//! `cargo run -p lp --example lpdump -- <super head image>`: prints the LP metadata (dev aid).
fn main() {
    let path = std::env::args().nth(1).expect("usage: lpdump <file>");
    let d = std::fs::read(&path).expect("read");
    match lp::parse(&d, 0) {
        Ok(m) => {
            println!("{:?} v{}.{}", m.geometry, m.version.0, m.version.1);
            for b in &m.block_devices {
                println!(
                    "block device {} first sector {} size {} MiB",
                    b.partition,
                    b.first_logical_sector,
                    b.size >> 20
                );
            }
            for p in &m.partitions {
                println!(
                    "{} group {} attr {:#x} {} MiB: {:?}",
                    p.name,
                    p.group,
                    p.attributes,
                    (p.sectors() * 512) >> 20,
                    p.extents
                );
            }
        }
        Err(e) => println!("error: {e}"),
    }
}
