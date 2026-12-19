//! `corpus [dir]`: the report of every phone in the corpus (default `$LUMEN_CORPUS`, else `.private/corpus`).
use std::path::PathBuf;

fn main() {
    let dir =
        std::env::args().nth(1).or_else(|| std::env::var("LUMEN_CORPUS").ok()).unwrap_or(".private/corpus".into());
    let phones = corpus::phones(&PathBuf::from(&dir));
    if phones.is_empty() {
        eprintln!("no phone folders in {dir}");
        std::process::exit(2);
    }
    let mut gaps = 0usize;
    for p in &phones {
        let r = corpus::report(p);
        gaps = gaps.saturating_add(r.gaps());
        println!("{}", r.text());
    }
    println!("{} phones, {gaps} gaps", phones.len());
}
