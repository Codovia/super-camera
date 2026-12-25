//! Person mask and face detection, on the processor, with ONNX Runtime.

use crate::effects::{FULL, Frame, Rect, resize};
use anyhow::{Context, Result, anyhow};
use ort::{environment::Environment, inputs, session::Session, value::TensorRef};
use std::sync::Mutex;

const MASK_W: usize = 256;
const MASK_H: usize = 144;
const FACE: usize = 640;

/// Marks which pixels are a person.
pub struct PersonModel {
    session: Session,
    mask: Vec<f32>,
}

/// Finds faces.
pub struct FaceModel(Session);

/// ONNX Runtime can be started only once per process, but cameras come and go.
fn environment() -> Result<Environment> {
    static STARTED: Mutex<Option<Environment>> = Mutex::new(None);
    let mut started = STARTED.lock().unwrap();
    if started.is_none() {
        let env = ort::init_from("/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23")
            .context("ONNX Runtime 1.23 is missing (package libonnxruntime1.23)")?
            .build()?;
        *started = Some(env);
    }
    Ok(started.clone().unwrap())
}

/// Turns RGBA into the planar float layout both models expect.
fn planar(frame: &Frame, w: usize, h: usize, order: [usize; 3], scale: f32) -> Vec<f32> {
    let mut out = vec![0.0; w * h * 3];
    for (plane, c) in out.chunks_exact_mut(w * h).zip(order) {
        for (row, src) in plane.chunks_exact_mut(w).zip(frame.data.chunks_exact(frame.w * 4)) {
            for (v, p) in row.iter_mut().zip(src.chunks_exact(4)) {
                *v = p[c] as f32 * scale;
            }
        }
    }
    out
}

fn load(model: &[u8], threads: usize) -> Result<Session> {
    let builder = Session::builder(&environment()?)?.with_intra_threads(threads);
    Ok(builder.map_err(|e| anyhow!("{e}"))?.commit_from_memory(model)?)
}

impl PersonModel {
    pub fn new() -> Result<Self> {
        let session = load(include_bytes!("../models/selfie_segmentation_landscape.onnx"), 2)?;
        Ok(Self { session, mask: vec![0.0; MASK_W * MASK_H] })
    }

    /// Person mask (0 to 255) at the size of `small`, steadied over time.
    pub fn mask(&mut self, small: &Frame) -> Result<Vec<u8>> {
        let input = planar(&resize(small, MASK_W, MASK_H, FULL), MASK_W, MASK_H, [0, 1, 2], 1.0 / 255.0);
        let tensor = TensorRef::from_array_view(([1usize, 3, MASK_H, MASK_W], input.as_slice()))?;
        let outputs = self.session.run(inputs![tensor])?;
        let (_, alpha) = outputs[0].try_extract_tensor::<f32>()?;
        for (m, a) in self.mask.iter_mut().zip(alpha) {
            *m = *m * 0.25 + a * 0.75;
        }
        let data = self
            .mask
            .iter()
            .flat_map(|m| [(((m - 0.25) * 2.0).clamp(0.0, 1.0) * 255.0) as u8; 4])
            .collect();
        let mask = resize(&Frame { w: MASK_W, h: MASK_H, data }, small.w, small.h, FULL);
        Ok(mask.data.chunks_exact(4).map(|p| p[0]).collect())
    }
}

impl FaceModel {
    pub fn new() -> Result<Self> {
        Ok(Self(load(include_bytes!("../models/face_detection_yunet_2023mar.onnx"), 1)?))
    }

    /// Box around every face in view.
    pub fn find(&mut self, small: &Frame) -> Result<Option<Rect>> {
        let scale = FACE as f32 / small.w.max(small.h) as f32;
        let (w, h) = ((small.w as f32 * scale) as usize, (small.h as f32 * scale) as usize);
        let input = planar(&resize(small, w, h, FULL), FACE, FACE, [2, 1, 0], 1.0);
        let tensor = TensorRef::from_array_view(([1usize, 3, FACE, FACE], input.as_slice()))?;
        let outputs = self.0.run(inputs![tensor])?;
        let mut boxes = Vec::new();
        for stride in [8, 16, 32] {
            let get = |name: &str| -> Result<&[f32]> {
                Ok(outputs[format!("{name}_{stride}").as_str()].try_extract_tensor::<f32>()?.1)
            };
            decode(stride, get("cls")?, get("obj")?, get("bbox")?, &mut boxes);
        }
        Ok(surround(&boxes, w as f32, h as f32))
    }
}

/// YuNet predicts, per grid cell, a score and a box relative to that cell. Boxes are x0, y0, x1, y1.
fn decode(stride: usize, cls: &[f32], obj: &[f32], bbox: &[f32], out: &mut Vec<[f32; 4]>) {
    let (cols, s) = (FACE / stride, stride as f32);
    for (i, b) in bbox.chunks_exact(4).enumerate() {
        if (cls[i].clamp(0.0, 1.0) * obj[i].clamp(0.0, 1.0)).sqrt() < 0.75 {
            continue;
        }
        let (cx, cy) = (((i % cols) as f32 + b[0]) * s, ((i / cols) as f32 + b[1]) * s);
        let (w, h) = (b[2].exp() * s, b[3].exp() * s);
        out.push([cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0]);
    }
}

fn surround(boxes: &[[f32; 4]], w: f32, h: f32) -> Option<Rect> {
    let all = boxes.iter().copied().reduce(|a, b| {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    })?;
    Some(Rect { x: all[0] / w, y: all[1] / h, w: (all[2] - all[0]) / w, h: (all[3] - all[1]) / h })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects;

    #[test]
    fn face_boxes_decode_to_the_right_place() {
        let cells = 20 * 20;
        let (mut score, mut bbox) = (vec![0.0; cells], vec![0.0; cells * 4]);
        score[5 * 20 + 10] = 1.0;
        bbox[(5 * 20 + 10) * 4 + 2] = 4f32.ln();
        bbox[(5 * 20 + 10) * 4 + 3] = 2f32.ln();
        let mut boxes = Vec::new();
        decode(32, &score, &score, &bbox, &mut boxes);
        assert_eq!(boxes.len(), 1);
        let r = surround(&boxes, 640.0, 360.0).unwrap();
        assert!((r.x - 0.4).abs() < 1e-3 && (r.w - 0.2).abs() < 1e-3 && (r.h - 64.0 / 360.0).abs() < 1e-3);
        assert!(surround(&[], 1.0, 1.0).is_none());
    }

    #[test]
    fn models_load_run_and_see_nobody_in_a_blank_view() {
        let (mut person, mut face) = (PersonModel::new().unwrap(), FaceModel::new().unwrap());
        let blank = Frame { w: 320, h: 180, data: [90, 90, 90, 255].repeat(320 * 180) };
        let time = |f: &mut dyn FnMut()| {
            f();
            let t = std::time::Instant::now();
            (0..20).for_each(|_| f());
            t.elapsed().as_secs_f32() * 50.0
        };
        assert!(face.find(&blank).unwrap().is_none());
        let mask = person.mask(&blank).unwrap();
        assert_eq!(mask.len(), 320 * 180);
        println!("person mask {:.1} ms", time(&mut || drop(person.mask(&blank).unwrap())));
        let mut frame = Frame { w: 1280, h: 720, data: vec![90; 1280 * 720 * 4] };
        let mut small = effects::shrink(&frame, 320);
        println!("shrink      {:.1} ms", time(&mut || small = effects::shrink(&frame, 320)));
        println!("blur        {:.1} ms", time(&mut || effects::blur_background(&mut small, &mask, 8)));
        println!("enlarge     {:.1} ms", time(&mut || drop(resize(&small, 1280, 720, FULL))));
        println!("compose     {:.1} ms", time(&mut || effects::compose(&mut frame, &small, effects::Background::Blur, None, 0.5)));
        println!("faces       {:.1} ms", time(&mut || assert!(face.find(&blank).unwrap().is_none())));
    }
}
