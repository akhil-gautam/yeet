//! Render the 1024x1024 app icon to a PNG (scripts/bundle-macos.sh turns it into .icns).
//! cargo run --release -p yeet-gui --example icon -- gui/assets/icon.png
//!
//! The mark: a bold white ↗ (the yeet) on a graphite squircle, trailing a
//! small dot-matrix spray that fades away behind it. Drawn with signed distance fields and
//! 4x4 supersampling, so every edge is antialiased and the corners are transparent.

const SIZE: u32 = 1024;
/// macOS icon grid: an 824px body centered on the 1024px canvas.
const BODY: f32 = 824.0;
const OFF: f32 = (SIZE as f32 - BODY) / 2.0;
const SS: u32 = 4;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "icon.png".into());
    let mut img = image::RgbaImage::new(SIZE, SIZE);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let mut acc = [0.0f32; 4]; // premultiplied
        for sy in 0..SS {
            for sx in 0..SS {
                let fx = x as f32 + (sx as f32 + 0.5) / SS as f32;
                let fy = y as f32 + (sy as f32 + 0.5) / SS as f32;
                let c = shade(fx, fy);
                for i in 0..4 {
                    acc[i] += c[i];
                }
            }
        }
        let n = (SS * SS) as f32;
        let a = acc[3] / n;
        let un = |v: f32| if a > 0.0 { (v / n / a).clamp(0.0, 1.0) } else { 0.0 };
        *p = image::Rgba([
            (un(acc[0]) * 255.0).round() as u8,
            (un(acc[1]) * 255.0).round() as u8,
            (un(acc[2]) * 255.0).round() as u8,
            (a * 255.0).round() as u8,
        ]);
    }
    img.save(&out).expect("save png");
    println!("{out}");
}

/// Color of one sample, premultiplied RGBA.
fn shade(px: f32, py: f32) -> [f32; 4] {
    // Body coordinates: u, v in 0..1 across the squircle's bounding box.
    let (u, v) = ((px - OFF) / BODY, (py - OFF) / BODY);
    let mut out = [0.0f32; 4];

    // Soft shadow under the body.
    let ds = squircle((px - OFF) / BODY, (py - OFF - 8.0) / BODY) * BODY;
    if ds > 0.0 {
        let a = 0.22 * (-ds / 12.0).exp();
        over(&mut out, [0.0, 0.0, 0.0], a);
    }

    let d = squircle(u, v) * BODY;
    if d >= 0.0 {
        return out;
    }

    // Graphite body: lighter at the top, with a faint highlight along the top edge.
    let g = lerp(0.19, 0.055, v.clamp(0.0, 1.0));
    let mut body = [g, g, g];
    let rim = (1.0 - (-d / 3.0)).clamp(0.0, 1.0) * (1.0 - v).powi(3) * 0.18;
    for c in &mut body {
        *c += rim;
    }
    over(&mut out, body, 1.0);

    // The arrow: shaft from the tail to the tip, plus a two-stroke head.
    let w = 0.085; // stroke width, in body units
    let (tail, tip) = ((0.415, 0.585), (0.705, 0.295));
    let head = 0.19;
    let mut arrow = seg(u, v, tail, tip);
    arrow = arrow.min(seg(u, v, tip, (tip.0 - head, tip.1)));
    arrow = arrow.min(seg(u, v, tip, (tip.0, tip.1 + head)));
    let arrow_cov = coverage((arrow - w / 2.0) * BODY);

    // Dot-matrix spray behind the tail: rows of 1, 2, 3, 4 dots fanning out,
    // each row smaller and fainter.
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let (dir, perp) = ((-s2, s2), (s2, s2));
    let mut dots = 0.0f32;
    for row in 0..4 {
        let along = 0.088 + 0.052 * row as f32;
        let r = 0.019 - 0.0027 * row as f32;
        let alpha = [1.0, 0.72, 0.48, 0.28][row];
        let n = row + 1;
        for j in 0..n {
            let off = (j as f32 - (n - 1) as f32 / 2.0) * 0.052;
            let cx = tail.0 + dir.0 * along + perp.0 * off;
            let cy = tail.1 + dir.1 * along + perp.1 * off;
            let dd = ((u - cx).powi(2) + (v - cy).powi(2)).sqrt() - r;
            dots = dots.max(coverage(dd * BODY) * alpha);
        }
    }

    let white = [0.97, 0.97, 0.97];
    over(&mut out, white, dots.max(arrow_cov));
    out
}

/// Signed distance-ish value for a superellipse (n = 5), the shape of macOS icons.
/// Negative inside; near the edge it is close to true distance in body units.
fn squircle(u: f32, v: f32) -> f32 {
    let (x, y) = ((u - 0.5).abs() * 2.0, (v - 0.5).abs() * 2.0);
    let n = 5.0f32;
    (x.powf(n) + y.powf(n)).powf(1.0 / n) / 2.0 - 0.5
}

/// Distance from point to segment a-b, in body units.
fn seg(u: f32, v: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (px, py) = (u - a.0, v - a.1);
    let (bx, by) = (b.0 - a.0, b.1 - a.1);
    let h = ((px * bx + py * by) / (bx * bx + by * by)).clamp(0.0, 1.0);
    ((px - bx * h).powi(2) + (py - by * h).powi(2)).sqrt()
}

/// Hard edge; supersampling does the antialiasing. `d` in pixels, negative = inside.
fn coverage(d: f32) -> f32 {
    if d < 0.0 { 1.0 } else { 0.0 }
}

/// Source-over onto a premultiplied accumulator.
fn over(dst: &mut [f32; 4], rgb: [f32; 3], a: f32) {
    for i in 0..3 {
        dst[i] = rgb[i] * a + dst[i] * (1.0 - a);
    }
    dst[3] = a + dst[3] * (1.0 - a);
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

