//! Generates the app icon (1024x1024 PNG): dark rounded square + glowing green brain.
#![allow(dead_code)]
#[path = "../src/disk.rs"]
mod disk;
#[path = "../src/scan.rs"]
mod scan;
#[path = "../src/gfx.rs"]
mod gfx;

use tiny_skia::*;

fn main() {
    let out = std::env::args().nth(1).expect("usage: icon <out.png>");
    let s = 1024.0f32;
    let mut pm = Pixmap::new(1024, 1024).unwrap();

    // macOS-style rounded square (100px margin per Apple's template).
    let (m, w) = (100.0, s - 200.0);
    let card = gfx::rrect(m, m, w, w, 185.0).unwrap();
    let mut p = Paint::default();
    p.anti_alias = true;
    p.shader = LinearGradient::new(
        Point::from_xy(0.0, m),
        Point::from_xy(0.0, m + w),
        vec![GradientStop::new(0.0, Color::from_rgba8(34, 38, 52, 255)), GradientStop::new(1.0, Color::from_rgba8(12, 13, 19, 255))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    pm.fill_path(&card, &p, FillRule::Winding, Transform::identity(), None);

    // Brain: soft glow passes, then the crisp glyph.
    let green = gfx::GREEN;
    let (cx, cy, r) = (s / 2.0, s / 2.0 + 8.0, 290.0);
    for (weight, alpha) in [(0.34, 0.10), (0.22, 0.22), (0.14, 0.45)] {
        gfx::draw_brain_w(&mut pm, cx, cy, r, green, alpha, 1.0, false, weight);
    }
    gfx::draw_brain_w(&mut pm, cx, cy, r, green, 1.0, 1.0, true, 0.075);
    pm.save_png(&out).unwrap();
}
