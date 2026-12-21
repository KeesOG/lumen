# Drivers: Lumen against Android/LineageOS on the reference phone · 2026-12-19

LineageOS brings a phone's drivers up the way the maker's Android does: Android's `init` runs the system's and
the vendor's start scripts whole. That way is proven on every Android phone. Lumen runs the vendor's scripts
through its own reader and starts vendor services only when something asks for them. This audit lists where the
vendor's drivers get **less or other** than Android gives them, from one boot's log of the reference phone and
the phone's own files (corpus). **Rule from the maintainer (2026-12-19): do it as Lineage/Android does, or
better; do not reinvent what is proven.** Not known for any line below: whether stock Android shows the same
kernel message (no stock log was taken).

## 1. What Android starts and Lumen does not
The vendor's scripts declare 103 services. Android starts the 63 that are not `disabled` (classes `core`, `hal`,
`main`, `default`, `late_start`). Lumen runs 10: the two service managers' vendor one, keymaster, gralloc,
composer, the Wi-Fi HAL and supplicant, `wmt_loader`, `wmt_launcher`, `wlan_assistant`, `fuelgauged`.

| Not started | What it does for a driver | Seen without it | Weight |
|---|---|---|---|
| `thermal_manager`, `thermal`, `thermalloadalgod`, thermal HAL | load the maker's thermal policy into the kernel's thermal driver, watch temperatures | kernel: "failed to open task file" ×9, "Get ACTIVE_TABLE failed"; the kernel runs on its built-in policy | **high**: heat limits are safety |
| `spm_script` (one-shot, `core`) | loads the sleep controller's firmware/settings | not measured: sleep current may be higher than stock | **high** for battery |
| ↳ checked 2026-12-19 | the phone ships no `/vendor/bin/spm_loader` and its kernel makes no `/dev/spm`: the script line is dead on this phone, nothing to start | | none |
| `nvram_daemon` (one-shot, `core`), `nvram-hidl` | hands calibration from `nvdata` to drivers (Wi-Fi, Bluetooth, sensors, gauge) | `wlan_assistant`: "Unable to access mac file"; Wi-Fi works | medium |
| `fuelgauged_nvram` | keeps the gauge's learned battery data | kernel: "MTK_FG: Save old_data fail" ×4, gauge daemon "init failed" ×5 (then runs) | medium: charge % accuracy over time |
| ↳ D114 built 2026-12-19 | the calibration partitions carry a writable copy (overlay: the partition below, a directory on Lumen's encrypted data above); device: 5 of 5 mounted so, kernel "Save old_data fail" 1 → 0 a start, Wi-Fi online; `nvram_daemon` and `fuelgauged_nvram` themselves not started yet | | |
| `pq-2-2` | picture-quality settings of the display driver | composer: "libpq_cust.so absent"; colours are the driver's defaults | low–medium |
| `ccci_mdinit`, `ccci_fsd`, `ccci_rpcd`, RIL | start the modem | no modem: no calls or data (not built yet, ROADMAP) | later |
| audio, camera, sensors, Bluetooth, GNSS, vibrator (kernel paths built: `power::vibrator`), light, health, power HALs | each block's HAL | blocks Lumen has no client for yet; light/battery/power use kernel-standard files instead | later / by design |
| `aee_aedv*`, loggers (`emdlogger`, `connsyslogger`, `mnld` debug) | the maker's crash and log collectors | nothing | **keep off** (better than Android: less code, nothing collected) |

## 2. What Android's own start script sets up and Lumen does not
Android's `init.rc` (599 set-up lines on this phone) is not run: it is Android's, not the vendor's.
| Missing | Who expects it | Seen | Weight |
|---|---|---|---|
| Control groups: `/dev/cpuset`, `/dev/cpuctl`, `/dev/stune` (top-app, foreground, background, rt…), `/dev/blkio` | the vendor's scripts (`writepid` on 12 services), the maker's scheduler boost, HAL processes (`libprocessgroup`) | kernel: "perf boost for stune group no exist" ×6; composer and allocator: "Failed to find HighPerformance task profile" | **high**: the composer's threads run without the priority Android gives them |
| Service options `priority`, `ioprio`, `writepid`, `rlimit` | vendor scripts: 1, 11, 12, 1 uses (composer: `ioprio rt 4`) | Lumen's reader ignores them | **high**, cheap |
| Scheduler and memory settings (`sched_latency_ns`, `sched_wakeup_granularity_ns`, `dirty_*`, `overcommit_memory`, …) | the kernel as Android tunes it | kernel defaults | medium |
| zram swap (`swapon_all`, left undone) | memory under pressure | no swap; 3.7 of 3.9 GB free today | low now |
| `restorecon`, SELinux labels | SELinux | none loaded (LINEAGE.md gap 2) | DECISION |
| tracing, perf, bootreceiver lines | Android's debugging | nothing | keep off |

## 3. Kernel driver messages worth a look
- Touch: `fts_write: i2c_transfer(write) fail` ×3 with `i2c-0 addr 0x38 ACK error`. Touch works; when they
  happen (sleep? start?) is not known.
- `i2c-1 addr 0x67 ACK error` ×3: device not identified.
- Wi-Fi: `mtsoc1_0_patch_e1_hdr.bin`, `wifi.cfg`, `txpowerctrl.cfg`, `WMT_STEP.cfg` asked for and not on the
  phone at all (so Android cannot give them either): harmless. `rgx.fw.22.87…` likewise; the GPU runs.
- SD slot (`msdc1` command errors): an empty slot being probed.
- `chmod /sys/kernel/debug` refused, writes under read-only `nvdata`/`protect`: Lumen keeps those partitions
  read-only on purpose (never-write list). Android mounts them writable; `nvram_daemon` and the gauge's saved
  data depend on that. **DECISION** before those are started: stay read-only (safe, some calibration state is
  lost at each start) or give the vendor's daemons their writable copy elsewhere.

## 4. What Lumen does better than Android here (keep)
Vendor services run only when asked for and only as the vendor's scripts declare (user, groups, capabilities);
a HAL may register only the names its script declares (seen: a supplicant interface refused); the maker's
loggers and crash collectors never run; no Android process at all (D63).

## 5. Order proposed
1. Service options (`priority`, `ioprio`, `writepid`, `rlimit`) and the control-group tree they name: generic,
   read from the vendor's scripts and the kernel's own list of controllers. Small.
2. The driver helpers Android starts at boot and the kernel waits for or reads from: thermal first, then the
   sleep controller's loader, then calibration (after the DECISION on `nvdata`). This widens D68/D80 (today:
   only helpers the kernel reports waiting for): **DECISION**, asked.
3. Kernel settings Android writes that a vendor kernel is tuned for (scheduler, dirty pages).
4. The i2c messages.

## 6. Done (reference phone)
- **Step 1, 2026-12-19:** the vendor scripts' `priority`, `ioprio`, `writepid` and `rlimit` lines are read and
  applied when a service starts (`vendorrc::script`, `lsys::run_as_tuned`), and the control groups are made
  before the vendor's scripts run (`vendorrc::cgroups`: which, from the kernel's `/proc/cgroups`; the groups,
  Android's base set plus every one the scripts name). On the phone: cpuset (7 groups), cpu (1), schedtune (5);
  the vendor's script lines that now find their files: init 8 -> 13, post-fs-data 245 -> 257, boot 99 -> 107,
  boot_completed 22 -> 33; the kernel's "perf boost for stune group no exist" gone (6 -> 0); the composer
  runs in `cpuset/system-background` with its I/O class, as under Android. Wi-Fi and the screen as before.
  Not done: the HALs' own thread profiles (`libprocessgroup` wants Android's `task_profiles.json` and the
  group list file Android's init writes).

## 7. Phones we do not have: Lineage's repositories as the corpus (D99)
`crates/corpus/lineage-fetch.py` makes a corpus folder per maintained LineageOS device (378 codenames in
Lineage's own list) from its device trees and the maker's files Lineage tracks: start scripts, device rules,
storage tables, HAL lists, HAL programs. `cargo run -p corpus` then runs Lumen's readers over each. These are
source trees placed by rule of thumb, not installed images: no SELinux policy (Lineage builds it), so that
check shows as a gap for them. **Result, 2026-12-19, all 378** (278 Qualcomm, 27 Exynos, 22 Amlogic, 21 Tensor, 18 MediaTek, 12 Tegra):
30 500 services and 84 995 device rules read, **0 warnings, no user or group name unknown**. Gaps shown: the
SELinux policy on all (the source form has none), an empty HAL list on 10 (Lineage ships those HALs' lists
with the HALs it builds), no hardware name or storage table found on 3. This proves the readers take what
those phones' scripts say; it does not prove Lumen starts on them.

## 8. Open design: which helpers start at boot (D113), without names in code
Looked at, not decided. "Every one-shot of the vendor's boot classes" is not safe: on the reference phone that
set holds the modem's starter, and a modem powered up with nothing controlling it is not acceptable. The
vendor's own SELinux policy says what each service may write (thermal: `sysfs_therm`, `proc_mtktz`,
`proc_mtkcooler`; the sleep loader: `spm_device`; calibration: `nvdata_file`, sensor devices; the modem's
starter: `ccci_device`; the loggers: their own log files), so a rule can be read from it: a helper is started
when everything it may write belongs to a hardware block Lumen already runs (thermal, sleep, battery, display).
What is missing is the map from the policy's types to those blocks without naming a maker's types: through the
paths the policy labels (`file_contexts`, `genfscon`) against kernel-standard places.


**Tried on the corpus, 2026-12-19** (`Rules::feeds`, corpus line `helpers`): a service is a thermal helper when
its domain may write a type the policy gives to the kernel's thermal tree itself (`/devices/virtual/thermal`,
`/class/thermal`; a domain that may write all of sysfs is not picked), it is not a HAL and not kept off. On
the 15 phones that ship a policy this names `thermal_manager` on the reference phone and `thermal-engine` on
all 7 Qualcomm phones, nothing on 3 Exynos, Unisoc T612 and one Pixel (their thermal policy is a HAL or in
the kernel). It also names what must not be started by it: Android's own `ueventd` (one phone), a power or
health HAL that declares no interface in its script (Pixel 6, 9), the vendor's shell scripts (2 phones; not
run under D63 anyway). So the rule is not yet enough alone; nothing is started by it on a phone yet.

**Built and on the reference phone, 2026-12-19.** `Rules::driver_half` adds: started in a normal boot (its
class), not a HAL's server by the policy (`halserverdomain`), not a shell by its label, and the file is a
program (ELF), not a script. The corpus then names only thermal daemons (`thermal_manager`; `thermal-engine`
on the 7 Qualcomm phones, where 6 lack the program file in the corpus and the two with vendor scripts cannot be
told apart from scripts there). init starts what the rule names beside the battery's driver half. Device log:
`thermal: the vendor's policy daemon, by its own policy: thermal_manager`, then the kernel takes the vendor's
limits from it (`tscpu_write_atm_setting`, `tscpu_write_ctm`, coolers bound: `tscpu_bind binding OK`), where
before no limit table was loaded. Proven on the reference phone only; a Qualcomm `thermal-engine` (a daemon
that stays and opens sockets) is untested. Open: a service under `/system/vendor/` (older phones) is not yet
taken as the vendor's by init.

**Battery halves, built and on the reference phone, 2026-12-19.** The policy rule now takes the labels from the
real device paths of a kernel class (`/sys/class/thermal`, `/sys/class/power_supply`; `Policy::label_of`). For
the battery it names nothing on the reference phone: the gauge's daemons may only read those files (they talk
to the kernel another way). Second signal, from the scripts: what the vendor starts by name in its `on charger`
blocks is what its charging hardware needs with no Android running; of those, the vendor's own daemons that a
normal boot starts too (`Rules::own_daemon`: not kept off, not a HAL, not a shell, a program on the vendor's
partitions) are started. Device: `fuelgauged` and `fuelgauged_nvram`; with the writable copy (D114) the gauge
saves what it learned (`nvcfg/fg/old_fg_data`) and reads it back after a restart (`GM3_old_data`,
`NVRAM_ready 1`), which it could not before. These daemons do not hold the boot's settling: the script says
`oneshot` of a keeper that stays, and Wi-Fi's service waited for it for good until that was changed.
Corpus (15 phones with a policy): the charging signal names daemons on 2 (the reference phone; one Xiaomi:
`thermal-engine` and its power-off charging program); on Qualcomm phones the chargers' daemons are kept off in
the script and started by name elsewhere, which this rule does not follow. Still open: `nvram_daemon`
(calibration to Wi-Fi, Bluetooth, sensors), gauge daemon "init failed" x4 a start (unchanged).

**Partition lock (D115), built and on the reference phone, 2026-12-19.** 35 partitions held read-only by the
kernel (`nvram`, `proinfo`, `nvdata`, `boot` read back as 1; `userdata` and `super` 0); Lumen's installer
wrote `boot` through it five times, read back identical; Wi-Fi online, no late frame. Not covered yet: the
whole-disk node (`mmcblk0`) stays writable, since on newer kernels a read-only disk makes every partition
read-only (the eMMC boot areas are read-only by the kernel's own default); a card's or USB disk's partitions
are locked too on a phone whose bootloader names no storage controller. `nvram_daemon` is **not started
yet**: the whole-disk node comes first, and no rule read from what the vendor ships picks it without also
picking the modem's starter (both may write the same partitions and files by the policy).
Found on the way: std waits on `/dev/random` before it reads `/dev/urandom` while the kernel's pool fills;
init now makes that node first too (the crash store held an init panic "failed to generate random data:
NotFound" at 1.35 s of unknown date; six starts after the change showed none new). Dev builds mount the
kernel's crash store at `/sys/fs/pstore`.

**Whole-disk nodes, 2026-12-19 (D115).** Installed, a whole disk of the phone's own storage (by the
bootloader's word) gets no device node: device ✅ (`mmcblk0` and its boot areas are gone from `/dev/block`,
304 nodes instead of 308, the phone starts, Wi-Fi online). A phone whose bootloader names no storage keeps
those nodes. `nvram_daemon` run once by hand through the bridge with all of this in place: exit 0, reports
ready, reads the Wi-Fi, Bluetooth and ADC calibration files, writes only into the copy, and `nvram`,
`proinfo`, `nvdata` read back read-only after it. It is not started at boot: the rule for that is with the
maintainer.

## 9. Every maker program that runs on the reference phone, and why (D116)
Read from the phone, 2026-12-19 (unlocked, Wi-Fi on, home screen). "Own code?" is an estimate, not yet
checked against sources.

| Program | Runs | Need it serves | Own code instead? |
|---|---|---|---|
| `fuelgauged` | always | the kernel's gauge driver waits for it (charge %) | no: the gauge's algorithm is in it, closed |
| ~~`fuelgauged_nvram`~~ | **no longer started** (2026-12-20) | hands the gauge a factory calibration value | not replaced: it did nothing on Lumen, see below |
| ~~`thermal_manager`~~ | **no longer run** (2026-12-19) | loads the maker's temperature limits into the kernel | **done**: `power::thermal_table`, see below |
| ~~`wmt_loader`~~ | **no longer run** (2026-12-20) | starts the Wi-Fi/Bluetooth chip's driver | **done**: `init/connsys.rs`, see below |
| ~~`wmt_launcher`~~ | **no longer run** (2026-12-20) | hands the chip its firmware at its first power-on | **done**: `init/connsys.rs` (`feed`), see below |
| ~~`wlan_assistant`~~ | **no longer run** (2026-12-20) | hands Wi-Fi calibration to the driver | **done**: `init/connsys.rs` (`calibrate`), see below |
| keymaster HAL | always | the chip key that guards the PIN (D111) | no: talks to the trusted side |
| allocator, composer HALs | always | the screen | no (closed), until a mainline display path |
| Wi-Fi HAL, `wpa_supplicant` | while Wi-Fi is on | Wi-Fi | `wpa_supplicant` is open source; the HAL perhaps |
| `nvram_daemon` | **not started** | Bluetooth and sensor calibration (Wi-Fi works without it) | to be looked at first, before running it |

Next under D116: take the short-lived ones first (`thermal_manager`, `wmt_loader`), read what they do from the
open kernel side and Lineage's trees, and replace each with Lumen's own code where that is proven equal.

**Least privilege for what still runs (D116), built and on the reference phone, 2026-12-19.** A maker service
that is not root and has no `capabilities` line in its script can now never hold more than its own program
file grants (its `security.capability` attribute, read before the start; the bounding set is cut to it).
Attacker stopped: one who has taken over such a daemon and runs another program whose file grants
capabilities. Read from the phone (`/proc/<pid>/status`): `fuelgauged`, `wmt_launcher`, `wlan_assistant` and
the keymaster service run as their own users with no capability and an empty bounding set (it was all 38
before); composer and allocator hold one (`sys_nice`), the Wi-Fi service three. Wi-Fi online, no late frame.
Not covered: a service its script starts as root (`wpa_supplicant` starts as root and lowers itself; its
bounding set is still full), and the root one-shots (`thermal_manager`): those are the first to replace.

**`thermal_manager` replaced by Lumen's own loader (D116), reference phone, 2026-12-19.** The maker's table
(`/vendor/etc/.tp/thermal.conf`) is plain text behind a fixed letter shift (each character moved up by its
place in the line, counted in tens): pairs of a kernel file and the words to write to it. `power::thermal_table`
decodes it and writes each pair, only to a file that exists directly in `/proc/driver/thermal`,
`/proc/mtkcooler` or `/proc/mtktz`, only plain text, nothing ever created (tests: the phone's real lines, a
table that names `/etc/passwd`, `..`, a sub-directory, control bytes, junk). The maker's program ran as root
with every capability and loaded a closed library; it is not started when Lumen loaded the table.
Proof: all 48 files the table names were read back after the maker's program (twice) and after Lumen's loader.
Between the two maker runs only live temperatures differ; after Lumen's loader the same, plus one value the
kernel works out itself from an input of 0 (`M cpu` 1309 instead of 1207; the kernel log shows the same input
line, `tscpu_write_atm_setting input 0 2000 10 15 1 685 0 280 0`). 35 settings written; the 3 files the
kernel does not have are the same 3 the maker's program could not write. Wi-Fi online, no late frame.
Other MediaTek phones: untested; a phone without the table or the directories is left as it was (its thermal
daemon, if the policy names one, is started as before).

**`wmt_loader` replaced by Lumen's own calls (D116), reference phone, 2026-12-20.** What the maker's program
does was read from its 15 KB of code and from the kernel's log of its calls: on the detect device
(`/dev/wmtdetect`) ask which chip the processor carries, set it, clean up the detect driver, start the chip's
driver; then report the chip (`persist.vendor.connsys.chipid`) and "ready" (`vendor.connsys.driver.ready`).
`init/connsys.rs` makes the same four calls (14 to 19 ms) and init reports the two properties as the maker's
program would, so the vendor's blocks that wait for "ready" run as before (4 blocks, 6 steps: the Wi-Fi,
Bluetooth, GPS and FM drivers). Which service is the maker's loader is read from the vendor's policy (the
one-shot allowed to write that device node); it is held until Lumen's calls end and not run when they did.
Two things the first tries showed: the device's node exists only once the loop has handled its event (the
loader is held until then, no retry), and the driver's start asks for a firmware file that this same loop
must answer (the calls run on a thread; done on the loop they took 61 s, the kernel's firmware time-out).
Proof: 3 starts of 3 with the driver up through Lumen, `wmt_loader` never run, Wi-Fi connected, no late
frame. Not covered: a phone with a separate combo chip (the kernel then names no chip in the processor):
there the maker's program runs as before; no such phone has been tried. Bluetooth, GPS and FM themselves are
not used by Lumen yet, so only their drivers' loading is seen, not their working.

**`wmt_launcher` replaced by Lumen's own hand-over (D116), reference phone, 2026-12-20.** An earlier note here
said the kernel needs this program's open device as a sign of life. That was wrong: the kernel's close does
nothing; it was the maker's program itself that told the kernel "I may be killed" when it was stopped.
- What the job is, from the open kernel side of this driver (`connectivity/common/common_main`: `wmt_dev.c`,
  `wmt_ctrl.c`, `wmt_ic_soc.c`, read in a kernel tree of a sister processor, not this phone's own): on
  `/dev/stpwmt` set the transport, power the chip on once, and during that first power-on answer two
  questions of the kernel, "which ROM patches" and "which patches", each with file names and addresses. The
  kernel keeps the answers and asks only while it has none. So nothing has to stay running.
- Example and proof by others: an open launcher for this chip family (`wmt-pyloader`) does the same calls
  with the same records; the maker's own values were traced on the phone (`systrace --calls`: transport 0x23,
  power request 2).
- Lumen's hand-over (`connsys::feed`, on a thread of init, about 1.3 s, most of it the chip's power-on):
  the files are picked from their own heads (the firmware version the kernel reports for the chip, the part
  or order each file names), not from a table of chips. Two files for one part (firmware of several chips in
  one folder) is not guessed: the answer is "fail" and the maker's program runs. The power request is read
  from the maker's command line in the vendor's script. Which service is the maker's feeder is read from the
  vendor's policy (the daemon allowed to write that device node); it is held and not run when Lumen's
  hand-over succeeded. Wi-Fi's service waits only until the hand-over is listening.
- Proof: 4 starts of 4, kernel log equal to the maker's run (the same three ROM patches at the same offsets
  0x80000, 0x140000 and 0, "patch dwn ok"), Wi-Fi connected, no late frame, no feeder process afterwards,
  no kernel question left unanswered. The safety net was run once on purpose (Lumen's answer made to fail):
  the maker's program started and the chip came up 4 s later.
- Not covered: the maker's program also wrote the firmware's versions into four properties (read on this
  phone only by itself and a factory-test tool) and could dump the chip's debug log on the kernel's request;
  Lumen does neither. A chip reset after a firmware crash was not tried (by the kernel source it asks no new
  question). Only this one phone ran it; phones with a separate combo chip keep the maker's programs.

**`wlan_assistant` replaced by one write of Lumen's own (D116), reference phone, 2026-12-20.** LineageOS
publishes an open version of this helper (`android_hardware_mediatek/wlan/wlan_assistant`); the maker's own,
traced on the phone, does the same: read the radio's calibration file (`WIFI` in the calibration folder, or
the name a small file gives), drop its 2 checksum bytes, write it behind the command `WR-BUF:NVRAM` to the
Wi-Fi driver's control device, report "ready". `connsys::calibrate` does that once, on a thread (2.6 ms), and
init reports "ready" as the helper would. The helper is told from the vendor's policy (a daemon of the
vendor's own, no HAL, allowed to write that device node). A file that is no calibration (size not whole
blocks), a name that leaves the folder or an unreadable address file is not sent: the maker's helper runs.
Proof: 3 starts of 3, the kernel logs the same write (2060 bytes, 2048 taken), Wi-Fi connected, no late
frame, no helper process. Not covered: the maker's helper stays running to send the file again when it
changes; nothing on Lumen changes it today, and when something does (the calibration keeper, if it is ever
started) this must be revisited. The fallback to the maker's helper is tested on the PC only.

**`fuelgauged_nvram` is no longer started (D116), reference phone, 2026-12-20.** Earlier notes here called it
the keeper of what the gauge learned. That was wrong: the gauge's learned data is kept by `fuelgauged`
itself. Read from this program's own texts and its log: it waits (35 s) for the calibration keeper
(`nvram_daemon`) to report ready, then reads one factory value (the gauge's current-meter tuning) through
the keeper's library and hands it to the kernel. Lumen does not run the keeper, so on every start it waited,
logged "open fd failed / init failed" and ended; the phone's calibration folder holds no gauge file either.
It was the only program Lumen started for being named in the vendor's charging-only script; that rule is
removed (D116: being started on Android is no reason). Proof: battery level and state read the same before
and after, its failure lines are gone (they were the "init failed" lines noted under the gauge), Wi-Fi
connected, no late frame. Not covered: whether this phone's gauge would be more exact with that factory
value; that belongs to the study of the calibration keeper.

**Root-started maker programs are held to their policy's capabilities (D116), reference phone, 2026-12-20.**
A maker service that starts as root with no `capabilities` line kept every capability in its bounding set.
The vendor's own policy says which capabilities each program may use (on Android the kernel refuses any
other), so Lumen reads those (`Policy::capabilities`: the domain's rules and its attributes'; a domain the
policy marks permissive is left alone) and cuts the bounding set to them before the program starts. Read
from the phone: the supplicant, the one such program running, went from all 38 to 4 (network admin, raw
sockets, change user, change group: `CapBnd 0x30c0`), and still drops to its own user holding 2. Wi-Fi
connected, no late frame. With this every maker program running holds a bounded set: gauge and keymaster
none, graphics one, Wi-Fi HAL three, supplicant four. Not covered: a root-started program whose policy is
wider than it needs keeps that width; phones other than this one.

**The calibration keeper (`nvram_daemon`) stays off; the maker-program list is closed for the reference
phone (D116), 2026-12-20.** Read from its texts and from the one run by hand (2026-12-19): it runs as root,
restores the calibration folder from the backup inside the `nvram` partition when files are missing, makes
default records (product info, Wi-Fi), hands one converter calibration to the kernel, and reports "ready".
On Lumen today nothing waits for that report any more (its two waiters are gone: the Wi-Fi calibration is
Lumen's own write, the gauge's helper is not started), and the folder already holds its files (Wi-Fi,
Bluetooth address, GPS). So it is not started and nothing of it is rebuilt. Known gap, untested: a phone
whose calibration folder is empty (wiped) has no Wi-Fi calibration for Lumen to send; then the maker's
helper runs and waits for a keeper that never comes, and Wi-Fi stays off. Restoring from the backup would
be a reader of the `nvram` partition's format, to be written only when such a phone is at hand.
What still runs of the maker's, and why: the gauge (`fuelgauged`: the kernel's gauge driver waits for its
closed algorithm), the supplicant (the maker's build of the open hostap; Wi-Fi sign-in cryptography is
never Lumen's own, D16) and four HALs (graphics ×2, keymaster, Wi-Fi), each with a capped capability set.

