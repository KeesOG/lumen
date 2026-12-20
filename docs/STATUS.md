# Status (≤ 40 lines of ≤ 120 characters, newest only; history: HISTORY.md, tasks/, DRIVERS.md, AUDIT.md)

**Updated:** 2026-12-20 · **Milestone:** M4 phone basics (M3 apps core done) · Decisions D1–D119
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
## Done 2026-12-20: debugging over Wi-Fi (D62 (3) built, D118)
- `LUM_NET=<phone's address> lum …`: an encrypted session (X25519 + ML-KEM-768, sealed records), the PC's
  approved key signed into it. Commands, files, screenshots and `cargo xtask install` run over it.
- A debug image can run without a PIN (D118; `.private/no-pin`): the phone returns on Wi-Fi by itself.
## Next, in order
1. The code audit (docs/AUDIT.md, "Audit 2026-12-20"): init, the Wi-Fi daemon and the bridge are read,
   28 findings fixed. Next to read: render/gles, shell/ui, bootimg/installer, the rest of the PIN code.
2. Wi-Fi and sleep (AUDIT O8, ask first): asleep the phone is woken by every broadcast and loses its link.
   A debug image stays awake while its network bridge listens. Then: speed items, text shaping (D31 (3)).
## Watch (seen, cause not found)
- `bootreason=kernel_panic` after a clean restart.
- Thermal: kernel-computed `M cpu` 1309 with Lumen's loader, 1207 with the maker's, same input line.
- A stale, undated init panic in pstore ("failed to generate random data"); six later starts were normal.
- A phone whose bootloader names no storage would get its SD-card partitions locked (D115): untested.
- Init does not accept service paths under `/system/vendor/`.
## How to test
- `cargo xtask check` must print `check: ok` (read its exit status, never through a pipe).
- Promote: `cargo xtask install` (writes `boot`, keeps a backup, restarts the phone). Then `lum pin`,
  unless the phone runs without one. Over Wi-Fi: set `LUM_NET` (address in `.private/phone-ip`).
- Test slot: `cargo xtask image && cargo xtask flash-recovery --boot`. Way back: Vol Up + Power → fastboot.
- After each start set the backlight to 40. One bridge client at a time.
## Open questions for the maintainer
- One used phone per chip family (Qualcomm, Exynos, Tensor, Unisoc) would prove the real drivers.
- S1 bootloader part: decision still open.
