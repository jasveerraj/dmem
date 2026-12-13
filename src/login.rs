//! "Open at login": one LaunchAgent plist, written only when the user ticks the row.
//! launchd reads it at the next login, so nothing is loaded or started here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const LABEL: &str = "com.dmem.widget";

pub fn plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

/// Only an installed app may register itself: not a `cargo run` build, not one run straight from
/// the disk image, and not a quarantined copy that macOS runs from a temporary folder.
pub fn installed(exe: &Path) -> bool {
    let Some(s) = exe.to_str() else { return false };
    s.contains(".app/Contents/MacOS/") && !s.starts_with("/Volumes/") && !s.contains("/AppTranslocation/")
}

fn program(exe: &Path) -> String {
    let s = exe.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("<string>{s}</string>")
}

/// True when the plist exists and starts this copy of the app.
pub fn enabled(plist: &Path, exe: &Path) -> bool {
    fs::read_to_string(plist).is_ok_and(|s| s.contains(&program(exe)))
}

pub fn set(plist: &Path, exe: &Path, on: bool) -> io::Result<()> {
    if !on {
        return match fs::remove_file(plist) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = plist.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(
        plist,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array>{}</array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
</dict></plist>
"#,
            program(exe)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_installed_apps_qualify() {
        assert!(installed(Path::new("/Applications/dmem.app/Contents/MacOS/dmem")));
        for bad in [
            "/Users/x/dmem/target/release/dmem",
            "/Volumes/dmem/dmem.app/Contents/MacOS/dmem",
            "/private/var/folders/a/T/AppTranslocation/123/d/dmem.app/Contents/MacOS/dmem",
        ] {
            assert!(!installed(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn toggles_a_valid_plist_in_a_temp_home() {
        let home = std::env::temp_dir().join(format!("dmem-login-{}", std::process::id()));
        let plist = plist_path(&home);
        let exe = Path::new("/Applications/A & <B>/dmem.app/Contents/MacOS/dmem");
        assert!(!enabled(&plist, exe));
        set(&plist, exe, false).unwrap(); // removing a missing file is fine
        set(&plist, exe, true).unwrap();
        assert!(enabled(&plist, exe));
        assert!(!enabled(&plist, Path::new("/Applications/dmem.app/Contents/MacOS/dmem")));
        let lint = std::process::Command::new("/usr/bin/plutil").arg("-lint").arg(&plist).output().unwrap();
        assert!(lint.status.success(), "{}", String::from_utf8_lossy(&lint.stdout));
        set(&plist, exe, false).unwrap();
        assert!(!plist.exists());
        fs::remove_dir_all(&home).unwrap();
    }
}
