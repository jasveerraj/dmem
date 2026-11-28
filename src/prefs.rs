//! Remember where the widget was and which mode it was in
//! (~/Library/Application Support/dmem/window.txt, one line: "x y mode", logical px).

use std::fs;
use std::path::Path;

use crate::gfx::Mode;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Prefs {
    pub x: f64,
    pub y: f64,
    pub mode: Mode,
}

pub fn encode(p: &Prefs) -> String {
    let m = match p.mode {
        Mode::Icon => "icon",
        Mode::Pill => "pill",
        Mode::Card => "card",
    };
    format!("{:.0} {:.0} {m}\n", p.x, p.y)
}

pub fn decode(s: &str) -> Option<Prefs> {
    let mut it = s.split_whitespace();
    let x: f64 = it.next()?.parse().ok()?;
    let y: f64 = it.next()?.parse().ok()?;
    let mode = match it.next()? {
        "icon" => Mode::Icon,
        "pill" => Mode::Pill,
        "card" => Mode::Card,
        _ => return None,
    };
    (x.is_finite() && y.is_finite()).then_some(Prefs { x, y, mode })
}

pub fn load(dir: &Path) -> Option<Prefs> {
    decode(&fs::read_to_string(dir.join("window.txt")).ok()?)
}

pub fn save(dir: &Path, p: &Prefs) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::write(dir.join("window.txt"), encode(p));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_reject_garbage() {
        let p = Prefs { x: -1200.0, y: 44.0, mode: Mode::Pill };
        assert_eq!(decode(&encode(&p)), Some(p));
        for bad in ["", "1 2", "a b card", "1 2 huge", "NaN 2 card", "inf 2 icon"] {
            assert_eq!(decode(bad), None, "{bad:?}");
        }
    }
}
