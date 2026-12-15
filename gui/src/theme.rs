//! Design tokens and components.
//!
//! The look: monochrome. A light grey canvas with a soft blurred graphite glow, big confident
//! numerals, white rounded cards with a round icon chip and a black ↗ action,
//! black pill tabs, and a dark band along the bottom.

use gpui::{
    Background, BoxShadow, Div, fill, FontWeight, Hsla, PathBuilder, Rgba, SharedString, Stateful, canvas, div,
    linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgb, rgba,
};

pub const MONO: &str = ".AppleSystemUIFontMonospaced";

// Surfaces
pub fn canvas_bg() -> Rgba {
    rgb(0xe6e6e6)
}
pub fn card_bg() -> Rgba {
    rgba(0xfffffff0)
}
pub fn band() -> Rgba {
    rgb(0x0e0e0f)
}

// Ink
pub fn ink() -> Rgba {
    rgb(0x0c0c0d)
}
pub fn ink_2() -> Rgba {
    rgb(0x5f5f5f)
}
pub fn ink_3() -> Rgba {
    rgb(0x9c9c9c)
}
pub fn line() -> Rgba {
    rgba(0x0c0c0d1f)
}
pub fn line_soft() -> Rgba {
    rgba(0x0c0c0d12)
}
pub fn on_dark() -> Rgba {
    rgb(0xf2f2f2)
}
pub fn on_dark_2() -> Rgba {
    rgb(0x8e8e8e)
}

// State
pub fn amber() -> Rgba {
    rgb(0x8e8e8e)
}
pub fn good() -> Rgba {
    rgb(0x0c0c0d)
}
pub fn bad() -> Rgba {
    rgb(0x4a4a4a)
}

fn glow(color: u32, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color: rgba(color).into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: false,
    }
}

/// A soft blurred blob of light, positioned as a fraction of the parent.
fn blob(x: f32, y: f32, size: f32, color: u32, blur: f32) -> Div {
    div()
        .absolute()
        .left(relative(x))
        .top(relative(y))
        .size(px(size))
        .rounded_full()
        .shadow(vec![glow(color, blur, size * 0.25)])
}

/// The soft graphite glow behind everything. `heat` (0..1) brightens it while working.
pub fn backdrop(heat: f32) -> Div {
    let a = |base: u32, alpha: f32| (base << 8) | ((alpha.clamp(0.0, 1.0) * 255.0) as u32);
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(blob(0.80, 0.50, 320., a(0xa6a6a6, 0.75), 160.))
        .child(blob(0.33, -0.16, 250., a(0x8a8a8a, 1.0), 120.))
        .child(blob(0.35, 0.42, 230., a(0xbdbdbd, 0.85 + 0.15 * heat), 120.))
        .child(blob(0.375, -0.02, 90., a(0x4d4d4d, 0.8 + 0.2 * heat), 70.))
        .child(blob(0.40, 0.80, 160., a(0xd2d2d2, 0.7), 110.))
        .child(blob(-0.16, 0.28, 300., a(0xefefef, 1.0), 120.))
        .child(dot_matrices())
}

/// One patch of dots: where it sits (fraction of the window), its grid, and
/// which corner of the patch it fades away from.
struct Matrix {
    x: f32,
    y: f32,
    cols: u32,
    rows: u32,
    /// Fade origin inside the patch, 0..1 on each axis (dots get fainter away from it).
    fx: f32,
    fy: f32,
    seed: u32,
}

const MATRICES: [Matrix; 8] = [
    // The four corners, each fading inward.
    Matrix { x: 0.028, y: 0.125, cols: 9, rows: 4, fx: 0.0, fy: 0.0, seed: 1 },
    Matrix { x: 0.865, y: 0.125, cols: 12, rows: 4, fx: 1.0, fy: 0.0, seed: 2 },
    Matrix { x: 0.028, y: 0.835, cols: 11, rows: 4, fx: 0.0, fy: 1.0, seed: 3 },
    Matrix { x: 0.835, y: 0.835, cols: 15, rows: 4, fx: 1.0, fy: 1.0, seed: 4 },
    // A few scattered ones.
    Matrix { x: 0.415, y: 0.40, cols: 3, rows: 9, fx: 0.5, fy: 0.5, seed: 5 },
    Matrix { x: 0.30, y: 0.15, cols: 6, rows: 5, fx: 1.0, fy: 0.0, seed: 6 },
    Matrix { x: 0.50, y: 0.135, cols: 7, rows: 3, fx: 0.0, fy: 0.5, seed: 7 },
    Matrix { x: 0.60, y: 0.845, cols: 9, rows: 3, fx: 0.5, fy: 1.0, seed: 8 },
];

/// Cheap deterministic hash, so the dither pattern is the same every frame.
fn hash(mut v: u32) -> u32 {
    v ^= v >> 16;
    v = v.wrapping_mul(0x7feb352d);
    v ^= v >> 15;
    v = v.wrapping_mul(0x846ca68b);
    v ^ (v >> 16)
}

/// Faint dithered dot-matrix patches in the corners and a few random spots.
fn dot_matrices() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |b, _, window, _| {
            const STEP: f32 = 9.0;
            const DOT: f32 = 2.4;
            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
            for m in &MATRICES {
                let (ox, oy) = (f32::from(b.origin.x) + m.x * w, f32::from(b.origin.y) + m.y * h);
                for r in 0..m.rows {
                    for c in 0..m.cols {
                        let u = if m.cols > 1 { c as f32 / (m.cols - 1) as f32 } else { 0.5 };
                        let v = if m.rows > 1 { r as f32 / (m.rows - 1) as f32 } else { 0.5 };
                        let dist = ((u - m.fx).powi(2) + (v - m.fy).powi(2)).sqrt() / 1.2;
                        let noise = (hash(m.seed * 7919 + r * 131 + c) % 1000) as f32 / 1000.0;
                        // Fade with distance, and drop dots at random as they fade.
                        let strength = (1.0 - dist).clamp(0.0, 1.0);
                        if noise > strength + 0.15 {
                            continue;
                        }
                        let alpha = 0.10 + 0.32 * strength;
                        let color = Hsla { h: 0.0, s: 0.0, l: 0.05, a: alpha };
                        let at = point(px(ox + c as f32 * STEP), px(oy + r as f32 * STEP));
                        window.paint_quad(
                            fill(gpui::Bounds::new(at, gpui::size(px(DOT), px(DOT))), color).corner_radii(px(DOT / 2.0)),
                        );
                    }
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

/// White rounded card.
pub fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .p(px(16.))
        .rounded(px(22.))
        .bg(card_bg())
        .shadow(vec![BoxShadow {
            color: rgba(0x0000000d).into(),
            offset: point(px(0.), px(6.)),
            blur_radius: px(24.),
            spread_radius: px(0.),
            inset: false,
        }])
}

/// The tinted "glass" card: graphite melting into silver.
pub fn glass_card() -> Div {
    let bg: Background = linear_gradient(
        205.,
        linear_color_stop(rgb(0x5c5c5e), 0.0),
        linear_color_stop(rgb(0xb4b4b4), 1.0),
    );
    div()
        .relative()
        .overflow_hidden()
        .flex()
        .flex_col()
        .p(px(16.))
        .rounded(px(22.))
        .bg(bg)
        .text_color(on_dark())
}

/// Outlined round chip with a glyph, top-left of a card.
pub fn icon_chip(glyph: &'static str, dark: bool) -> Div {
    div()
        .size(px(28.))
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(if dark { rgba(0xffffff40) } else { line() })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .text_color(if dark { on_dark() } else { ink_2() })
        .child(glyph)
}

/// The round ↗ action. Black on white cards, white on the glass card.
pub fn arrow_button(id: impl Into<gpui::ElementId>, on_glass: bool) -> Stateful<Div> {
    div()
        .id(id.into())
        .size(px(28.))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .cursor_pointer()
        .when(on_glass, |d| d.bg(rgb(0xffffff)).text_color(ink()).hover(|s| s.bg(rgb(0xf0f0f0))))
        .when(!on_glass, |d| d.bg(ink()).text_color(on_dark()).hover(|s| s.bg(rgb(0x2a2a2c))))
        .child("↗")
}

/// Card header: chip on the left, optional action on the right.
pub fn card_head(chip: Div, action: Option<Stateful<Div>>) -> Div {
    div().flex().items_center().justify_between().child(chip).children(action)
}

/// Pill tab: solid black when on, outlined when off.
pub fn pill_tab(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_center()
        .h(px(30.))
        .px(px(18.))
        .rounded_full()
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(on, |d| d.bg(ink()).text_color(on_dark()))
        .when(!on, |d| d.border_1().border_color(line()).text_color(ink_2()).hover(|s| s.bg(rgba(0xffffff66))))
        .child(label.into())
}

/// Round outlined icon button for the top bar.
pub fn round_button(id: impl Into<gpui::ElementId>, glyph: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id.into())
        .size(px(32.))
        .rounded_full()
        .border_1()
        .border_color(line())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .text_color(ink())
        .cursor_pointer()
        .hover(|s| s.bg(rgba(0xffffff80)))
        .child(glyph.into())
}

/// A big number with a small trailing unit: `100 %`.
pub fn value(v: impl Into<SharedString>, unit: impl Into<SharedString>, size: f32, unit_color: impl Into<Hsla>) -> Div {
    let unit: SharedString = unit.into();
    div()
        .flex()
        .items_baseline()
        .gap(px(3.))
        .child(div().text_size(px(size)).font_weight(FontWeight::MEDIUM).line_height(relative(1.0)).child(v.into()))
        .when(!unit.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(unit_color.into()).child(unit)))
}

/// Row of small circles; filled ones are "on".
pub fn dots(on: &[bool], dark: bool) -> Div {
    let (fill, ring) = if dark { (rgb(0xffffff), rgba(0xffffff66)) } else { (ink(), line()) };
    div().flex().items_center().gap(px(5.)).children(on.iter().map(|&o| {
        div()
            .size(px(9.))
            .rounded_full()
            .when(o, |d| d.bg(fill))
            .when(!o, |d| d.border_1().border_color(ring))
    }))
}

/// Tiny bar chart, values 0..1.
pub fn bars(values: &[f32], dark: bool) -> Div {
    let color = if dark { rgb(0xffffff) } else { ink() };
    div().flex().items_end().gap(px(4.)).h(px(22.)).children(values.iter().map(|&v| {
        div().w(px(3.)).rounded_full().bg(color).h(px(2. + 20. * v.clamp(0.0, 1.0)))
    }))
}

/// Thin track with a black fill.
pub fn meter(fraction: f32, dark: bool) -> Div {
    let (track, fill) = if dark { (rgba(0xffffff40), rgb(0xffffff)) } else { (line_soft(), ink()) };
    div()
        .w(px(48.))
        .h(px(4.))
        .rounded_full()
        .bg(track)
        .child(div().h_full().rounded_full().bg(fill).w(relative(fraction.clamp(0.0, 1.0))))
}

/// Semicircular gauge with a needle, like a speedometer. `fraction` 0..1.
pub fn gauge(fraction: f32) -> impl IntoElement {
    let f = fraction.clamp(0.0, 1.0);
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let w = f32::from(b.size.width);
            let h = f32::from(b.size.height);
            let r = (w / 2.0).min(h) - 8.0;
            let (cx, cy) = (f32::from(b.origin.x) + w / 2.0, f32::from(b.origin.y) + h - 4.0);
            let at = |t: f32, rr: f32| {
                let a = std::f32::consts::PI * (1.0 - t);
                point(px(cx + rr * a.cos()), px(cy - rr * a.sin()))
            };
            let arc = |width: f32, rr: f32, to: f32| {
                let mut p = PathBuilder::stroke(px(width));
                p.move_to(at(0.0, rr));
                p.arc_to(point(px(rr), px(rr)), px(0.), false, true, at(to, rr));
                p.build().ok()
            };
            // Soft wide track, then the thin black progress arc on its outer edge.
            if let Some(p) = arc(14.0, r - 7.0, 1.0) {
                window.paint_path(p, rgba(0x0c0c0d0d));
            }
            if f > 0.001 {
                if let Some(p) = arc(2.5, r, f) {
                    window.paint_path(p, ink());
                }
            }
            // Needle from near the center to the arc, with a dot at each end.
            let mut n = PathBuilder::stroke(px(1.2));
            n.move_to(at(f, r * 0.12));
            n.line_to(at(f, r));
            if let Ok(p) = n.build() {
                window.paint_path(p, ink());
            }
            for (t, rr, s) in [(f, r, 3.0), (f, r * 0.12, 2.0)] {
                let c = at(t, rr);
                let mut d = PathBuilder::fill();
                d.move_to(point(c.x - px(s), c.y));
                d.arc_to(point(px(s), px(s)), px(0.), false, true, point(c.x + px(s), c.y));
                d.arc_to(point(px(s), px(s)), px(0.), false, true, point(c.x - px(s), c.y));
                d.close();
                if let Ok(p) = d.build() {
                    window.paint_path(p, ink());
                }
            }
        },
    )
    .w(px(190.))
    .h(px(104.))
}

/// Keyboard hint on the dark band.
pub fn kbd(keys: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .h(px(20.))
        .px(px(7.))
        .rounded_full()
        .border_1()
        .border_color(rgba(0xffffff26))
        .font_family(MONO)
        .text_size(px(10.5))
        .text_color(on_dark())
        .child(keys)
}

/// 6px status dot.
pub fn dot(color: impl Into<Hsla>) -> Div {
    div().size(px(6.)).rounded_full().bg(color.into())
}
