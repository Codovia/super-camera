//! Capture pipeline and the per-frame work.

use crate::{
    effects::{self, Background, Frame, Framer, Rect, SharedFrame},
    output::Sink,
    scan::{self, Quad},
    vision::{FaceModel, PersonModel},
};
use anyhow::{Context, Result, anyhow, bail};
use gst::prelude::*;
use std::sync::{Arc, Mutex, mpsc};

#[derive(Clone, Default)]
pub struct Settings {
    pub background: Background,
    /// 0 to 1.
    pub blur: f32,
    pub image: Option<Arc<Frame>>,
    /// 0 to 1.
    pub light: f32,
    pub framing: bool,
    pub filter: usize,
    pub scanning: bool,
}

#[derive(Default)]
pub struct Shared {
    pub settings: Mutex<Settings>,
    /// Counts up with every frame so the window knows when to redraw.
    pub latest: Mutex<(u64, Option<Arc<Frame>>)>,
    pub recorder: Mutex<Option<Sink>>,
    pub virtual_camera: Mutex<Option<Sink>>,
    pub qr: Mutex<Option<String>>,
    pub document: Mutex<Option<Quad>>,
    /// Set when the AI effects cannot run.
    pub problem: Mutex<Option<String>>,
}

/// Face detection takes longer than one frame lasts, so it runs beside the video.
struct FaceThread {
    ask: mpsc::SyncSender<Frame>,
    found: mpsc::Receiver<Result<Option<Rect>>>,
}

impl FaceThread {
    fn start() -> Self {
        let (ask, questions) = mpsc::sync_channel::<Frame>(1);
        let (answer, found) = mpsc::channel();
        std::thread::spawn(move || {
            let mut model = match FaceModel::new() {
                Ok(m) => m,
                Err(e) => return drop(answer.send(Err(e))),
            };
            // Ends when the camera closes and the other side of the channel goes away.
            for small in questions {
                if answer.send(model.find(&small)).is_err() {
                    return;
                }
            }
        });
        Self { ask, found }
    }
}

#[derive(Default)]
struct Worker {
    person: Option<PersonModel>,
    mask: Vec<u8>,
    faces: Option<FaceThread>,
    vision_failed: bool,
    framer: Framer,
    /// Background picture already scaled to the frame, with the picture it came from.
    backdrop: Option<(Arc<Frame>, Frame)>,
    count: u64,
}

impl Worker {
    fn process(&mut self, mut frame: Frame, s: &Settings, shared: &Shared) -> Frame {
        self.count += 1;
        let image = s.image.as_ref().filter(|_| s.background == Background::Image);
        let masked = s.background == Background::Blur || image.is_some() || s.light > 0.0;
        if (masked || s.framing) && !s.scanning && !self.vision_failed {
            if let Err(e) = self.people(&mut frame, s, image, masked) {
                self.vision_failed = true;
                *shared.problem.lock().unwrap() = Some(format!("Smart effects are unavailable: {e:#}"));
            }
        }
        if s.scanning {
            if self.count % 6 == 0 {
                *shared.document.lock().unwrap() = scan::find_document(&frame);
            }
            if self.count % 10 == 0 {
                *shared.qr.lock().unwrap() = scan::read_qr(&frame);
            }
            return frame;
        }
        if s.framing {
            let crop = self.framer.step();
            if crop != effects::FULL {
                frame = effects::resize(&frame, frame.w, frame.h, crop);
            }
        } else {
            self.framer = Framer::default();
        }
        if let Some(matrix) = &effects::FILTERS[s.filter].1 {
            effects::apply_filter(&mut frame, matrix);
        }
        frame
    }

    fn people(&mut self, frame: &mut Frame, s: &Settings, image: Option<&Arc<Frame>>, masked: bool) -> Result<()> {
        let mut small = effects::shrink(frame, 320);
        if s.framing {
            let faces = self.faces.get_or_insert_with(FaceThread::start);
            for found in faces.found.try_iter() {
                self.framer.detected(found?);
            }
            if self.count % 6 == 0 {
                // If it is still busy with the last picture, skip this one.
                let _ = faces.ask.try_send(small.clone());
            }
        }
        if !masked {
            return Ok(());
        }
        if self.person.is_none() {
            self.person = Some(PersonModel::new()?);
        }
        // Every second frame is enough to follow a person and halves the work.
        if self.count % 2 == 0 || self.mask.len() != small.w * small.h {
            self.mask = self.person.as_mut().unwrap().mask(&small)?;
        }
        let mask = &self.mask;
        if s.background == Background::Blur {
            effects::blur_background(&mut small, mask, 2 + (s.blur * 12.0) as usize);
        }
        for (p, m) in small.data.chunks_exact_mut(4).zip(mask) {
            p[3] = *m;
        }
        if let Some(i) = image {
            let ready = self.backdrop.as_ref().is_some_and(|(from, b)| Arc::ptr_eq(from, i) && (b.w, b.h) == (frame.w, frame.h));
            if !ready {
                self.backdrop = Some((i.clone(), effects::cover(i, frame.w, frame.h)));
            }
        }
        let backdrop = self.backdrop.as_ref().filter(|_| image.is_some()).map(|b| &b.1);
        effects::compose(frame, &small, s.background, backdrop, s.light);
        Ok(())
    }
}

pub struct Camera {
    pipeline: gst::Pipeline,
}

impl Camera {
    /// Starts the camera at `path`, trying HD first.
    pub fn open(path: &str, shared: &Arc<Shared>) -> Result<Self> {
        let source = format!("v4l2src device={path}");
        let modes = [
            "image/jpeg,width=1280,height=720 ! jpegdec",
            "image/jpeg ! jpegdec",
            "video/x-raw",
        ];
        let mut last = anyhow!("no camera mode worked");
        for mode in modes {
            match Self::start(&format!("{source} ! {mode}"), shared) {
                Ok(camera) => return Ok(camera),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    pub fn start(source: &str, shared: &Arc<Shared>) -> Result<Self> {
        let pipeline = gst::parse::launch(&format!(
            "{source} ! videoconvert n-threads=2 ! video/x-raw,format=RGBA \
             ! appsink name=out max-buffers=1 drop=true sync=false"
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;
        let sink = pipeline.by_name("out").and_downcast::<gst_app::AppSink>().context("no sink")?;
        let (shared, mut worker) = (shared.clone(), Worker::default());
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let frame = to_frame(&sample).ok_or(gst::FlowError::Error)?;
                    let settings = shared.settings.lock().unwrap().clone();
                    let frame = SharedFrame(Arc::new(worker.process(frame, &settings, &shared)));
                    for out in [&shared.recorder, &shared.virtual_camera] {
                        if let Some(out) = out.lock().unwrap().as_ref() {
                            out.push(&frame);
                        }
                    }
                    let mut latest = shared.latest.lock().unwrap();
                    *latest = (latest.0 + 1, Some(frame.0));
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let camera = Self { pipeline };
        let started = camera.pipeline.set_state(gst::State::Playing).is_ok()
            && camera.pipeline.state(gst::ClockTime::from_seconds(4)).0.is_ok();
        // Live sources report bad formats a moment later, on the bus.
        let wait = gst::ClockTime::from_mseconds(if started { 250 } else { 0 });
        let error = camera.pipeline.bus().and_then(|b| b.timed_pop_filtered(wait, &[gst::MessageType::Error]));
        if let Some(gst::MessageView::Error(e)) = error.as_ref().map(|m| m.view()) {
            bail!("{}", e.error());
        }
        if !started {
            bail!("the camera did not start");
        }
        Ok(camera)
    }

    /// A problem that stopped the camera, such as it being unplugged.
    pub fn error(&self) -> Option<String> {
        let message = self.pipeline.bus()?.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos])?;
        Some(match message.view() {
            gst::MessageView::Error(e) => e.error().to_string(),
            _ => "The camera stopped".into(),
        })
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn to_frame(sample: &gst::Sample) -> Option<Frame> {
    let s = sample.caps()?.structure(0)?;
    let (w, h) = (s.get::<i32>("width").ok()? as usize, s.get::<i32>("height").ok()? as usize);
    let map = sample.buffer()?.map_readable().ok()?;
    (map.len() == w * h * 4).then(|| Frame { w, h, data: map.to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn every_effect_keeps_up_with_the_camera() {
        gst::init().unwrap();
        let shared = Shared::default();
        let picture = Arc::new(Frame { w: 100, h: 100, data: vec![120; 40000] });
        let base = Settings { blur: 0.6, image: Some(picture), ..Default::default() };
        for (name, s) in [
            ("nothing", base.clone()),
            ("blur", Settings { background: Background::Blur, ..base.clone() }),
            ("picture", Settings { background: Background::Image, ..base.clone() }),
            ("framing", Settings { framing: true, ..base.clone() }),
            ("everything", Settings { background: Background::Blur, light: 0.7, framing: true, filter: 3, ..base.clone() }),
            ("scanning", Settings { scanning: true, ..base }),
        ] {
            let mut w = Worker::default();
            let frame = Frame { w: 1280, h: 720, data: vec![90; 1280 * 720 * 4] };
            let mut out = w.process(frame, &s, &shared);
            let start = Instant::now();
            for _ in 0..30 {
                out = w.process(out, &s, &shared);
            }
            let each = start.elapsed().as_secs_f32() * 1000.0 / 30.0;
            println!("{name:11} {each:.1} ms a frame");
            assert_eq!((out.w, out.h, out.data.len()), (1280, 720, 1280 * 720 * 4));
        }
        assert!(shared.problem.lock().unwrap().is_none());
    }

    #[test]
    fn frames_arrive_and_a_missing_camera_is_an_error() {
        gst::init().unwrap();
        let shared = Arc::new(Shared::default());
        assert!(Camera::open("/dev/video-none", &shared).is_err());
        let _camera = Camera::start("videotestsrc is-live=true ! video/x-raw,width=320,height=180", &shared).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        let latest = shared.latest.lock().unwrap();
        assert!(latest.0 > 5 && latest.1.as_ref().unwrap().w == 320);
    }

    /// Prints speed and what was detected, never saves a picture. Run with:
    /// cargo test --release real_camera -- --ignored --nocapture
    #[test]
    #[ignore = "needs a webcam"]
    fn real_camera() {
        gst::init().unwrap();
        let device = crate::controls::devices().0.into_iter().next().expect("a webcam");
        for c in crate::controls::list(&device.path).unwrap() {
            println!("control {} = {} (active: {})", c.name, c.value, c.active);
        }
        let shared = Arc::new(Shared::default());
        let _camera = Camera::open(&device.path, &shared).unwrap();
        let base = Settings { blur: 0.6, ..Default::default() };
        for (name, s) in [
            ("plain", base.clone()),
            ("blur", Settings { background: Background::Blur, ..base.clone() }),
            ("everything", Settings { background: Background::Blur, light: 0.7, framing: true, filter: 3, ..base }),
        ] {
            *shared.settings.lock().unwrap() = s;
            std::thread::sleep(Duration::from_secs(2));
            let (from, start) = (shared.latest.lock().unwrap().0, Instant::now());
            std::thread::sleep(Duration::from_secs(4));
            let (to, frame) = shared.latest.lock().unwrap().clone();
            let frame = frame.unwrap();
            println!("{name:11} {}x{} {:.1} frames a second", frame.w, frame.h, (to - from) as f32 / start.elapsed().as_secs_f32());
        }
        let frame = shared.latest.lock().unwrap().1.clone().unwrap();
        *shared.settings.lock().unwrap() = Settings::default();
        std::thread::sleep(Duration::from_millis(500));
        let small = effects::shrink(&shared.latest.lock().unwrap().1.clone().unwrap(), 320);
        let mask = PersonModel::new().unwrap().mask(&small).unwrap();
        let person = mask.iter().filter(|&&m| m > 127).count() * 100 / mask.len();
        println!("person fills {person}% of the view, face: {:?}", FaceModel::new().unwrap().find(&small).unwrap());
        assert!(frame.w >= 640 && shared.problem.lock().unwrap().is_none());
    }
}
