//! Tiny software renderer: tiny-skia for shapes, fontdue for text (glyphs cached).

use std::collections::{HashMap, HashSet};

use fontdue::{Font, FontSettings, Metrics};
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, LineCap, LineJoin, Mask, Paint, Path, PathBuilder, Pixmap, Point,
    SpreadMode, Stroke, Transform,
};

use crate::disk::{fmt_gb, DiskInfo, GB};
use crate::scan::{Cat, Item, Risk, Scan, CATS};

pub const SIZE_ICON: (f64, f64) = (52.0, 52.0);
pub const SIZE_PILL: (f64, f64) = (256.0, 44.0);
/// Height of the fixed top part of the card; the list lives below it.
pub const TOP_H: f32 = 212.0;
const HEAD_H: f32 = 38.0;
const ITEM_H: f32 = 36.0;
/// "Grant access" row at the top of the list when macOS refused some folders.
const HINT_H: f32 = 34.0;
/// "Open at login" row after the last section.
const LOGIN_H: f32 = 34.0;
/// Sticky footer (selection summary + action) below the list.
const LIST_PAD: f32 = 46.0;
const BTN_W: f32 = 108.0;
const CHIP_W: f32 = 46.0;
const LEFT: f32 = 24.0;

pub type Rgb = (u8, u8, u8);

pub const GREEN: Rgb = (52, 224, 161);
pub const AMBER: Rgb = (255, 196, 61);
pub const RED: Rgb = (255, 92, 108);
pub const TEXT: Rgb = (244, 246, 250);
pub const MUTED: Rgb = (138, 146, 163);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Icon,
    Pill,
    Card,
}

/// Everything the renderer needs; main builds it, gfx never touches global state.
pub struct View {
    pub disk: DiskInfo,
    pub mode: Mode,
    pub muted: bool,
    /// Safe-to-clean bytes from the last scan (None = no scan yet).
    pub reclaimable: Option<u64>,
    /// Bytes worth a look (REVIEW class).
    pub review: u64,
    /// A background scan is running right now.
    pub scanning: bool,
    pub scan: Option<Scan>,
    /// Category indices (into CATS) in display order.
    pub order: Vec<usize>,
    /// Section open fraction 0..1 (animated), per category index.
    pub open_t: [f32; 6],
    /// Expanded-list fraction 0..1 (animated) and its target.
    pub exp_t: f32,
    pub exp_on: bool,
    pub scroll: f32,
    /// (category index, item index) under the cursor, and whether the cursor is on "Reveal".
    pub hover: Option<(usize, usize)>,
    pub hover_reveal: bool,
    pub selected: HashSet<String>,
    /// Unix seconds "now", for ages.
    pub now: u64,
    /// Max window height (logical px) — ~80% of the monitor.
    pub max_h: f32,
    /// In-widget confirmation panel (dry-run preview) when set.
    pub confirm: Option<ConfirmView>,
    /// Result message (text, ok) shown in place of the Reclaimable row for a few seconds.
    pub toast: Option<(String, bool)>,
    pub busy: bool,
    /// Whether dmem opens at login; None hides the row (not running as an installed app).
    pub login: Option<bool>,
}

pub struct ConfirmView {
    pub title: String,
    pub summary: String,
    pub paths: Vec<String>,
    pub more: usize,
    pub warn: Vec<String>,
    pub ok_label: String,
    pub danger: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfirmHit {
    Cancel,
    Ok,
    None,
}

/// Buttons of the confirmation panel (logical px, y fixed so it fits the 212 px card).
pub fn confirm_hit(x: f32, y: f32) -> ConfirmHit {
    if (164.0..194.0).contains(&y) {
        if (24.0..132.0).contains(&x) {
            return ConfirmHit::Cancel;
        }
        if (148.0..256.0).contains(&x) {
            return ConfirmHit::Ok;
        }
    }
    ConfirmHit::None
}

impl View {
    pub fn new(disk: DiskInfo) -> Self {
        View {
            disk,
            mode: Mode::Card,
            muted: false,
            reclaimable: None,
            review: 0,
            scanning: false,
            scan: None,
            order: vec![],
            open_t: [0.0; 6],
            exp_t: 0.0,
            exp_on: false,
            scroll: 0.0,
            hover: None,
            hover_reveal: false,
            selected: HashSet::new(),
            now: 0,
            max_h: 700.0,
            confirm: None,
            toast: None,
            busy: false,
            login: None,
        }
    }

    /// Per-category totals (zero entries omitted) for the stacked bar.
    pub fn cat_totals(&self) -> Vec<(Cat, u64)> {
        self.scan.as_ref().map_or(vec![], |s| s.cats.iter().filter(|c| c.total() > 0).map(|c| (c.cat, c.total())).collect())
    }

    /// (count, bytes) of selected items present in the last scan.
    pub fn selection(&self) -> (usize, u64) {
        let Some(sc) = self.scan.as_ref() else { return (0, 0) };
        sc.cats.iter().flat_map(|c| &c.items).filter(|i| self.selected.contains(&i.path)).fold((0, 0), |(n, b), i| (n + 1, b + i.size))
    }

    fn items(&self, ci: usize) -> &[Item] {
        self.scan.as_ref().and_then(|s| s.cats.get(ci)).map_or(&[], |c| &c.items)
    }

    /// Total scrollable content height (animated sections contribute partially).
    pub fn content_h(&self) -> f32 {
        if self.order.is_empty() {
            return 44.0;
        }
        let secs: f32 = self.order.iter().map(|&ci| HEAD_H + self.open_t[ci] * self.items(ci).len() as f32 * ITEM_H).sum();
        self.hint_h() + secs + self.login_h()
    }

    fn hint_h(&self) -> f32 {
        if self.scan.as_ref().is_some_and(|s| s.fda_denied) { HINT_H } else { 0.0 }
    }

    fn login_h(&self) -> f32 {
        if self.login.is_some() { LOGIN_H } else { 0.0 }
    }

    pub fn list_h(&self) -> f32 {
        self.content_h().min((self.max_h - TOP_H - LIST_PAD).max(80.0))
    }

    /// Window height for the card at the current expansion.
    pub fn win_h(&self) -> f32 {
        TOP_H + self.exp_t * (self.list_h() + LIST_PAD)
    }

    pub fn max_scroll(&self) -> f32 {
        (self.content_h() - self.list_h()).max(0.0)
    }

    fn vp_bottom(&self) -> f32 {
        (self.win_h() - LIST_PAD * self.exp_t).max(TOP_H)
    }

    fn cat_total(&self, ci: usize) -> u64 {
        self.scan.as_ref().and_then(|s| s.cats.get(ci)).map_or(0, |c| c.total())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    None,
    Brain,
    Toggle,
    Footer,
    EmptyTrash,
    Access,
    Login,
    Head(usize),
    Check(usize, usize),
    Reveal(usize, usize),
    Row(usize, usize),
}

impl Hit {
    pub fn sec(self) -> Option<usize> {
        match self {
            Hit::Head(c) | Hit::Check(c, _) | Hit::Reveal(c, _) | Hit::Row(c, _) => Some(c),
            _ => None,
        }
    }
}

/// Hit-test in logical px (card mode). Mirrors `draw_list` geometry.
pub fn hit_test(v: &View, x: f32, y: f32) -> Hit {
    if y >= v.win_h() {
        return Hit::None;
    }
    if y < 44.0 && y > 10.0 && x > 234.0 {
        return Hit::Brain;
    }
    if (182.0..TOP_H).contains(&y) {
        return Hit::Toggle;
    }
    let right = 280.0 - LEFT;
    if v.exp_t > 0.9 && y >= v.vp_bottom() && x >= right - BTN_W {
        return Hit::Footer;
    }
    if v.exp_t > 0.02 && y >= TOP_H && y < v.vp_bottom() {
        let mut cy = TOP_H - v.scroll;
        if y < cy + v.hint_h() {
            return Hit::Access;
        }
        cy += v.hint_h();
        for &ci in &v.order {
            if (cy..cy + HEAD_H).contains(&y) {
                if CATS[ci] == Cat::Trash && v.cat_total(ci) > 0 && x >= right - 18.0 - CHIP_W && x < right - 18.0 {
                    return Hit::EmptyTrash;
                }
                return Hit::Head(ci);
            }
            let n = v.items(ci).len();
            let bh = v.open_t[ci] * n as f32 * ITEM_H;
            let top = cy + HEAD_H;
            if y >= top && y < top + bh {
                let i = ((y - top) / ITEM_H) as usize;
                if i < n {
                    let local = y - top - i as f32 * ITEM_H;
                    if selectable(CATS[ci], &v.items(ci)[i]) && x < LEFT + 18.0 {
                        return Hit::Check(ci, i);
                    }
                    if local > 17.0 && x > right - 96.0 {
                        return Hit::Reveal(ci, i);
                    }
                    return Hit::Row(ci, i);
                }
            }
            cy += HEAD_H + bh;
        }
        if y >= cy && y < cy + v.login_h() {
            return Hit::Login;
        }
    }
    Hit::None
}

/// Items that can be ticked: not report-only, and not inside the Trash (that has its own Empty action).
pub fn selectable(cat: Cat, it: &Item) -> bool {
    it.risk != Risk::Info && cat != Cat::Trash
}

fn risk_color(r: Risk) -> Rgb {
    match r {
        Risk::Safe => GREEN,
        Risk::Review => AMBER,
        Risk::Careful => RED,
        Risk::Info => MUTED,
    }
}

fn risk_label(r: Risk) -> &'static str {
    match r {
        Risk::Safe => "SAFE",
        Risk::Review => "REVIEW",
        Risk::Careful => "CAREFUL",
        Risk::Info => "INFO",
    }
}

fn fmt_age(now: u64, mtime: u64) -> String {
    let d = now.saturating_sub(mtime) / 86_400;
    match d {
        0 => "today".into(),
        1..=59 => format!("{d} d"),
        60..=729 => format!("{} mo", d / 30),
        _ => format!("{} yr", d / 365),
    }
}

fn cat_color(c: Cat) -> Rgb {
    match c {
        Cat::Caches => (56, 189, 248),
        Cat::Logs => (167, 139, 250),
        Cat::Dev => (99, 102, 241),
        Cat::Trash => (244, 114, 182),
        Cat::Downloads => (251, 146, 60),
        Cat::Backups => (94, 234, 212),
    }
}

/// Disk-fullness colour: <70% green, 70–85% amber, >85% red, short blends around the thresholds.
pub fn level_color(pct: f32) -> Rgb {
    let lerp = |a: Rgb, b: Rgb, t: f32| {
        let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
    };
    match pct {
        p if p < 67.0 => GREEN,
        p if p < 73.0 => lerp(GREEN, AMBER, (p - 67.0) / 6.0),
        p if p < 82.0 => AMBER,
        p if p < 88.0 => lerp(AMBER, RED, (p - 82.0) / 6.0),
        _ => RED,
    }
}

pub fn level_label(pct: f32) -> &'static str {
    match pct {
        p if p < 70.0 => "Normal",
        p if p < 85.0 => "Filling",
        _ => "Critical",
    }
}

fn col(c: Rgb, a: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

fn paint_solid(c: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(c);
    p.anti_alias = true;
    p
}

fn paint_vgrad(y0: f32, y1: f32, a: Color, b: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.anti_alias = true;
    p.shader = LinearGradient::new(
        Point::from_xy(0.0, y0),
        Point::from_xy(0.0, y1),
        vec![GradientStop::new(0.0, a), GradientStop::new(1.0, b)],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap_or(tiny_skia::Shader::SolidColor(a));
    p
}

fn paint_hgrad(x0: f32, x1: f32, a: Color, b: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.anti_alias = true;
    p.shader = LinearGradient::new(
        Point::from_xy(x0, 0.0),
        Point::from_xy(x1.max(x0 + 0.01), 0.0),
        vec![GradientStop::new(0.0, a), GradientStop::new(1.0, b)],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap_or(tiny_skia::Shader::SolidColor(b));
    p
}

pub fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_75 * r;
    let mut b = PathBuilder::new();
    b.move_to(x + r, y);
    b.line_to(x + w - r, y);
    b.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    b.line_to(x + w, y + h - r);
    b.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    b.line_to(x + r, y + h);
    b.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    b.line_to(x, y + r);
    b.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    b.close();
    b.finish()
}

/// Brain glyph in unit space (-1..1): two hemispheres, centre fissure, a few folds.
/// Returns (outline paths, fold/fissure paths) so callers can stroke them with different weights.
fn brain_paths() -> (Vec<Path>, Path) {
    // Left hemisphere outline; the right one is the mirror image.
    let half = |s: f32| -> Option<Path> {
        let mut b = PathBuilder::new();
        b.move_to(s * 0.05, -0.72);
        b.cubic_to(s * 0.30, -0.97, s * 0.72, -0.92, s * 0.80, -0.55);
        b.cubic_to(s * 1.06, -0.50, s * 1.10, -0.04, s * 0.90, 0.10);
        b.cubic_to(s * 1.04, 0.36, s * 0.86, 0.70, s * 0.62, 0.62);
        b.cubic_to(s * 0.55, 0.92, s * 0.20, 0.96, s * 0.05, 0.70);
        b.close();
        b.finish()
    };
    let mut folds = PathBuilder::new();
    // Centre fissure.
    folds.move_to(0.0, -0.66);
    folds.line_to(0.0, 0.66);
    for s in [-1.0f32, 1.0] {
        folds.move_to(s * 0.42, -0.50);
        folds.cubic_to(s * 0.55, -0.34, s * 0.30, -0.22, s * 0.38, -0.05);
        folds.move_to(s * 0.84, -0.10);
        folds.cubic_to(s * 0.62, -0.06, s * 0.54, 0.06, s * 0.44, 0.16);
        folds.move_to(s * 0.58, 0.38);
        folds.cubic_to(s * 0.40, 0.36, s * 0.30, 0.46, s * 0.24, 0.58);
    }
    let outlines = [half(-1.0), half(1.0)].into_iter().flatten().collect();
    (outlines, folds.finish().unwrap_or_else(|| PathBuilder::from_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, 0.1, 0.1).unwrap())))
}

/// Draw a brain of radius `r` (logical px) centred at (cx, cy). `weight` is the stroke in unit space.
pub fn draw_brain(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, c: Rgb, alpha: f32, sc: f32, fill: bool) {
    draw_brain_w(pix, cx, cy, r, c, alpha, sc, fill, (1.7 / r).max(0.07));
}

/// Like `draw_brain` with an explicit stroke weight in unit space (used for the app icon glow).
#[allow(clippy::too_many_arguments)]
pub fn draw_brain_w(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, c: Rgb, alpha: f32, sc: f32, fill: bool, weight: f32) {
    let (outlines, folds) = brain_paths();
    let ts = Transform::from_scale(sc, sc).pre_translate(cx, cy).pre_scale(r, r);
    let st = Stroke { width: weight, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    for o in &outlines {
        if fill {
            pix.fill_path(o, &paint_solid(col(c, 0.14 * alpha)), FillRule::Winding, ts, None);
        }
        pix.stroke_path(o, &paint_solid(col(c, alpha)), &st, ts, None);
    }
    let st2 = Stroke { width: weight * 0.8, ..st };
    pix.stroke_path(&folds, &paint_solid(col(c, alpha * 0.85)), &st2, ts, None);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Face {
    Regular,
    Bold,
}

pub struct Renderer {
    regular: Option<Font>,
    bold: Option<Font>,
    cache: HashMap<(Face, char, u32), (Metrics, Vec<u8>)>,
    pix: Option<Pixmap>,
    mask: Option<Mask>,
    /// Active clip rows in physical px [y0, y1) (applies to shapes via mask and to text).
    clip: Option<(i32, i32)>,
    home: String,
}

impl Renderer {
    pub fn new() -> Self {
        let (regular, bold) = load_fonts();
        Self { regular, bold, cache: HashMap::new(), pix: None, mask: None, clip: None, home: std::env::var("HOME").unwrap_or_default() }
    }

    fn font(&self, f: Face) -> Option<&Font> {
        match f {
            Face::Bold => self.bold.as_ref().or(self.regular.as_ref()),
            Face::Regular => self.regular.as_ref(),
        }
    }

    fn text_width(&mut self, face: Face, s: &str, size: f32, spacing: f32) -> f32 {
        let Some(font) = self.font(face) else { return 0.0 };
        s.chars().map(|c| font.metrics(c, size).advance_width + spacing).sum()
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, face: Face, s: &str, x: f32, base: f32, size: f32, spacing: f32, color: Rgb, alpha: f32, scale: f32) {
        let px = size * scale;
        let key_size = (px * 4.0) as u32;
        let mut pen = x * scale;
        let base = base * scale;
        let clip = self.clip;
        for ch in s.chars() {
            let font = match face {
                Face::Bold => self.bold.as_ref().or(self.regular.as_ref()),
                Face::Regular => self.regular.as_ref(),
            };
            let Some(font) = font else { return };
            let entry = self.cache.entry((face, ch, key_size)).or_insert_with(|| font.rasterize(ch, px));
            let (m, bitmap) = (&entry.0, &entry.1);
            let Some(pix) = self.pix.as_mut() else { return };
            let (pw, ph) = (pix.width() as i32, pix.height() as i32);
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = (base - m.height as f32 - m.ymin as f32).round() as i32;
            let data = pix.data_mut();
            for row in 0..m.height as i32 {
                let y = gy + row;
                if y < 0 || y >= ph || clip.is_some_and(|(a, b)| y < a || y >= b) {
                    continue;
                }
                for colx in 0..m.width as i32 {
                    let xx = gx + colx;
                    if xx < 0 || xx >= pw {
                        continue;
                    }
                    let cov = bitmap[(row as usize) * m.width + colx as usize] as f32 / 255.0 * alpha;
                    if cov <= 0.0 {
                        continue;
                    }
                    let i = ((y * pw + xx) * 4) as usize;
                    let inv = 1.0 - cov;
                    data[i] = (color.0 as f32 * cov + data[i] as f32 * inv) as u8;
                    data[i + 1] = (color.1 as f32 * cov + data[i + 1] as f32 * inv) as u8;
                    data[i + 2] = (color.2 as f32 * cov + data[i + 2] as f32 * inv) as u8;
                    data[i + 3] = (255.0 * cov + data[i + 3] as f32 * inv) as u8;
                }
            }
            pen += m.advance_width + spacing * scale;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn text_right(&mut self, face: Face, s: &str, right: f32, base: f32, size: f32, spacing: f32, c: Rgb, a: f32, sc: f32) {
        let w = self.text_width(face, s, size, spacing);
        self.text(face, s, right - w, base, size, spacing, c, a, sc);
    }

    fn dot(&mut self, x: f32, y: f32, r: f32, c: Color, sc: f32) {
        let Some(pix) = self.pix.as_mut() else { return };
        let mut pb = PathBuilder::new();
        pb.push_circle(x, y, r);
        if let Some(p) = pb.finish() {
            pix.fill_path(&p, &paint_solid(c), FillRule::Winding, Transform::from_scale(sc, sc), None);
        }
    }

    fn fill(&mut self, p: &Path, paint: &Paint, sc: f32) {
        let m = if self.clip.is_some() { self.mask.as_ref() } else { None };
        if let Some(pix) = self.pix.as_mut() {
            pix.fill_path(p, paint, FillRule::Winding, Transform::from_scale(sc, sc), m);
        }
    }

    fn stroke(&mut self, p: &Path, paint: &Paint, st: &Stroke, sc: f32) {
        let m = if self.clip.is_some() { self.mask.as_ref() } else { None };
        if let Some(pix) = self.pix.as_mut() {
            pix.stroke_path(p, paint, st, Transform::from_scale(sc, sc), m);
        }
    }

    /// Clip subsequent list drawing to logical rows [y0, y1).
    fn set_clip(&mut self, y0: f32, y1: f32, lw: f32, sc: f32) {
        let (Some(pix), y1) = (self.pix.as_ref(), y1.max(y0)) else { return };
        let (w, h) = (pix.width(), pix.height());
        if self.mask.as_ref().is_none_or(|m| m.width() != w || m.height() != h) {
            self.mask = Mask::new(w, h);
        }
        let Some(m) = self.mask.as_mut() else { return };
        m.clear();
        if let Some(r) = tiny_skia::Rect::from_xywh(0.0, y0, lw, (y1 - y0).max(0.01)) {
            m.fill_path(&PathBuilder::from_rect(r), FillRule::Winding, false, Transform::from_scale(sc, sc));
        }
        self.clip = Some(((y0 * sc).floor() as i32, (y1 * sc).ceil() as i32));
    }

    /// Truncate `s` with an ellipsis so it fits `maxw` logical px.
    fn fit(&mut self, face: Face, s: &str, size: f32, maxw: f32) -> String {
        if self.text_width(face, s, size, 0.0) <= maxw {
            return s.to_string();
        }
        let mut t: Vec<char> = s.chars().collect();
        while !t.is_empty() {
            t.pop();
            let cand: String = t.iter().collect::<String>() + "…";
            if self.text_width(face, &cand, size, 0.0) <= maxw {
                return cand;
            }
        }
        String::new()
    }

    pub fn render(&mut self, v: &View, w: u32, h: u32, scale: f32, out: &mut [u32]) {
        if self.pix.as_ref().is_none_or(|p| p.width() != w || p.height() != h) {
            self.pix = Pixmap::new(w, h);
        }
        let Some(pix) = self.pix.as_mut() else { return };
        pix.fill(Color::TRANSPARENT);

        let lw = w as f32 / scale;
        // The card may be shorter than the window: during an animation the window keeps one size
        // (so buffers are reused, not reallocated every frame) and the rest stays transparent.
        let lh = match v.mode {
            Mode::Card => (h as f32 / scale).min(v.win_h().round()),
            _ => h as f32 / scale,
        };
        let ts = Transform::from_scale(scale, scale);
        let round = matches!(v.mode, Mode::Icon | Mode::Pill);

        // Card background + hairline border.
        let radius = if round { lh / 2.0 } else { 22.0 };
        if let Some(bg) = rrect(0.5, 0.5, lw - 1.0, lh - 1.0, radius) {
            let fill = paint_vgrad(0.0, lh, Color::from_rgba8(26, 29, 40, 238), Color::from_rgba8(12, 13, 19, 240));
            pix.fill_path(&bg, &fill, FillRule::Winding, ts, None);
            let line = paint_vgrad(0.0, lh, Color::from_rgba8(255, 255, 255, 40), Color::from_rgba8(255, 255, 255, 12));
            pix.stroke_path(&bg, &line, &Stroke { width: 1.0, ..Stroke::default() }, ts, None);
        }

        self.clip = None;
        let pct = v.disk.used_pct();
        match v.mode {
            Mode::Icon => self.draw_icon(pct, lw, lh, scale),
            Mode::Pill => self.draw_pill(v, lw, lh, scale),
            Mode::Card => {
                self.draw_card(v, lw, scale);
                if v.exp_t > 0.001 {
                    self.draw_list(v, lw, lh, scale);
                    self.clip = None;
                    self.draw_footer(v, lw, lh, scale);
                }
                if v.confirm.is_some() {
                    self.draw_confirm(v, lw, lh, scale);
                }
            }
        }

        // tiny-skia: premultiplied RGBA bytes -> 0xAARRGGBB premultiplied (CoreGraphics expects this).
        let Some(pix) = self.pix.as_ref() else { return };
        for (dst, px) in out.iter_mut().zip(pix.data().chunks_exact(4)) {
            *dst = (px[3] as u32) << 24 | (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
        }
    }

    /// Minimal mode: round badge, ring + brain tinted by disk fullness.
    fn draw_icon(&mut self, pct: f32, lw: f32, lh: f32, sc: f32) {
        let c = level_color(pct);
        let ts = Transform::from_scale(sc, sc);
        let Some(pix) = self.pix.as_mut() else { return };
        if let Some(ring) = rrect(2.0, 2.0, lw - 4.0, lh - 4.0, (lw - 4.0) / 2.0) {
            let st = Stroke { width: 1.5, ..Stroke::default() };
            pix.stroke_path(&ring, &paint_solid(col(c, 0.55)), &st, ts, None);
        }
        draw_brain(pix, lw / 2.0, lh / 2.0 + 0.5, 15.0, c, 1.0, sc, true);
    }

    fn draw_pill(&mut self, v: &View, _lw: f32, lh: f32, sc: f32) {
        let pct = v.disk.used_pct();
        let c = level_color(pct);
        let mid = lh / 2.0;
        self.dot(20.0, mid, 7.0, col(c, 0.16), sc);
        self.dot(20.0, mid, 3.0, col(c, 1.0), sc);
        let main = format!("{:.0} / {:.0} GB", v.disk.used() as f64 / GB, v.disk.total as f64 / GB);
        self.text(Face::Bold, &main, 36.0, mid + 4.5, 13.0, 0.0, TEXT, 1.0, sc);
        let mw = self.text_width(Face::Bold, &main, 13.0, 0.0);
        let tail = match v.reclaimable {
            Some(b) => format!("·  {} reclaimable", fmt_gb(b)),
            None => format!("·  {:.0}% used", pct),
        };
        self.text(Face::Regular, &tail, 36.0 + mw + 8.0, mid + 4.0, 11.0, 0.0, MUTED, 1.0, sc);
    }

    fn draw_card(&mut self, v: &View, lw: f32, sc: f32) {
        let (left, right) = (24.0, lw - 24.0);
        let ts = Transform::from_scale(sc, sc);
        let pct = v.disk.used_pct();
        let wc = level_color(pct);

        // Header: dot, title, status chip, brain button.
        self.dot(left + 3.0, 27.0, 7.0, col(wc, 0.16), sc);
        self.dot(left + 3.0, 27.0, 3.0, col(wc, 1.0), sc);
        self.text(Face::Regular, "STORAGE", left + 18.0, 31.0, 10.0, 1.6, MUTED, 1.0, sc);
        if v.muted {
            let w = self.text_width(Face::Regular, "STORAGE", 10.0, 1.6);
            self.text(Face::Regular, "· MUTED", left + 18.0 + w + 6.0, 31.0, 9.0, 1.2, MUTED, 0.6, sc);
        }
        self.text_right(Face::Bold, level_label(pct), right - 24.0, 31.0, 11.0, 0.0, wc, 1.0, sc);
        if let Some(pix) = self.pix.as_mut() {
            draw_brain(pix, right - 7.0, 27.0, 8.5, MUTED, 0.95, sc, false);
        }

        // Big "% used" block.
        let y0 = 44.0;
        let detail = format!("{:.0} / {:.0} GB", v.disk.used() as f64 / GB, v.disk.total as f64 / GB);
        self.text(Face::Regular, "DISK USED", left, y0 + 10.0, 10.0, 1.6, MUTED, 1.0, sc);
        self.text_right(Face::Regular, &detail, right, y0 + 10.0, 10.0, 0.0, MUTED, 0.9, sc);
        let num = format!("{:.0}", pct);
        self.text(Face::Bold, &num, left, y0 + 44.0, 36.0, -0.5, TEXT, 1.0, sc);
        let nw = self.text_width(Face::Bold, &num, 36.0, -0.5);
        self.text(Face::Regular, "%", left + nw + 2.0, y0 + 44.0, 15.0, 0.0, wc, 1.0, sc);
        self.text_right(Face::Bold, &format!("{} free", fmt_gb(v.disk.free())), right, y0 + 33.0, 12.0, 0.0, TEXT, 1.0, sc);
        let sub = if v.disk.purgeable() > 0 {
            format!("incl. {} purgeable", fmt_gb(v.disk.purgeable()))
        } else {
            "on this Mac".to_string()
        };
        self.text_right(Face::Regular, &sub, right, y0 + 46.0, 9.5, 0.0, MUTED, 0.85, sc);

        // Progress bar.
        let (by, bh) = (y0 + 54.0, 5.0);
        if let Some(pix) = self.pix.as_mut() {
            if let Some(track) = rrect(left, by, right - left, bh, bh / 2.0) {
                pix.fill_path(&track, &paint_solid(Color::from_rgba8(255, 255, 255, 22)), FillRule::Winding, ts, None);
            }
            let fw = ((right - left) * pct.clamp(0.0, 100.0) / 100.0).max(bh);
            if let Some(fill) = rrect(left, by, fw, bh, bh / 2.0) {
                let a = Color::from_rgba8((wc.0 as f32 * 0.65) as u8, (wc.1 as f32 * 0.65) as u8, (wc.2 as f32 * 0.65) as u8, 255);
                pix.fill_path(&fill, &paint_hgrad(left, left + fw, a, col(wc, 1.0)), FillRule::Winding, ts, None);
            }
        }

        // Stacked category bar over the used space; the remainder (system, apps, documents) is the dark track.
        let (sy, sh) = (116.0, 8.0);
        let used = v.disk.used().max(1) as f64;
        let cats = v.cat_totals();
        if let Some(pix) = self.pix.as_mut() {
            if let Some(track) = rrect(left, sy, right - left, sh, 3.0) {
                pix.fill_path(&track, &paint_solid(Color::from_rgba8(255, 255, 255, 22)), FillRule::Winding, ts, None);
            }
            let mut x = left;
            for (c, bytes) in &cats {
                let w = ((*bytes as f64 / used) * (right - left) as f64) as f32;
                let w = w.max(2.0);
                if x + w > right + 0.5 {
                    break;
                }
                if let Some(r) = rrect(x, sy, (w - 1.0).max(1.5), sh, 2.0) {
                    pix.fill_path(&r, &paint_solid(col(cat_color(*c), 1.0)), FillRule::Winding, ts, None);
                }
                x += w;
            }
        }
        // Legend: the biggest categories, as many as fit.
        let mut top = cats.clone();
        top.sort_by_key(|t| std::cmp::Reverse(t.1));
        let mut x = left;
        for (c, bytes) in top.iter().take(3) {
            let label = format!("{} {}", c.name(), fmt_gb(*bytes));
            let w = self.text_width(Face::Regular, &label, 9.5, 0.0) + 22.0;
            if x + w > right + 4.0 {
                break;
            }
            self.dot(x + 3.0, 137.5, 3.0, col(cat_color(*c), 1.0), sc);
            self.text(Face::Regular, &label, x + 10.0, 141.0, 9.5, 0.0, MUTED, 1.0, sc);
            x += w;
        }
        if cats.is_empty() {
            let msg = if v.scanning { "Scanning for reclaimable space…" } else { "No scan yet" };
            self.text(Face::Regular, msg, left, 141.0, 9.5, 0.0, MUTED, 0.8, sc);
        }

        // Result toast replaces the Reclaimable row for a few seconds.
        if let Some((msg, ok)) = v.toast.as_ref().filter(|_| v.confirm.is_none()) {
            let msg = self.fit(Face::Bold, msg, 11.0, right - left);
            self.text(Face::Bold, &msg, left, 168.0, 11.0, 0.0, if *ok { GREEN } else { AMBER }, 1.0, sc);
        } else {
        // Reclaimable summary.
        self.text(Face::Regular, "RECLAIMABLE", left, 168.0, 10.0, 1.6, MUTED, 1.0, sc);
        let lab_w = self.text_width(Face::Regular, "RECLAIMABLE", 10.0, 1.6);
        if v.scanning && v.reclaimable.is_some() {
            self.text(Face::Regular, "· UPDATING", left + lab_w + 6.0, 168.0, 9.0, 1.2, MUTED, 0.6, sc);
        } else if v.review > 0 && v.reclaimable.is_some() {
            let t = format!("+ {} to review", fmt_gb(v.review));
            self.text(Face::Regular, &t, left + lab_w + 8.0, 168.0, 9.5, 0.0, AMBER, 0.8, sc);
        }
        match v.reclaimable {
            Some(b) => self.text_right(Face::Bold, &fmt_gb(b), right, 168.0, 13.0, 0.0, GREEN, 1.0, sc),
            None => self.text_right(Face::Regular, "scanning…", right, 168.0, 10.5, 0.0, MUTED, 0.8, sc),
        }
        }

        // Toggle row.
        if let Some(pix) = self.pix.as_mut() {
            let mut pb = PathBuilder::new();
            pb.move_to(left, 182.0);
            pb.line_to(right, 182.0);
            if let Some(l) = pb.finish() {
                pix.stroke_path(&l, &paint_solid(Color::from_rgba8(255, 255, 255, 18)), &Stroke { width: 1.0, ..Stroke::default() }, ts, None);
            }
        }
        let expanded = v.exp_on;
        let label = if expanded { "SEE LESS" } else { "REVIEW" };
        let tw = self.text_width(Face::Regular, label, 9.5, 1.6);
        let cx = lw / 2.0 - (tw + 16.0) / 2.0;
        self.text(Face::Regular, label, cx, 202.0, 9.5, 1.6, MUTED, 1.0, sc);
        if let Some(pix) = self.pix.as_mut() {
            let (ax, ay) = (cx + tw + 8.0, 198.0);
            let d = if expanded { -3.0 } else { 3.0 };
            let mut pb = PathBuilder::new();
            pb.move_to(ax - 4.0, ay - d / 2.0);
            pb.line_to(ax, ay + d / 2.0 + d * 0.3);
            pb.line_to(ax + 4.0, ay - d / 2.0);
            if let Some(ch) = pb.finish() {
                let st = Stroke { width: 1.6, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
                pix.stroke_path(&ch, &paint_solid(col(MUTED, 1.0)), &st, ts, None);
            }
        }
    }

    /// Scrollable list of collapsible sections, clipped to the area under the card's top part.
    fn draw_list(&mut self, v: &View, lw: f32, lh: f32, sc: f32) {
        let (vp_top, vp_bot) = (TOP_H, (lh - LIST_PAD * v.exp_t).max(TOP_H));
        if vp_bot - vp_top < 1.0 {
            return;
        }
        let right = lw - LEFT;
        self.set_clip(vp_top, vp_bot, lw, sc);
        let Some(scan) = v.scan.as_ref() else {
            self.text(Face::Regular, "Nothing scanned yet", LEFT, vp_top + 24.0, 11.0, 0.0, MUTED, 0.8, sc);
            return;
        };
        let mut cy = vp_top - v.scroll;
        if v.hint_h() > 0.0 {
            self.draw_hint(right, cy, sc);
            cy += HINT_H;
        }
        for (n, &ci) in v.order.iter().enumerate() {
            let res = &scan.cats[ci];
            let items = &res.items;
            if n > 0 && cy > vp_top && cy < vp_bot {
                self.hline(LEFT, right, cy, 14, sc);
            }
            if cy + HEAD_H > vp_top && cy < vp_bot {
                self.draw_head(res.cat, res.total(), worst_risk(&res.totals), v.open_t[ci], LEFT, right, cy, sc);
            }
            let bh = v.open_t[ci] * items.len() as f32 * ITEM_H;
            if bh > 0.5 {
                let top = cy + HEAD_H;
                self.set_clip(top.max(vp_top), (top + bh).min(vp_bot), lw, sc);
                let maxsz = items.first().map_or(1, |i| i.size.max(1));
                for (i, it) in items.iter().enumerate() {
                    let y = top + i as f32 * ITEM_H;
                    if y + ITEM_H < vp_top || y > vp_bot {
                        continue;
                    }
                    let hov = v.hover == Some((ci, i));
                    self.draw_item(v, res.cat, it, maxsz, hov && v.hover_reveal, hov, LEFT, right, y, sc);
                }
                self.set_clip(vp_top, vp_bot, lw, sc);
            }
            cy += HEAD_H + bh;
        }
        if let Some(on) = v.login {
            if cy + LOGIN_H > vp_top && cy < vp_bot {
                self.draw_login(on, right, cy, sc);
            }
        }
        // Thin scrollbar.
        let ms = v.max_scroll();
        // While the card is opening or closing there may be no room for the 24 px minimum thumb
        // (and `clamp` panics if its minimum exceeds its maximum).
        if ms > 0.5 && vp_bot - vp_top >= 32.0 {
            let (ty0, ty1) = (vp_top + 4.0, vp_bot - 4.0);
            let th = ((ty1 - ty0) * v.list_h() / v.content_h()).clamp(24.0, ty1 - ty0);
            let ty = ty0 + (ty1 - ty0 - th) * (v.scroll / ms).clamp(0.0, 1.0);
            if let Some(r) = rrect(lw - 9.0, ty, 3.0, th, 1.5) {
                self.fill(&r, &paint_solid(Color::from_rgba8(255, 255, 255, 56)), sc);
            }
        }
    }

    fn hline(&mut self, x0: f32, x1: f32, y: f32, alpha: u8, sc: f32) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y);
        pb.line_to(x1, y);
        if let Some(l) = pb.finish() {
            self.stroke(&l, &paint_solid(Color::from_rgba8(255, 255, 255, alpha)), &Stroke { width: 1.0, ..Stroke::default() }, sc);
        }
    }

    fn draw_footer(&mut self, v: &View, lw: f32, lh: f32, sc: f32) {
        let (left, right) = (LEFT, lw - LEFT);
        let top = lh - LIST_PAD;
        if v.exp_t < 0.3 || top < TOP_H {
            return;
        }
        self.hline(left, right, top, 22, sc);
        let (n, bytes) = v.selection();
        if n > 0 {
            self.text(Face::Regular, "SELECTED", left, top + 17.0, 8.5, 1.4, MUTED, 1.0, sc);
            self.text(Face::Bold, &fmt_gb(bytes), left, top + 33.0, 13.0, 0.0, TEXT, 1.0, sc);
            let w = self.text_width(Face::Bold, &fmt_gb(bytes), 13.0, 0.0);
            self.text(Face::Regular, &format!("{n} item{}", if n == 1 { "" } else { "s" }), left + w + 8.0, top + 33.0, 10.0, 0.0, MUTED, 1.0, sc);
        } else {
            self.text(Face::Regular, "Nothing selected", left, top + 28.0, 10.5, 0.0, MUTED, 0.8, sc);
        }
        let on = n > 0 && !v.busy;
        if let Some(r) = rrect(right - BTN_W, top + 9.0, BTN_W, 28.0, 14.0) {
            let paint = if on { paint_solid(col(GREEN, 0.95)) } else { paint_solid(Color::from_rgba8(255, 255, 255, 18)) };
            self.fill(&r, &paint, sc);
        }
        let label = if v.busy { "Working…" } else { "Move to Trash" };
        let tw = self.text_width(Face::Bold, label, 10.5, 0.0);
        let c = if on { (10, 14, 18) } else { MUTED };
        self.text(Face::Bold, label, right - BTN_W / 2.0 - tw / 2.0, top + 27.0, 10.5, 0.0, c, 1.0, sc);
    }

    /// Dry-run / confirmation panel drawn over the whole card (not a modal OS dialog).
    fn draw_confirm(&mut self, v: &View, lw: f32, lh: f32, sc: f32) {
        let Some(c) = v.confirm.as_ref() else { return };
        self.clip = None;
        if let Some(r) = rrect(0.5, 0.5, lw - 1.0, lh - 1.0, 22.0) {
            self.fill(&r, &paint_solid(Color::from_rgba8(8, 9, 14, 247)), sc);
        }
        let (left, right) = (LEFT, lw - LEFT);
        let accent = if c.danger { RED } else { GREEN };
        self.text(Face::Bold, &c.title, left, 40.0, 15.0, 0.0, TEXT, 1.0, sc);
        let sm = self.fit(Face::Regular, &c.summary, 11.0, right - left);
        self.text(Face::Regular, &sm, left, 60.0, 11.0, 0.0, accent, 1.0, sc);
        for (i, p) in c.paths.iter().take(3).enumerate() {
            let t = self.fit_left(p, 9.5, right - left);
            self.text(Face::Regular, &t, left, 82.0 + i as f32 * 14.0, 9.5, 0.0, MUTED, 1.0, sc);
        }
        if c.more > 0 {
            self.text(Face::Regular, &format!("+ {} more", c.more), left, 82.0 + 3.0 * 14.0, 9.5, 0.0, MUTED, 0.7, sc);
        }
        for (i, w) in c.warn.iter().take(2).enumerate() {
            let t = self.fit(Face::Bold, w, 9.5, right - left);
            self.text(Face::Bold, &t, left, 140.0 + i as f32 * 13.0, 9.5, 0.0, if c.danger { RED } else { AMBER }, 1.0, sc);
        }
        // Buttons.
        if let Some(r) = rrect(24.0, 164.0, 108.0, 30.0, 15.0) {
            self.fill(&r, &paint_solid(Color::from_rgba8(255, 255, 255, 24)), sc);
        }
        let tw = self.text_width(Face::Bold, "Cancel", 11.0, 0.0);
        self.text(Face::Bold, "Cancel", 24.0 + 54.0 - tw / 2.0, 183.0, 11.0, 0.0, TEXT, 1.0, sc);
        if let Some(r) = rrect(148.0, 164.0, 108.0, 30.0, 15.0) {
            self.fill(&r, &paint_solid(col(accent, 0.95)), sc);
        }
        let ok = self.fit(Face::Bold, &c.ok_label, 11.0, 100.0);
        let tw = self.text_width(Face::Bold, &ok, 11.0, 0.0);
        self.text(Face::Bold, &ok, 148.0 + 54.0 - tw / 2.0, 183.0, 11.0, 0.0, (10, 14, 18), 1.0, sc);
    }

    /// Truncate from the left ("…/tail") so the file name stays visible.
    fn fit_left(&mut self, s: &str, size: f32, maxw: f32) -> String {
        if self.text_width(Face::Regular, s, size, 0.0) <= maxw {
            return s.to_string();
        }
        let chars: Vec<char> = s.chars().collect();
        for start in 1..chars.len() {
            let cand: String = std::iter::once('…').chain(chars[start..].iter().copied()).collect();
            if self.text_width(Face::Regular, &cand, size, 0.0) <= maxw {
                return cand;
            }
        }
        String::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_hint(&mut self, right: f32, cy: f32, sc: f32) {
        if let Some(r) = rrect(LEFT - 8.0, cy + 4.0, right - LEFT + 16.0, HINT_H - 8.0, 8.0) {
            self.fill(&r, &paint_solid(col(AMBER, 0.14)), sc);
        }
        let base = cy + HINT_H / 2.0 + 4.0;
        self.text(Face::Regular, "Some folders are hidden", LEFT, base, 11.0, 0.0, TEXT, 0.9, sc);
        self.text_right(Face::Bold, "Grant access", right, base, 11.0, 0.0, AMBER, 1.0, sc);
    }

    fn draw_login(&mut self, on: bool, right: f32, cy: f32, sc: f32) {
        self.hline(LEFT, right, cy, 14, sc);
        let mid = cy + LOGIN_H / 2.0;
        self.draw_checkbox(on, GREEN, LEFT, mid - 6.0, sc);
        self.text(Face::Regular, "Open at login", LEFT + 22.0, mid + 4.0, 11.0, 0.0, TEXT, 0.9, sc);
    }

    fn draw_checkbox(&mut self, on: bool, color: Rgb, bx: f32, by: f32, sc: f32) {
        if let Some(r) = rrect(bx, by, 12.0, 12.0, 3.0) {
            if on {
                self.fill(&r, &paint_solid(col(color, 1.0)), sc);
            } else {
                self.stroke(&r, &paint_solid(col(MUTED, 0.7)), &Stroke { width: 1.2, ..Stroke::default() }, sc);
            }
        }
        if on {
            let mut pb = PathBuilder::new();
            pb.move_to(bx + 3.0, by + 6.2);
            pb.line_to(bx + 5.2, by + 8.4);
            pb.line_to(bx + 9.2, by + 3.8);
            if let Some(c) = pb.finish() {
                let st = Stroke { width: 1.6, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
                self.stroke(&c, &paint_solid(col((14, 16, 22), 1.0)), &st, sc);
            }
        }
    }

    fn draw_head(&mut self, cat: Cat, total: u64, risk: Risk, open_t: f32, left: f32, right: f32, cy: f32, sc: f32) {
        let empty = total == 0;
        let a = if empty { 0.4 } else { 1.0 };
        let mid = cy + HEAD_H / 2.0;
        if let Some(d) = circle(left + 4.0, mid, 4.0) {
            self.fill(&d, &paint_solid(col(cat_color(cat), a)), sc);
        }
        self.text(Face::Bold, cat.name(), left + 16.0, mid + 4.5, 12.0, 0.0, TEXT, a, sc);
        // Chevron (down when closed, up when open).
        let (ax, d) = (right - 4.0, 3.0 - 6.0 * open_t);
        let mut pb = PathBuilder::new();
        pb.move_to(ax - 4.0, mid - d / 2.0);
        pb.line_to(ax, mid + d / 2.0 + d * 0.3);
        pb.line_to(ax + 4.0, mid - d / 2.0);
        if let Some(ch) = pb.finish() {
            let st = Stroke { width: 1.6, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
            self.stroke(&ch, &paint_solid(col(MUTED, a)), &st, sc);
        }
        // Risk badge.
        let mut edge = right - 18.0;
        if cat == Cat::Trash && !empty {
            if let Some(r) = rrect(edge - CHIP_W, mid - 8.0, CHIP_W, 16.0, 8.0) {
                self.fill(&r, &paint_solid(col(RED, 0.18)), sc);
                self.stroke(&r, &paint_solid(col(RED, 0.55)), &Stroke { width: 1.0, ..Stroke::default() }, sc);
            }
            let tw = self.text_width(Face::Bold, "EMPTY", 8.0, 0.8);
            self.text(Face::Bold, "EMPTY", edge - CHIP_W / 2.0 - tw / 2.0, mid + 3.0, 8.0, 0.8, RED, 1.0, sc);
            edge -= CHIP_W + 8.0;
        } else if !empty {
            let (lab, rc) = (risk_label(risk), risk_color(risk));
            let tw = self.text_width(Face::Bold, lab, 7.5, 0.8);
            let bw = tw + 10.0;
            if let Some(r) = rrect(edge - bw, mid - 7.0, bw, 14.0, 7.0) {
                self.fill(&r, &paint_solid(col(rc, 0.16)), sc);
            }
            self.text(Face::Bold, lab, edge - bw + 5.0, mid + 2.8, 7.5, 0.8, rc, 1.0, sc);
            edge -= bw + 8.0;
        }
        let size = if empty { "—".to_string() } else { fmt_gb(total) };
        self.text_right(Face::Bold, &size, edge, mid + 4.5, 12.0, 0.0, if empty { MUTED } else { TEXT }, if empty { 0.5 } else { 0.95 }, sc);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_item(&mut self, v: &View, cat: Cat, it: &Item, maxsz: u64, reveal_hot: bool, hover: bool, left: f32, right: f32, y: f32, sc: f32) {
        if hover {
            if let Some(r) = rrect(left - 8.0, y + 1.0, right - left + 16.0, ITEM_H - 2.0, 8.0) {
                self.fill(&r, &paint_solid(Color::from_rgba8(255, 255, 255, 12)), sc);
            }
        }
        // Checkbox (report-only items get none).
        let rc = risk_color(it.risk);
        if selectable(cat, it) {
            self.draw_checkbox(v.selected.contains(&it.path), rc, left, y + 7.0, sc);
        }
        let tx = left + 22.0;
        let size = fmt_gb(it.size);
        let sw = self.text_width(Face::Bold, &size, 11.0, 0.0);
        let (name, parent) = split_path(&it.path, &self.home);
        let name = self.fit(Face::Regular, &name, 11.0, right - tx - sw - 8.0);
        self.text(Face::Regular, &name, tx, y + 15.0, 11.0, 0.0, TEXT, 0.95, sc);
        self.text_right(Face::Bold, &size, right, y + 15.0, 11.0, 0.0, TEXT, 1.0, sc);
        // Line 2: age · folder (full folder path on hover) and the Reveal action.
        let sub = format!("{} · {}", fmt_age(v.now, it.mtime), parent);
        let reserve = if hover { 92.0 } else { 0.0 };
        let sub = self.fit(Face::Regular, &sub, 9.0, right - tx - reserve);
        self.text(Face::Regular, &sub, tx, y + 27.0, 9.0, 0.0, MUTED, 0.9, sc);
        if hover {
            let c = (120, 200, 255);
            self.text_right(Face::Regular, "Reveal in Finder", right, y + 27.0, 9.0, 0.0, c, if reveal_hot { 1.0 } else { 0.75 }, sc);
        }
        // Size relative to the biggest item in the section.
        let bw = ((right - tx) * (it.size as f32 / maxsz as f32)).max(2.0);
        if let Some(r) = rrect(tx, y + 31.0, bw, 2.0, 1.0) {
            self.fill(&r, &paint_solid(col(cat_color(cat), 0.6)), sc);
        }
    }
}

/// Load Helvetica Neue (ships with macOS): Medium (idx 10) for labels, Bold (idx 1) for numerals.
/// Faces are selected by collection index: fontdue reports name() == None for most of them.
fn load_fonts() -> (Option<Font>, Option<Font>) {
    let Ok(data) = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc") else { return (None, None) };
    let load = |i: u32| Font::from_bytes(data.as_slice(), FontSettings { collection_index: i, ..FontSettings::default() }).ok();
    let regular = load(10).or_else(|| load(0));
    let bold = load(1).or_else(|| load(0));
    (regular, bold)
}

fn circle(x: f32, y: f32, r: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.push_circle(x, y, r);
    pb.finish()
}

/// Most cautionary risk class present (Info only if nothing else).
fn worst_risk(t: &[u64; 4]) -> Risk {
    if t[Risk::Careful as usize] > 0 {
        Risk::Careful
    } else if t[Risk::Review as usize] > 0 {
        Risk::Review
    } else if t[Risk::Safe as usize] > 0 {
        Risk::Safe
    } else {
        Risk::Info
    }
}

/// (file name, "~/parent/folder") with $HOME abbreviated.
fn split_path(path: &str, home: &str) -> (String, String) {
    let p = if !home.is_empty() && path.starts_with(home) { format!("~{}", &path[home.len()..]) } else { path.to_string() };
    match p.rfind('/') {
        Some(i) if i > 0 => (p[i + 1..].to_string(), p[..i].to_string()),
        _ => (p.clone(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(risk: Risk) -> Item {
        Item { path: "/x".into(), size: 1, mtime: 0, risk }
    }

    #[test]
    fn confirm_buttons() {
        assert_eq!(confirm_hit(50.0, 170.0), ConfirmHit::Cancel);
        assert_eq!(confirm_hit(200.0, 170.0), ConfirmHit::Ok);
        assert_eq!(confirm_hit(140.0, 170.0), ConfirmHit::None); // gap between buttons
        assert_eq!(confirm_hit(50.0, 100.0), ConfirmHit::None); // above buttons
    }

    #[test]
    fn selectable_rules() {
        assert!(selectable(Cat::Caches, &item(Risk::Safe)));
        assert!(selectable(Cat::Downloads, &item(Risk::Review)));
        assert!(selectable(Cat::Backups, &item(Risk::Careful)));
        assert!(!selectable(Cat::Caches, &item(Risk::Info)));
        assert!(!selectable(Cat::Trash, &item(Risk::Safe)));
    }

    /// Regression: the scrollbar panicked in the frames where the list was only a few pixels tall.
    #[test]
    fn renders_every_expansion_step() {
        let mut scan = Scan::default();
        scan.cats = CATS.iter().map(|&cat| crate::scan::CatResult { cat, totals: [0; 4], items: vec![item(Risk::Safe); 50] }).collect();
        let mut v = View::new(DiskInfo { total: 100, free_raw: 50, free_important: 50 });
        v.scan = Some(scan);
        v.order = (0..CATS.len()).collect();
        v.open_t[0] = 1.0;
        v.max_h = 720.0;
        let mut r = Renderer::new();
        for step in 0..=400 {
            v.exp_t = step as f32 / 400.0;
            let (w, h) = (280u32, v.win_h().round() as u32);
            let mut buf = vec![0u32; (w * h) as usize];
            r.render(&v, w, h, 1.0, &mut buf);
        }
    }

    /// Render and hit-test thousands of odd but possible states (any size, scroll, animation step,
    /// hover, toast, confirm, scan contents) and make sure nothing panics.
    #[test]
    fn rendering_never_panics() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let words = ["", "x", "Library/Caches/Ünïcode 日本語 😀", "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/u/v/w/x/y/z/long-long-long-long-long-name.bin"];
        let sizes = [0u64, 1, 999, 1_000_000, 123_456_789_012, 900_000_000_000_000];
        let mut r = Renderer::new();
        for round in 0..1500 {
            let mut scan = Scan::default();
            scan.fda_denied = rnd() < 0.5;
            scan.cats = CATS
                .iter()
                .map(|&cat| {
                    let n = [0, 1, 3, 50][(rnd() * 4.0) as usize];
                    let items: Vec<Item> = (0..n)
                        .map(|_| Item {
                            path: words[(rnd() * 4.0) as usize].into(),
                            size: sizes[(rnd() * 6.0) as usize],
                            mtime: [0, 1_000, 2_000_000_000][(rnd() * 3.0) as usize],
                            risk: [Risk::Safe, Risk::Review, Risk::Careful, Risk::Info][(rnd() * 4.0) as usize],
                        })
                        .collect();
                    let mut totals = [0u64; 4];
                    for i in &items {
                        totals[i.risk as usize] += i.size;
                    }
                    crate::scan::CatResult { cat, totals, items }
                })
                .collect();
            let free = (rnd() * 100.0) as u64;
            let mut v = View::new(DiskInfo { total: [0, 100][(rnd() * 2.0) as usize], free_raw: free, free_important: free * 2 });
            v.mode = [Mode::Icon, Mode::Pill, Mode::Card][(rnd() * 3.0) as usize];
            v.scan = if rnd() < 0.1 { None } else { Some(scan) };
            v.order = if rnd() < 0.1 { vec![] } else { (0..CATS.len()).collect() };
            v.open_t = [(); 6].map(|_| [0.0, 0.5, 1.0, rnd() as f32][(rnd() * 4.0) as usize]);
            v.exp_t = [0.0, 0.001, 1.0, rnd() as f32][(rnd() * 4.0) as usize];
            v.exp_on = v.exp_t > 0.5;
            v.max_h = [0.0, 50.0, 300.0, 720.0, 2000.0][(rnd() * 5.0) as usize];
            v.scroll = ((rnd() - 0.2) * 3000.0) as f32;
            v.now = [0, 1_500_000_000, 2_100_000_000][(rnd() * 3.0) as usize];
            v.scanning = rnd() < 0.5;
            v.login = [None, Some(false), Some(true)][(rnd() * 3.0) as usize];
            v.reclaimable = if rnd() < 0.3 { None } else { Some(sizes[(rnd() * 6.0) as usize]) };
            v.review = sizes[(rnd() * 6.0) as usize];
            v.hover = if rnd() < 0.5 { Some(((rnd() * 8.0) as usize % 6, (rnd() * 60.0) as usize)) } else { None };
            v.hover_reveal = rnd() < 0.5;
            if rnd() < 0.3 {
                v.toast = Some((words[(rnd() * 4.0) as usize].repeat(3), rnd() < 0.5));
            }
            if rnd() < 0.2 {
                v.confirm = Some(ConfirmView {
                    title: words[(rnd() * 4.0) as usize].into(),
                    summary: words[(rnd() * 4.0) as usize].into(),
                    paths: (0..(rnd() * 8.0) as usize).map(|i| words[i % 4].into()).collect(),
                    more: (rnd() * 20.0) as usize,
                    warn: vec![words[(rnd() * 4.0) as usize].into()],
                    ok_label: "Move".into(),
                    danger: rnd() < 0.5,
                });
            }
            let scale = if round % 5 == 0 { 2.0 } else { 1.0 };
            let (w, h) = ([1.0, 52.0, 256.0, 280.0, 400.0][(rnd() * 5.0) as usize], [1.0, 44.0, 212.0, v.win_h(), 700.0][(rnd() * 5.0) as usize]);
            let (pw, ph) = ((w * scale) as u32, ((h * scale) as u32).max(1));
            let mut buf = vec![0u32; (pw * ph) as usize];
            r.render(&v, pw, ph, scale, &mut buf);
            for _ in 0..8 {
                let _ = hit_test(&v, (rnd() * 320.0 - 20.0) as f32, (rnd() * 800.0 - 20.0) as f32);
            }
        }
    }

    #[test]
    fn nothing_drawn_below_the_card() {
        let v = View::new(DiskInfo { total: 100, free_raw: 50, free_important: 50 });
        let (w, h) = (280u32, 700u32);
        let mut buf = vec![0u32; (w * h) as usize];
        Renderer::new().render(&v, w, h, 1.0, &mut buf);
        let card = v.win_h().round() as u32;
        assert!(buf[(w * (card / 2) + w / 2) as usize] >> 24 > 0);
        assert!(buf[(w * card) as usize..].iter().all(|&p| p == 0));
        assert_eq!(hit_test(&v, 100.0, 600.0), Hit::None);
    }

    #[test]
    fn access_hint_row() {
        let mut v = View::new(DiskInfo { total: 100, free_raw: 50, free_important: 50 });
        let cats = CATS.iter().map(|&cat| crate::scan::CatResult { cat, totals: [0; 4], items: vec![] }).collect();
        v.scan = Some(Scan { cats, ..Default::default() });
        v.order = (0..CATS.len()).collect();
        (v.exp_t, v.max_h) = (1.0, 720.0);
        let plain = v.content_h();
        assert_eq!(hit_test(&v, 100.0, TOP_H + 10.0), Hit::Head(0));
        v.scan.as_mut().unwrap().fda_denied = true;
        assert_eq!(v.content_h(), plain + HINT_H);
        assert_eq!(hit_test(&v, 100.0, TOP_H + 10.0), Hit::Access);
        assert_eq!(hit_test(&v, 100.0, TOP_H + HINT_H + 10.0), Hit::Head(0));
    }

    #[test]
    fn login_row_sits_after_the_last_section() {
        let mut v = View::new(DiskInfo { total: 100, free_raw: 50, free_important: 50 });
        let cats = CATS.iter().map(|&cat| crate::scan::CatResult { cat, totals: [0; 4], items: vec![] }).collect();
        v.scan = Some(Scan { cats, ..Default::default() });
        v.order = (0..CATS.len()).collect();
        (v.exp_t, v.max_h) = (1.0, 720.0);
        let plain = v.content_h();
        v.login = Some(false);
        assert_eq!(v.content_h(), plain + LOGIN_H);
        assert_eq!(hit_test(&v, 100.0, TOP_H + plain - 5.0), Hit::Head(CATS.len() - 1));
        assert_eq!(hit_test(&v, 100.0, TOP_H + plain + 10.0), Hit::Login);
    }

    #[test]
    fn collapsed_card_hits() {
        let v = View::new(DiskInfo { total: 100, free_raw: 50, free_important: 50 });
        assert_eq!(hit_test(&v, 250.0, 20.0), Hit::Brain);
        assert_eq!(hit_test(&v, 100.0, 190.0), Hit::Toggle);
        assert_eq!(hit_test(&v, 100.0, 100.0), Hit::None);
    }
}
