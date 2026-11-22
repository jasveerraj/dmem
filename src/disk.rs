//! Volume totals via statfs (FFI, no libc crate) + purgeable-aware free space via NSURL.

use std::ffi::{c_char, c_int, CString};

#[repr(C)]
struct StatFs {
    f_bsize: u32,
    f_iosize: i32,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_fsid: [i32; 2],
    f_owner: u32,
    f_type: u32,
    f_flags: u32,
    f_fssubtype: u32,
    f_fstypename: [u8; 16],
    f_mntonname: [u8; 1024],
    f_mntfromname: [u8; 1024],
    f_flags_ext: u32,
    f_reserved: [u32; 7],
}

extern "C" {
    #[cfg_attr(target_arch = "x86_64", link_name = "statfs$INODE64")]
    fn statfs(path: *const c_char, buf: *mut StatFs) -> c_int;
}

/// Decimal gigabytes, like Finder / System Settings.
pub const GB: f64 = 1_000_000_000.0;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct DiskInfo {
    pub total: u64,
    /// Free bytes as `df` sees them (excludes purgeable space).
    pub free_raw: u64,
    /// Free bytes incl. purgeable space macOS can reclaim on demand (0 = unknown).
    pub free_important: u64,
}

impl DiskInfo {
    /// Free space as Finder reports it (purgeable counts as free).
    pub fn free(&self) -> u64 {
        if self.free_important > 0 { self.free_important.max(self.free_raw) } else { self.free_raw }
    }
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free())
    }
    pub fn purgeable(&self) -> u64 {
        self.free().saturating_sub(self.free_raw)
    }
    pub fn used_pct(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.used() as f64 / self.total as f64 * 100.0) as f32 }
    }
}

pub fn read() -> DiskInfo {
    let mut d = DiskInfo::default();
    let root = CString::new("/").unwrap();
    let mut s: StatFs = unsafe { std::mem::zeroed() };
    if unsafe { statfs(root.as_ptr(), &mut s) } == 0 {
        let bs = s.f_bsize as u64;
        d.total = s.f_blocks * bs;
        d.free_raw = s.f_bavail * bs;
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    d.free_important = important_available(&home).unwrap_or(0);
    d
}

/// NSURLVolumeAvailableCapacityForImportantUsageKey — free space including purgeable.
fn important_available(path: &str) -> Option<u64> {
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    let cpath = CString::new(path).ok()?;
    let ckey = CString::new("NSURLVolumeAvailableCapacityForImportantUsageKey").ok()?;
    autoreleasepool(|_| unsafe {
        let ns: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: cpath.as_ptr()];
        let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: ns];
        let key: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: ckey.as_ptr()];
        if url.is_null() || key.is_null() {
            return None;
        }
        let mut val: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = msg_send![url, getResourceValue: &mut val as *mut *mut AnyObject, forKey: key, error: std::ptr::null_mut::<*mut AnyObject>()];
        if !ok.as_bool() || val.is_null() {
            return None;
        }
        let n: i64 = msg_send![val, longLongValue];
        (n > 0).then_some(n as u64)
    })
}

pub fn fmt_gb(bytes: u64) -> String {
    let g = bytes as f64 / GB;
    if g >= 100.0 { format!("{:.0} GB", g) } else if g >= 1.0 { format!("{:.1} GB", g) } else { format!("{:.0} MB", g * 1000.0) }
}
