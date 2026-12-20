# Status (≤ 40 lines of ≤ 120 characters, newest only; history: HISTORY.md, tasks/, DRIVERS.md, AUDIT.md)

**Updated:** 2026-12-20 · **Milestone:** M4 phone basics (M3 apps core done) · Decisions D1–D120
## What runs today (reference phone only, unless a line says otherwise)
- Lumen is installed on `boot`: own PID 1, PIN screen, lock, home, Settings, 7 apps, Wi-Fi, battery, sleep.
- Renderer, toolkit, app sandbox, `.lum` apps, encrypted `/data`, PIN guard, developer mode: built, on device.
- 0 late frames in the measured runs (docs/SPEED.md, BENCH.md).
- Corpus: 393 phones, 378 Lineage devices read by Lumen's readers, 0 warnings. No second phone has run it.
## Done 2026-12-20: as few maker programs as possible (D116, docs/DRIVERS.md section 9)
- No longer run: thermal table loader, `wmt_loader`, `wmt_launcher`, `wlan_assistant` (Lumen does their jobs,
  falling back to the maker's), `fuelgauged_nvram`; never started: `nvram_daemon` (gap: wiped calibration).
- Still run: `fuelgauged`, the supplicant, 4 HALs, each held to its file's capabilities and vendor policy (D116).
## Done 2026-12-20: debugging over Wi-Fi (D62 (3) built, D118)
- `LUM_NET=<address> lum …`: encrypted session (X25519 + ML-KEM-768), the PC's approved key signed into it;
  `xtask install` and the MCP tools (`LUM_NET_FILE`) use it. Debug image may run without a PIN (D118).
## Next, in order
1. Code audit (docs/AUDIT.md, "Audit 2026-12-20"): S1 to S14 read (S14: the installer), A1 to A36 fixed
   (A34–A36: `glow`, `render`, `ui`, `text` under the no-panic lints). Open: O5, O8.
2. W2 (D120): asleep, the radio passes on only this phone's packets (reference phone, on the charger: Wi-Fi
   wakes 40 → 3 per 100 s). Left: off the charger, second phone. Seen 12-20: screen off, no answer (not even
   ARP) for 8+ min, until the power key; `wifid events` now records the link and filter for the next time.
3. H1 Phone health: checked start read from the bootloader (weak: unlocked) and the maker's patch level shown
   (12-20, reference phone). Next there: a home tile, `lum health`.
4. I8 try notice: built (init's `try` line, home countdown, Settings without PIN), PC shots, tests. Device shot
   and frame log need a USB cable: a try never opens `/data`, so it has no Wi-Fi to reach it by.
## Watch (seen, cause not found)
- `bootreason=kernel_panic` after a clean restart; pstore's one init panic record is stale (same over 3 boots).
- A phone whose bootloader names no storage would get its SD-card partitions locked (D115): untested.
- Thermal: kernel-computed `M cpu` 1309 with Lumen's loader, 1207 with the maker's, same input line.
- Init does not accept service paths under `/system/vendor/`.
- `xtask run shell` beside the installed shell gets no composer (error 6): fbdev CPU path, its numbers mean nothing.
## How to test
- `cargo xtask check` must print `check: ok` (read its exit status, never through a pipe).
- Promote: `cargo xtask install` (writes `boot`, keeps a backup, restarts the phone). Then `lum pin`,
  unless the phone runs without one. Over Wi-Fi: set `LUM_NET` (address in `.private/phone-ip`).
- Test slot: `cargo xtask image && cargo xtask flash-recovery --boot`. Way back: Vol Up + Power → fastboot.
- After each start set the backlight to 40. One bridge client at a time.
## Open questions for the maintainer
- One used phone per chip family (Qualcomm, Exynos, Tensor, Unisoc) would prove the real drivers.
- S1 bootloader part: decision still open.
