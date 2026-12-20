# LumenOS: rules for everyone who changes it, people and AI agents (short; read fully)

LumenOS (Lumen for short) is an open, secure phone OS for every phone: fast, light, rich graphics (depth, blur, physics motion), native
apps anyone can write. It is built to hold in an age where AI finds and exploits bugs at scale (D90). Linux kernel (the phone's own, or mainline) + everything above it written by us in Rust and asm.
Maintainer decisions are law: docs/DECISIONS.md. Never contradict one; propose a new decision instead.

## Every session
1. Read `docs/STATUS.md` (≤ 40 lines of ≤ 120 characters). 2. Read the task file you pick up (`docs/tasks/<ID>.md`).
Read DESIGN.md, ROADMAP.md or `devices/<id>/HARDWARE.md` only when the task needs them. Don't re-probe facts in HARDWARE.md.

## How we work
- **Read the intent, then confirm.** A request may not use the exact term. Work out what it is meant to achieve;
  when your reading differs from the literal words,
  or you see a better idea than what was asked, put it to the maintainer as a prompt they can answer yes or no
  (your reading first, as the recommended option), then act on the answer. Never silently do less, more or other.
- **Agree before building big things.** New subsystems or design changes: write the options + a recommendation,
  ask the maintainer, record the answer as a decision. Small steps inside an agreed design: just do them.
- **Ground up (D14).** System code is ours: no crates in shipped code. Dev-only tools (xtask, tests, simulator
  window glue) may use crates. Complex apps (a browser) may use open source.
- **No Android in the OS (D63).** No Android program, service, tool or shell runs on the phone: not at boot, not in
  tests or debugging over the bridge (no `/system/bin/sh`, toybox, Android init/servicemanager/ueventd). Only the
  vendor's drivers and HAL processes, with what they load in their own process, started by Lumen code.
- **One vendor edge (D78).** Android names, properties and protocols live only in the vendor-edge crates/modules
  (listed in D78, each marked "Vendor edge (D78)"). Lumen's own code asks the edge in Lumen's terms.
- **Native and fast (D1, D2, D5).** Rust, asm where a measurement shows a significant gain. No VMs, interpreters,
  JS/Java. 60 fps on the cheapest supported phone is the floor; a dropped frame is a bug, measured on the device.
- **Works on all phones of all manufacturers (D15, whole-project rule).** MediaTek, Qualcomm, Exynos, Tensor,
  Unisoc…, every vendor generation (HIDL to AIDL). One baseline image for every arm64 phone (no per-CPU builds;
  extras by runtime HWCAP). Vendor differences are read from what the vendor ships, never from names in code. Each hardware block needs a generic backend (kernel-standard interfaces, Treble HALs) before any
  chip-specific fast path. Done = works through the generic path, not just on the reference phone.
- **Always the best way (D68, whole project).** Pick what gives the best result on every phone of every maker: no
  rough fallback because it is simpler, no way that only fits the reference phone. Vendor driver halves (e.g. a
  fuel-gauge daemon the kernel waits for) are used, started the generic way, picked from what the kernel reports.
- **Crypto (D16)** is never self-written: hybrid ML-DSA-87 + Ed25519 signatures, X25519 + ML-KEM-768 key exchange,
  formally verified libcrux/HACL*, pinned. The only shipped-code exception to D14.
- **No symptom fixing (D18).** Find the cause, fix it in the lowest shared layer. No delays, retries, magic
  offsets or per-device exceptions. Read every device difference from the kernel/driver, never assume it.
- **Every device is a backend (from Pulsar).** Anything that differs between phones sits behind one trait with
  backends (treble / mainline / host), picked from what the hardware reports; `devices/<id>/device.toml` only
  overrides. Never device literals in shared code. Fix causes in the shared layer, never symptoms.
- **Built as the defence (D90, whole project).** Assume an attacker with unlimited, automated bug finding. So: the
  least code and the least privilege everywhere; nothing reachable by name; no secret ever stored unwrapped; new,
  working, verified technology (post-quantum hybrids, hardware keys) over the familiar; every security step names
  the attacker it stops. A protection that exists only on the reference phone is not done: every phone gets a
  generic floor first, stronger hardware paths on top, and the phone says honestly which one it has.
- **Honest status.** Docs say what is built and proven, never what is planned as if it were there. "Works on all
  phones" is claimed only for what ran beyond the reference phone (a second phone, the vendor corpus or a virtual
  phone: AUDIT.md U1); until then write "proven on the reference phone, generic path untested on: …".
- **Proof or it isn't done.** A test, a device log, a benchmark in docs/BENCH.md or a screenshot in docs/screenshots/.
- **UI gets looked at.** Render it (host shot or device shot), check layout, touch targets ≥ 48 px, motion, beauty.

## Code that reads foreign bytes (audit 2026-12-13, docs/AUDIT.md)
Release builds abort on a panic: a panic in a daemon ends it, a panic in `lumen-init` is a kernel panic.
- Bytes from another process, the wire, a file of another partition or shared memory are **foreign**. Code that
  reads them returns `Result`/`Option` and has no `[i]`/`[a..b]`, `unwrap`, `expect`, plain `+ - *` on their
  numbers (use `get`, `checked_*`), and no allocation sized by them before the size is checked against the input.
- Shared memory can change under you: read a value once, check it, use that copy.
- A file descriptor number is ours only when the kernel installed it for us; never use one a peer wrote as data.
- Every `unsafe` block has a `// SAFETY:` line saying why it holds. New parser = a test with broken input.
- Assembly (D129, D134): keep the Rust reference; the Rust check before it proves each bound with the loop's own
  arithmetic; a test on random and broken input runs as arm64 in the check (`ASM_CRATES` in xtask).
- Open CRITICAL items in docs/AUDIT.md come before any new feature.
- Before picking the next task, look at the open items in docs/AUDIT.md; items marked DECISION are asked to the
  maintainer as a prompt first. When unsure whether a step is inside an agreed design: ask, don't guess.

## Commands (quiet; full logs in .private/logs/)
- `cargo xtask check`: fmt + clippy + tests. Must print `check: ok` before every commit.
- `cargo xtask build <crate>` · `cargo xtask run <crate> [-- args]` (push + run as root on the phone) ·
  `cargo xtask shell <cmd>`. Options: `--device <id>`.

## The phone as tools
`.mcp.json` registers `lum mcp` (server `lumen`): phone_info, phone_run, phone_screenshot, phone_logs, phone_push,
phone_pull, phone_reboot against a phone running Lumen. Use them to check work on the device; `lum` on the CLI does
the same (`cargo run -p lum -- help`).

## Device safety (the reference phone is one of a kind: treat it so)
- Stock backup: the path in `devices/<id>/device.toml` (`stock_backup`; hash-checked, all partitions). Only read it.
- Only ever write `boot`, `recovery`, `super`/`system`, `userdata`, `logo` (D73), and `init_boot` on phones that
  have one (D101), and the first 32 bytes of the boot-command partition (`misc`/`para`, D109: only to clear a
  recovery command). **Never** preloader, lk, nvram, nvdata, persist, proinfo, seccfg, md1img, `vendor_boot`. A-only phone: no fallback slot. Way back: Vol Up + Power → fastboot.
- Flashing the reference phone, native install to `boot` included, needs no asking; say what you write. One
  device job at a time.

## Session end
Update STATUS.md (newest state only: replace lines, never append to them) and ROADMAP status, then commit (attribution line from the system).
