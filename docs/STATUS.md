# Status (≤ 40 lines of ≤ 120 characters, newest only; history: HISTORY.md, tasks/, DRIVERS.md, AUDIT.md)

**Updated:** 2026-12-21 · **Milestone:** M4 phone basics (M3 apps core done) · Decisions D1–D137
## What runs today (reference phone only, unless a line says otherwise)
- Lumen is installed on `boot`: own PID 1, PIN screen, lock, home, Settings, 7 apps, Wi-Fi, battery, sleep.
- Renderer, toolkit, app sandbox, `.lum` apps, encrypted `/data`, PIN guard, developer mode: built, on device.
- 0 late frames in the measured runs (docs/SPEED.md, BENCH.md "X1"); a panel's uneven slow reports evened (D137).
- Corpus: 393 phones, 378 Lineage devices read by Lumen's readers, 0 warnings. No second phone has run it.
## Decided 2026-12-20: the new look and SDK, "living light" (D121–D128, tasks/V1.md)
- Glass and one light for every app, one-space navigation with morphs, home cards + library, living type,
  haptics/sound tokens, colour from the sun; declarative SDK with live reload, four signature parts.
- Built, on the phone: living glass (2.5 ms GPU per sky step), light from the tilt (D130), new home (Today card,
  search, library), quick settings (D131), living type (step 2), one space begun (step 3: windows and Settings
  grow out of their tiles), feel (step 6: motor; LED class), sky by the sun, city picked in Settings (D138, host proof).
## Next, in order
1. **X1 done** (docs/tasks/X1.md): the felt lag was latency. Touch to glass 36.5 → 28–32 ms, 0 late frames in
   37 gesture runs; the quick panel is ready before the pull (D133); glass keeps its lit edge in a fade. Next: V1.
2. V1 step 1 built (glass, rim, shadows by one light, tier by fence-measured GPU time, tilt host shot); glass in
   apps comes with the SDK (step 5). Next: step 3 rest (switcher: needs D96), cards, steps 5, 7, 8.
3. W2 (D120): asleep, the radio passes on only this phone's packets (reference phone, on the charger: Wi-Fi
   wakes 40 → 3 per 100 s). Left: off the charger, second phone. Seen 12-20: screen off, no answer (not even
   ARP) for 8+ min, until the power key; `wifid events` records it. A phone being debugged stays awake (D135).
4. H1 Phone health: checked start read from the bootloader (weak: unlocked) and the maker's patch level shown
   (12-20, reference phone). Next: `lum health`; its home tile becomes a card (D123).
5. D134: NEON glyphs 2.3x, icons 1.4x, light 1.3x, sky 1.2x: `crates/*/src/neon/*.S`, tested as arm64, audited.
## Watch (seen, cause not found)
- `bootreason=kernel_panic` after a clean restart; pstore's one init panic record is stale (same over 3 boots).
- A phone whose bootloader names no storage would get its SD-card partitions locked (D115): untested.
- Thermal: kernel-computed `M cpu` 1309 with Lumen's loader, 1207 with the maker's, same input line.
- Init does not accept service paths under `/system/vendor/`.
- `xtask run shell` beside the installed shell gets no composer (error 6): fbdev path; GPU time compares, pacing not.
## How to test
- `cargo xtask check` must print `check: ok` (read its exit status, never through a pipe). `cargo xtask home`.
- Promote: `cargo xtask install` (writes `boot`, keeps a backup, restarts the phone). Then `lum pin`,
  unless the phone runs without one. Over Wi-Fi: set `LUM_NET` (address in `.private/phone-ip`).
- Test slot: `cargo xtask image && cargo xtask flash-recovery --boot`. Way back: Vol Up + Power → fastboot.
- After each start set the backlight to 40. One bridge client at a time.
## Open questions for the maintainer
- One used phone per chip family (Qualcomm, Exynos, Tensor, Unisoc) would prove the real drivers.
- S1 bootloader part: decision still open.
