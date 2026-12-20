//! The vendor's supplicant (hostap's `wpa_supplicant`, a vendor HAL process, D63, D76), started the Android way and
//! described in Lumen's terms: where its control socket is, which configuration it starts an interface with.
//!
//! Android starts it on demand for its HIDL interface; Lumen asks the hwbinder manager for that interface the same
//! way, which makes init start the script's service (with the control socket its `socket` line asks for). Lumen
//! then speaks hostap's own control protocol on that socket (D76), not HIDL.
use std::path::PathBuf;
use std::time::Duration;

use binder::hidl::ServiceManager;

use vendorrc::wifi::SUPPLICANT as ISUPPLICANT;
/// AOSP's supplicant HAL: the vendor's template configuration and the overlay it adds on top.
const TEMPLATE: &str = "/vendor/etc/wifi/wpa_supplicant.conf";
const OVERLAY: &str = "/vendor/etc/wifi/wpa_supplicant_overlay.conf";
/// Where Android's supplicant keeps interface control sockets (the vendor's `post-fs-data` makes it, owned by wifi).
const IFACE_SOCKETS: &str = "/data/vendor/wifi/wpa/sockets";
/// The configuration an interface starts with: the template, then the overlay (a later line wins in hostap), as
/// AOSP's supplicant HAL hands both over. Written into the caller's directory.
const CONFIG: &str = "supplicant.conf";
const START_TIME: Duration = Duration::from_secs(5);

/// The command that tells the maker's driver the phone is going to sleep, or is awake again (W2, D120): asleep,
/// the chip itself answers "who has this address" and passes on only packets for this phone, so broadcasts on
/// the network no longer wake it. It is the private driver command the makers' systems send when the screen
/// goes off (`DRIVER SETSUSPENDMODE`), carried by hostap's control protocol on a supplicant built for Android.
/// A supplicant or driver without it answers with a failure, which the caller reports: the phone then keeps
/// only what the kernel's own interface gives (the `wowlan_triggers` of the configuration).
pub fn sleep_filter(asleep: bool) -> &'static str {
    if asleep { "DRIVER SETSUSPENDMODE 1" } else { "DRIVER SETSUSPENDMODE 0" }
}

/// The running supplicant, as Lumen needs it.
#[derive(Debug)]
pub struct Supplicant {
    /// Its global control socket: commands for every interface (`IFNAME=<if> <command>`), and all events.
    pub control: PathBuf,
    /// The configuration an interface starts with (the vendor's tuning: PMF, driver parameters…; no networks).
    pub config: PathBuf,
    /// A directory for an interface's own control socket (`DIR=… GROUP=…` as hostap takes it).
    pub iface_control: String,
}

impl Supplicant {
    /// Starts the vendor's supplicant if it is not running, its interface configuration written into `dir` (which
    /// the supplicant's group must be able to enter). None: this phone has none.
    pub fn start(dir: &std::path::Path) -> Result<Option<Supplicant>, String> {
        let scripts = vendorrc::Scripts::vendor();
        let Some(svc) = vendorrc::wifi::supplicant(&scripts) else { return Ok(None) };
        let control = vendorrc::wifi::global_control(&svc.argv)
            .ok_or_else(|| format!("{}: no global control socket", svc.name))?;
        let sm = ServiceManager::open().map_err(|e| format!("hwbinder: {e}"))?;
        sm.wait_for(ISUPPLICANT, "default", START_TIME)
            .map_err(|e| format!("{ISUPPLICANT}: {e}"))?
            .ok_or_else(|| format!("{}: did not start", svc.name))?;
        let template = std::fs::read_to_string(TEMPLATE).map_err(|e| format!("{TEMPLATE}: {e}"))?;
        let overlay = std::fs::read_to_string(OVERLAY).unwrap_or_default();
        let mut text = String::new();
        for (k, v) in settings(&template).into_iter().chain(settings(&overlay)) {
            text.push_str(&format!("{k}={v}\n"));
        }
        let gid = std::os::unix::fs::MetadataExt::gid(
            &std::fs::metadata(&control).map_err(|e| format!("{}: {e}", control.display()))?,
        );
        let config = dir.join(CONFIG);
        write_for_group(&config, &text, gid)?;
        Ok(Some(Supplicant { control, config, iface_control: format!("DIR={IFACE_SOCKETS} GROUP=wifi") }))
    }
}

/// `text` at `path`, readable by group `gid` too (the group of the supplicant's socket: the user it becomes is in
/// it), written by nobody else.
fn write_for_group(path: &std::path::Path, text: &str, gid: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("new");
    let (tmp_s, path_s) = (tmp.display().to_string(), path.display().to_string());
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o640)
        .open(&tmp)
        .map_err(|e| format!("{tmp_s}: {e}"))?;
    std::os::unix::fs::fchown(&f, None, Some(gid)).map_err(|e| format!("{tmp_s}: {e}"))?;
    f.write_all(text.as_bytes()).map_err(|e| format!("{tmp_s}: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{path_s}: {e}"))
}

/// `name=value` lines of a configuration file, outside `network={…}` blocks (networks are Lumen's to give);
/// comments and blanks skipped.
fn settings(text: &str) -> Vec<(String, String)> {
    let mut depth = 0usize;
    let mut out = vec![];
    for line in text.lines().map(str::trim) {
        if line.ends_with('{') {
            depth = depth.saturating_add(1);
        } else if line == "}" {
            depth = depth.saturating_sub(1);
        } else if depth == 0
            && !line.starts_with('#')
            && let Some((k, v)) = line.split_once('=')
            && !k.is_empty()
            && !k.contains(char::is_whitespace)
        {
            out.push((k.to_string(), v.to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_settings() {
        let t = "# c\np2p_disabled=1\n\nnetwork={\n ssid=\"x\"\n}\nbad line\n =1\nwowlan_triggers=disconnect\n";
        assert_eq!(settings(t), [("p2p_disabled".into(), "1".into()), ("wowlan_triggers".into(), "disconnect".into())]);
        assert!(settings("}}}\n{{{").is_empty());
    }
}
