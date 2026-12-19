//! Gathers `devices/<id>/device.toml` into the program: what is known about each phone model.
use std::{env, fs, path::Path};

fn main() {
    let devices = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../devices");
    println!("cargo:rerun-if-changed={}", devices.display());
    let mut out = String::from("pub const PROFILES: &[(&str, &str)] = &[\n");
    let mut ids: Vec<_> = fs::read_dir(&devices).into_iter().flatten().flatten().map(|e| e.path()).collect();
    ids.sort();
    for dir in ids {
        let file = dir.join("device.toml");
        if let (Some(id), true) =
            (dir.file_name().and_then(|n| n.to_str()).filter(|n| !n.starts_with('_')), file.is_file())
        {
            out.push_str(&format!("    ({id:?}, include_str!({:?})),\n", file.canonicalize().unwrap()));
        }
    }
    out.push_str("];\n");
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("profiles.rs"), out).unwrap();
}
