//! User-triggered actions: Reveal, Move to Trash, Empty Trash, action log.
//!
//! SAFETY MODEL (the only deletion paths in the program):
//!  * `trash_items` — moves to Trash via NSFileManager (recoverable), never `rm`.
//!    Every path is re-validated by `validate` immediately before the move.
//!  * `empty_trash_dir` — permanently deletes ONLY direct children of ~/.Trash.
//!  * Everything is appended to actions.log.

use std::ffi::{c_char, CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Open System Settings at Privacy & Security > Full Disk Access (the user grants it there).
pub fn open_access_settings() {
    std::thread::spawn(|| {
        let url = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
        if let Ok(mut c) = Command::new("/usr/bin/open").arg(url).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            let _ = c.wait();
        }
    });
}

/// Reveal `path` in Finder (`open -R`). Harmless and read-only.
pub fn reveal(path: &str) {
    let path = path.to_string();
    std::thread::spawn(move || {
        if let Ok(mut c) = Command::new("/usr/bin/open").arg("-R").arg(&path).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            let _ = c.wait(); // reap, no zombies
        }
    });
}

/// Paths that can never be moved, even if they sit under an allowlisted root (relative to $HOME).
const DENY_REL: &[&str] =
    &["Documents", "Desktop", "Library/Mail", "Library/Messages", "Library/Keychains", "Library/Application Support/AddressBook", ".ssh", ".gnupg"];

/// Allowlist + blocklist check. `roots` = (allowed root, whether the root itself may be moved).
/// Paths are canonicalised (parent dir) so `..` and symlink tricks cannot escape.
pub fn validate(home: &Path, roots: &[(PathBuf, bool)], path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err("not an absolute, normalised path");
    }
    let name = path.file_name().ok_or("no file name")?;
    let parent = path.parent().ok_or("no parent")?;
    let cparent = fs::canonicalize(parent).map_err(|_| "parent does not exist")?;
    let cpath = cparent.join(name);
    let chome = fs::canonicalize(home).map_err(|_| "home not found")?;
    if fs::symlink_metadata(&cpath).is_err() {
        return Err("does not exist");
    }
    if cpath == chome || !cpath.starts_with(&chome) {
        return Err("outside the home folder");
    }
    for d in DENY_REL {
        if cpath.starts_with(chome.join(d)) {
            return Err("careful: review manually in Finder");
        }
    }
    let allowed = roots.iter().any(|(r, self_ok)| {
        let cr = fs::canonicalize(r).unwrap_or_else(|_| r.clone());
        cpath.starts_with(&cr) && (cpath != cr || *self_ok)
    });
    if allowed { Ok(()) } else { Err("not in an allowlisted location") }
}

/// Move one item to the Trash with NSFileManager. Returns where it ended up.
pub fn trash_one(path: &Path) -> Result<PathBuf, String> {
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "bad path".to_string())?;
    autoreleasepool(|_| unsafe {
        let ns: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()];
        let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: ns];
        let fm: *mut AnyObject = msg_send![class!(NSFileManager), defaultManager];
        if ns.is_null() || url.is_null() || fm.is_null() {
            return Err("Foundation unavailable".into());
        }
        let mut out: *mut AnyObject = std::ptr::null_mut();
        let mut err: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = msg_send![fm, trashItemAtURL: url, resultingItemURL: &mut out as *mut *mut AnyObject, error: &mut err as *mut *mut AnyObject];
        if ok.as_bool() {
            if out.is_null() {
                return Ok(PathBuf::new());
            }
            let p: *mut AnyObject = msg_send![out, path];
            let u: *const c_char = msg_send![p, UTF8String];
            return Ok(if u.is_null() { PathBuf::new() } else { PathBuf::from(std::ffi::OsStr::from_bytes(CStr::from_ptr(u).to_bytes())) });
        }
        let mut msg = String::from("trash failed");
        if !err.is_null() {
            let d: *mut AnyObject = msg_send![err, localizedDescription];
            let u: *const c_char = msg_send![d, UTF8String];
            if !u.is_null() {
                msg = CStr::from_ptr(u).to_string_lossy().into_owned();
            }
        }
        Err(msg)
    })
}

#[derive(Default, Debug)]
pub struct Outcome {
    /// (path, bytes) successfully handled.
    pub done: Vec<(String, u64)>,
    /// (path, reason)
    pub failed: Vec<(String, String)>,
}

impl Outcome {
    pub fn bytes(&self) -> u64 {
        self.done.iter().map(|d| d.1).sum()
    }
}

fn log_line(log_dir: Option<&Path>, kind: &str, path: &str, size: u64, note: &str) {
    let Some(dir) = log_dir else { return };
    let _ = fs::create_dir_all(dir);
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Keep the record, but not forever in one file: past 1 MB the old log becomes actions.log.1.
    let file = dir.join("actions.log");
    if fs::metadata(&file).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = fs::rename(&file, dir.join("actions.log.1"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{ts}\t{kind}\t{size}\t{}\t{note}", path.replace(['\t', '\n'], " "));
    }
}

/// Move `items` (path, bytes) to the Trash. Each path is validated; rejects are reported, never moved.
pub fn trash_items(home: &Path, roots: &[(PathBuf, bool)], items: Vec<(String, u64)>, log_dir: Option<&Path>) -> Outcome {
    let mut o = Outcome::default();
    for (p, size) in items {
        let path = PathBuf::from(&p);
        if let Err(why) = validate(home, roots, &path) {
            log_line(log_dir, "BLOCKED", &p, size, why);
            o.failed.push((p, why.to_string()));
            continue;
        }
        match trash_one(&path) {
            Ok(dest) => {
                log_line(log_dir, "TRASH", &p, size, &format!("-> {}", dest.display()));
                o.done.push((p, size));
            }
            Err(e) => {
                log_line(log_dir, "FAILED", &p, size, &e);
                o.failed.push((p, e));
            }
        }
    }
    o
}

/// Permanently delete the direct children of `trash` (must be a directory literally named ".Trash").
/// Never follows symlinks. Used only for Empty Trash, after confirmation.
pub fn empty_trash_dir(trash: &Path, log_dir: Option<&Path>) -> Outcome {
    let mut o = Outcome::default();
    if trash.file_name().and_then(|n| n.to_str()) != Some(".Trash") {
        o.failed.push((trash.display().to_string(), "not a .Trash folder".into()));
        return o;
    }
    let Ok(rd) = fs::read_dir(trash) else {
        o.failed.push((trash.display().to_string(), "cannot read Trash (Full Disk Access?)".into()));
        return o;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let ps = p.display().to_string();
        if ent.file_name() == ".DS_Store" {
            continue;
        }
        let Ok(md) = fs::symlink_metadata(&p) else { continue };
        let r = if md.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
        match r {
            Ok(()) => {
                log_line(log_dir, "EMPTY_TRASH", &ps, 0, "permanent");
                o.done.push((ps, 0));
            }
            Err(e) => {
                log_line(log_dir, "FAILED", &ps, 0, &e.to_string());
                o.failed.push((ps, e.to_string()));
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Fake "home" under the system temp dir; real user files are never touched.
    fn fake_home(tag: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("dmem-home-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&h);
        for d in ["Library/Caches/app", "Documents", "Desktop", "Downloads", ".Trash", "Library/Mail"] {
            fs::create_dir_all(h.join(d)).unwrap();
        }
        fs::write(h.join("Library/Caches/app/blob"), vec![7u8; 4096]).unwrap();
        fs::write(h.join("Documents/thesis.txt"), b"precious").unwrap();
        fs::write(h.join("Downloads/old.zip"), b"zip").unwrap();
        h
    }

    fn roots(h: &Path) -> Vec<(PathBuf, bool)> {
        vec![(h.join("Library/Caches"), false), (h.join("Downloads"), false), (h.join(".npm"), true)]
    }

    #[test]
    fn validator_blocks_everything_outside_the_allowlist() {
        let h = fake_home("val");
        let r = roots(&h);
        // allowed
        assert!(validate(&h, &r, &h.join("Library/Caches/app")).is_ok());
        assert!(validate(&h, &r, &h.join("Downloads/old.zip")).is_ok());
        // the root itself (Children-mode root) is not allowed
        assert!(validate(&h, &r, &h.join("Library/Caches")).is_err());
        // documents / desktop / home / mail / system / traversal
        assert!(validate(&h, &r, &h.join("Documents/thesis.txt")).is_err());
        assert!(validate(&h, &r, &h.join("Documents")).is_err());
        assert!(validate(&h, &r, &h).is_err());
        assert!(validate(&h, &r, &h.join("Library/Mail")).is_err());
        assert!(validate(&h, &r, Path::new("/System/Library")).is_err());
        assert!(validate(&h, &r, Path::new("/Applications/Safari.app")).is_err());
        assert!(validate(&h, &r, Path::new("/usr/bin/true")).is_err());
        assert!(validate(&h, &r, &h.join("Library/Caches/../../Documents/thesis.txt")).is_err());
        assert!(validate(&h, &r, Path::new("relative/path")).is_err());
        // missing
        assert!(validate(&h, &r, &h.join("Library/Caches/ghost")).is_err());
        // symlink inside an allowed root pointing at Documents: moving the *link* is fine, but a path
        // reached THROUGH the link must resolve outside the allowlist and be refused.
        symlink(h.join("Documents"), h.join("Library/Caches/sneaky")).unwrap();
        assert!(validate(&h, &r, &h.join("Library/Caches/sneaky/thesis.txt")).is_err());
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn a_big_action_log_rolls_over_without_losing_the_old_one() {
        let h = fake_home("logroll");
        let log = h.join("log");
        fs::create_dir_all(&log).unwrap();
        fs::write(log.join("actions.log"), vec![b'x'; 1_000_001]).unwrap();
        log_line(Some(&log), "TRASH", "/some/path", 5, "new");
        assert_eq!(fs::metadata(log.join("actions.log.1")).unwrap().len(), 1_000_001);
        let now = fs::read_to_string(log.join("actions.log")).unwrap();
        assert!(now.lines().count() == 1 && now.contains("new"), "{now}");
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn trash_moves_file_recoverably_and_logs() {
        let h = fake_home("trash");
        let r = roots(&h);
        let log = h.join("log");
        let victim = h.join("Library/Caches/app/blob");
        let out = trash_items(&h, &r, vec![(victim.display().to_string(), 4096), (h.join("Documents/thesis.txt").display().to_string(), 8)], Some(&log));
        assert_eq!(out.done.len(), 1, "{out:?}");
        assert_eq!(out.failed.len(), 1); // Documents refused
        assert!(!victim.exists(), "file should have left its folder");
        assert!(h.join("Documents/thesis.txt").exists(), "Documents file must be untouched");
        let l = fs::read_to_string(log.join("actions.log")).unwrap();
        assert!(l.contains("TRASH") && l.contains("BLOCKED"), "{l}");
        // Clean up exactly the one item we trashed (it sits in the real ~/.Trash under a name we created).
        let dest = l.lines().find(|x| x.contains("\tTRASH\t")).and_then(|x| x.split("-> ").nth(1)).map(PathBuf::from).unwrap();
        assert!(dest.exists(), "trashed copy should exist in Trash: {dest:?}");
        assert!(dest.to_string_lossy().contains(".Trash"), "{dest:?}");
        fs::remove_file(&dest).unwrap();
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn empty_trash_only_touches_a_dot_trash_folder() {
        let h = fake_home("empty");
        fs::write(h.join(".Trash/a.txt"), b"x").unwrap();
        fs::create_dir_all(h.join(".Trash/dir/sub")).unwrap();
        fs::write(h.join(".Trash/dir/sub/b"), b"y").unwrap();
        symlink(h.join("Documents"), h.join(".Trash/link")).unwrap(); // must not be followed
        // refuses any folder not named .Trash
        assert_eq!(empty_trash_dir(&h.join("Documents"), None).done.len(), 0);
        assert!(h.join("Documents/thesis.txt").exists());
        let o = empty_trash_dir(&h.join(".Trash"), Some(&h.join("log")));
        assert_eq!(o.done.len(), 3, "{o:?}");
        assert_eq!(fs::read_dir(h.join(".Trash")).unwrap().count(), 0);
        assert!(h.join("Documents/thesis.txt").exists(), "symlink target must survive");
        fs::remove_dir_all(&h).unwrap();
    }
}
