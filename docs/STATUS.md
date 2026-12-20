# Status (≤ 40 lines of ≤ 120 characters, newest only; history: HISTORY.md, tasks/, DRIVERS.md, AUDIT.md)

**Updated:** 2026-12-20 · **Milestone:** M4 phone basics (M3 apps core done) · Decisions D1–D116
## What runs today (reference phone only, unless a line says otherwise)
- Lumen is installed on `boot`: own PID 1, PIN screen, lock, home, Settings, 7 apps, Wi-Fi, battery, sleep.
- Renderer, toolkit, app sandbox, `.lum` apps, encrypted `/data`, PIN guard, developer mode: built, on device.
- 0 late frames in the measured runs (docs/SPEED.md, BENCH.md).
- Corpus: 393 phones, 378 Lineage devices read by Lumen's readers, 0 warnings. No second phone has run it.
## Done 2026-12-20: as few maker programs as possible (D116, docs/DRIVERS.md section 9)
- No longer run: the thermal table loader, the connectivity chip's loader (`wmt_loader`), its firmware
  feeder (`wmt_launcher`) and the Wi-Fi calibration helper (`wlan_assistant`). Lumen's own code does their
  jobs; each falls back to the maker's program.
- No longer started: `fuelgauged_nvram` (it only waited for the calibration keeper Lumen does not run).
- Still run: `fuelgauged`, the supplicant, 4 HALs (graphics ×2, keymaster, Wi-Fi). None can hold more
  capabilities than its file grants or, started as root, than the vendor's policy allows it (D116).
- Never started: `nvram_daemon` (job read: nothing on Lumen needs it; gap: a wiped calibration folder).
- Vendor data is a writable copy over read-only partitions (D114); 35 partitions are locked (D115).
## Next, in order
1. Asked by the maintainer 2026-12-20: an audit of all core systems, everything firmware-related most
   thoroughly (chip start, firmware hand-over and serving, calibration, thermal table, locks). Begun:
   plain-file opens (`lsys::open_plain`). Findings go to docs/AUDIT.md.
2. The calibration path's folders are not walked link-free yet (only the last part is checked).
3. Asked 2026-12-20, after the audit and its fixes: debugging (`lum`) over Wi-Fi; the security shape of
   a bridge reachable from the network is put to the maintainer first.
4. Open speed items: SHA-2/Argon2, text layout. Text shaping (D31 (3)). Keymaster `KeyGuard` (A2 step 3).
## Watch (seen, cause not found)
- `bootreason=kernel_panic` after a clean restart.
- Thermal: kernel-computed `M cpu` 1309 with Lumen's loader, 1207 with the maker's, same input line.
- A stale, undated init panic in pstore ("failed to generate random data"); six later starts were normal.
- A phone whose bootloader names no storage would get its SD-card partitions locked (D115): untested.
- Init does not accept service paths under `/system/vendor/`.
## How to test
- `cargo xtask check` must print `check: ok` (read its exit status, never through a pipe).
- Promote: `cargo xtask install` (writes `boot`, keeps a backup, restarts the phone). Then `lum pin`.
- Test slot: `cargo xtask image && cargo xtask flash-recovery --boot`. Way back: Vol Up + Power → fastboot.
- After each start set the backlight to 40. One USB client at a time.
## Open questions for the maintainer
- One used phone per chip family (Qualcomm, Exynos, Tensor, Unisoc) would prove the real drivers.
- S1 bootloader part: decision still open.
