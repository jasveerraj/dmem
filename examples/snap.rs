//! Headless snapshots: renders every mode/state at 2x to PNG using the real gfx module.
//! Usage: cargo run --release --example snap -- <out_dir>
#![allow(dead_code)]
#[path = "../src/disk.rs"]
mod disk;
#[path = "../src/scan.rs"]
mod scan;
#[path = "../src/gfx.rs"]
mod gfx;

use disk::DiskInfo;
use gfx::{ConfirmView, Mode, Renderer, View};
use scan::{Cat, CatResult, Item, Risk, Scan, CATS};

const H: &str = "/Users/demo";

fn it(p: &str, mb: u64, days: u64, r: Risk) -> Item {
    Item { path: format!("{H}/{p}"), size: mb * 1_000_000, mtime: 1_800_000_000 - days * 86_400, risk: r }
}

fn fake_scan() -> Scan {
    let mut cats: Vec<CatResult> = CATS.iter().map(|c| CatResult { cat: *c, totals: [0; 4], items: vec![] }).collect();
    let mut put = |c: Cat, items: Vec<Item>| {
        let r = &mut cats[CATS.iter().position(|x| *x == c).unwrap()];
        for i in &items { r.totals[i.risk as usize] += i.size; }
        r.items = items;
    };
    put(Cat::Caches, vec![it(".cache/huggingface", 10602, 40, Risk::Safe), it("Library/Caches/Google", 4666, 2, Risk::Safe), it(".cache/whisper", 2108, 95, Risk::Safe),
        it("Library/Caches/com.spotify.client", 910, 1, Risk::Safe), it("Library/Caches/Adobe", 640, 12, Risk::Safe), it("Library/Caches/node-gyp", 180, 300, Risk::Safe), it("Library/Caches/ms-playwright", 120, 20, Risk::Safe)]);
    put(Cat::Logs, vec![it("Library/Logs/CreativeCloud", 169, 3, Risk::Safe), it("Library/Logs/Adobe", 13, 8, Risk::Safe)]);
    put(Cat::Dev, vec![it(".npm", 1856, 2, Risk::Safe), it("Library/Containers/com.docker.docker/Data/vms", 1501, 1, Risk::Info), it("Library/Caches/pip", 1073, 30, Risk::Safe),
        it("Library/Developer/Xcode/Archives", 800, 400, Risk::Review)]);
    put(Cat::Downloads, vec![it("Downloads/D.mp4", 19404, 120, Risk::Review), it("Downloads/C.mp4", 13687, 150, Risk::Review), it("Downloads/reels", 4097, 200, Risk::Review)]);
    put(Cat::Trash, vec![it(".Trash/old-installer.dmg", 1400, 20, Risk::Review), it(".Trash/screenshots", 320, 9, Risk::Review)]);
    put(Cat::Backups, vec![it("Library/Application Support/MobileSync/Backup/00008110", 6200, 500, Risk::Careful)]);
    Scan { cats, fda_denied: false, at: 1_800_000_000, ms: 20000 }
}

fn view(tag: &str) -> View {
    let (total, used, purg) = match tag { "green" => (494u64, 180u64, 3u64), "red" => (494, 460, 20), _ => (494, 412, 14) };
    let disk = DiskInfo { total: total * 1_000_000_000, free_raw: (total - used - purg) * 1_000_000_000, free_important: (total - used) * 1_000_000_000 };
    let mut v = View::new(disk);
    let s = fake_scan();
    let sum = |r: Risk| s.cats.iter().map(|c| c.totals[r as usize]).sum::<u64>();
    v.reclaimable = Some(sum(Risk::Safe));
    v.review = sum(Risk::Review);
    let mut order: Vec<usize> = (0..6).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(s.cats[i].total()));
    v.order = order;
    v.selected = s.cats.iter().flat_map(|c| &c.items).filter(|i| i.risk == Risk::Safe).map(|i| i.path.clone()).collect();
    v.now = 1_800_000_000;
    v.scan = Some(s);
    v.max_h = 800.0 * 0.8;
    v
}

fn save(r: &mut Renderer, v: &View, w: f64, h: f64, name: &str, dir: &str) {
    let (pw, ph) = ((w * 2.0) as u32, (h * 2.0) as u32);
    let mut buf = vec![0u32; (pw * ph) as usize];
    r.render(v, pw, ph, 2.0, &mut buf);
    let mut pm = tiny_skia::Pixmap::new(pw, ph).unwrap();
    for (px, s) in pm.data_mut().chunks_exact_mut(4).zip(buf.iter()) {
        px[0] = (s >> 16) as u8; px[1] = (s >> 8) as u8; px[2] = *s as u8; px[3] = (s >> 24) as u8;
    }
    pm.save_png(format!("{dir}/{name}.png")).unwrap();
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: snap <out_dir>");
    std::fs::create_dir_all(&dir).unwrap();
    let mut r = Renderer::new();
    for tag in ["amber", "green", "red"] {
        for (mode, w, h, name) in [(Mode::Icon, 52.0, 52.0, "icon"), (Mode::Pill, 256.0, 44.0, "pill"), (Mode::Card, 280.0, 212.0, "card")] {
            let mut v = view(tag);
            v.mode = mode;
            if tag == "red" { v.scan = None; v.reclaimable = None; v.order.clear(); v.scanning = true; }
            save(&mut r, &v, w, h, &format!("m4_{name}_{tag}"), &dir);
        }
    }
    // Expanded: Caches + Developer open, hovering the second Caches row.
    let mut v = view("amber");
    v.exp_on = true; v.exp_t = 1.0;
    v.open_t[0] = 1.0; v.open_t[2] = 1.0;
    v.hover = Some((0, 1)); v.hover_reveal = true;
    save(&mut r, &v, 280.0, v.win_h() as f64, "m4_expanded_open", &dir);
    // Scrolled.
    v.scroll = 160.0; v.hover = None;
    save(&mut r, &v, 280.0, v.win_h() as f64, "m4_expanded_scrolled", &dir);
    // Everything closed (headers only) and mid-animation (Downloads half open, expand 70%).
    let mut v = view("amber");
    v.exp_on = true; v.exp_t = 1.0;
    save(&mut r, &v, 280.0, v.win_h() as f64, "m4_expanded_closed", &dir);
    v.login = Some(true);
    save(&mut r, &v, 280.0, v.win_h() as f64, "m5_login_on", &dir);
    v.login = Some(false);
    save(&mut r, &v, 280.0, v.win_h() as f64, "m5_login_off", &dir);
    v.login = None;
    v.open_t[4] = 0.45; v.exp_t = 0.9;
    save(&mut r, &v, 280.0, v.win_h() as f64, "m4_expanded_anim", &dir);
    // M4: footer + Empty chip (Trash open), confirm (dry run), careful confirm, toast.
    let mut v = view("amber");
    v.exp_on = true; v.exp_t = 1.0; v.open_t[0] = 1.0; v.open_t[3] = 1.0; v.open_t[1] = 1.0;
    v.scroll = 0.0;
    save(&mut r, &v, 280.0, v.win_h() as f64, "m4_footer_trash", &dir);
    v.confirm = Some(ConfirmView { title: "Move to Trash?".into(), summary: "Would move 22.3 GB · 14 items".into(),
        paths: vec!["~/.cache/huggingface".into(), "~/Library/Caches/Google".into(), "~/.cache/whisper".into()], more: 11,
        warn: vec!["Recoverable. Frees space once emptied.".into()], ok_label: "Move to Trash".into(), danger: false });
    save(&mut r, &v, 280.0, v.win_h() as f64, "m4_confirm_expanded", &dir);
    let mut c = view("amber");
    c.confirm = Some(ConfirmView { title: "Are you sure?".into(), summary: "22.3 GB · 14 items".into(),
        paths: vec!["~/Library/Application Support/MobileSync/Backup/00008110-001A2C3E4F".into()], more: 0,
        warn: vec!["Includes CAREFUL items (backups).".into(), "That is more than 1 GB.".into()], ok_label: "Yes, move 22.3 GB".into(), danger: true });
    save(&mut r, &c, 280.0, 212.0, "m4_confirm_careful", &dir);
    let mut t = view("amber");
    t.toast = Some(("Moved 22.3 GB to Trash · empty it to free space".into(), true));
    save(&mut r, &t, 280.0, 212.0, "m4_toast", &dir);
}

#[allow(dead_code)]
fn extra() {}
