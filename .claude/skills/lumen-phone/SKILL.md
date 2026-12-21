---
name: lumen-phone
description: How to check Lumen work on the reference phone - reach it (Wi-Fi or USB), install a build to boot, run a test image on recovery, wait for it to come back, take logs and screenshots, and stay inside the device-safety rules. Use before any step that pushes, installs, flashes, reboots or reads from the phone, or when a phone_* MCP tool or `lum` call fails.
---

# Working with the reference phone

The reference phone is one of a kind. These steps are the proven way to use it; CLAUDE.md "Device safety" is law.

## Reaching it
- **MCP tools** (`phone_info`, `phone_run`, `phone_screenshot`, `phone_tap`…, server `lumen` in `.mcp.json`): they go over Wi-Fi
  when `.private/phone-ip` holds the address (`LUM_NET_FILE`), else over USB. Use them for quick looks.
- **CLI**: `LUM_NET=$(cat .private/phone-ip) target/debug/lum <cmd>` (or `LUM_NET_FILE=.private/phone-ip`).
  Wrap every call in `timeout` (20 s for a request; installs longer): the link can be weak.
- Never print the phone's address: pipe output through `sed -E 's/[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+/x.x.x.x/g'`.
- One bridge client at a time; one device job at a time.

## Is it up?
Poll a real condition, never a fixed sleep: `timeout 10 lum info | grep -q native=true` in a loop (Wi-Fi is
back about 20 s after a restart). Over USB: watch `lsusb` for `1d6b:0104` to go and come back.

## Installing a build (no asking needed; say what is written)
1. `cargo xtask check` must print `check: ok` (read its exit status, not through a pipe). Changes to init,
   storage, Wi-Fi or `lumd` also run on the virtual phone through that check: a build that does not boot or
   join Wi-Fi leaves a cable-less phone unreachable.
2. `cargo xtask install` (with `LUM_NET` set): writes `boot`, keeps a backup, restarts. The line must say
   "written whole".
3. Wait (above). Then the PIN, unless `.private/no-pin` exists (debug image without PIN, D118): `lum pin`.
4. Set the backlight low: `lum write /sys/class/leds/lcd-backlight/brightness 40`; restart the shell if it
   started at full light (it takes the level it finds as its "bright").

## Test image (the slot that changes nothing on `boot`)
`cargo xtask image && cargo xtask flash-recovery --boot`. Read what you need, then reboot back yourself
(`phone_reboot`): never sit out the test image's timer. Way back if all fails: Vol Up + Power, fastboot.

## Looking
- Screenshot: `phone_screenshot` / `lum shot docs/screenshots/<name>.png` (proof goes in docs/screenshots/).
  Check layout, touch targets of at least 48 px, motion.
- Logs: `phone_logs` / `lum run dmesg`. The kernel ring holds only about 25 s when idle (a maker's audio-clock
  line floods it): read right after the event.
- Input: `lum tap`, `swipe` (add `fits` for a slow finger as a cheap panel reports it), `key`, `input --recent 5`. Settings closes with its Done button (top right), not
  the back key.
- A second shell from the bridge (`cargo xtask run shell -- …`) runs as root: init's lock does not answer it, so
  it stays at the lock screen; on exit it leaves the backlight at 255 and screenshots stale. Afterwards set
  the backlight to 40 and restart the service shell (`lum run kill <shell pid>`; init starts it again).

## Never
- Write any partition outside CLAUDE.md's list (`boot`, `recovery`, `super`/`system`, `userdata`, `logo`;
  `init_boot` where present; the first 32 bytes of `misc`/`para` to clear a recovery command). Never
  preloader, lk, nvram, nvdata, persist, proinfo, seccfg, md1img, `vendor_boot`. The stock backup is read-only.
- Run any Android program on the phone, debugging included (D63): no `/system/bin/sh`, no toybox.
- Write the phone's address, Wi-Fi names or anything personal into the repo or a screenshot.

## When a tool is missing
If a check needs something `lum` or its MCP server cannot do, add it to `crates/lum` (CLI in `main.rs`, tool
in `mcp.rs`) as part of the task, and add the line here.
