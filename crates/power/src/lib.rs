//! Clock policy (D28, tasks/P1.md): the compositor raises a CPU floor while frames are being made and releases it
//! when idle. Backends are picked from the kernel's own answers (D15, D18), never from a device name:
//!
//! - **cpufreq** (every kernel): `scaling_min_freq` of each policy, where the kernel honours a write (read back).
//! - **mtk-ppm**: MediaTek's PPM owns the limits on its kernels and silently ignores `scaling_min_freq` (the write
//!   returns 0, the value reads back unchanged). Then the floor goes through `/proc/ppm/policy/userlimit_min_cpu_freq`
//!   ("<cluster> <kHz>", released with "<cluster> -1"), clusters in policy order.
//!
//! GPU: devfreq (`/sys/class/devfreq/*` of the GPU) is the generic interface; MediaTek's `/proc/gpufreq` is read
//! where no devfreq exists ([`gpu_state`], read only).

pub mod backlight;
pub mod ctl;
pub mod suspend;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One cpufreq policy: its directory and the frequencies (kHz, ascending) the kernel offers.
#[derive(Clone, Debug)]
pub struct Policy {
    pub dir: PathBuf,
    pub freqs: Vec<u32>,
}

impl Policy {
    pub fn min(&self) -> u32 {
        self.freqs.first().copied().unwrap_or(0)
    }
    pub fn max(&self) -> u32 {
        self.freqs.last().copied().unwrap_or(0)
    }
    /// The floor while busy: the lowest step at or above 70 % of the top (on the reference phone 1484 of 2001 MHz,
    /// measured free in battery terms, Pulsar P1.1). `device.toml` may override.
    pub fn busy_floor(&self) -> u32 {
        let want = self.max() as u64 * 7 / 10;
        self.freqs.iter().copied().find(|&f| f as u64 >= want).unwrap_or(self.max())
    }
}

/// Parses `scaling_available_frequencies` ("2001000 1961000 … 900000") into ascending kHz.
pub fn parse_freqs(text: &str) -> Vec<u32> {
    let mut v: Vec<u32> = text.split_whitespace().filter_map(|s| s.parse().ok()).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The cpufreq policies under `root` (`/sys/devices/system/cpu/cpufreq`), in policy order.
/// The kernel's cpufreq policies.
pub const CPUFREQ: &str = "/sys/devices/system/cpu/cpufreq";
/// MediaTek's performance manager, where cpufreq's own floor is not honoured.
pub const PPM: &str = "/proc/ppm/policy";

/// Every file a [`Floor`] may write, whichever backend it picks (for init to grant them to the shell, D83).
pub fn floor_files() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        policies(Path::new(CPUFREQ)).into_iter().map(|p| p.dir.join("scaling_min_freq")).collect();
    let ppm = Path::new(PPM).join("userlimit_min_cpu_freq");
    if ppm.exists() {
        v.push(ppm);
    }
    v
}

pub fn policies(root: &Path) -> Vec<Policy> {
    let mut dirs: Vec<(u32, PathBuf)> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().strip_prefix("policy")?.parse().ok()?;
            Some((n, e.path()))
        })
        .collect();
    dirs.sort();
    dirs.into_iter()
        .map(|(_, dir)| {
            let mut freqs =
                parse_freqs(&fs::read_to_string(dir.join("scaling_available_frequencies")).unwrap_or_default());
            if freqs.is_empty() {
                // Drivers without a table: the hardware limits are still there.
                let r = |n: &str| fs::read_to_string(dir.join(n)).ok().and_then(|s| s.trim().parse().ok());
                freqs = [r("cpuinfo_min_freq"), r("cpuinfo_max_freq")].into_iter().flatten().collect();
            }
            Policy { dir, freqs }
        })
        .filter(|p| !p.freqs.is_empty())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    Cpufreq,
    MtkPpm(PathBuf),
}

/// A CPU floor: raised while busy, released after `linger` without a busy frame, released on drop.
pub struct Floor {
    policies: Vec<Policy>,
    backend: Backend,
    linger: Duration,
    raised: Option<Instant>,
}

impl Floor {
    /// Finds the backend the kernel honours. Leaves every limit as it found it.
    pub fn detect() -> io::Result<Self> {
        Self::detect_at(Path::new(CPUFREQ), Path::new(PPM))
    }

    pub fn detect_at(cpufreq: &Path, ppm: &Path) -> io::Result<Self> {
        let policies = policies(cpufreq);
        let p = policies.first().ok_or_else(|| io::Error::other("no cpufreq policy"))?;
        // The test is the clock itself: a raised floor moves `scaling_cur_freq` at once (cpufreq clamps the running
        // frequency into the new limits synchronously). A stored-but-ignored value (MediaTek PPM: the write is kept
        // for a moment, then put back) leaves the clock where it was. When the CPU already runs at the top the test
        // can't tell; then a present vendor limit owner wins.
        let min_file = p.dir.join("scaling_min_freq");
        let cur = |p: &Policy| -> u32 {
            fs::read_to_string(p.dir.join("scaling_cur_freq")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
        };
        let before = fs::read_to_string(&min_file)?.trim().to_string();
        let ppm_knob = ppm.join("userlimit_min_cpu_freq");
        let now = cur(p);
        let probe = if now < p.busy_floor() { p.busy_floor() } else { p.max() };
        let honoured = if now >= p.max() {
            !ppm_knob.exists()
        } else {
            fs::write(&min_file, probe.to_string()).is_ok() && cur(p) >= probe
        };
        let _ = fs::write(&min_file, &before);
        let backend = if honoured {
            Backend::Cpufreq
        } else if ppm_knob.exists() {
            Backend::MtkPpm(ppm.join("userlimit_min_cpu_freq"))
        } else {
            return Err(io::Error::other("cpufreq ignores scaling_min_freq and no other floor exists"));
        };
        Ok(Floor { policies, backend, linger: Duration::from_millis(100), raised: None })
    }

    pub fn describe(&self) -> String {
        let floors: Vec<String> = self.policies.iter().map(|p| format!("{} MHz", p.busy_floor() / 1000)).collect();
        format!("{:?} floor {}", self.backend, floors.join(", "))
    }

    fn set(&self, busy: bool) -> io::Result<()> {
        for (i, p) in self.policies.iter().enumerate() {
            match &self.backend {
                Backend::Cpufreq => {
                    let f = if busy { p.busy_floor() } else { p.min() };
                    fs::write(p.dir.join("scaling_min_freq"), f.to_string())?;
                }
                Backend::MtkPpm(knob) => {
                    let v = if busy { format!("{i} {}", p.busy_floor()) } else { format!("{i} -1") };
                    fs::write(knob, v)?;
                }
            }
        }
        Ok(())
    }

    /// A frame is being made now: raise (once) and keep raised.
    pub fn busy(&mut self, now: Instant) -> io::Result<()> {
        if self.raised.is_none() {
            self.set(true)?;
        }
        self.raised = Some(now);
        Ok(())
    }

    /// Call when idle (or each loop turn): releases after `linger` without `busy`.
    pub fn tick(&mut self, now: Instant) -> io::Result<()> {
        if let Some(t) = self.raised
            && now.duration_since(t) >= self.linger
        {
            self.raised = None;
            self.set(false)?;
        }
        Ok(())
    }

    pub fn is_raised(&self) -> bool {
        self.raised.is_some()
    }
}

impl Drop for Floor {
    fn drop(&mut self) {
        if self.raised.take().is_some() {
            let _ = self.set(false);
        }
    }
}

/// What MediaTek's gpufreq driver reports (`gpufreq_var_dump`): its OPP and the measured clock, kHz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuState {
    pub opp_khz: u32,
    /// The OPP's voltage (10 µV units, as the driver writes it).
    pub opp_volt: u32,
    pub real_khz: u32,
    /// `g_volt_enable_state`: whether the GPU is powered.
    pub powered: bool,
}

impl GpuState {
    /// The clock reads under 95 % of the driver's own operating point.
    pub fn low(&self) -> bool {
        self.opp_khz > 0 && (self.real_khz as u64) * 100 < (self.opp_khz as u64) * 95
    }
}

/// `g_cur_opp_freq = 376000, …` / `real freq = 188000, …` out of a var_dump.
pub fn parse_gpufreq(dump: &str) -> Option<GpuState> {
    let field = |key: &str| -> Option<u32> {
        let rest = dump[dump.find(key)? + key.len()..].trim_start().strip_prefix('=')?.trim_start();
        rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())].parse().ok()
    };
    Some(GpuState {
        opp_khz: field("g_cur_opp_freq")?,
        opp_volt: field("g_cur_opp_volt")?,
        real_khz: field("real freq")?,
        // A dump without the field (another driver version) counts as off: nothing is written.
        powered: field("g_volt_enable_state") == Some(1),
    })
}

/// The GPU clock as the vendor gpufreq driver reports it, where that driver exists (read only; ~128 ms on the
/// reference phone because the read runs the clock meter). Lumen never reprograms it: asking the driver for its own
/// OPP froze the reference phone twice (tasks/P1.md P1.2, owner: stop for good).
pub fn gpu_state() -> Option<GpuState> {
    parse_gpufreq(&fs::read_to_string("/proc/gpufreq/gpufreq_var_dump").ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-power-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn fake_policy(root: &Path, n: u32, cur: u32) -> PathBuf {
        let p = root.join(format!("policy{n}"));
        fs::create_dir_all(&p).unwrap();
        fs::write(
            p.join("scaling_available_frequencies"),
            "2001000 1961000 1927000 1897000 1868000 1838000 1809000 1779000 1750000 1617000 1484000 1351000 \
             1218000 1085000 979000 900000 \n",
        )
        .unwrap();
        fs::write(p.join("scaling_min_freq"), "900000\n").unwrap();
        fs::write(p.join("scaling_cur_freq"), format!("{cur}\n")).unwrap();
        p
    }

    #[test]
    fn busy_floor_is_lowest_step_at_70_percent() {
        let p = Policy { dir: PathBuf::new(), freqs: parse_freqs("2001000 1617000 1484000 1351000 900000") };
        assert_eq!((p.min(), p.max(), p.busy_floor()), (900000, 2001000, 1484000));
    }

    #[test]
    fn a_clock_that_does_not_follow_uses_ppm_and_releases_it() {
        // Plain files never move the clock: exactly a kernel that stores the floor and ignores it.
        let root = tmp("ppm");
        let p = fake_policy(&root, 0, 900000);
        let ppm = root.join("ppm");
        fs::create_dir_all(&ppm).unwrap();
        fs::write(ppm.join("userlimit_min_cpu_freq"), "").unwrap();
        let mut f = Floor::detect_at(&root, &ppm).unwrap();
        assert_eq!(f.backend, Backend::MtkPpm(ppm.join("userlimit_min_cpu_freq")));
        assert_eq!(fs::read_to_string(p.join("scaling_min_freq")).unwrap().trim(), "900000", "detect restores");
        let t = Instant::now();
        f.busy(t).unwrap();
        assert_eq!(fs::read_to_string(ppm.join("userlimit_min_cpu_freq")).unwrap(), "0 1484000");
        f.tick(t + Duration::from_millis(50)).unwrap();
        assert!(f.is_raised());
        f.tick(t + Duration::from_millis(150)).unwrap();
        assert_eq!(fs::read_to_string(ppm.join("userlimit_min_cpu_freq")).unwrap(), "0 -1");
        f.busy(t).unwrap();
        drop(f);
        assert_eq!(fs::read_to_string(ppm.join("userlimit_min_cpu_freq")).unwrap(), "0 -1", "drop releases");
    }

    #[test]
    fn no_working_floor_is_an_error() {
        let root = tmp("none");
        fake_policy(&root, 0, 900000);
        assert!(Floor::detect_at(&root, &root.join("no-ppm")).is_err());
    }

    #[test]
    fn cpufreq_floor_writes_scaling_min() {
        // CPU already at the top and no vendor limit owner: cpufreq it is.
        let root = tmp("cpufreq");
        let p = fake_policy(&root, 0, 2001000);
        let mut f = Floor::detect_at(&root, &root.join("no-ppm")).unwrap();
        assert_eq!(f.backend, Backend::Cpufreq);
        f.busy(Instant::now()).unwrap();
        assert_eq!(fs::read_to_string(p.join("scaling_min_freq")).unwrap(), "1484000");
        drop(f);
        assert_eq!(fs::read_to_string(p.join("scaling_min_freq")).unwrap(), "900000");
    }

    #[test]
    fn gpufreq_dump_parses() {
        let d = "g_cur_opp_idx = 0\ng_cur_opp_freq = 376000, g_cur_opp_volt = 65000\nreal freq = 188000, real volt = 0\n\
                 g_volt_enable_state = 1\n";
        let s = parse_gpufreq(d).unwrap();
        assert_eq!(s, GpuState { opp_khz: 376000, opp_volt: 65000, real_khz: 188000, powered: true });
        assert!(s.low());
        assert!(!parse_gpufreq(&d.replace("state = 1", "state = 0")).unwrap().powered);
        assert!(!GpuState { real_khz: 376000, ..s }.low());
        assert!(parse_gpufreq("nothing").is_none());
    }
}
