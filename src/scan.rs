//! QR codes, and finding and straightening documents.

use crate::effects::{Frame, shrink};

/// Corners as fractions of the frame: top left, top right, bottom right, bottom left.
pub type Quad = [(f32, f32); 4];

fn luma(p: &[u8]) -> u8 {
    ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8
}

pub fn read_qr(frame: &Frame) -> Option<String> {
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(frame.w, frame.h, |x, y| {
        luma(&frame.data[(y * frame.w + x) * 4..])
    });
    img.detect_grids().iter().find_map(|g| g.decode().ok()).map(|(_, text)| text)
}

/// Brightness level that best separates light from dark (Otsu's method).
fn threshold(pixels: &[u8]) -> u8 {
    let mut hist = [0f64; 256];
    for &p in pixels {
        hist[p as usize] += 1.0;
    }
    let total = pixels.len() as f64;
    let sum: f64 = hist.iter().enumerate().map(|(i, n)| i as f64 * n).sum();
    let (mut below, mut sum_below, mut best, mut level) = (0.0, 0.0, 0.0, 0);
    for (i, n) in hist.iter().enumerate() {
        below += n;
        sum_below += i as f64 * n;
        if below == 0.0 || below == total {
            continue;
        }
        let gap = sum_below / below - (sum - sum_below) / (total - below);
        let score = below * (total - below) * gap * gap;
        if score > best {
            (best, level) = (score, i as u8);
        }
    }
    level
}

/// Finds the largest bright four-sided shape.
/// shortcut: needs paper lighter than the table, switch to edge detection if that is not enough.
pub fn find_document(frame: &Frame) -> Option<Quad> {
    let small = shrink(frame, 320);
    let (w, h) = (small.w, small.h);
    let gray: Vec<u8> = small.data.chunks_exact(4).map(luma).collect();
    let level = threshold(&gray);
    let mut seen: Vec<bool> = gray.iter().map(|&g| g <= level).collect();
    let mut best: Vec<usize> = Vec::new();
    for start in 0..seen.len() {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut region = vec![start];
        let mut next = 0;
        while next < region.len() {
            let i = region[next];
            next += 1;
            let (x, y) = (i % w, i / w);
            let around = [(x > 0, i.wrapping_sub(1)), (x + 1 < w, i + 1), (y > 0, i.wrapping_sub(w)), (y + 1 < h, i + w)];
            for (inside, j) in around {
                if inside && !seen[j] {
                    seen[j] = true;
                    region.push(j);
                }
            }
        }
        if region.len() > best.len() {
            best = region;
        }
    }
    if best.len() < w * h / 12 {
        return None;
    }
    let corner = |score: fn(i32, i32) -> i32| {
        let i = *best.iter().max_by_key(|&&i| score((i % w) as i32, (i / w) as i32)).unwrap();
        ((i % w) as f32, (i / w) as f32)
    };
    let q = [
        corner(|x, y| -x - y),
        corner(|x, y| x - y),
        corner(|x, y| x + y),
        corner(|x, y| y - x),
    ];
    let area = (0..4)
        .map(|i| {
            let (a, b) = (q[i], q[(i + 1) % 4]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum::<f32>()
        / 2.0;
    // Print inside the page leaves holes, so allow some, but reject shapes that are not a page.
    let filled = best.len() as f32 / area.max(1.0);
    let whole_view = area > 0.97 * (w * h) as f32;
    if area < (w * h) as f32 / 12.0 || !(0.6..1.2).contains(&filled) || whole_view {
        return None;
    }
    Some(q.map(|(x, y)| ((x + 0.5) / w as f32, (y + 0.5) / h as f32)))
}

/// Perspective transform that maps the unit square onto `q`.
fn unit_square_to(q: [(f32, f32); 4]) -> [f32; 8] {
    let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = q;
    let (dx1, dx2, dx3) = (x1 - x2, x3 - x2, x0 - x1 + x2 - x3);
    let (dy1, dy2, dy3) = (y1 - y2, y3 - y2, y0 - y1 + y2 - y3);
    let det = dx1 * dy2 - dx2 * dy1;
    let g = (dx3 * dy2 - dx2 * dy3) / det;
    let h = (dx1 * dy3 - dx3 * dy1) / det;
    [x1 - x0 + g * x1, x3 - x0 + h * x3, x0, y1 - y0 + g * y1, y3 - y0 + h * y3, y0, g, h]
}

/// Cuts out `quad` as a flat rectangle and stretches contrast so paper looks white.
pub fn straighten(frame: &Frame, quad: &Quad) -> Frame {
    let q = quad.map(|(x, y)| (x * frame.w as f32, y * frame.h as f32));
    let side = |a: usize, b: usize| (q[a].0 - q[b].0).hypot(q[a].1 - q[b].1);
    let w = (side(0, 1).max(side(3, 2)) as usize).max(1);
    let h = (side(0, 3).max(side(1, 2)) as usize).max(1);
    let m = unit_square_to(q);
    let mut data = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
            let d = m[6] * u + m[7] * v + 1.0;
            let sx = ((m[0] * u + m[1] * v + m[2]) / d - 0.5).clamp(0.0, (frame.w - 1) as f32);
            let sy = ((m[3] * u + m[4] * v + m[5]) / d - 0.5).clamp(0.0, (frame.h - 1) as f32);
            let (x0, y0) = (sx as usize, sy as usize);
            let (x1, y1) = ((x0 + 1).min(frame.w - 1), (y0 + 1).min(frame.h - 1));
            let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
            for c in 0..4 {
                let at = |x: usize, y: usize| frame.data[(y * frame.w + x) * 4 + c] as f32;
                let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
                let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
                data.push((top * (1.0 - fy) + bottom * fy + 0.5) as u8);
            }
        }
    }
    stretch(&mut data);
    Frame { w, h, data }
}

fn stretch(data: &mut [u8]) {
    let mut lum: Vec<u8> = data.chunks_exact(4).map(luma).collect();
    lum.sort_unstable();
    let (low, high) = (lum[lum.len() / 100] as f32, lum[lum.len() * 7 / 10] as f32);
    if high - low < 30.0 {
        return;
    }
    let lut: [u8; 256] =
        std::array::from_fn(|i| ((i as f32 - low) * 250.0 / (high - low)).clamp(0.0, 255.0) as u8);
    for p in data.chunks_exact_mut(4) {
        for v in &mut p[..3] {
            *v = lut[*v as usize];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dark table with a bright, tilted page whose left half is lighter than its right.
    fn table_with_page() -> (Frame, [(f32, f32); 4]) {
        let (w, h) = (1280, 720);
        let q = [(300.0, 120.0), (900.0, 160.0), (960.0, 620.0), (260.0, 580.0)];
        let inside = |x: f32, y: f32| {
            (0..4).all(|i| {
                let (a, b): ((f32, f32), (f32, f32)) = (q[i], q[(i + 1) % 4]);
                (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0) >= 0.0
            })
        };
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = if inside(x as f32, y as f32) { 220 } else { 40 };
                data.extend([v, v, v, 255]);
            }
        }
        (Frame { w, h, data }, q)
    }

    #[test]
    fn finds_and_straightens_a_tilted_page() {
        let (frame, truth) = table_with_page();
        let quad = find_document(&frame).expect("page should be found");
        for (found, real) in quad.iter().zip(truth) {
            assert!((found.0 * 1280.0 - real.0).abs() < 12.0 && (found.1 * 720.0 - real.1).abs() < 12.0, "{found:?} vs {real:?}");
        }
        let page = straighten(&frame, &quad);
        assert!((600..740).contains(&page.w) && (420..500).contains(&page.h));
        let light = page.data.chunks(4).filter(|p| p[0] > 200).count();
        assert!(light as f32 > 0.95 * (page.w * page.h) as f32, "result should be nearly all page");
    }

    #[test]
    fn corners_map_exactly() {
        let q = [(10.0, 20.0), (110.0, 30.0), (120.0, 140.0), (5.0, 125.0)];
        let m = unit_square_to(q);
        for ((u, v), want) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].into_iter().zip(q) {
            let d = m[6] * u + m[7] * v + 1.0;
            let got = ((m[0] * u + m[1] * v + m[2]) / d, (m[3] * u + m[4] * v + m[5]) / d);
            assert!((got.0 - want.0).abs() < 0.01 && (got.1 - want.1).abs() < 0.01);
        }
    }

    #[test]
    fn reads_a_qr_code_inside_a_larger_view() {
        let code = qrcode::QrCode::new("https://example.com/a?b=1").unwrap();
        let (n, dots) = (code.width(), code.to_colors());
        let mut f = Frame { w: 1280, h: 720, data: [190, 190, 190, 255].repeat(1280 * 720) };
        for y in 0..(n + 8) * 8 {
            for x in 0..(n + 8) * 8 {
                let (cx, cy) = ((x / 8).wrapping_sub(4), (y / 8).wrapping_sub(4));
                let dark = cx < n && cy < n && dots[cy * n + cx] == qrcode::Color::Dark;
                let at = ((y + 150) * 1280 + x + 400) * 4;
                f.data[at..at + 3].fill(if dark { 30 } else { 245 });
            }
        }
        assert_eq!(read_qr(&f).as_deref(), Some("https://example.com/a?b=1"));
    }

    #[test]
    fn plain_views_have_no_document() {
        for v in [0, 128, 255] {
            let f = Frame { w: 640, h: 360, data: [v, v, v, 255].repeat(640 * 360) };
            assert!(find_document(&f).is_none() && read_qr(&f).is_none());
        }
    }
}
