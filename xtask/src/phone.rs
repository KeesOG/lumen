//! `cargo xtask phone`: the firmware check for one phone, made easy for anyone (D91, D99). It unpacks a phone's
//! firmware on this PC, runs Lumen's readers over it and writes a report ready to paste into an issue. Nothing is
//! ever written to a phone; the firmware stays outside the repository.

use crate::{R, root};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const HELP: &str = "\
cargo xtask phone <cmd>
  add <id> <factory-image.zip>        unpack a maker's factory image into the corpus as <id>, then report
  add <id> --dump <maker/codename> <branch>
                                      fetch the config files of a phone from the public firmware dump archive
  report <id>                         run Lumen's readers over <id> and write the report (also to
                                      .private/reports/<id>.md), ready to paste into a GitHub issue
  list                                the phones in the corpus
  ask                                 ask a phone in fastboot mode what it is (model, lock state, partitions);
                                      reads only, changes nothing
<id> is a short name of your choice: maker-codename, e.g. fairphone-fp5.
The corpus folder is $LUMEN_CORPUS, else .private/corpus (made when missing; about 1-3 GB a phone).";

fn corpus() -> R<PathBuf> {
    let dir = std::env::var("LUMEN_CORPUS").map(PathBuf::from).unwrap_or_else(|_| root().join(".private/corpus"));
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

fn id_ok(id: &str) -> R<()> {
    let ok = !id.is_empty()
        && id.len() <= 48
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-');
    if ok { Ok(()) } else { Err(format!("phone id {id:?}: use lower-case letters, digits and '-' (maker-codename)")) }
}

/// The first value of `key` in the build.prop files of an unpacked phone.
fn prop(phone: &Path, key: &str) -> Option<String> {
    ["root/vendor/build.prop", "root/odm/etc/build.prop", "root/system/build.prop", "root/vendor/default.prop"]
        .iter()
        .filter_map(|f| fs::read_to_string(phone.join(f)).ok())
        .find_map(|text| {
            text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=').map(|v| v.trim().to_string()))
        })
        .filter(|v| !v.is_empty())
}

/// What the phone's own files say it is, for the lines of `phone.txt` nobody filled in.
fn describe(phone: &Path, source: &str) -> R<()> {
    let file = phone.join("phone.txt");
    let old = fs::read_to_string(&file).unwrap_or_default();
    let had = |k: &str| {
        old.lines().any(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')).is_some_and(|v| !v.trim().is_empty()))
    };
    let first = |keys: &[&str]| keys.iter().find_map(|k| prop(phone, k));
    let maker = first(&["ro.product.vendor.manufacturer", "ro.product.vendor.brand", "ro.product.manufacturer"]);
    let model = first(&["ro.product.vendor.model", "ro.product.model", "ro.product.vendor.device"]);
    let name = match (maker, model) {
        (Some(mk), Some(md)) if md.to_lowercase().starts_with(&mk.to_lowercase()) => Some(md),
        (Some(mk), Some(md)) => Some(format!("{mk} {md}")),
        (_, md) => md,
    };
    let found = [
        ("name", name),
        ("soc", first(&["ro.soc.model", "ro.board.platform", "ro.product.board"])),
        ("android", first(&["ro.vendor.build.version.release", "ro.build.version.release"])),
        ("source", Some(source.to_string())),
    ];
    let mut text: String = old
        .lines()
        .filter(|l| l.split_once('=').is_some_and(|(_, v)| !v.trim().is_empty()))
        .map(|l| format!("{l}\n"))
        .collect();
    for (key, value) in found {
        if let (false, Some(v)) = (had(key), value) {
            text.push_str(&format!("{key}={v}\n"));
        }
    }
    fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))
}

fn script(name: &str, args: &[&str]) -> R<()> {
    let path = root().join("crates/corpus").join(name);
    let status = Command::new("bash").arg(&path).args(args).status().map_err(|e| format!("{name}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{name} failed: `./setup.sh` lists the tools it needs")) }
}

/// The report as text for an issue: what the phone is, each reader's line, and what it adds up to.
pub fn issue_text(id: &str, r: &corpus::Report, commit: &str) -> String {
    let about = |k: &str| r.about.get(k).map(String::as_str).filter(|v| !v.is_empty()).unwrap_or("(not known)");
    let gaps = r.gaps();
    let verdict = match gaps {
        0 => "Lumen's readers handle everything this firmware ships.".to_string(),
        n => format!("{n} gap(s): places where Lumen cannot handle this phone yet."),
    };
    format!(
        "### Firmware check: {name}\n\n| | |\n|---|---|\n| Phone | {name} |\n| Chip | {soc} |\n| Android of the firmware | \
         {android} |\n| Firmware from | {source} |\n| Lumen commit | `{commit}` |\n\n**Result:** {verdict}\n\n```\n{report}\n```\n\n\
         This was read on a PC from the phone's firmware files. No phone was started or written to.\n",
        name = about("name"),
        soc = about("soc"),
        android = about("android"),
        source = about("source"),
        report = r.text().trim_end(),
    ) + &format!("\n<!-- corpus id: {id} -->\n")
}

fn report(id: &str) -> R<()> {
    id_ok(id)?;
    let dir = corpus()?.join(id);
    if !dir.join("phone.txt").is_file() {
        return Err(format!("no phone {id:?} in the corpus ({}): `cargo xtask phone add` first", dir.display()));
    }
    let r = corpus::report(&dir);
    let commit = Command::new("git").args(["-C"]).arg(root()).args(["rev-parse", "--short", "HEAD"]).output();
    let commit = commit.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let text = issue_text(id, &r, &commit);
    let out = root().join(".private/reports");
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let file = out.join(format!("{id}.md"));
    fs::write(&file, &text).map_err(|e| format!("{}: {e}", file.display()))?;
    println!("{text}");
    println!("Saved to {}.", file.display());
    println!("To share it: paste the text above into https://github.com/KeesOG/lumenOS/issues/new?template=phone.yml");
    Ok(())
}

pub fn run(args: &[String]) -> R<()> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["add", id, "--dump", repo, branch] => {
            id_ok(id)?;
            let dir = corpus()?;
            script("fetch.sh", &[&dir.to_string_lossy(), id, repo, branch])?;
            describe(&dir.join(id), &format!("public firmware dump {repo} ({branch})"))?;
            report(id)
        }
        ["add", id, zip] => {
            id_ok(id)?;
            if !Path::new(zip).is_file() {
                return Err(format!("{zip}: no such file (the maker's factory image, a .zip)"));
            }
            let dir = corpus()?;
            script("unpack.sh", &[&dir.to_string_lossy(), id, zip])?;
            let name = Path::new(zip).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            describe(&dir.join(id), &format!("factory image {name}"))?;
            report(id)
        }
        ["report", id] => report(id),
        ["ask"] => {
            // The installer's `check`: it only sends the bootloader's read commands.
            let mut cmd = Command::new("cargo");
            cmd.current_dir(root()).args(["run", "-q", "-p", "installer", "--", "check"]);
            let status = cmd.status().map_err(|e| format!("cargo: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err("no answer: is the phone in fastboot mode and on the cable?".into())
            }
        }
        ["list"] => {
            for p in corpus::phones(&corpus()?) {
                let r = corpus::report(&p);
                let id = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                println!("{id:<24} {:<44} {} gaps", r.about.get("name").map(String::as_str).unwrap_or(""), r.gaps());
            }
            Ok(())
        }
        _ => Err(HELP.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_plain() {
        assert!(id_ok("fairphone-fp5").is_ok() && id_ok("pixel9").is_ok());
        for bad in ["", "../x", "My Phone", "-x", "a/b", &"x".repeat(49)] {
            assert!(id_ok(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_phone_describes_itself() {
        let dir = std::env::temp_dir().join(format!("lumen-phone-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("root/vendor")).unwrap();
        fs::write(
            dir.join("root/vendor/build.prop"),
            "ro.product.vendor.manufacturer=Fairphone\nro.product.vendor.model=FP5\nro.soc.model=QCM6490\n\
             ro.vendor.build.version.release=14\n",
        )
        .unwrap();
        // A line someone filled in by hand is kept; empty ones are filled.
        fs::write(dir.join("phone.txt"), "name=\nsoc=Qualcomm QCM6490\n").unwrap();
        describe(&dir, "factory image fp5.zip").unwrap();
        let text = fs::read_to_string(dir.join("phone.txt")).unwrap();
        assert_eq!(text, "soc=Qualcomm QCM6490\nname=Fairphone FP5\nandroid=14\nsource=factory image fp5.zip\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
