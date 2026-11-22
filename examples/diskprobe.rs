#![allow(dead_code)]
#[path = "../src/disk.rs"]
mod disk;
fn main() {
    let d = disk::read();
    println!("total {} free_raw {} free_important {}", disk::fmt_gb(d.total), disk::fmt_gb(d.free_raw), disk::fmt_gb(d.free_important));
    println!("used {} ({:.1}%) free {} purgeable {}", disk::fmt_gb(d.used()), d.used_pct(), disk::fmt_gb(d.free()), disk::fmt_gb(d.purgeable()));
}
