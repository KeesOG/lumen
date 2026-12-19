//! `cargo run -p lp --example lpadd -- <super head image> <name> <bytes> <out>`: a copy of the head with one
//! partition added by `lp::add_partition`, to look at with `lpdump` or another reader (dev aid; writes a file,
//! never a phone).
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [head, name, bytes, out] = a.as_slice() else { panic!("usage: lpadd <head> <name> <bytes> <out>") };
    let mut d = std::fs::read(head).expect("read");
    let added = lp::add_partition(&d, name, bytes.parse().expect("bytes")).expect("add");
    for (at, copy) in &added.writes {
        d[*at as usize..*at as usize + copy.len()].copy_from_slice(copy);
    }
    std::fs::write(out, &d).expect("write");
    println!(
        "{name}: device {}, sector {}, {} sectors; {} writes",
        added.device,
        added.start,
        added.sectors,
        added.writes.len()
    );
}
