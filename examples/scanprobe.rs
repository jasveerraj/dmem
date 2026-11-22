//! Read-only: runs the quick scan against $HOME and prints a summary.
#![allow(dead_code)]
#[path = "../src/scan.rs"]
mod scan;
use std::sync::atomic::AtomicBool;
fn main() {
    let t = std::time::Instant::now();
    let s = scan::quick_scan(&AtomicBool::new(false)).expect("scan");
    println!("scan took {:?}, fda_denied={}", t.elapsed(), s.fda_denied);
    for c in &s.cats {
        println!("{:<15} total {:>8.2} GB  safe {:.2} review {:.2} careful {:.2} info {:.2}  items {}", c.cat.name(), c.total() as f64 / 1e9,
            c.totals[0] as f64 / 1e9, c.totals[1] as f64 / 1e9, c.totals[2] as f64 / 1e9, c.totals[3] as f64 / 1e9, c.items.len());
        for i in c.items.iter().take(3) { println!("    {:>8.1} MB  {}", i.size as f64 / 1e6, i.path); }
    }
    println!("safe {:.2} GB", s.cats.iter().map(|c| c.totals[0]).sum::<u64>() as f64 / 1e9);
}
