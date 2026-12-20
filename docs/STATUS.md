# Status (≤ 40 lines of ≤ 120 characters, newest only; history: HISTORY.md, tasks/, DRIVERS.md, AUDIT.md)

**Updated:** 2026-12-20 · **Milestone:** M4 phone basics (M3 apps core done) · Decisions D1–D120
## What runs today (reference phone only, unless a line says otherwise)
- Lumen is installed on `boot`: own PID 1, PIN screen, lock, home, Settings, 7 apps, Wi-Fi, battery, sleep.
- Renderer, toolkit, app sandbox, `.lum` apps, encrypted `/data`, PIN guard, developer mode: built, on device.
- 0 late frames in the measured runs (docs/SPEED.md, BENCH.md).
- Corpus: 393 phones, 378 Lineage devices read by Lumen's readers, 0 warnings. No second phone has run it.
## Done 2026-12-20: as few maker programs as possible (D116, docs/DRIVERS.md section 9)
- No longer run: thermal table loader, `wmt_loader`, `wmt_launcher`, `wlan_assistant` (Lumen's code does their
  jobs, each falls back to the maker's), `fuelgauged_nvram` (it only waited for a keeper Lumen does not run).
- Still run: `fuelgauged`, the supplicant, 4 HALs (graphics ×2, keymaster, Wi-Fi). None can hold more
  capabilities than its file grants or, started as root, than the vendor's policy allows it (D116).
- Never started: `nvram_daemon` (job read: nothing on Lumen needs it; gap: a wiped calibration folder).
## Done 2026-12-20: debugging over Wi-Fi (D62 (3) built, D118)
- `LUM_NET=<phone's address> lum …`: an encrypted session (X25519 + ML-KEM-768, sealed records), the PC's
  approved key signed into it; `cargo xtask install` and the MCP tools (`LUM_NET_FILE`) run over it.
  A debug image can run without a PIN (D118; `.private/no-pin`): the phone returns on Wi-Fi by itself.
## Next, in order
1. The code audit (docs/AUDIT.md, "Audit 2026-12-20"): A1 to A33 fixed.
   S1 to S14 read and found sound (S14: the installer); A34–A36: `glow`, `render`, `ui`, `text` under the
   no-panic lints. Open: O5, O8.
2. W2 (D120): asleep, the radio passes on only this phone's packets (built; reference phone: Wi-Fi wakes
   down from about 40 to 3 per 100 s, on the charger). Lease counts sleep. Left: count off the charger, second phone.
## Watch (seen, cause not found)
- `bootreason=kernel_panic` after a clean restart. pstore shows one old init panic ("failed to generate random
  data") at every boot, byte for byte the same over 3 boots and after its file was deleted: stale, not new.
- Thermal: kernel-computed `M cpu` 1309 with Lumen's loader, 1207 with the maker's, same input line.
- A phone whose bootloader names no storage would get its SD-card partitions locked (D115): untested.
- Init does not accept service paths under `/system/vendor/`.
- `xtask run shell -- --script` runs as root; init's lock answers only the shell's uid: such benches stop locked.
## How to test
- `cargo xtask check` must print `check: ok` (read its exit status, never through a pipe).
- Promote: `cargo xtask install` (writes `boot`, keeps a backup, restarts the phone). Then `lum pin`,
  unless the phone runs without one. Over Wi-Fi: set `LUM_NET` (address in `.private/phone-ip`).
- Test slot: `cargo xtask image && cargo xtask flash-recovery --boot`. Way back: Vol Up + Power → fastboot.
- After each start set the backlight to 40. One bridge client at a time.
## Open questions for the maintainer
- One used phone per chip family (Qualcomm, Exynos, Tensor, Unisoc) would prove the real drivers.
- S1 bootloader part: decision still open.
