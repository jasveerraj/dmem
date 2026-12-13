//! dmem — "delete memory": an ultra-light floating disk-cleanup widget for macOS.
//!
//! Software rendering (tiny-skia), no GPU, no webview. Redraws only when something changed.

mod actions;
mod disk;
mod gfx;
mod login;
mod prefs;
mod scan;

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS, WindowAttributesExtMacOS};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId, WindowLevel};

use gfx::{ConfirmHit, ConfirmView, Hit, Mode, Renderer, View, SIZE_ICON, SIZE_PILL};
use scan::{Cat, Risk, Scan, CATS};

/// Messages from the scanner thread to the UI thread (no polling).
enum Ev {
    ScanDone(Option<Scan>),
    ActionDone(Kind, actions::Outcome),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Trash,
    EmptyTrash,
}

/// An action waiting for the user's confirmation (the dry-run preview).
struct Pending {
    kind: Kind,
    /// (path, bytes, risk)
    items: Vec<(String, u64, Risk)>,
    total: u64,
    careful: bool,
    /// Needs a second confirmation (> 1 GB, CAREFUL items, or permanent delete of > 1 GB).
    extra: bool,
    stage: u8,
}

const ONE_GB: u64 = 1_000_000_000;
const TOAST_FOR: Duration = Duration::from_secs(10);

/// Disk totals are cheap (one statfs); refresh rarely and redraw only when they changed.
const DISK_TICK: Duration = Duration::from_secs(10);
/// Quick-scan interval while the card is visible / while collapsed.
const SCAN_VISIBLE: Duration = Duration::from_secs(30 * 60);
const SCAN_HIDDEN: Duration = Duration::from_secs(60 * 60);
const FRAME: Duration = Duration::from_millis(16);
const WIDTH: f64 = 280.0;

struct App {
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    ctx: Option<softbuffer::Context<Rc<Window>>>,
    renderer: Renderer,
    view: View,
    /// Section open targets (by category index).
    open_target: [bool; 6],
    animating: bool,
    next_anim: Instant,
    cursor_x: f64,
    cursor_y: f64,
    cursor_p: PhysicalPosition<f64>,
    /// Icon-mode press: (start position, moved beyond tap threshold).
    press: Option<(PhysicalPosition<f64>, bool)>,
    last_click: Option<Instant>,
    next_disk: Instant,
    sel_init: bool,
    cancel: Arc<AtomicBool>,
    proxy: EventLoopProxy<Ev>,
    next_scan: Instant,
    pending: Option<Pending>,
    toast_until: Option<Instant>,
    /// An action finished while a scan was running: that result is stale, scan again.
    rescan_again: bool,
    /// Saved position/mode from the previous run.
    saved: Option<prefs::Prefs>,
    /// Debounce for writing window.txt after the window moves.
    save_at: Option<Instant>,
    /// Set while the card is pushed up to stay on screen: (y the user chose, y we moved it to).
    lift: Option<(f64, f64)>,
    /// Window height held for the whole of an animation (the taller of its start and end).
    hold_h: f32,
}

/// Room kept free at the bottom of the monitor (the Dock draws above floating windows).
const BOTTOM_GAP: f64 = 80.0;

/// Top edge for a window of height `h` placed at `anchor`, moved up only if it would run off the bottom.
fn fit_y(anchor: f64, h: f64, top: f64, bottom: f64) -> f64 {
    let limit = bottom - BOTTOM_GAP - h;
    if anchor <= limit {
        anchor
    } else {
        limit.max(top + 24.0).min(anchor)
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl App {
    fn new(proxy: EventLoopProxy<Ev>) -> Self {
        let mut app = Self {
            window: None,
            surface: None,
            ctx: None,
            renderer: Renderer::new(),
            view: View { login: Self::login_state(), ..View::new(disk::read()) },
            open_target: [false; 6],
            animating: false,
            next_anim: Instant::now(),
            cursor_x: 0.0,
            cursor_y: 0.0,
            cursor_p: PhysicalPosition::new(0.0, 0.0),
            press: None,
            last_click: None,
            next_disk: Instant::now() + DISK_TICK,
            sel_init: false,
            cancel: Arc::new(AtomicBool::new(false)),
            proxy,
            next_scan: Instant::now(),
            pending: None,
            toast_until: None,
            rescan_again: false,
            saved: scan::data_dir().and_then(|d| prefs::load(&d)),
            save_at: None,
            lift: None,
            hold_h: 0.0,
        };
        if let Some(p) = app.saved {
            app.view.mode = p.mode;
        }
        // Open instantly from the cache, then refresh in the background.
        if let Some(s) = scan::load_cache() {
            app.apply_scan(s);
        }
        app
    }

    /// Fold a scan into the view: headline numbers, section order, pre-selection of SAFE items.
    fn apply_scan(&mut self, s: Scan) {
        let mut order: Vec<usize> = (0..CATS.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(s.cats[i].total()));
        self.view.order = order;
        if !self.sel_init {
            // Only SAFE items are pre-selected (first scan only; later scans keep the user's choices).
            self.view.selected = s.cats.iter().flat_map(|c| &c.items).filter(|i| i.risk == Risk::Safe).map(|i| i.path.clone()).collect();
            self.sel_init = true;
        } else {
            let present: std::collections::HashSet<&str> = s.cats.iter().flat_map(|c| &c.items).map(|i| i.path.as_str()).collect();
            self.view.selected.retain(|p| present.contains(p.as_str()));
        }
        self.view.now = unix_now();
        self.view.scan = Some(s);
        self.refresh_headline();
        self.view.scroll = self.view.scroll.min(self.view.max_scroll());
    }

    /// Persist position + mode for the next launch.
    fn save_prefs(&mut self) {
        self.save_at = None;
        let (Some(win), Some(dir)) = (&self.window, scan::data_dir()) else { return };
        let Ok(pos) = win.outer_position() else { return };
        let l = pos.to_logical::<f64>(win.scale_factor());
        // While lifted, remember where the user put it, not where we pushed it.
        let y = match self.lift {
            Some((anchor, set)) if (l.y - set).abs() < 2.0 => anchor,
            _ => l.y,
        };
        let p = prefs::Prefs { x: l.x, y, mode: self.view.mode };
        if self.saved != Some(p) {
            prefs::save(&dir, &p);
            self.saved = Some(p);
        }
    }

    /// Recompute headline numbers from the current scan.
    fn refresh_headline(&mut self) {
        let Some(s) = self.view.scan.as_ref() else { return };
        let sum = |r: Risk| s.cats.iter().map(|c| c.totals[r as usize]).sum::<u64>();
        let (safe, review) = (sum(Risk::Safe), sum(Risk::Review));
        self.view.reclaimable = Some(safe);
        self.view.review = review;
    }

    fn start_scan(&mut self) {
        if self.view.scanning {
            return;
        }
        self.view.scanning = true;
        self.cancel.store(false, Ordering::Relaxed);
        let proxy = self.proxy.clone();
        scan::spawn(self.cancel.clone(), move |r| {
            let _ = proxy.send_event(Ev::ScanDone(r));
        });
        self.redraw();
    }

    fn size(&self) -> (f64, f64) {
        match self.view.mode {
            Mode::Icon => SIZE_ICON,
            Mode::Pill => SIZE_PILL,
            Mode::Card => {
                let h = self.view.win_h();
                let h = if self.animating { h.max(self.hold_h) } else { h };
                (WIDTH, h.round() as f64)
            }
        }
    }

    /// Apply the current mode/animation state to the OS window and repaint.
    fn apply_size(&mut self) {
        let (w, h) = self.size();
        self.keep_on_screen(h);
        if let Some(win) = &self.window {
            let _ = win.request_inner_size(LogicalSize::new(w, h));
            win.request_redraw();
        }
    }

    /// Move the card up while it is too tall for its spot, and back down when it shrinks.
    fn keep_on_screen(&mut self, h: f64) {
        let Some(win) = &self.window else { return };
        let (Ok(pos), Some(m)) = (win.outer_position(), win.current_monitor()) else { return };
        let sf = win.scale_factor();
        let l = pos.to_logical::<f64>(sf);
        // If the window is not where we left it, the user dragged it: that is the new anchor.
        let anchor = match self.lift {
            Some((anchor, set)) if (l.y - set).abs() < 2.0 => anchor,
            _ => l.y,
        };
        let msf = m.scale_factor();
        let top = m.position().to_logical::<f64>(msf).y;
        let bottom = top + m.size().to_logical::<f64>(msf).height;
        let y = if self.view.mode == Mode::Card { fit_y(anchor, h, top, bottom) } else { anchor };
        if (y - l.y).abs() >= 1.0 {
            win.set_outer_position(LogicalPosition::new(l.x, y));
        }
        self.lift = ((anchor - y).abs() >= 1.0).then_some((anchor, y));
    }

    fn set_mode(&mut self, m: Mode) {
        self.view.mode = m;
        if m != Mode::Card {
            self.pending = None;
            self.view.confirm = None;
            // Collapse instantly when leaving the card.
            self.view.exp_on = false;
            self.view.exp_t = 0.0;
            self.view.hover = None;
        }
        self.apply_size();
        self.save_prefs();
    }

    fn update_max_h(&mut self) {
        if let Some(win) = &self.window {
            if let Some(m) = win.current_monitor() {
                self.view.max_h = (m.size().to_logical::<f64>(m.scale_factor()).height * 0.8) as f32;
            }
        }
    }

    /// Card height once the current animation has finished.
    fn target_h(&mut self) -> f32 {
        let (exp, open) = (self.view.exp_t, self.view.open_t);
        self.view.exp_t = if self.view.exp_on { 1.0 } else { 0.0 };
        self.view.open_t = self.open_target.map(|o| if o { 1.0 } else { 0.0 });
        let h = self.view.win_h();
        self.view.exp_t = exp;
        self.view.open_t = open;
        h
    }

    fn start_anim(&mut self) {
        let held = if self.animating { self.hold_h } else { 0.0 };
        self.hold_h = held.max(self.view.win_h()).max(self.target_h());
        self.animating = true;
        self.next_anim = Instant::now();
    }

    fn toggle_exp(&mut self) {
        self.view.exp_on = !self.view.exp_on;
        if self.view.exp_on {
            self.update_max_h();
        }
        self.start_anim();
    }

    fn toggle_section(&mut self, ci: usize) {
        self.open_target[ci] = !self.open_target[ci];
        self.start_anim();
    }

    /// One eased animation step (0.32 per 16 ms tick). Runs only while something is moving.
    fn step_anim(&mut self) {
        let mut moving = false;
        let mut ease = |t: &mut f32, target: f32| {
            let d = target - *t;
            if d.abs() < 0.004 {
                *t = target;
            } else {
                *t += d * 0.32;
                moving = true;
            }
        };
        ease(&mut self.view.exp_t, if self.view.exp_on { 1.0 } else { 0.0 });
        for i in 0..CATS.len() {
            let tgt = if self.open_target[i] { 1.0 } else { 0.0 };
            ease(&mut self.view.open_t[i], tgt);
        }
        self.animating = moving;
        self.view.scroll = self.view.scroll.clamp(0.0, self.view.max_scroll());
        self.apply_size();
    }

    fn hit(&self) -> Hit {
        if self.view.mode == Mode::Card {
            gfx::hit_test(&self.view, self.cursor_x as f32, self.cursor_y as f32)
        } else {
            Hit::None
        }
    }

    fn update_hover(&mut self) {
        let h = if self.pending.is_some() { Hit::None } else { self.hit() };
        let (hov, rev) = match h {
            Hit::Row(c, i) | Hit::Check(c, i) => (Some((c, i)), false),
            Hit::Reveal(c, i) => (Some((c, i)), true),
            _ => (None, false),
        };
        if hov != self.view.hover || rev != self.view.hover_reveal {
            self.view.hover = hov;
            self.view.hover_reveal = rev;
            self.redraw();
        }
    }

    fn click(&mut self, hit: Hit) {
        let item_of = |v: &View, c: usize, i: usize| v.scan.as_ref().and_then(|s| s.cats.get(c)).and_then(|r| r.items.get(i)).cloned();
        match hit {
            Hit::Head(c) => self.toggle_section(c),
            Hit::Toggle => self.toggle_exp(),
            Hit::Check(c, i) | Hit::Row(c, i) => {
                if let Some(it) = item_of(&self.view, c, i) {
                    if gfx::selectable(CATS[c], &it) && !self.view.selected.remove(&it.path) {
                        self.view.selected.insert(it.path);
                    }
                    self.redraw();
                }
            }
            Hit::Reveal(c, i) => {
                if let Some(it) = item_of(&self.view, c, i) {
                    actions::reveal(&it.path);
                }
            }
            Hit::Footer => self.begin_trash(),
            Hit::EmptyTrash => self.begin_empty_trash(),
            Hit::Access => actions::open_access_settings(),
            Hit::Login => self.toggle_login(),
            Hit::Brain | Hit::None => {}
        }
    }

    fn home() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
    }

    /// The running binary, when it belongs to an installed app that may open at login.
    fn installed_exe() -> Option<std::path::PathBuf> {
        std::env::current_exe().ok().filter(|p| login::installed(p))
    }

    fn login_state() -> Option<bool> {
        Self::installed_exe().map(|exe| login::enabled(&login::plist_path(&Self::home()), &exe))
    }

    fn toggle_login(&mut self) {
        let (Some(exe), Some(on)) = (Self::installed_exe(), self.view.login) else { return };
        if login::set(&login::plist_path(&Self::home()), &exe, !on).is_err() {
            self.view.toast = Some(("Could not change the login item".into(), false));
            self.toast_until = Some(Instant::now() + TOAST_FOR);
        }
        self.view.login = Self::login_state();
        self.redraw();
    }

    /// Build the dry-run preview for the current selection ("Would move N items / X GB").
    fn begin_trash(&mut self) {
        if self.view.busy {
            return;
        }
        let Some(sc) = self.view.scan.as_ref() else { return };
        let mut items: Vec<(String, u64, Risk)> = sc
            .cats
            .iter()
            .filter(|c| c.cat != Cat::Trash)
            .flat_map(|c| &c.items)
            .filter(|i| i.risk != Risk::Info && self.view.selected.contains(&i.path))
            .map(|i| (i.path.clone(), i.size, i.risk))
            .collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.1));
        if items.is_empty() {
            return;
        }
        let total = items.iter().map(|i| i.1).sum();
        let careful = items.iter().any(|i| i.2 == Risk::Careful);
        self.pending = Some(Pending { kind: Kind::Trash, items, total, careful, extra: careful || total > ONE_GB, stage: 0 });
        self.sync_confirm();
    }

    fn begin_empty_trash(&mut self) {
        if self.view.busy {
            return;
        }
        let Some(sc) = self.view.scan.as_ref() else { return };
        let Some(c) = sc.cats.iter().find(|c| c.cat == Cat::Trash) else { return };
        let items: Vec<(String, u64, Risk)> = c.items.iter().map(|i| (i.path.clone(), i.size, i.risk)).collect();
        let total = c.total();
        if total == 0 {
            return;
        }
        self.pending = Some(Pending { kind: Kind::EmptyTrash, items, total, careful: false, extra: total > ONE_GB, stage: 0 });
        self.sync_confirm();
    }

    /// Mirror the pending action into what the renderer shows.
    fn sync_confirm(&mut self) {
        self.view.confirm = self.pending.as_ref().map(|p| {
            let n = p.items.len();
            let size = disk::fmt_gb(p.total);
            let noun = |n: usize| format!("{n} item{}", if n == 1 { "" } else { "s" });
            let (title, summary, ok_label, danger, mut warn) = match (p.kind, p.stage) {
                (Kind::Trash, 0) => ("Move to Trash?".to_string(), format!("Would move {size} · {}", noun(n)), "Move to Trash".to_string(), false, vec!["Recoverable. Frees space once emptied.".to_string()]),
                (Kind::Trash, _) => ("Are you sure?".to_string(), format!("{size} · {}", noun(n)), format!("Yes, move {size}"), true, vec![]),
                (Kind::EmptyTrash, 0) => ("Empty Trash?".to_string(), format!("Would free {size} permanently"), "Empty Trash".to_string(), true, vec!["Cannot be undone.".to_string()]),
                (Kind::EmptyTrash, _) => ("Are you sure?".to_string(), format!("Permanently delete {size}"), format!("Yes, delete {size}"), true, vec![]),
            };
            if p.stage == 1 {
                if p.careful {
                    warn.push("Includes CAREFUL items (backups).".into());
                }
                if p.total > ONE_GB {
                    warn.push(format!("That is more than 1 GB."));
                }
            } else if p.careful {
                warn.push("Includes CAREFUL items (backups).".into());
            }
            let home = std::env::var("HOME").unwrap_or_default();
            let paths = p.items.iter().take(3).map(|i| if i.0.starts_with(&home) { format!("~{}", &i.0[home.len()..]) } else { i.0.clone() }).collect();
            ConfirmView { title, summary, paths, more: n.saturating_sub(3), warn, ok_label, danger }
        });
        self.redraw();
    }

    fn cancel_pending(&mut self) {
        self.pending = None;
        self.view.confirm = None;
        self.redraw();
    }

    fn confirm_ok(&mut self) {
        let Some(p) = self.pending.as_mut() else { return };
        if p.extra && p.stage == 0 {
            p.stage = 1;
            self.sync_confirm();
            return;
        }
        let Some(p) = self.pending.take() else { return };
        self.view.confirm = None;
        self.view.busy = true;
        self.view.toast = Some(("Working…".into(), true));
        self.toast_until = None;
        let proxy = self.proxy.clone();
        let home = Self::home();
        let log = scan::data_dir();
        let kind = p.kind;
        std::thread::spawn(move || {
            let out = match kind {
                Kind::Trash => {
                    let roots = scan::trash_roots(&home);
                    let items = p.items.into_iter().map(|i| (i.0, i.1)).collect();
                    actions::trash_items(&home, &roots, items, log.as_deref())
                }
                Kind::EmptyTrash => {
                    let mut o = actions::empty_trash_dir(&home.join(".Trash"), log.as_deref());
                    // Sizes were measured by the scan; attribute them to the first entries for the summary.
                    if let Some(f) = o.done.first_mut() {
                        f.1 = p.total;
                    }
                    o
                }
            };
            let _ = proxy.send_event(Ev::ActionDone(kind, out));
        });
        self.redraw();
    }

    fn finish_action(&mut self, kind: Kind, o: actions::Outcome) {
        self.view.busy = false;
        for (p, _) in &o.done {
            self.view.selected.remove(p);
        }
        let size = disk::fmt_gb(o.bytes());
        let (msg, ok) = match (kind, o.done.is_empty(), o.failed.is_empty()) {
            (Kind::Trash, false, true) => (format!("Moved {size} to Trash · empty it to free space"), true),
            (Kind::Trash, false, false) => (format!("Moved {size} · {} skipped (see log)", o.failed.len()), false),
            (Kind::EmptyTrash, false, true) => (format!("Trash emptied · {size} freed"), true),
            (Kind::EmptyTrash, false, false) => (format!("Emptied {size} · {} items could not be deleted", o.failed.len()), false),
            (_, true, false) => (format!("Nothing changed · {}", o.failed[0].1), false),
            (_, true, true) => ("Nothing to do".to_string(), true),
        };
        self.view.toast = Some((msg, ok));
        self.toast_until = Some(Instant::now() + TOAST_FOR);
        // Update the list at once, then refresh disk numbers and folder sizes.
        if let Some(sc) = self.view.scan.as_mut() {
            sc.remove(&o.done.iter().map(|d| d.0.as_str()).collect());
            scan::save_cache(sc);
        }
        self.refresh_headline();
        self.view.hover = None;
        self.view.scroll = self.view.scroll.min(self.view.max_scroll());
        self.apply_size();
        self.view.disk = disk::read();
        if self.view.scanning {
            self.rescan_again = true;
        } else {
            self.start_scan();
        }
        self.redraw();
    }

    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn draw(&mut self) {
        let (Some(win), Some(surface)) = (&self.window, &mut self.surface) else { return };
        let phys = win.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(phys.width), NonZeroU32::new(phys.height)) else { return };
        if surface.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buf) = surface.buffer_mut() else { return };
        let scale = win.scale_factor() as f32;
        self.renderer.render(&self.view, phys.width, phys.height, scale, &mut buf);
        let _ = buf.present();
    }

    fn wake(&self) -> Instant {
        let mut base = self.next_disk.min(self.next_scan);
        for t in [self.toast_until, self.save_at].into_iter().flatten() {
            base = base.min(t);
        }
        if self.animating { base.min(self.next_anim) } else { base }
    }
}

/// Make the panel float above full-screen apps and follow the user across Spaces.
fn pin_everywhere(win: &Window) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    let Ok(handle) = win.window_handle() else { return };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return };
    unsafe {
        let view = h.ns_view.as_ptr() as *mut AnyObject;
        let nswin: *mut AnyObject = msg_send![view, window];
        if nswin.is_null() {
            return;
        }
        // CanJoinAllSpaces | Stationary | IgnoresCycle | FullScreenAuxiliary
        let behavior: usize = (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8);
        let _: () = msg_send![nswin, setCollectionBehavior: behavior];
        let level: isize = 25; // NSStatusWindowLevel
        let _: () = msg_send![nswin, setLevel: level];
        let _: () = msg_send![nswin, setMovableByWindowBackground: true];
        let _: () = msg_send![nswin, setOpaque: false];
        let _: () = msg_send![nswin, setHasShadow: false];
        let clear: *mut AnyObject = msg_send![objc2::class!(NSColor), clearColor];
        let _: () = msg_send![nswin, setBackgroundColor: clear];
    }
}

impl ApplicationHandler<Ev> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (w, h) = self.size();
        let attrs = Window::default_attributes()
            .with_title("dmem")
            .with_inner_size(LogicalSize::new(w, h))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_has_shadow(false)
            .with_window_level(WindowLevel::AlwaysOnTop);
        let Ok(win) = el.create_window(attrs) else { return el.exit() };
        let win = Rc::new(win);

        // Last position if it is still on a connected screen; otherwise top-right below the menu bar.
        let restore = self.saved.filter(|p| {
            el.available_monitors().any(|m| {
                let sf = m.scale_factor();
                let o = m.position().to_logical::<f64>(sf);
                let z = m.size().to_logical::<f64>(sf);
                let (cx, cy) = (p.x + 26.0, p.y + 26.0);
                cx >= o.x && cx < o.x + z.width && cy >= o.y && cy < o.y + z.height
            })
        });
        if let Some(p) = restore {
            win.set_outer_position(LogicalPosition::new(p.x, p.y));
        } else if let Some(m) = el.primary_monitor() {
            let sf = m.scale_factor();
            let ms = m.size().to_logical::<f64>(sf);
            let mp = m.position().to_logical::<f64>(sf);
            win.set_outer_position(LogicalPosition::new(mp.x + ms.width - w - 20.0, mp.y + 44.0));
        }
        pin_everywhere(&win);

        let ctx = softbuffer::Context::new(win.clone()).expect("softbuffer context");
        let surface = softbuffer::Surface::new(&ctx, win.clone()).expect("softbuffer surface");
        self.ctx = Some(ctx);
        self.surface = Some(surface);
        self.window = Some(win);
        self.update_max_h();
        self.draw();
        self.start_scan();
        self.next_scan = Instant::now() + SCAN_VISIBLE;
        el.set_control_flow(ControlFlow::WaitUntil(self.wake()));
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, ev: Ev) {
        match ev {
            Ev::ScanDone(r) => {
                self.view.scanning = false;
                if std::mem::take(&mut self.rescan_again) {
                    // This result may still list items that were just removed.
                    self.start_scan();
                } else if let Some(s) = r {
                    scan::save_cache(&s);
                    self.apply_scan(s);
                    self.apply_size(); // content height may have changed
                }
                self.redraw();
            }
            Ev::ActionDone(kind, out) => self.finish_action(kind, out),
        }
    }

    fn new_events(&mut self, _el: &ActiveEventLoop, _cause: StartCause) {
        let now = Instant::now();
        if self.animating && now >= self.next_anim {
            self.step_anim();
            self.next_anim = now + FRAME;
        }
        if self.toast_until.is_some_and(|t| now >= t) {
            self.toast_until = None;
            self.view.toast = None;
            self.redraw();
        }
        if self.save_at.is_some_and(|t| now >= t) {
            self.save_prefs();
        }
        if now >= self.next_disk {
            let d = disk::read();
            if d != self.view.disk {
                self.view.disk = d;
                self.redraw();
            }
            self.next_disk = now + DISK_TICK;
        }
        if now >= self.next_scan {
            self.start_scan();
            let visible = self.view.mode == Mode::Card;
            self.next_scan = now + if visible { SCAN_VISIBLE } else { SCAN_HIDDEN };
        }
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.save_prefs();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        el.set_control_flow(ControlFlow::WaitUntil(self.wake()));
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        let icon = self.view.mode == Mode::Icon;
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Moved(_) => self.save_at = Some(Instant::now() + Duration::from_secs(1)),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => match &event.logical_key {
                Key::Named(NamedKey::Escape) if self.pending.is_some() => self.cancel_pending(),
                Key::Named(NamedKey::Escape) => {
                    self.cancel.store(true, Ordering::Relaxed);
                    el.exit()
                }
                _ if self.pending.is_some() => {}
                Key::Named(NamedKey::Space) => {
                    if let Some(c) = self.hit().sec() {
                        self.toggle_section(c);
                    }
                }
                Key::Character(c) => match c.as_str() {
                    "q" => el.exit(),
                    "m" => {
                        self.view.muted = !self.view.muted;
                        self.redraw();
                    }
                    "r" => {
                        self.view.disk = disk::read();
                        self.start_scan();
                        self.redraw();
                    }
                    _ => {}
                },
                _ => {}
            },
            WindowEvent::MouseWheel { delta, .. } if self.view.mode == Mode::Card && self.pending.is_none() => {
                let sf = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64 * 28.0,
                    MouseScrollDelta::PixelDelta(p) => p.y / sf,
                };
                let ns = (self.view.scroll - dy as f32).clamp(0.0, self.view.max_scroll());
                if (ns - self.view.scroll).abs() > 0.01 {
                    self.view.scroll = ns;
                    self.update_hover();
                    self.redraw();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => match button {
                MouseButton::Right if self.pending.is_some() => self.cancel_pending(),
                MouseButton::Right => el.exit(),
                MouseButton::Left if self.pending.is_some() => match gfx::confirm_hit(self.cursor_x as f32, self.cursor_y as f32) {
                    ConfirmHit::Ok => self.confirm_ok(),
                    ConfirmHit::Cancel => self.cancel_pending(),
                    ConfirmHit::None => {}
                },
                MouseButton::Left if icon => self.press = Some((self.cursor_p, false)),
                MouseButton::Left => match self.hit() {
                    Hit::Brain => self.set_mode(Mode::Icon),
                    Hit::None => {
                        let now = Instant::now();
                        let dbl = self.last_click.is_some_and(|t| now.duration_since(t) < Duration::from_millis(350));
                        self.last_click = Some(now);
                        if dbl {
                            let next = if self.view.mode == Mode::Pill { Mode::Card } else { Mode::Pill };
                            self.set_mode(next);
                        } else if let Some(win) = &self.window {
                            let _ = win.drag_window();
                        }
                    }
                    h => self.click(h),
                },
                _ => {}
            },
            WindowEvent::CursorMoved { position, .. } => {
                let sf = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
                self.cursor_x = position.x / sf;
                self.cursor_y = position.y / sf;
                // Manual drag in icon mode so a tap can be told apart from a drag.
                if let (true, Some((start, moved)), Some(win)) = (icon, self.press.as_mut(), self.window.clone()) {
                    let (dx, dy) = (position.x - start.x, position.y - start.y);
                    if dx.abs() + dy.abs() > 4.0 {
                        *moved = true;
                    }
                    if *moved {
                        if let Ok(o) = win.outer_position() {
                            win.set_outer_position(PhysicalPosition::new(o.x as f64 + dx, o.y as f64 + dy));
                        }
                    }
                } else {
                    self.cursor_p = position;
                    self.update_hover();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.view.hover.take().is_some() {
                    self.redraw();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                if let Some((_, moved)) = self.press.take() {
                    if icon && !moved {
                        self.set_mode(Mode::Card);
                    } else if moved {
                        self.save_prefs();
                    }
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.draw(),
            _ => {}
        }
    }
}

/// Append panics to panic.log (local only): the release binary is stripped and aborts,
/// so a macOS crash report alone does not say what went wrong.
fn log_panics() {
    let Some(dir) = scan::data_dir() else { return };
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("panic.log")) {
            let _ = writeln!(f, "{} v{} {info}", unix_now(), env!("CARGO_PKG_VERSION"));
        }
    }));
}

fn main() {
    log_panics();
    let mut b = EventLoop::<Ev>::with_user_event();
    b.with_activation_policy(ActivationPolicy::Accessory);
    let el = b.build().expect("event loop");
    el.set_control_flow(ControlFlow::Wait);
    let mut app = App::new(el.create_proxy());
    el.run_app(&mut app).expect("run");
}

#[cfg(test)]
mod tests {
    use super::fit_y;

    #[test]
    fn card_stays_on_screen() {
        assert_eq!(fit_y(44.0, 600.0, 0.0, 900.0), 44.0); // fits: unchanged
        assert_eq!(fit_y(700.0, 600.0, 0.0, 900.0), 220.0); // moved up
        assert_eq!(fit_y(700.0, 2000.0, 0.0, 900.0), 24.0); // taller than the screen: pin near top
        assert_eq!(fit_y(10.0, 2000.0, 0.0, 900.0), 10.0); // never moved down
        assert_eq!(fit_y(-300.0, 600.0, -900.0, 0.0), -680.0); // monitor above the primary one
    }
}
