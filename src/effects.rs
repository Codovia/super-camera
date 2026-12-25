//! Pixel work. Every frame is tightly packed RGBA.

use std::sync::Arc;

#[derive(Clone)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

/// Lets one finished frame be shared with GTK and GStreamer without copying.
#[derive(Clone)]
pub struct SharedFrame(pub Arc<Frame>);

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        &self.0.data
    }
}

/// Area of a frame, as fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const FULL: Rect = Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Background {
    #[default]
    Off,
    Blur,
    Image,
}

/// Colour matrix rows: red, green, blue, constant.
type Matrix = [[f32; 4]; 3];

pub const FILTERS: [(&str, Option<Matrix>); 8] = [
    ("None", None),
    ("Mono", Some([[0.30, 0.59, 0.11, 0.0]; 3])),
    ("Noir", Some([[0.45, 0.89, 0.16, -64.0]; 3])),
    (
        "Sepia",
        Some([[0.39, 0.77, 0.19, 0.0], [0.35, 0.69, 0.17, 0.0], [0.27, 0.53, 0.13, 0.0]]),
    ),
    (
        "Vivid",
        Some([[1.35, -0.29, -0.06, 0.0], [-0.15, 1.21, -0.06, 0.0], [-0.15, -0.29, 1.44, 0.0]]),
    ),
    ("Warm", Some([[1.10, 0.0, 0.0, 6.0], [0.0, 1.02, 0.0, 2.0], [0.0, 0.0, 0.86, 0.0]])),
    ("Cool", Some([[0.88, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 2.0], [0.0, 0.0, 1.12, 6.0]])),
    ("Fade", Some([[0.80, 0.0, 0.0, 38.0], [0.0, 0.80, 0.0, 36.0], [0.0, 0.0, 0.76, 42.0]])),
];

/// Runs `f(row_index, row)` over all rows, split across a few threads.
fn par_rows(data: &mut [u8], row: usize, f: impl Fn(usize, &mut [u8]) + Sync) {
    if data.is_empty() {
        return;
    }
    let chunk = (data.len() / row).div_ceil(3);
    std::thread::scope(|s| {
        for (i, part) in data.chunks_mut(chunk * row).enumerate() {
            let f = &f;
            s.spawn(move || {
                for (j, r) in part.chunks_mut(row).enumerate() {
                    f(i * chunk + j, r);
                }
            });
        }
    });
}

/// Source pixels either side of output position `i`, and the blend weight (0..256).
fn sample(i: usize, n: usize, start: f32, len: f32, max: usize) -> (usize, usize, u32) {
    let p = (start + (i as f32 + 0.5) * len / n as f32 - 0.5).clamp(0.0, (max - 1) as f32);
    let i0 = p as usize;
    (i0, (i0 + 1).min(max - 1), ((p - i0 as f32) * 256.0) as u32)
}

/// Blend of two rows; `f` is the weight of `b`, 0 to 256.
fn blend_rows(out: &mut [u8], a: &[u8], b: &[u8], f: u32) {
    let (fa, fb) = (256 - f as u16, f as u16);
    for ((o, &a), &b) in out.iter_mut().zip(a).zip(b) {
        *o = ((a as u16 * fa + b as u16 * fb) >> 8) as u8;
    }
}

/// Stretches the rows of `src` that `crop` needs to `w` pixels wide. Doing this once per
/// source row, then blending rows, is several times faster than blending four pixels each time.
fn stretch_rows(src: &Frame, w: usize, crop: Rect) -> (usize, Vec<u8>) {
    let (sw, sh) = (src.w as f32, src.h as f32);
    let xs: Vec<_> = (0..w).map(|x| sample(x, w, crop.x * sw, crop.w * sw, src.w)).collect();
    let first = ((crop.y * sh - 0.5).max(0.0) as usize).min(src.h - 1);
    let last = (((crop.y + crop.h) * sh).ceil() as usize + 1).clamp(first + 1, src.h);
    let mut rows = vec![0; w * 4 * (last - first)];
    par_rows(&mut rows, w * 4, |y, row| {
        let line = &src.data[(first + y) * src.w * 4..][..src.w * 4];
        for (px, &(x0, x1, f)) in row.chunks_exact_mut(4).zip(&xs) {
            let (l, r) = (&line[x0 * 4..][..4], &line[x1 * 4..][..4]);
            for c in 0..4 {
                px[c] = ((l[c] as u32 * (256 - f) + r[c] as u32 * f) >> 8) as u8;
            }
        }
    });
    (first, rows)
}

/// Bilinear scale of the `crop` area of `src` to `w` x `h`.
pub fn resize(src: &Frame, w: usize, h: usize, crop: Rect) -> Frame {
    let (first, rows) = stretch_rows(src, w, crop);
    let mut data = vec![0; w * h * 4];
    par_rows(&mut data, w * 4, |y, row| {
        let (y0, y1, f) = sample(y, h, crop.y * src.h as f32, crop.h * src.h as f32, src.h);
        let line = |y: usize| &rows[(y - first).min(rows.len() / (w * 4) - 1) * w * 4..][..w * 4];
        blend_rows(row, line(y0), line(y1), f);
    });
    Frame { w, h, data }
}

/// Scale `src` to cover `w` x `h`, cutting off what does not fit.
pub fn cover(src: &Frame, w: usize, h: usize) -> Frame {
    let (from, to) = (src.w as f32 / src.h as f32, w as f32 / h as f32);
    let (cw, ch) = if from > to { (to / from, 1.0) } else { (1.0, from / to) };
    let crop = Rect { x: (1.0 - cw) / 2.0, y: (1.0 - ch) / 2.0, w: cw, h: ch };
    resize(src, w, h, crop)
}

/// Average blocks of pixels so the result is at most about `target` wide.
pub fn shrink(src: &Frame, target: usize) -> Frame {
    let f = (src.w / target).max(1);
    let (w, h) = (src.w / f, src.h / f);
    let mut data = vec![0; w * h * 4];
    par_rows(&mut data, w * 4, |y, row| {
        let mut sums = vec![0u32; w * 4];
        for line in 0..f {
            let src_row = &src.data[(y * f + line) * src.w * 4..][..w * f * 4];
            for (sum, block) in sums.chunks_exact_mut(4).zip(src_row.chunks_exact(f * 4)) {
                for px in block.chunks_exact(4) {
                    for c in 0..4 {
                        sum[c] += px[c] as u32;
                    }
                }
            }
        }
        for (out, sum) in row.iter_mut().zip(&sums) {
            *out = (sum / (f * f) as u32) as u8;
        }
    });
    Frame { w, h, data }
}

/// Horizontal box blur that writes its result transposed; run it twice for both directions.
fn box_blur(src: &[[f32; 4]], w: usize, h: usize, r: usize) -> Vec<[f32; 4]> {
    let mut out = vec![[0.0; 4]; w * h];
    let norm = 1.0 / (2 * r + 1) as f32;
    for y in 0..h {
        let row = &src[y * w..][..w];
        let at = |x: isize| row[x.clamp(0, w as isize - 1) as usize];
        let mut sum = [0.0f32; 4];
        for x in -(r as isize)..=r as isize {
            let p = at(x);
            for c in 0..4 {
                sum[c] += p[c];
            }
        }
        for x in 0..w {
            out[x * h + y] = sum.map(|v| v * norm);
            let (add, sub) = (at((x + r + 1) as isize), at(x as isize - r as isize));
            for c in 0..4 {
                sum[c] += add[c] - sub[c];
            }
        }
    }
    out
}

/// Blur only the background of `small`, so the person's colours do not leak into it.
pub fn blur_background(small: &mut Frame, mask: &[u8], radius: usize) {
    let (w, h) = (small.w, small.h);
    let mut buf: Vec<[f32; 4]> = small
        .data
        .chunks_exact(4)
        .zip(mask)
        .map(|(p, &m)| {
            let k = 1.0 - m as f32 / 255.0;
            [p[0] as f32 * k, p[1] as f32 * k, p[2] as f32 * k, k]
        })
        .collect();
    for _ in 0..2 {
        buf = box_blur(&buf, w, h, radius);
        buf = box_blur(&buf, h, w, radius);
    }
    for (p, b) in small.data.chunks_exact_mut(4).zip(&buf) {
        if b[3] > 0.004 {
            for c in 0..3 {
                p[c] = (b[c] / b[3]).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Mixes one row. `up` holds the mask in its alpha channel; `back` is the background row,
/// or None to keep the original. `lift` and `dim` are 0 to 256.
fn mix_row(row: &mut [u8], up: &[u8], back: Option<&[u8]>, lift: u32, dim: u32) {
    let mix = |fg: u8, back: u8, a: u32| {
        let (fg, back) = (fg as u32, (back as u32 * dim) >> 8);
        // A curve that brightens mid tones and leaves black and white alone.
        let fg = fg + ((fg * (255 - fg) * lift) >> 16);
        // (x * 257) >> 16 is x / 255 for this range.
        ((fg * a + back * (255 - a) + 128) * 257 >> 16) as u8
    };
    match back {
        Some(back) => {
            for ((px, u), b) in row.chunks_exact_mut(4).zip(up.chunks_exact(4)).zip(back.chunks_exact(4)) {
                let a = u[3] as u32;
                px.copy_from_slice(&[mix(px[0], b[0], a), mix(px[1], b[1], a), mix(px[2], b[2], a), 255]);
            }
        }
        None => {
            for (px, u) in row.chunks_exact_mut(4).zip(up.chunks_exact(4)) {
                let a = u[3] as u32;
                px.copy_from_slice(&[mix(px[0], px[0], a), mix(px[1], px[1], a), mix(px[2], px[2], a), 255]);
            }
        }
    }
}

/// Merge person and background. `small` carries the background colours and, in
/// its alpha channel, the person mask. `light` is 0 to 1.
pub fn compose(frame: &mut Frame, small: &Frame, bg: Background, image: Option<&Frame>, light: f32) {
    let stride = frame.w * 4;
    let up = resize(small, frame.w, frame.h, FULL);
    let (lift, dim) = ((light * 256.0) as u32, (256.0 - light * 77.0) as u32);
    par_rows(&mut frame.data, stride, |y, row| {
        let up = &up.data[y * stride..][..stride];
        let back = match (bg, image) {
            (Background::Blur, _) => Some(up),
            (Background::Image, Some(i)) => Some(&i.data[y * stride..][..stride]),
            _ => None,
        };
        mix_row(row, up, back, lift, dim);
    });
}

pub fn apply_filter(frame: &mut Frame, m: &Matrix) {
    let m = m.map(|r| r.map(|v| (v * 256.0) as i32));
    par_rows(&mut frame.data, frame.w * 4, |_, row| {
        for px in row.chunks_exact_mut(4) {
            let (r, g, b) = (px[0] as i32, px[1] as i32, px[2] as i32);
            for c in 0..3 {
                let v = (r * m[c][0] + g * m[c][1] + b * m[c][2] + m[c][3]) >> 8;
                px[c] = v.clamp(0, 255) as u8;
            }
        }
    });
}

/// Follows faces with a smooth crop.
pub struct Framer {
    current: Rect,
    target: Rect,
    missing: u32,
}

impl Default for Framer {
    fn default() -> Self {
        Self { current: FULL, target: FULL, missing: 0 }
    }
}

impl Framer {
    /// Feed a new detection: the box around all faces, or None when nobody is seen.
    pub fn detected(&mut self, faces: Option<Rect>) {
        let Some(f) = faces else {
            self.missing += 1;
            if self.missing >= 8 {
                self.target = FULL;
            }
            return;
        };
        self.missing = 0;
        let size = (f.h * 3.0).max(f.w * 1.6).clamp(0.45, 1.0);
        let max = 1.0 - size;
        let next = Rect {
            x: (f.x + f.w / 2.0 - size / 2.0).clamp(0.0, max),
            y: (f.y + f.h / 2.0 - size * 0.42).clamp(0.0, max),
            w: size,
            h: size,
        };
        // Ignore small movements so the picture does not wobble.
        let t = self.target;
        if (next.x - t.x).abs().max((next.y - t.y).abs()).max((next.w - t.w).abs()) > 0.05 {
            self.target = next;
        }
    }

    /// Crop for the next frame.
    pub fn step(&mut self) -> Rect {
        let ease = |c: f32, t: f32| if (t - c).abs() < 0.0005 { t } else { c + (t - c) * 0.1 };
        let (c, t) = (self.current, self.target);
        self.current =
            Rect { x: ease(c.x, t.x), y: ease(c.y, t.y), w: ease(c.w, t.w), h: ease(c.h, t.h) };
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, px: [u8; 4]) -> Frame {
        Frame { w, h, data: px.repeat(w * h) }
    }

    #[test]
    fn resizing_keeps_colour_and_crops_the_right_area() {
        assert_eq!(resize(&solid(8, 4, [9, 90, 200, 255]), 5, 7, FULL).data, solid(5, 7, [9, 90, 200, 255]).data);
        let mut f = solid(8, 8, [0, 0, 0, 255]);
        for y in 0..8 {
            for x in 4..8 {
                f.data[(y * 8 + x) * 4] = 255;
            }
        }
        let right = resize(&f, 4, 4, Rect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 });
        assert!(right.data.chunks(4).all(|p| p[0] > 120), "crop should show the red half");
        assert_eq!(shrink(&f, 2).data.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [0, 255, 0, 255]);
    }

    #[test]
    fn blur_and_image_change_only_the_background() {
        for (bg, image) in [(Background::Blur, None), (Background::Image, Some(solid(64, 64, [0, 0, 250, 255])))] {
            let mut frame = solid(64, 64, [200, 10, 10, 255]);
            let mut small = solid(16, 16, [10, 200, 10, 255]);
            for (i, p) in small.data.chunks_mut(4).enumerate() {
                p[3] = if i % 16 < 8 { 255 } else { 0 };
            }
            compose(&mut frame, &small, bg, image.as_ref(), 0.0);
            assert_eq!(&frame.data[..3], [200, 10, 10], "person untouched");
            let last = &frame.data[63 * 4..][..3];
            assert_eq!(last, if bg == Background::Blur { [10, 200, 10] } else { [0, 0, 250] });
        }
    }

    #[test]
    fn person_colour_does_not_leak_into_blurred_background() {
        let mut small = solid(32, 8, [0, 100, 0, 255]);
        let mask: Vec<u8> = (0..32 * 8).map(|i| if i % 32 < 16 { 255 } else { 0 }).collect();
        for (p, &m) in small.data.chunks_mut(4).zip(&mask) {
            if m == 255 {
                p[0] = 255;
            }
        }
        blur_background(&mut small, &mask, 4);
        assert!(small.data.chunks(4).skip(17).take(15).all(|p| p[0] == 0));
    }

    #[test]
    fn light_brightens_the_person_and_dims_the_rest() {
        let mut frame = solid(8, 8, [100, 100, 100, 255]);
        let mut small = solid(8, 8, [100, 100, 100, 0]);
        small.data[3] = 255;
        compose(&mut frame, &small, Background::Off, None, 1.0);
        assert!(frame.data[0] > 130 && frame.data[3] == 255 && *frame.data.iter().rev().nth(1).unwrap() < 80);
    }

    #[test]
    fn framing_follows_a_face_then_returns_to_the_full_view() {
        let mut f = Framer::default();
        let face = Rect { x: 0.8, y: 0.2, w: 0.1, h: 0.18 };
        f.detected(Some(face));
        let mut r = FULL;
        for _ in 0..200 {
            r = f.step();
            assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= 1.001 && r.y + r.h <= 1.001);
        }
        assert!(r.w < 0.6 && r.x <= face.x && r.x + r.w >= face.x + face.w);
        for _ in 0..8 {
            f.detected(None);
        }
        for _ in 0..200 {
            r = f.step();
        }
        assert_eq!(r, FULL);
    }

    #[test]
    fn filters_stay_in_range() {
        for (_, m) in FILTERS.iter().filter_map(|(n, m)| m.as_ref().map(|m| (n, m))) {
            let mut f = solid(2, 2, [255, 255, 255, 255]);
            apply_filter(&mut f, m);
            assert!(f.data[0] > 180 && f.data[3] == 255);
        }
    }
}
