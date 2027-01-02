//! Scanner: ONE low-priority background thread walking known locations.
//!
//! Keeps only totals per category plus a bounded top-N list per category (small heap) —
//! never every path. Sizes are allocated bytes (st_blocks * 512) like `du`; never crosses
//! filesystems, never follows symlinks, yields regularly and is cancellable.

use std::cmp::{Ordering as Ord_, Reverse};
use std::collections::{BinaryHeap, HashSet};
use std::ffi::c_int;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const TOP_N: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Cat {
    Caches,
    Logs,
    Dev,
    Trash,
    Downloads,
    Backups,
}

pub const CATS: [Cat; 6] = [Cat::Caches, Cat::Logs, Cat::Dev, Cat::Trash, Cat::Downloads, Cat::Backups];

impl Cat {
    pub fn id(self) -> u8 {
        CATS.iter().position(|c| *c == self).unwrap_or(0) as u8
    }
    pub fn name(self) -> &'static str {
        match self {
            Cat::Caches => "Caches",
            Cat::Logs => "Logs",
            Cat::Dev => "Developer",
            Cat::Trash => "Trash",
            Cat::Downloads => "Downloads",
            Cat::Backups => "Mail & backups",
        }
    }
}

/// SAFE = rebuildable, REVIEW = look first, CAREFUL = user data, INFO = report only (never deletable).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Risk {
    Safe = 0,
    Review = 1,
    Careful = 2,
    Info = 3,
}

impl Risk {
    fn from_u8(v: u8) -> Risk {
        match v {
            0 => Risk::Safe,
            1 => Risk::Review,
            2 => Risk::Careful,
            _ => Risk::Info,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub path: String,
    pub size: u64,
    /// Unix seconds of last modification.
    pub mtime: u64,
    pub risk: Risk,
}

impl Ord for Item {
    fn cmp(&self, o: &Self) -> Ord_ {
        self.size.cmp(&o.size).then_with(|| self.path.cmp(&o.path))
    }
}
impl PartialOrd for Item {
    fn partial_cmp(&self, o: &Self) -> Option<Ord_> {
        Some(self.cmp(o))
    }
}

/// Bounded "largest N" collector: a min-heap evicts the smallest when full.
pub struct TopN {
    n: usize,
    heap: BinaryHeap<Reverse<Item>>,
}

impl TopN {
    pub fn new(n: usize) -> Self {
        Self { n, heap: BinaryHeap::with_capacity(n + 1) }
    }
    pub fn push(&mut self, it: Item) {
        if self.heap.len() < self.n {
            self.heap.push(Reverse(it));
        } else if self.heap.peek().is_some_and(|min| it > min.0) {
            self.heap.pop();
            self.heap.push(Reverse(it));
        }
    }
    /// Largest first.
    pub fn into_sorted(self) -> Vec<Item> {
        let mut v: Vec<Item> = self.heap.into_iter().map(|r| r.0).collect();
        v.sort_by(|a, b| b.cmp(a));
        v
    }
}

#[derive(Clone, Debug)]
pub struct CatResult {
    pub cat: Cat,
    /// Bytes per risk class (indexed by `Risk as usize`).
    pub totals: [u64; 4],
    pub items: Vec<Item>,
}

impl CatResult {
    pub fn total(&self) -> u64 {
        self.totals.iter().sum()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub cats: Vec<CatResult>,
    /// A protected folder (Mail, Messages, Trash…) refused access: Full Disk Access is missing.
    pub fda_denied: bool,
    pub at: u64,
    pub ms: u64,
}

impl Scan {
    /// Drop items that were just moved or deleted, so the UI is correct before the rescan finishes.
    pub fn remove(&mut self, paths: &std::collections::HashSet<&str>) {
        for c in &mut self.cats {
            let totals = &mut c.totals;
            c.items.retain(|i| {
                let gone = paths.contains(i.path.as_str());
                if gone {
                    let t = &mut totals[i.risk as usize];
                    *t = t.saturating_sub(i.size);
                }
                !gone
            });
        }
    }
}

#[derive(Clone, Copy)]
enum Mode {
    /// The root itself is one item.
    Whole,
    /// Every immediate child is an item (per-app breakdown).
    Children,
}

struct Spec {
    cat: Cat,
    path: &'static str, // relative to $HOME
    mode: Mode,
    risk: Risk,
    min_age_days: u64,
    /// Child names handled elsewhere (avoids double counting).
    skip: &'static [&'static str],
    /// EPERM here means Full Disk Access is missing.
    protected: bool,
}

const fn spec(cat: Cat, path: &'static str, mode: Mode, risk: Risk) -> Spec {
    Spec { cat, path, mode, risk, min_age_days: 0, skip: &[], protected: false }
}

fn specs() -> Vec<Spec> {
    use Cat::*;
    use Mode::*;
    use Risk::*;
    vec![
        Spec { skip: &["Homebrew", "pip"], ..spec(Caches, "Library/Caches", Children, Safe) },
        Spec { skip: &["pip", "uv", "huggingface"], ..spec(Caches, ".cache", Children, Safe) },
        // Holds downloaded models and the login token, so it is never pre-selected.
        spec(Caches, ".cache/huggingface", Whole, Review),
        spec(Logs, "Library/Logs", Children, Safe),
        spec(Logs, "Library/Application Support/CrashReporter", Whole, Safe),
        spec(Dev, "Library/Developer/Xcode/DerivedData", Whole, Safe),
        spec(Dev, "Library/Developer/Xcode/Archives", Whole, Review),
        spec(Dev, "Library/Developer/Xcode/iOS DeviceSupport", Whole, Review),
        spec(Dev, "Library/Developer/Xcode/watchOS DeviceSupport", Whole, Review),
        spec(Dev, "Library/Developer/Xcode/tvOS DeviceSupport", Whole, Review),
        spec(Dev, "Library/Developer/CoreSimulator", Whole, Review),
        spec(Dev, "Library/Caches/Homebrew", Whole, Safe),
        spec(Dev, "Library/Caches/pip", Whole, Safe),
        spec(Dev, ".cache/pip", Whole, Safe),
        spec(Dev, ".cache/uv", Whole, Safe),
        spec(Dev, ".npm", Whole, Safe),
        spec(Dev, "Library/pnpm/store", Whole, Safe),
        spec(Dev, ".pnpm-store", Whole, Safe),
        spec(Dev, ".yarn/berry/cache", Whole, Safe),
        spec(Dev, ".bun/install/cache", Whole, Safe),
        // Downloaded extension packages; VS Code fetches them again when needed.
        spec(Dev, "Library/Application Support/Code/CachedExtensionVSIXs", Whole, Safe),
        spec(Dev, ".cargo/registry", Whole, Safe),
        spec(Dev, ".cargo/git", Whole, Safe),
        spec(Dev, ".gradle/caches", Whole, Safe),
        spec(Dev, ".gradle/wrapper/dists", Whole, Safe),
        spec(Dev, ".m2/repository", Whole, Review),
        // Re-downloadable, but needed to build offline: look first.
        spec(Dev, "go/pkg/mod", Whole, Review),
        spec(Dev, ".nuget/packages", Whole, Review),
        // Docker's disk image: reported, never offered for deletion.
        spec(Dev, "Library/Containers/com.docker.docker/Data/vms", Whole, Info),
        // Downloaded AI models: often large, but chosen by you. Remove them with `ollama rm`.
        spec(Dev, ".ollama/models", Whole, Info),
        // Installed Rust compilers: reported only. Remove old ones with `rustup toolchain uninstall`.
        spec(Dev, ".rustup/toolchains", Whole, Info),
        // Android SDK and installed Python versions: reported only. Use Android Studio's SDK Manager or `pyenv uninstall`.
        spec(Dev, "Library/Android/sdk", Whole, Info),
        spec(Dev, ".pyenv/versions", Whole, Info),
        Spec { protected: true, ..spec(Trash, ".Trash", Children, Review) },
        Spec { min_age_days: 90, ..spec(Downloads, "Downloads", Children, Review) },
        Spec { protected: true, ..spec(Backups, "Library/Application Support/MobileSync/Backup", Children, Careful) },
        Spec { protected: true, ..spec(Backups, "Library/Messages", Whole, Info) },
        Spec { protected: true, ..spec(Backups, "Library/Mail", Whole, Info) },
    ]
}

/// The ONLY places dmem may move things to Trash from: (root, allow_self).
/// Derived from the scan specs, so scanning and deleting can never disagree.
/// Report-only (Info) roots and the Trash itself are excluded.
pub fn trash_roots(home: &Path) -> Vec<(PathBuf, bool)> {
    specs()
        .into_iter()
        .filter(|s| s.risk != Risk::Info && s.cat != Cat::Trash)
        .map(|s| (home.join(s.path), matches!(s.mode, Mode::Whole)))
        .collect()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

struct Walker<'a> {
    cancel: &'a AtomicBool,
    ticks: u32,
    denied: bool,
}

impl Walker<'_> {
    /// Yield the CPU/disk regularly: 1 ms nap every 256 entries.
    fn tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % 256 == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Allocated bytes under `root` (iterative DFS). Stays on device `dev`, ignores symlink targets.
    fn size_of(&mut self, root: &Path, root_md: &fs::Metadata) -> u64 {
        let dev = root_md.dev();
        let mut total = root_md.blocks() * 512;
        if !root_md.is_dir() {
            return total;
        }
        let mut stack = vec![root.to_path_buf()];
        let mut linked = HashSet::new(); // inodes with several names, counted once
        while let Some(dir) = stack.pop() {
            if self.cancelled() {
                return total;
            }
            let rd = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        self.denied = true;
                    }
                    continue;
                }
            };
            for ent in rd.flatten() {
                self.tick();
                let Ok(md) = ent.metadata() else { continue }; // lstat: does not follow symlinks
                if md.dev() != dev {
                    continue;
                }
                if md.is_dir() {
                    stack.push(ent.path());
                } else if md.nlink() > 1 && !linked.insert(md.ino()) {
                    continue;
                }
                total += md.blocks() * 512;
            }
        }
        total
    }
}

struct Acc {
    top: TopN,
    totals: [u64; 4],
}

/// Quick scan of the known locations only — bounded and fast. `None` if cancelled.
pub fn quick_scan(cancel: &AtomicBool) -> Option<Scan> {
    let started = Instant::now();
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let now = now_secs();
    let mut w = Walker { cancel, ticks: 0, denied: false };
    let mut accs: Vec<Acc> = CATS.iter().map(|_| Acc { top: TopN::new(TOP_N), totals: [0; 4] }).collect();
    let mut fda = false;

    for s in specs() {
        if w.cancelled() {
            return None;
        }
        let root = home.join(s.path);
        let Ok(rmd) = fs::symlink_metadata(&root) else { continue };
        if rmd.file_type().is_symlink() {
            continue;
        }
        w.denied = false;
        let acc = &mut accs[s.cat.id() as usize];
        let mut add = |path: &Path, size: u64, mtime: u64| {
            if size == 0 {
                return;
            }
            acc.totals[s.risk as usize] += size;
            acc.top.push(Item { path: path.to_string_lossy().into_owned(), size, mtime, risk: s.risk });
        };
        match s.mode {
            Mode::Whole => {
                let size = w.size_of(&root, &rmd);
                if !w.denied {
                    add(&root, size, rmd.mtime().max(0) as u64);
                }
            }
            Mode::Children => {
                let rd = match fs::read_dir(&root) {
                    Ok(rd) => rd,
                    Err(e) => {
                        if e.kind() == std::io::ErrorKind::PermissionDenied && s.protected {
                            fda = true;
                        }
                        continue;
                    }
                };
                for ent in rd.flatten() {
                    w.tick();
                    if w.cancelled() {
                        return None;
                    }
                    let name = ent.file_name();
                    let name = name.to_string_lossy();
                    if s.skip.contains(&&*name) || name == ".DS_Store" {
                        continue;
                    }
                    let Ok(md) = ent.metadata() else { continue };
                    if md.dev() != rmd.dev() {
                        continue;
                    }
                    let mtime = md.mtime().max(0) as u64;
                    if s.min_age_days > 0 && now.saturating_sub(mtime) < s.min_age_days * 86_400 {
                        continue;
                    }
                    let size = w.size_of(&ent.path(), &md);
                    add(&ent.path(), size, mtime);
                }
            }
        }
        if s.protected && w.denied {
            fda = true;
        }
    }
    if w.cancelled() {
        return None;
    }
    let cats = CATS
        .iter()
        .zip(accs)
        .map(|(c, a)| CatResult { cat: *c, totals: a.totals, items: a.top.into_sorted() })
        .collect();
    Some(Scan { cats, fda_denied: fda, at: now, ms: started.elapsed().as_millis() as u64 })
}

extern "C" {
    fn setpriority(which: c_int, who: u32, prio: c_int) -> c_int;
    fn pthread_set_qos_class_self_np(qos: u32, rel: c_int) -> c_int;
}

/// Put the calling thread in the background class (lowest CPU + throttled disk I/O).
fn lower_priority() {
    const PRIO_DARWIN_THREAD: c_int = 3;
    const PRIO_DARWIN_BG: c_int = 0x1000;
    const QOS_CLASS_BACKGROUND: u32 = 0x09;
    unsafe {
        setpriority(PRIO_DARWIN_THREAD, 0, PRIO_DARWIN_BG);
        pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0);
    }
}

/// Run a quick scan on its own low-priority thread; `done` gets `None` when cancelled.
pub fn spawn<F: FnOnce(Option<Scan>) + Send + 'static>(cancel: Arc<AtomicBool>, done: F) {
    let _ = std::thread::Builder::new().name("dmem-scan".into()).stack_size(512 * 1024).spawn(move || {
        lower_priority();
        let r = quick_scan(&cancel);
        done(r);
    });
}

// ---------------------------------------------------------------------------------------------
// Cache file (tiny hand-written TSV, ~/Library/Application Support/dmem/cache.tsv).

pub fn data_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/dmem"))
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n")
}

fn unesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('t') => o.push('\t'),
                Some('n') => o.push('\n'),
                Some(x) => o.push(x),
                None => {}
            }
        } else {
            o.push(c);
        }
    }
    o
}

pub fn encode(s: &Scan) -> String {
    let mut o = String::from("dmem-cache 1\n");
    o += &format!("meta\t{}\t{}\t{}\n", s.at, s.fda_denied as u8, s.ms);
    for c in &s.cats {
        o += &format!("cat\t{}\t{}\t{}\t{}\t{}\n", c.cat.id(), c.totals[0], c.totals[1], c.totals[2], c.totals[3]);
        for i in &c.items {
            o += &format!("item\t{}\t{}\t{}\t{}\t{}\n", c.cat.id(), i.size, i.mtime, i.risk as u8, esc(&i.path));
        }
    }
    o
}

pub fn decode(txt: &str) -> Option<Scan> {
    let mut lines = txt.lines();
    if lines.next()? != "dmem-cache 1" {
        return None;
    }
    let mut s = Scan::default();
    for c in CATS {
        s.cats.push(CatResult { cat: c, totals: [0; 4], items: vec![] });
    }
    for l in lines {
        let f: Vec<&str> = l.splitn(6, '\t').collect();
        match f.as_slice() {
            ["meta", at, fda, ms] => {
                s.at = at.parse().ok()?;
                s.fda_denied = *fda == "1";
                s.ms = ms.parse().ok()?;
            }
            ["cat", id, a, b, c, d] => {
                let r = s.cats.get_mut(id.parse::<usize>().ok()?)?;
                r.totals = [a.parse().ok()?, b.parse().ok()?, c.parse().ok()?, d.parse().ok()?];
            }
            ["item", id, size, mtime, risk, path] => {
                let r = s.cats.get_mut(id.parse::<usize>().ok()?)?;
                r.items.push(Item { path: unesc(path), size: size.parse().ok()?, mtime: mtime.parse().ok()?, risk: Risk::from_u8(risk.parse().ok()?) });
            }
            _ => {}
        }
    }
    Some(s)
}

pub fn save_cache(s: &Scan) {
    let Some(dir) = data_dir() else { return };
    let _ = fs::create_dir_all(&dir);
    let tmp = dir.join("cache.tsv.tmp");
    if fs::write(&tmp, encode(s)).is_ok() {
        let _ = fs::rename(&tmp, dir.join("cache.tsv"));
    }
}

pub fn load_cache() -> Option<Scan> {
    decode(&fs::read_to_string(data_dir()?.join("cache.tsv")).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_caches_are_deletable_but_their_neighbours_are_not() {
        let h = std::env::temp_dir().join(format!("dmem-devcache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&h);
        let roots = trash_roots(&h);
        let caches = ["Library/pnpm/store", ".pnpm-store", ".yarn/berry/cache", ".bun/install/cache", ".gradle/wrapper/dists",
            "go/pkg/mod", ".nuget/packages", "Library/Application Support/Code/CachedExtensionVSIXs", "Library/Developer/Xcode/watchOS DeviceSupport", "Library/Developer/Xcode/tvOS DeviceSupport"];
        // tools, settings and source code that sit right next to those caches
        let neighbours = ["Library/Application Support/Code/User/settings.json", "Library/Application Support/Code/User/workspaceStorage", "Library/pnpm/pnpm", ".bun/bin/bun", ".gradle/gradle.properties", "go/src/app/main.go", "go/bin/tool", ".yarn/releases/yarn.cjs"];
        for p in caches.iter().chain(&neighbours) {
            let f = h.join(p).join("x");
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(&f, b"x").unwrap();
        }
        for c in caches {
            assert!(crate::actions::validate(&h, &roots, &h.join(c)).is_ok(), "{c} should be allowed");
        }
        for n in neighbours {
            assert!(crate::actions::validate(&h, &roots, &h.join(n)).is_err(), "{n} must be refused");
        }
        // report-only: listed, never movable
        fs::create_dir_all(h.join(".ollama/models/blobs")).unwrap();
        for p in [".ollama", ".ollama/models", ".ollama/models/blobs"] {
            assert!(crate::actions::validate(&h, &roots, &h.join(p)).is_err(), "{p} must be refused");
        }
        fs::create_dir_all(h.join(".rustup/toolchains/stable")).unwrap();
        fs::create_dir_all(h.join("Library/Android/sdk/platforms")).unwrap();
        fs::create_dir_all(h.join(".pyenv/versions/3.12.1")).unwrap();
        for p in ["Library/Android", "Library/Android/sdk", "Library/Android/sdk/platforms", ".pyenv", ".pyenv/versions", ".pyenv/versions/3.12.1"] {
            assert!(crate::actions::validate(&h, &roots, &h.join(p)).is_err(), "{p} must be refused");
        }
        for p in [".rustup", ".rustup/toolchains", ".rustup/toolchains/stable"] {
            assert!(crate::actions::validate(&h, &roots, &h.join(p)).is_err(), "{p} must be refused");
        }
        assert!(crate::actions::validate(&h, &roots, &h.join("go")).is_err());
        assert!(crate::actions::validate(&h, &roots, &h.join(".bun")).is_err());
        let _ = fs::remove_dir_all(&h);
    }

    #[test]
    fn hugging_face_needs_a_look_before_it_is_moved() {
        let all = specs();
        let cache = all.iter().find(|s| s.path == ".cache").unwrap();
        assert!(cache.skip.contains(&"huggingface"), "it must not also be listed as a safe child of .cache");
        let hf = all.iter().find(|s| s.path == ".cache/huggingface").unwrap();
        assert!(hf.risk == Risk::Review && matches!(hf.mode, Mode::Whole));
    }

    #[test]
    fn topn_keeps_largest() {
        let mut t = TopN::new(3);
        for i in 0..10u64 {
            t.push(Item { path: format!("p{i}"), size: i * 10, mtime: 0, risk: Risk::Safe });
        }
        let v = t.into_sorted();
        assert_eq!(v.iter().map(|i| i.size).collect::<Vec<_>>(), vec![90, 80, 70]);
    }

    #[test]
    fn cache_roundtrip() {
        let mut s = Scan { at: 5, ms: 7, fda_denied: true, ..Default::default() };
        for c in CATS {
            s.cats.push(CatResult { cat: c, totals: [1, 2, 3, 4], items: vec![] });
        }
        s.cats[0].items.push(Item { path: "/a\tb\nc\\d".into(), size: 9, mtime: 3, risk: Risk::Review });
        let d = decode(&encode(&s)).unwrap();
        assert_eq!(d.cats[0].items, s.cats[0].items);
        assert_eq!(d.cats[2].totals, [1, 2, 3, 4]);
        assert!(d.fda_denied && d.at == 5);
    }

    #[test]
    fn remove_drops_items_and_their_totals() {
        let it = |p: &str, size, risk| Item { path: p.into(), size, mtime: 0, risk };
        let mut s = Scan::default();
        s.cats.push(CatResult { cat: Cat::Caches, totals: [30, 5, 0, 0], items: vec![it("/a", 10, Risk::Safe), it("/b", 20, Risk::Safe), it("/c", 5, Risk::Review)] });
        s.remove(&["/a", "/c", "/nope"].into_iter().collect());
        assert_eq!(s.cats[0].totals, [20, 0, 0, 0]);
        assert_eq!(s.cats[0].items, vec![it("/b", 20, Risk::Safe)]);
    }

    #[test]
    fn hard_links_are_counted_once() {
        let d = std::env::temp_dir().join(format!("dmem-links-{}", std::process::id()));
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("a"), vec![7u8; 1 << 20]).unwrap();
        let cancel = AtomicBool::new(false);
        let size = |d: &Path| {
            let mut w = Walker { cancel: &cancel, ticks: 0, denied: false };
            w.size_of(d, &fs::symlink_metadata(d).unwrap())
        };
        let one = size(&d);
        fs::hard_link(d.join("a"), d.join("b")).unwrap();
        fs::hard_link(d.join("a"), d.join("sub/c")).unwrap();
        assert_eq!(size(&d), one);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn size_matches_du_on_temp_dir() {
        let d = std::env::temp_dir().join(format!("dmem-test-{}", std::process::id()));
        fs::create_dir_all(d.join("a/b")).unwrap();
        fs::write(d.join("a/b/f"), vec![1u8; 100_000]).unwrap();
        std::os::unix::fs::symlink("/System", d.join("link")).unwrap(); // must not be followed
        let cancel = AtomicBool::new(false);
        let mut w = Walker { cancel: &cancel, ticks: 0, denied: false };
        let md = fs::symlink_metadata(&d).unwrap();
        let sz = w.size_of(&d, &md);
        assert!((100_000..1_000_000).contains(&sz), "size {sz}");
        fs::remove_dir_all(&d).unwrap();
    }
}
