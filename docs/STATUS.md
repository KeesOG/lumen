# Status (≤ 40 lines, newest only)

**Updated:** 2026-12-19 · **Milestone:** M4 phone basics (M3 apps core done)
## Done
- Design: DECISIONS.md D1–D104 (D68: always the best way; D78: Android names only in the vendor edge). Workspace, `xtask`, profile `s25clone`.
- **Lumen boots natively** from the `recovery` partition: own PID 1 `lumen-init` (up 34 ms after the kernel,
  /dev from sysfs, BCB clear, splash on fbdev), own bridge `lumd` over USB FunctionFS; `lum` on the PC: info,
  run, push/pull, logs, shot, flash, reboot, `lum mcp`. Input (D27) `lum tap/swipe/key/input`. tasks/M2.md.
- **G1.2 B (installed boot)**: own binder + `hwsm`, vendor HALs on demand from the vendor's scripts (their
  user/groups/caps) in 80–106 ms, node owners from ueventd rules. B4: zero-copy scan-out, 59.6 fps (BENCH.md).
## How to test natively
**Lumen is installed on `boot`** (2026-12-19, audit fixes F24–F35 build, key wrap `pinkey` v2: older boot backups cannot open /data; boot PIN screen asks only the PIN, test PIN **1234**, `lum pin` types it; the shell starts by itself as uid 8005 with the lock screen on every wake (pad keys at y 954/1087/1220/1353, x 196/360/524) and Settings (Change PIN, developer mode: off every boot, on in Settings with the PIN); boot logo on `logo` (D73); D39–D41 own uids + seccomp, dm-verity, signed; previous boot: see `ls -t .private/backup/boot-lum-*`; signing key .private/keys/image.key).
Test a change: `cargo xtask image && cargo xtask flash-recovery --boot` (recovery = test slot), then
`lum info`; reboot back yourself when done (600 s timer is only a net). Promote: `cargo xtask install`. Way back:
Vol Up + Power → fastboot. Pushed shell: image `--conf shell=`, `lum detach /tmp/shell.log /tmp/lumen/shell`.
## Next
- **G2 renderer** ✅ (D30). **G3 toolkit** (D32) ✅; open: minute repaint in a fade; next: text shaping (D31 (3)). G3.md.
- **M3 apps (D49)**: A1 ✅ sandboxed app process, generated app protocol (`cargo xtask gen`), retained tree in the
  shell, C ABI `lumenc` + lumen.h, Rust SDK, a C app (`xtask sdk-c`); 0 late frames. tasks/A1.md.
- **A2 storage (D50–D53)** ✅ own ext4 formatter; userdata = Lumen header + dm-crypt AES-256-XTS (KAT, D52; vold
  routing, D53) + ext4 at /data. Keymaster `KeyGuard` (A2 step 3) later. **S1 lockdown (D55–D62)** ✅ kmod
  `lumen_hacc` (1 guess = 1.69 s), boot PIN screen (`lum pin`), wrong-PIN limit, developer mode (switch on the PIN
  screen, approve computers on the phone, `lum key`, `lum --auth`; since D87 on in Settings). S1 bootloader part: open open decision.
- **A3 `.lum` (D54)** ✅ `appd` installs signed verity apps. **A4 handles (D40, D64)** ✅ data folder, picker grants.
  **A5 own surface (D9, D65, D66)** ✅ zero-copy dma-buf pair, bounce 0 late. Apps in `apps/` (7).
- **M4 B1 battery (D67)** ✅ power_supply, vendor gauge daemon (D68), status bar; (D70) dim, sleep, suspend; `lum
  detach`. (D71) clean power-off/restart through init, empty notice, power menu (hold Power), `lum poweroff`.
  Watch: USB bridge hung twice after restart; bootreason reads `kernel_panic` after our clean restart. B1.md.
- **L1 look (D72–D75)** ✅: charging screen, splash blooming from the boot logo's seed, live GPU home sky (9 ms a
  step, 0 late), boot logo (`cargo xtask logo`, MediaTek). Watch: a rare single late frame, sky or not. L1.md.
- **W1 Wi-Fi (D76–D81)**: 1a–1d ✅ wifid service (D80), icon, list, `lum wifi`; step 2 ✅ shell keyboard + password
  sheet (D81, toolkit `on_hold`, 0 late frames typing); real join ✅ (a home network, DHCP; rejoin loop fixed).
  D83 ✅ shell is an init service (uid 8005, measured syscalls, granted GPU/input groups + light/sleep/floor files,
  power/wifid/appd accept its uid). Watch: restart ~2 min after PIN (not seen 2026-12-18). Backlight ~40.
- **L2 (D84–D87)** ✅ home, lock, Settings, icons (`lumicon`, `xtask app`); apps Calculator, Phone, Messages. L2.md. Next (D89): app typing (system field + raw keys), raw touch + full screen, widgets, GPU (GLES) in apps.
- **Audit 2026-12-18/19** (AUDIT.md top, D90–D98): F24 two-slot mounts (host only), F25 PIN guard without a chip key
  (S12; host only, no such phone here), F26 lock held by init (FL1 ✅ device), F27 kernel switches (S16 ✅ device), F28
  clone filter + app limits (S17 ✅ device), F29 app images proven plain (D95 ✅ device), F30 FL2 (a), F31 pinkey v2 (S13 ✅ device), F32 (S29; PC shell runs need `--features dev`). F33 strict lints in 16 parser crates (S22), F34 FL2 (b)(c): app message budget, appd asked without waiting (✅ device; flood and slow appd host-tested only). F35 FL3: the shell waits in one place, no thread per source (✅ device, sleep and wake with the cable out; sleep cannot be tested from the `recovery` test image: USB lock). F36 U1 step 1: corpus tool (`cargo run -p corpus`), 1 phone in it (the reference phone). F37 U3 step 1: readers for boot v3/v4, `init_boot`, `vendor_boot` (host tests only). F38 corpus finds fixed (Pixel 1/3/6: names, table on `system_<slot>`). Corpus: reference phone + Pixel 1, 3, 6, 9. F39 U3 step 2: module load order (`modlist`), multi-line quoted script values. F40 corpus: 14 phones. F41–F46 (2026-12-19): v3/v4 images with Lumen's ramdisk (own LZ4/gzip packers), vendor modules loaded by init, storage waits for its uevent, phones without `super`, private ids (D100), `skip_initramfs` rename, stripped programs (ramdisk 7.4 MiB). **Corpus: 14 phones, 0 gaps** (built and read on the PC, not booted). **Virtual phone** `cargo xtask virt` (QEMU + Google's 6.6 kernel, parts via `crates/corpus/virt-fetch.sh`): init as PID 1 from v4 images, 147 modules, late USB disk waited for, slot a mounted. Reference phone re-checked from `recovery`. F47: by-name links only on the bootloader's own storage (virtual phone ✅, reference phone ✅ from `recovery`; storage step 47-49 ms against 37 ms earlier: look into it). Corpus has a 15th phone (Galaxy S24, read over USB debugging, config files only). Repo: front page, DESIGN.md (replaces ARCHITECTURE and PROPOSAL), INSTALL, CONTRIBUTING, SECURITY, `setup.sh`, issue and PR forms, CI; history starts at one clean commit; nothing personal in the repo and the role is called maintainer; `check` now scans for MAC addresses, home network addresses, home paths and session links. Repo is public: github.com/KeesOG/lumen. D102 installer: step 1 ✅ `cargo run -p installer -- check` (own fastboot client, read-only; reference phone ✅). F51–F53: one image builder (`bootimg::phone`), **try mode** in init (storage read-only in the kernel, data in memory, limit; virtual phone ✅ disk byte-identical, reference phone ✅ from `recovery`: 41 devices locked, data intact after), `lumen-install try` (signature checked; the reference phone's bootloader does not start from memory: from-memory start proven on no real phone, U13). A `--try` image on `recovery` comes back after its restart: leave via `lum reboot bootloader` + `lumen-install reboot`. Next there: `install`, `restore`, one ramdisk for all phones (U14), release files. F49 (U4): init's screens on KMS, virtual phone shows the splash (`xtask virt` takes a picture). F50: `cargo xtask phone add|report|list` + AGENTS.md for contributors and their AI tools. F55 (D104 step 1 ✅ device): dm-verity values from the installer's part, init judges replaced partitions. Next: D103 (programs on the system area), rest of D104 (restart-flag partition, modules), a phone per chip family. F54 (U11): the bridge survives a killed `lum` (700 kills on the device; three causes fixed: endpoint reset at open, `cat` read whole files into memory, a missed link-up event). Dev: `lum logs` never ends: use `lum run dmesg`; `probe lastlog` = pstore.
## Open questions for the maintainer
- One used phone per chip family (Qualcomm, Exynos, Tensor, Unisoc) proves the real drivers; the rest is corpus + virtual phone.
