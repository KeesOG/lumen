//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! The VINTF manifests a phone ships: every HAL the vendor (and the framework partitions) declares, with its
//! format, versions, instances and transport. The service managers answer from it (`getTransport`, lazy starts,
//! `isDeclared`). All manifests found are merged, whatever the Android release: the one-file form of Android 8
//! (`/vendor/manifest.xml`), `etc/vintf/manifest.xml` and its `manifest/` fragments on every partition, and the
//! fragments inside vendor APEXes (Android 13+).
//!
//! Version matching is the manifest rule: a HIDL HAL declared at `@M.n` serves clients of `@M.k` for k ≤ n.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
use std::path::{Path, PathBuf};

mod xml;
use xml::Element;

/// How a HAL is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Hwbinder,
    Passthrough,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Hidl,
    Aidl,
    Native,
}

/// One declared interface instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub format: Format,
    /// The package (`android.hardware.graphics.composer`).
    pub package: String,
    /// HIDL: (major, minor); AIDL: (version, 0), 0 when not given.
    pub version: (u32, u32),
    pub interface: String,
    pub instance: String,
    /// HIDL only; AIDL HALs are always binder services.
    pub transport: Option<Transport>,
    /// The APEX that brings it (`updatable-via-apex`, or the APEX the fragment was found in).
    pub apex: Option<String>,
}

#[derive(Debug, Default)]
pub struct Manifest {
    pub entries: Vec<Entry>,
    /// Files read, for logs.
    pub files: Vec<PathBuf>,
}

/// Where manifests live, under a root (`/` on the phone).
pub fn manifest_files(root: &Path) -> Vec<(PathBuf, Option<String>)> {
    let mut out = vec![];
    let mut one = |p: PathBuf, apex: Option<String>| {
        if p.is_file() {
            out.push((p, apex));
        }
    };
    let dir = |d: PathBuf, apex: Option<String>, out: &mut dyn FnMut(PathBuf, Option<String>)| {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&d)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "xml"))
            .collect();
        v.sort();
        for p in v {
            out(p, apex.clone());
        }
    };
    for part in ["vendor", "odm", "system", "system_ext", "product"] {
        one(root.join(part).join("etc/vintf/manifest.xml"), None);
        dir(root.join(part).join("etc/vintf/manifest"), None, &mut one);
    }
    // Android 8: one file per partition.
    one(root.join("vendor/manifest.xml"), None);
    one(root.join("odm/etc/manifest.xml"), None);
    one(root.join("system/manifest.xml"), None);
    // Vendor APEXes (activated under /apex, by name; `@version` directories are the same APEX again).
    let mut apexes: Vec<PathBuf> =
        std::fs::read_dir(root.join("apex")).into_iter().flatten().flatten().map(|e| e.path()).collect();
    apexes.sort();
    for a in apexes {
        let name = a.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.contains('@') {
            continue;
        }
        dir(a.join("etc/vintf"), Some(name), &mut one);
    }
    out
}

impl Manifest {
    /// Every manifest under `root`, merged.
    pub fn load(root: &Path) -> Manifest {
        let mut m = Manifest::default();
        for (p, apex) in manifest_files(root) {
            if let Ok(s) = std::fs::read_to_string(&p) {
                m.add(&s, apex.as_deref());
                m.files.push(p);
            }
        }
        m
    }

    /// Add one manifest's HALs (`apex`: the APEX it came from).
    pub fn add(&mut self, text: &str, apex: Option<&str>) {
        let Some(root) = xml::parse(text) else { return };
        for hal in root.children("hal") {
            self.add_hal(hal, apex);
        }
    }

    fn add_hal(&mut self, hal: &Element, apex: Option<&str>) {
        let format = match hal.attr("format").unwrap_or("hidl") {
            "hidl" => Format::Hidl,
            "aidl" => Format::Aidl,
            _ => Format::Native,
        };
        let Some(package) = hal.child_text("name") else { return };
        let transport = match hal.child_text("transport") {
            Some("hwbinder") => Some(Transport::Hwbinder),
            Some("passthrough") => Some(Transport::Passthrough),
            _ => None,
        };
        let apex = hal.attr("updatable-via-apex").or(apex).map(str::to_string);
        let versions: Vec<(u32, u32)> = hal.children("version").filter_map(|v| version(v.text())).collect();
        let mut add = |version: (u32, u32), interface: &str, instance: &str| {
            let e = Entry {
                format,
                package: package.to_string(),
                version,
                interface: interface.to_string(),
                instance: instance.to_string(),
                transport,
                apex: apex.clone(),
            };
            if !self.entries.contains(&e) {
                self.entries.push(e);
            }
        };
        let declared = if versions.is_empty() { vec![(0, 0)] } else { versions };
        for i in hal.children("interface") {
            let Some(name) = i.child_text("name") else { continue };
            for inst in i.children("instance") {
                for &v in &declared {
                    add(v, name, inst.text());
                }
            }
        }
        // `<fqname>`: HIDL `@1.2::IFoo/default`, AIDL `IFoo/default`.
        for f in hal.children("fqname") {
            let s = f.text();
            let (v, rest) = match s.strip_prefix('@').and_then(|r| r.split_once("::")) {
                Some((v, rest)) => match version(v) {
                    Some(v) => (v, rest),
                    None => continue,
                },
                None => (declared.first().copied().unwrap_or((0, 0)), s),
            };
            if let Some((iface, inst)) = rest.split_once('/') {
                add(v, iface, inst);
            }
        }
    }

    /// The HIDL entries that serve a client of `fq_name` (`pkg@M.m::IFoo`) as `instance`.
    fn hidl_matches<'a>(&'a self, fq_name: &'a str) -> impl Iterator<Item = &'a Entry> + 'a {
        let want = split_fq(fq_name);
        self.entries.iter().filter(move |e| {
            let Some((pkg, (major, minor), iface)) = want else { return false };
            e.format == Format::Hidl
                && e.package == pkg
                && e.interface == iface
                && e.version.0 == major
                && e.version.1 >= minor
        })
    }

    /// How a HIDL client reaches `fq_name/instance`, if declared.
    pub fn transport(&self, fq_name: &str, instance: &str) -> Option<Transport> {
        self.hidl_matches(fq_name).find(|e| e.instance == instance).and_then(|e| e.transport)
    }

    /// The instances declared for a HIDL `fq_name`.
    pub fn instances(&self, fq_name: &str) -> Vec<String> {
        let mut v: Vec<String> = self.hidl_matches(fq_name).map(|e| e.instance.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The AIDL entry for `package.IFoo/instance`.
    pub fn aidl(&self, name: &str) -> Option<&Entry> {
        let (ty, instance) = name.split_once('/')?;
        let (package, iface) = ty.rsplit_once('.')?;
        self.entries.iter().find(|e| {
            e.format == Format::Aidl && e.package == package && e.interface == iface && e.instance == instance
        })
    }

    /// The instances declared for the AIDL type `package.IFoo`.
    pub fn aidl_instances(&self, ty: &str) -> Vec<String> {
        let Some((package, iface)) = ty.rsplit_once('.') else { return vec![] };
        self.entries
            .iter()
            .filter(|e| e.format == Format::Aidl && e.package == package && e.interface == iface)
            .map(|e| e.instance.clone())
            .collect()
    }
}

/// `pkg@M.m::IFoo` → (package, (M, m), IFoo).
pub fn split_fq(fq: &str) -> Option<(&str, (u32, u32), &str)> {
    let (pkg, rest) = fq.split_once('@')?;
    let (v, iface) = rest.split_once("::")?;
    Some((pkg, version(v)?, iface))
}

fn version(v: &str) -> Option<(u32, u32)> {
    let v = v.trim();
    match v.split_once('.') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => Some((v.parse().ok()?, 0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VENDOR: &str = r#"<?xml version="1.0"?>
<!-- the vendor's manifest -->
<manifest version="1.0" type="device" target-level="3">
    <hal format="hidl">
        <name>android.hardware.graphics.composer</name>
        <transport>hwbinder</transport>
        <version>2.1</version>
        <interface>
            <name>IComposer</name>
            <instance>default</instance>
        </interface>
    </hal>
    <hal format="hidl">
        <name>android.hardware.graphics.mapper</name>
        <transport arch="32+64">passthrough</transport>
        <fqname>@2.1::IMapper/default</fqname>
    </hal>
    <!-- <hal><name>commented.out</name></hal> -->
    <hal format="aidl" updatable-via-apex="com.vendor.power">
        <name>android.hardware.power</name>
        <version>4</version>
        <fqname>IPower/default</fqname>
    </hal>
    <hal format="native"><name>netutils-wrapper</name><version>1.0</version></hal>
</manifest>"#;

    #[test]
    fn transports_follow_the_version_rule() {
        let mut m = Manifest::default();
        m.add(VENDOR, None);
        let c = "android.hardware.graphics.composer";
        assert_eq!(m.transport(&format!("{c}@2.1::IComposer"), "default"), Some(Transport::Hwbinder));
        assert_eq!(m.transport(&format!("{c}@2.0::IComposer"), "default"), Some(Transport::Hwbinder));
        assert_eq!(m.transport(&format!("{c}@2.2::IComposer"), "default"), None);
        assert_eq!(m.transport(&format!("{c}@1.0::IComposer"), "default"), None);
        assert_eq!(m.transport(&format!("{c}@2.1::IComposer"), "secondary"), None);
        assert_eq!(
            m.transport("android.hardware.graphics.mapper@2.0::IMapper", "default"),
            Some(Transport::Passthrough)
        );
        assert_eq!(m.instances(&format!("{c}@2.1::IComposer")), ["default"]);
        assert!(!m.entries.iter().any(|e| e.package == "commented.out"));
    }

    #[test]
    fn aidl_entries_and_apex() {
        let mut m = Manifest::default();
        m.add(VENDOR, None);
        let e = m.aidl("android.hardware.power.IPower/default").unwrap();
        assert_eq!((e.version, e.apex.as_deref()), ((4, 0), Some("com.vendor.power")));
        assert_eq!(m.aidl_instances("android.hardware.power.IPower"), ["default"]);
        assert!(m.aidl("android.hardware.power.IPower/other").is_none());
    }

    #[test]
    fn files_on_every_partition_and_in_apexes() {
        let root = std::env::temp_dir().join(format!("lumen-vintf-{}", std::process::id()));
        let w = |p: &str, s: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        w("vendor/etc/vintf/manifest.xml", VENDOR);
        w(
            "vendor/etc/vintf/manifest/extra.xml",
            "<manifest><hal><name>a.b</name><transport>hwbinder</transport><version>1.0</version><interface><name>IX</name><instance>default</instance></interface></hal></manifest>",
        );
        w(
            "apex/com.vendor.gfx/etc/vintf/gfx.xml",
            "<manifest><hal format=\"aidl\"><name>android.hardware.graphics.composer3</name><fqname>IComposer/default</fqname></hal></manifest>",
        );
        w("apex/com.vendor.gfx@1/etc/vintf/gfx.xml", "<manifest/>");
        let m = Manifest::load(&root);
        assert_eq!(m.files.len(), 3);
        assert_eq!(m.transport("a.b@1.0::IX", "default"), Some(Transport::Hwbinder));
        let gfx = m.aidl("android.hardware.graphics.composer3.IComposer/default").unwrap();
        assert_eq!(gfx.apex.as_deref(), Some("com.vendor.gfx"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
