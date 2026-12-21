# Decisions

The numbered log of design decisions, newest last. Code and docs refer to them as D1, D2, …; a decision is
never edited away, a later one amends or replaces it and says so. The design as one story: [DESIGN.md](DESIGN.md).

**D1 · 2026-12-12 · Apps are native code, as fast as possible, and easy for AI to write.**
No WebAssembly, VM or interpreter between an
app and the CPU. AI-friendliness comes from a small, consistent, documented system API, the host simulator and
screenshot tests, not from a high-level language.

**D2 · 2026-12-12 · Only low-level languages and assembly.**
No JS/TS, Java/Kotlin, Python or managed runtimes in the OS or the app SDK. The system API is a plain C ABI
so any low-level language can use it. (Which languages: D5.)

**D3 · 2026-12-12 · New code; Pulsar contributes knowledge only.** Reused: probed device facts, docs,
lessons, the stock backup (`../Pulsar/.private/backup/stock-2026-11-13`). No code is copied.
- Restated 2026-12-13:
  G1.2 B had broken it (binder, hwsm/sm, composer client + mapper, vendorrc were ported). Those crates are being
  rewritten from scratch in Lumen's own design, binder first; Pulsar is read for facts (codes, layouts, causes) only.

**D4 · 2026-12-12 · Boot-image install on the reference phone first; every other phone stays in the design.**
First boot: our kernel-side image on
`boot` of the s25clone (fastboot + stock backup = way back). The HAL traits are designed from day one for the
GSI/Treble path (any unlocked phone) and the mainline path (new OEM devices), even if only one backend exists yet.

**D5 · 2026-12-12 · The OS and the first app SDK are Rust, with assembly for hot paths.** Apps reach the
system through a C ABI, so C, Zig and asm apps work as well. Hot paths get an asm kernel only when a measurement shows
a significant gain over the Rust version (Pulsar lesson: measure first, then decide).

**D6 · 2026-12-12 · Look: a new identity built on depth and motion.** Glassy layers, blur, physics springs,
gesture navigation, dark by default, holding 60 fps on the cheapest supported phone.

**D7 · 2026-12-12 · No Android apps, ever.** No APK support, no Android runtime, no container.

**D8 · 2026-12-12 · Name: Lumen.**

**D9 · 2026-12-12 · Apps get both UI paths.** Default: the app sends a UI tree and the system compositor
draws and animates it (shared look, no stutter, low memory). Escape hatch: the app renders its own GPU surface
(games, custom renderers), which the compositor places like any other layer.

**D10 · 2026-12-12 · Every app is its own sandboxed process.** Linux namespaces + seccomp (works on 4.9
vendor kernels; Landlock when the kernel has it), permissions granted at runtime.

**D11 · 2026-12-12 · One signed app file.** Binary + manifest + assets;
install from a store app or a file, one-command sideload for developers. The format: D13.

**D12 · 2026-12-12 · Milestone order.** Simulator window + on the phone over adb (no flash) first: animated
home cards at 60+ fps and touch. Then boot from `boot` as the real OS.

**D13 · 2026-12-12 · App file format `.lum`.** Header + manifest + native binaries per
architecture (aarch64 for phones, x86_64 for the simulator, riscv64 later) + page-aligned assets that the system
memory-maps straight from the file (no unpacking). Ed25519 signature over a hash tree, checked per page as it is
read; updates download only changed chunks.

**D14 · 2026-12-12 · The system is written from the ground up; complex apps may use open source.** System = kernel-facing code, init, HAL backends, renderer, compositor, UI toolkit, text, image decoders,
app runtime, services, installer, updater. Development-only tools that never ship
(xtask, test harness, the simulator's desktop window glue) may use crates. Cryptography: D16.
Restated 2026-12-13: the OS is built from the ground up with only the essential maker drivers. So the
only foreign code that runs is the vendor driver a block needs (GPU EGL/GLES blobs) plus what that driver itself
loads (bionic linker/libc, VNDK libs). Android tools and services (linkerconfig, property service, ueventd, logd,
servicemanagers, init) never run; Lumen writes what the drivers expect from them (M2 step 7c).

**D15 · 2026-12-12 · Everything works on all phones.**
- One system image for every arm64 phone: built for baseline ARMv8.0-A (`target-cpu=generic`), never for one CPU.
  Faster paths (crypto/CRC extensions, newer NEON, asm kernels) are picked at runtime from HWCAP.
- Every hardware block has a generic backend that works on any phone (kernel-standard interfaces first: DRM/KMS or
  fbdev, evdev, ALSA, power_supply sysfs; vendor HALs through Treble where the kernel is not enough). Chip-specific
  backends (e.g. MediaTek's mtk_disp_mgr) are optional fast paths, never the only way in.
- Baseline vendor contract: Android 8 / API 26 Treble vendors (phones from about 2018 on); bionic sysroot API 26.
- A feature counts as done only when it works through the generic path; the reference phone is one test device,
  not the target.
- Widened 2026-12-13, a rule for the whole project: **every manufacturer and SoC vendor**, not just MediaTek: Qualcomm,
  Samsung Exynos, Google Tensor, Unisoc, HiSilicon/Kirin and others, and every vendor generation (Android 8 HIDL
  through AIDL-only vendors, HALs in vendor APEXes). Vendor differences are read from what the vendor ships (its
  init scripts, VINTF manifests, binaries' symbols, kernel answers), never from vendor or device names in code. A
  path that serves one manufacturer only is a fast path beside the generic one, never the way in. Each step's
  task file names which vendor kinds it covers and which it does not cover yet.

**D16 · 2026-12-12 · Crypto: post-quantum hybrid, formally verified code.** The one exception to D14 for shipped code.
- Signatures (apps `.lum`, system images, updates): **ML-DSA-87 (FIPS 204) + Ed25519, both required** (a break of
  either alone is not enough; ML-DSA-87 is the level CNSA 2.0 accepts for firmware signing).
- Key exchange (network, sync): **X25519 + ML-KEM-768** hybrid (as deployed in browsers' TLS).
- Hash tree for per-page verification: SHA-256 (hardware-accelerated on almost every arm64 phone; 128-bit
  post-quantum margin). Signed root covers the whole file.
- Implementation: **formally verified libcrux / HACL*** (proven correct and constant-time), pinned versions,
  advisories checked in CI. Never self-written. Why: CVE-2026-22705 (RustCrypto ml-dsa, Jan 2026) leaked key bits
  through a hardware divide; hand-written crypto fails exactly this way.
- Phones only verify (public data). Signing keys live on developer/OEM machines; OEM keys in hardware tokens.

**D17 · 2026-12-12 · Display backends, in build order: fbdev → composer → KMS.** All behind one `Display`
trait, picked from what the hardware reports (tasks/G1.md). fbdev gives first pixels on the reference phone;
`composer` (Treble HAL, own binder client) is the universal backend that makes D15 true; `kms` serves mainline
phones, new OEM devices and the host. `mtk-disp` only later, as an optional fast path.

**D18 · 2026-12-12 · No symptom fixing; ground up and as universal as possible.** A fix that hides what one device, one
file or one screen showed is not allowed: find the cause and fix it in the lowest layer every device shares. No
delays, retries, magic offsets or per-device exceptions as fixes. Everything that differs between devices is read
from what the kernel/driver reports (sizes, strides, formats, buffer counts, timings), never assumed. When the cause
is outside our code (a vendor driver lacks something), build the device-independent layer that removes the need.

**D19 · 2026-12-12 · Crypto stays verified; future-proof.** Confirms
D16 over D18 for crypto. Future-proofing: (1) crypto agility: every signature, key and hash in every format carries
an algorithm ID, so algorithms are added or retired without a format change; (2) hybrid PQ now (D16), ML-DSA-87 at
the highest NIST level; (3) pinned, formally verified implementations, advisories (RustSec, NVD, NIST PQC forum)
checked by `xtask check`; (4) constant-time verification (analyzers on the compiled code) for any crypto path;
(5) keys rotate: a signed key list per trust root, revocable, with a compromise plan.

**D20 · 2026-12-12 · Native boot first: flash as fast as possible.** Replaces D12's order: M2 (Lumen boots as the OS: own init as PID 1,
own USB debug channel) comes before the simulator. Test boots go to RAM (`fastboot boot`) or the `recovery`
partition first, then `boot` (D4), with backups and the stock way back.

**D21 · 2026-12-12 · Developer mode: adb + a control channel, built in.** Lumen ships its own `adbd` (standard adb protocol: shell,
push/pull, reboot incl. bootloader/recovery, port forwarding later) over USB FunctionFS (UDC found from sysfs: any
phone) and TCP (Wi-Fi). Developer mode adds a control service reachable through adb (forwarded socket): logs,
screenshots, input injection (tap/swipe/keys), state inspection, start/stop apps, and an MCP endpoint so an AI agent
can drive a real phone. Dev images: no adb auth yet (dev only); release images: adb off by default, and on only
with authenticated keys (RSA verify from a verified implementation, D19).

**D22 · 2026-12-12 · Our own developer bridge: `lum` + `lumd`, own protocol (replaces the adb part of D21).** Host CLI `lum` (shell, push, pull, logs, shot, tap, reboot, mcp) and phone
daemon `lumd`, speaking the Lumen bridge protocol (spec: docs/LUMBRIDGE.md) over USB (FunctionFS vendor interface,
class ff/4c/01, found by class not by VID/PID: any phone, any host with usbfs) and TCP (Wi-Fi). Nothing from adb.
Dev images: no auth yet. Release: off by default; pairing + session keys from the D16 hybrid crypto (verified
libcrux), never self-written.

**D23 · 2026-12-12 · Three system modes + a security dashboard.** One switch, system-wide:
- **Beautiful**: the full depth + motion look (D6): blur, glow, physics animation.
- **Minimal**: the same UI with few animations and no eye candy, drawn as cheaply as possible (fastest, longest
  battery). The renderer and the UI toolkit support both from the start: effects are optional layers, never needed
  for layout or meaning.
- **Ultra secure**: deny by default. Only allowed things go in and out of the phone: per-app network allow lists
  (hosts/ports), no USB data unless allowed (charging only), the bridge (lumd) off, sensors (camera, mic,
  location) only for allowed apps, and only signed apps (D13/D16) from allowed publishers. Enforced by the kernel
  (seccomp, namespaces, firewall rules from the system) and by the system services, not by asking apps.
- **Security dashboard**: a system app in plain language for non-technical users. What went in and out (which
  app talked to which server, how much), who used the camera, mic or location and when, what was blocked, whether
  updates and app signatures are OK, which mode is on, and one-tap fixes. No jargon. The dashboard reads the same
  event log the enforcement writes (one source of truth).
Details (UI, exact rules) get agreed when their milestones start (renderer G2 for modes, M5/M6 for security).

**D24 · 2026-12-12 · Live debugging for app developers, through `lum`.** Planned set, built as the
app platform lands (M3+):
- `lum app run <dir>`: build, sign with a dev key, install, start, stream that app's logs. With `--watch`, every
  save re-sends only the changed `.lum` chunks (D13 delta) and restarts the app in under a second. UI-tree apps
  (D9) hot-swap their UI and keep their state.
- Live inspectors: the UI tree with sizes and touch targets, frame timing and dropped frames, CPU/GPU/memory per
  app, permission and network events (the same log as the D23 dashboard).
- Native debugging: a debug server on the phone in dev mode, reached through `lum` (gdb/lldb remote protocol, so
  standard debuggers attach), plus symbolized crash reports pulled automatically.
- Input and screen: `lum shot`, `lum record`, `lum tap/swipe/type`, and `lum mcp` so an AI agent can run,
  look at and drive an app.
- The host simulator runs the same app binary's logic, for testing without a phone.
Dev-only tools may use open source (D14); none of it exists in release images, and Ultra secure (D23) turns it off.

**D25 · 2026-12-13 · Open source, MIT OR Apache-2.0.** All Lumen code is licensed MIT OR Apache-2.0 at the user's
choice (LICENSE-MIT, LICENSE-APACHE); contributions come in under the same terms. Publishing the repository (where,
when) is a separate step the maintainer approves. Third-party code keeps its own license (crypto per D16).

**D26 · 2026-12-13 · MCP for developers and AI agents: computer now, phone later.** `lum mcp` on the computer
(stdio, open MCP standard, works with any MCP client) is the developer path now; it implements the current MCP spec
(2026-07-28) and stays compatible with older clients. Later, in developer mode, the phone itself offers MCP over
Wi-Fi, only to paired computers (D16 hybrid crypto), off in Ultra secure (D23).

**D27 · 2026-12-13 · Input stack (tasks/I1.md).** (1) The compositor reads
input itself, on its own thread: an `input` crate with an `Input` trait, backends `evdev` (every phone) and `host`
(simulator); device classes from capability bits, ranges from the kernel, touch resampled to frame time.
(2) `lum tap/swipe/key` and the MCP tools inject through **uinput** virtual devices created by lumd, so injected
input takes the same kernel path as a finger. (3) Gestures: the compositor recognises system edge gestures first;
everything else goes to the app with one shared recogniser in the UI toolkit.

**D28 · 2026-12-13 · Clock policy: Lumen's own, frame-driven.** Natively
nothing raises the clocks (CPU 900 of 2001 MHz on the reference phone (a quad-core bin, HARDWARE.md); on Android vendor power
services did it, which Lumen never runs, D14). A `power` crate owns CPU frequency, core hotplug and GPU frequency,
with backends picked from what the kernel exposes: kernel-standard cpufreq / CPU hotplug / devfreq first, vendor GPU
nodes (e.g. `/proc/gpufreq`) only where devfreq is missing (D15). The compositor drives it: boost on touch and
during animation, decay when idle; `device.toml` may only override limits.

**D29 · 2026-12-13 · Vendor APEXes: trusted as their partition.** APEXes in
`/vendor/apex` and `/odm/apex` are mounted without checking their own hash tree or signature: the partition is
already covered by the phone's verified boot, and Lumen does not update APEXes separately. If Lumen ever lets an
APEX be updated apart from its partition, that payload must be verified (hash tree + signature, D16) first.

**D30 · 2026-12-13 · G2 renderer: cached layers on GLES 3.0 (tasks/G2.md).**
(1) A retained scene tree: expensive content (backgrounds, blur results, text, card faces) is drawn into cached
textures only when it changes; each frame composes cached layers with their animated transforms and redraws only
changed rectangles. Handing moving layers to the composer's display planes comes later as a fast path, decided by
each vendor's validate answer, never assumed. (2) GLES 3.0 is the one baseline, behind a renderer trait; a Vulkan
backend may follow where it measures faster.

**D31 · 2026-12-13 · Text: own CPU coverage rasterizer, Inter first, simple scripts first (tasks/G2.md).** (1) Glyph outlines are rasterized on the CPU by our own exact-area-coverage
rasterizer into a glyph atlas per size; the GPU only composes cached quads (D30). Zoom animates by scaling the cached
layer and settles with a sharp re-raster. (2) Inter (OFL) ships as the UI font; Noto Sans follows for further
scripts once shaping covers them. Font files are data; their parser is ours (D14). (3) Shaping starts with simple
scripts (cmap, kerning, standard ligatures) behind a layout API built for a full OpenType shaper, which is its own
later step.

**D32 · 2026-12-13 · UI toolkit (tasks/G3.md).** (1) Declarative: a UI is
`fn view(&State) -> View`, a tree of plain data the toolkit diffs against the last one, updating only changed layers;
input becomes messages that change the state. The D9 protocol is this tree serialised. (2) Layout by stacks: Row,
Column, Stack with padding, spacing, alignment, grow, min/max, plus Scroll and a lazy List; one measure and one place
pass. (3) Motion by implicit springs run by the compositor: position, size, opacity, scale and colour changes animate;
a released gesture hands its velocity to the spring; Minimal mode uses quick springs. (4) The toolkit and the shell
run in one process first (M1); the process split and protocol follow in M3.

**D33 · 2026-12-13 · (superseded by D34) Plain shapes are drawn directly, not cached (amends D30 (1); tasks/G3.md G3.2).** Cards and other plain shapes (rounded rectangles: fill, rim, gloss) are cheap maths per pixel:
they are drawn straight into each frame and never get a cached texture. Content that is costly to draw (text, blur
results, shadows, images) stays cached as D30 says. Reason: on the GE8320 at 188 MHz, caching a full-screen card face
cost ~10 ms of fill on the frame it appeared plus 4 MB, while drawing it costs about what sampling its cache did.

**D34 · 2026-12-13 · Cards stay cached; D33 is withdrawn (tasks/G3.md G3.2).**
Measured on the GE8320 at 188 MHz, drawing cards directly cost more per frame than sampling their cache (window
frames 12.6 ms cached vs 16.8–24 ms direct in three variants; home 10.2 vs 13.2 ms): D33's reason was wrong. Cards are
cached as D30 says; a card's flat inside is painted with a trivial fill and only its edge ring with the full shader.
Direct drawing returns only where a measurement shows it faster (e.g. a stronger GPU, behind the renderer trait).

**D35 · 2026-12-13 · Fading subtrees are composed as one group layer (tasks/G3.md G3.3).** While a view's own opacity or scale animates (a window opening or closing), the renderer paints
its whole subtree once into one cached texture and composes that as a single layer; at rest the subtree splits back
into its own layers (so scrolling and changes inside stay cheap). Fading children no longer show through each other.
The group is painted a frame ahead, as fading views already are. Reason: on the GE8320 a window with a list fading in
blended 91 layers one by one (16 ms of GPU, 9 late frames).

**D36 · 2026-12-13 · Layers that don't show yet are painted ahead over frames, within a budget (tasks/G3.md G3.6).** The renderer paints what is visible now first; layers that do not show yet
(members of an arriving group, a group not yet live) are painted a few per frame within a per-frame GPU budget, and
the renderer reports back which groups are ready. A fading group starts its fade only once its cache is ready. A
window may start appearing 1–2 frames later; no frame may be late for it. Reason: with press feedback running up to a
tap, a window open painted 36 layers (~28 ms GPU) in one frame on the GE8320 (1 late frame per open).

**D37 · 2026-12-13 · A service name belongs to its declared owner (AUDIT.md
S1).** `sm` and `hwsm` accept a registration only from the vendor service whose own init script declares the name
(`interface` line, or the registrations of its binary), running as the user that script names; anything else is
refused and logged. Read from what the vendor ships (D15), no names in our code. Enforced, not warn-only.

**D38 · 2026-12-13 · Every Lumen daemon runs as its own user with limits (AUDIT.md S2).** Own uid, only the capabilities it needs, no-new-privileges and a seccomp filter, for `sm`, `hwsm`,
`lumd`, `shell` and every later daemon. Built once in `lsys` and reused as the app sandbox (D10).

**D39 · 2026-12-13 · Init: a service table and one event loop (AUDIT.md
proposals 1+2, S3).** Init runs services from a declared table (binary, user, capabilities, seccomp profile,
restart rule, what it must be ready before) on one epoll loop in `lsys` (children by pidfd/signalfd, timers,
sockets). A service that ends is restarted with the reason logged; a crash loop stops and is reported (no silent
retry, D18). Lumen's daemons and the vendor's HALs go through the same mechanism.

**D40 · 2026-12-13 · App IPC: own sockets, access only as handles (AUDIT.md
proposals 3+4).** Apps talk to the system over Unix sockets with fd passing and sealed memfd rings; both sides are
generated from one schema file, every length checked by generated code, the peer known from `SO_PEERCRED`. An app
reaches nothing by name: everything it may use is handed to it as a file descriptor by the system, and every grant
is logged in one place (the base of D23's modes and dashboard). Binder is only for vendor code.

**D41 · 2026-12-13 · Verified boot is built before apps (AUDIT.md proposal 5;
gives D19 its place in the order).** vbmeta read from the phone, dm-verity tables for the logical partitions, signed
Lumen ramdisk: done before M3 starts. Does not block the UI work in progress.

**D42 · 2026-12-13 · The developer bridge exists only in dev builds (AUDIT.md
S7).** The unauthenticated `lumd` and the `/tmp/lumen/` program directory are compiled in only with a `dev`
feature; `xtask image` writes dev or release into the image and refuses a release image that contains them.

**D43 · 2026-12-13 · Renderer scaling: benchmark first (AUDIT.md P1).** A host
benchmark of `Scene::record` + `damage` at 100 / 1000 / 5000 layers goes into BENCH.md; the scene lookups change
only if the numbers show a problem.

**D44 · 2026-12-13 · Init's service table is code (task I2).** Lumen's own
services are a typed table compiled into `lumen-init` (command line, user/groups/capabilities, restart rule,
readiness, what each must be ready before): no parser in PID 1 for it, a wrong entry fails at build time.
`/lumen/boot.conf` (from `xtask image`) keeps only image-time switches: which services an image has (no bridge in
release images, D42), a different command line, the test-image limit. Vendor HALs keep coming from the vendor's
own rc scripts.

**D45 · 2026-12-13 · How D38 is built (task I3).** (1) Each Lumen daemon has
its own uid (and group) from a Lumen block that no Android or vendor range uses; the image build and init at boot
check the block against the uids the vendor ships (passwd/group files, config.fs), and vendor nodes are reached
only through groups the vendor's own rules name. (2) Seccomp is an allow-list per daemon (from its code plus a
measured run on the phone); any other syscall ends the daemon and init logs which one, then D39's restart and
crash-loop rules apply. Built once in `lsys`, reused for apps (D10). (3) `lumd` stays root with all capabilities
as the one written exception until D42 builds it only into dev images.

**D46 · 2026-12-13 · How D37 knows the caller (task I4).** On a registration
`sm`/`hwsm` ask init over their existing pipes: "may pid P with uid U register name N?". Init started every vendor
service, so it answers from its own table: the service with that pid, the user its script names, the names its
script declares (`interface` lines or its binary's registrations). The managers stay unprivileged (D38); the
question is an event with a fixed order (init records a pid before it reads the next line), not a race (D18).

**D47 · 2026-12-13 · How D41 is built (task I6).** (1) Trust is pinned at
install: `xtask install` reads the vbmeta chain from the phone and writes each logical partition's dm-verity
parameters (root digest, salt, tree/FEC layout) and the SHA-256 of each vbmeta image into Lumen's ramdisk; init
maps every logical partition through dm-verity with those pinned values. No RSA check (outside D16's verified set);
the ramdisk is the root. (2) A block that fails its hash returns an I/O error for that block only (FEC corrects
small damage first), the event is logged, the phone keeps running; later shown on the D23 dashboard. (3) A
partition with no hash the vendor ships is mounted read-only as today, logged as unverified, later shown on the
dashboard (D15: works on every phone).

**D48 · 2026-12-13 · The ramdisk part of D41: signed images (task I6).** Every
release image is signed by `xtask` with the D16 hybrid signature (ML-DSA-87 + Ed25519, libcrux, pinned). Whatever
installs an image (`xtask install` now, Lumen's updater later) refuses one that is unsigned or wrongly signed. At
boot the ramdisk stays the root (D47 (1)): an unlocked bootloader does not check it, and relocking would write
`seccfg`, which the device rules forbid. Covers the install and update path, not physical access with fastboot.

**D49 · 2026-12-13 · How M3 is built.** (1) A thin slice first: one tiny app
end to end (started by the system in its sandbox, a D40 socket to the shell, a small UI tree the shell draws and
animates, taps back), then each part is widened (node types, `.lum`, full SDK, the other samples). (2) The D40
schema is our own small text format (messages; fixed-size ints, bytes, strings, fds, lists; fields numbered for
versions); a dev-time generator in xtask writes the Rust code and the C header, and generated readers check every
length. (3) The UI is a retained tree plus edits: the app creates nodes once and then sends only edits (set
property, insert, remove, animate-to); the system keeps the tree and does layout, motion, hit-testing and
scrolling, and sends input events back, so animation never waits on the app. (4) SDK: a C ABI and C header as the
stable base, a thin safe Rust SDK on top, the 3 samples in Rust; one small C program proves the header.

**D50 · 2026-12-13 · Installed apps and storage.** (1) Storage: `userdata` is Lumen's. It may be wiped and
all of it used, laid out properly for an OS; the never-write partitions stay untouched. (2) A separate system daemon `appd`
installs and starts apps: it assigns each app its uid (8100..8900), keeps the list across boots, forks the app into
its sandbox (D10) and hands the app's D40 socket to the shell, which only draws. (3) An installed `.lum` is checked
by the kernel page by page as it is read: mapped through a loop device + dm-verity (generic kernel parts, as I6),
assets mmapped straight from it; fs-verity instead where the kernel has it. (4) `.lum` signatures are hybrid
ML-DSA-87 + Ed25519 as D16 requires (the D48 format); this replaces D13's "Ed25519 signature".

**D51 · 2026-12-13 · Storage: ext4, own formatter, most secure encryption.**
(1) userdata is ext4 (in every kernel, D15), made by our own formatter (D14) on the phone when it finds no Lumen
filesystem: at install and at every factory reset, no PC needed. (2) Encryption, "most secure", two tiers: the whole partition is dm-crypt (AES-256-XTS; the CPU's AES instructions by HWCAP), keyed by a random
master key stored wrapped by a hardware-bound key of the phone's TEE, so system state (settings, alarms, the app
list) opens at boot; every user's and app's data is fscrypt-encrypted under keys derived from the PIN and stays
sealed until the first unlock after each boot. Wrapped keys mean protection can rise later without re-encrypting.
(3) Hardware: the generic Treble HALs every phone ships (KeyMint/Keymaster, Gatekeeper; Weaver where a secure
element exists, D15), called over vendor binder. (4) The PIN (researched; no
formally verified Argon2 exists in HACL*, libcrux or libjade, 2026-12-13): every guess is entangled with a
non-exportable TEE key (HMAC inside the TEE), so guessing needs that phone; Weaver or Gatekeeper rate-limit the
guesses in hardware; Argon2id (RFC 9106) stretches the PIN first, as defence in depth: one pinned, reviewed
implementation, a named exception next to D16, used only on the PIN and its salt (a fault there can weaken the
stretch, never expose a key). All encryption and key wrapping stays in verified code (kernel dm-crypt/fscrypt,
HACL*/libcrux, the TEE). A phone with no TEE key HAL gets the Argon2id stretch only and says so (D23 dashboard).

**D52 · 2026-12-13 · Encryption layer chosen by a self-test (amends D51 (2)).** Found on the reference
phone: MediaTek's dm-crypt (CONFIG_MTK_HW_FDE) refuses a major:minor device and, given the internal-storage name,
hands the I/O to MediaTek's engine, which ignores the key it is given and the data offset (A2, tested). So at the
first format Lumen checks that the kernel's dm-crypt really writes standard AES-256-XTS under Lumen's key at the
right place (one test block, checked against the kernel crypto API's own `xts(aes)`, no names in code). Passes:
dm-crypt as D51. Fails: userdata is ext4 over a plain linear map, and fscrypt carries everything: system state under
the device key, every user's and app's data under PIN-derived keys (M4), after the same kind of check proves
fscrypt writes standard ciphertext under Lumen's key. The header records which layer was chosen. Such phones hide
less metadata (file sizes, directory shape); the PIN protection is the same.

**D53 · 2026-12-14 · Lumen's userdata code is the phone's vold; its dm-crypt node lives in /dev/block/vold/.**
MediaTek's kernel (source: mt6765 4.9 tree, devices/s25clone/HARDWARE.md) routes dm-crypt by the backing
device's path: "bootdevice" goes to its hardware engine (key sent to the secure world, output not reproducible),
"vold"/"externdevice" to the stock software dm-crypt, anything else is refused; fscrypt is always forced onto its
inline engine (contents mode 0x7F) once that engine is ready. Lumen does what AOSP's vold does: the node it maps
userdata through is `/dev/block/vold/userdata`, harmless on every other kernel. The D52 self-test still decides; on
this phone it passes (standard AES-256-XTS under Lumen's key, proven on the device).

**D54 · 2026-12-14 · Inside a `.lum`, and whose signatures count (A3).**
(1) The kernel-verified area of a `.lum` is a read-only ext4 image made by our own `ext4fmt` (D51 (1)), followed by
its dm-verity hash tree and a signed footer. appd maps it (loop + dm-verity) and mounts it read-only, nosuid, nodev;
binaries run and assets are mapped straight from verified pages (as APEX does). (2) Every app is signed by its
developer's own key (anyone can make one). The first install pins that key to the app's id; an update must carry
the same key, or a rotation signed by the old one. A store countersignature may come later as an extra, never a
requirement.

**D55 · 2026-12-14 · Lockdown: debugging off, developer mode behind the PIN.** Release phones ship with every debug path off (D42). A Settings switch that needs the PIN turns on an
authenticated bridge (only PCs whose key the user approved on the phone); it turns off again at every reboot.

**D56 · 2026-12-14 · No-TEE phones: the PIN guards the whole disk (amends D51 (2) for phones without a hardware key).** Where no TEE key HAL is found (securityLevel SOFTWARE counts as
none), the whole-disk key is wrapped by a key stretched from the PIN (Argon2id, D51 (4)): the phone asks for the PIN
before /data opens, and nothing on it is readable without it. With a TEE, D51's two tiers stand. Open, not decided:
relocking the bootloader / clearing "OEM unlocking allowed" (needs `frp`, and `seccfg` is never-write; tasks/S1.md).

**D57 · 2026-12-14 · Data safe without the PIN: guesses limited by hardware (any PIN length allowed).**
On every phone with a hardware key holder (TEE KeyMint/Keymaster, Gatekeeper, Weaver), the disk key needs the PIN
entangled with a non-exportable hardware key, and the hardware limits guesses, so a copied disk cannot be guessed
offline. A limit enforced in software cannot stop offline guessing. Next (before A3):
find the TEE the reference phone's `tee1`/`tee2` partitions and its "trustonic" Keymaster entry point to, so this
phone gets a hardware limit too; findings and options are written up first. Built now, before A3.

**D58 · 2026-12-14 · Phones without a TEE: chip key + RPMB counter + honest advice (S1).** Found: the reference phone runs no TEE (tee1 = ATF only, gz1 empty, no TEE driver or memory); it has
MediaTek's HACC engine, an AES block whose key never leaves the chip, and RPMB with its key held by ATF. On such
phones: (1) the disk key needs the PIN tangled with the chip key (Argon2id interleaved with chip-key AES, ~1 s a
guess, only on that phone), reached by a small Lumen kernel module (Rust, no C) that drives the block the device
tree names; it is the MTK backend behind the generic `KeyGuard` trait, TEE phones use KeyMint/Weaver. (2) A guess
counter in RPMB (a restored disk cannot reset it) wipes the key after 10 wrong PINs. (3) The PIN screen shows how
long the chosen PIN holds against an attacker who can run code on the phone (MT6765 has a public boot-ROM exploit,
so the counter can be bypassed there; length is the defence). Not proven yet: that the chip key differs per phone
(needs a second phone).

**D59 · 2026-12-14 · The boot PIN screen is drawn by lumen-init (S1 step 4).** Where the disk key is kept
under the PIN (D56, D58), lumen-init itself draws the PIN screen (framebuffer + touch, the splash path) and opens
/data with the PIN, before /data is mounted and before any vendor service starts. No other process sees the PIN.

**D60 · 2026-12-14 · Setting the PIN, and testing behind it (S1 step 4).** (1) When lumen-init finds a
disk key kept by no guard (or a new disk) on a phone that can keep it under the PIN, its PIN screen has the user
choose one (typed twice, with how long it holds against guessing on this phone) and rewraps the same key: no
format, no data lost. A header copied before then still holds the key; a fresh key needs a reset. (2) Dev and
release images ask the same way; agents type a test PIN kept in `.private/test-pin` with `lum pin` (lumd's
virtual keys), so the real path runs on every test boot. (3) Newer phones get the stronger guard
they offer, hardware guess limits first (Weaver/Gatekeeper/KeyMint, D57); the chip key + RPMB counter (D58) is the
floor for phones without them.

**D61 · 2026-12-14 · Wrong-PIN limit without RPMB; build only what this phone can test (S1 step 3;
amends D58 (2)).** Found: with an unlocked bootloader (and MT6765's boot-ROM exploit) anyone can boot their own
code and skip any counter Lumen keeps, RPMB included, so on such phones a counter only stops guessing at the PIN
screen. Decided: the count of wrong PINs lives in Lumen's userdata header (counted before each check, reset by the
right PIN); after 5 wrong PINs each try waits 30 s, doubling (a reboot restarts a wait in full); the 20th wrong PIN
erases the header (the wrapped key) and discards the payload, and the phone starts over with a new PIN. A guard
whose hardware limits guesses itself (TEE Gatekeeper, Weaver) says so (`KeyGuard::limits_guesses`) and the header
count is not used. TEE / secure-chip guards and RPMB wait for a phone to test them on (other guards must stay possible later).

**D62 · 2026-12-14 · Developer mode for now (S1; how D55 is built until a Settings app).** (1) The boot
PIN screen has a "Developer mode" switch, off at every boot, effective only with the right PIN. When it is on,
after the PIN init shows a developer screen: computers that try to connect appear with their key fingerprint (`lum`
shows the same), Allow remembers that key in /data, Continue goes on with the boot. A Settings app takes this over
later. (2) Dev images keep the open bridge (D42) and run the same switch + approval + authenticated path, so it is
tested over `lum`; release images carry only the authenticated `lumd`, started only when developer mode is on.
(3) USB only; each PC proves its key with the D16 hybrid signatures (ML-DSA-87 + Ed25519) over a fresh challenge;
Wi-Fi and an encrypted session (X25519 + ML-KEM-768) come later.

**D63 · 2026-12-14 · No Android in the OS.** No Android program, service, tool or shell runs on a Lumen phone: not at boot, not as a fallback, not
in a test or a debugging step over the bridge (no `/system/bin/sh`, toybox, Android init, servicemanager, ueventd,
linkerconfig, …). Everything the OS or a test needs is ours (D14). The one allowance stays as it was: the vendor's
own drivers and HAL processes, with only what they load into their own process (bionic linker, libc, VNDK
libraries), started and answered by Lumen code.

**D64 · 2026-12-14 · How apps get handles (D40 made concrete).** (1) Files
and photos: the app asks, the system shows a picker, and the user's pick is the grant: only that file or folder is
handed over, with no permission dialog. Camera, mic and location: one system prompt, remembered per app, which can
be undone in the security dashboard (D23). appd logs every grant in one place. (2) First step: every installed app
gets its own private data folder as a handle at start, with no question asked. Plus the generic "ask for a
handle" message in the app protocol, the shell's prompt or picker for it, and appd's grant log. The first real kind
is a picked file. (3) Mechanics (no openat2/RESOLVE_BENEATH on 4.9 kernels): a directory handle is only ever
opened inside the app's own root, from a bind mount there, so `..` cannot walk out of it. File handles are opened
by the system and passed over the app's socket.

**D65 · 2026-12-14 · An app's own surface: CPU first, GPU later (D9's
escape hatch made concrete).** Step 1: the shell hands the app shared pixel buffers (a sealed memfd, so the app
cannot shrink them under the shell). The app draws into them with the CPU, and the shell shows them as a texture
in the app's node, paced by frame callbacks. It works on every phone (D15) and keeps vendor code out of apps.
Step 2, once step 1 runs: GPU rendering in the app's process as the fast path (a GPU handle from the system,
dma-bufs composited with fences).

**D66 · 2026-12-14 · App surfaces: zero-copy CPU before GPU in the app.**
A surface's two buffers are dma-bufs from the kernel's generic allocator (dma-heap, ION; the G1.2 A order) when
the shell's GPU driver imports them (EGL_EXT_image_dma_buf_import); the shell then composes straight from them,
with no upload. The app keeps drawing on the CPU, rows `pitch` bytes apart. The shell does the cache syncs
(DMA_BUF_IOCTL_SYNC) and gives a buffer back only after the GPU has finished every frame that read it (a fence).
Where no allocator or import works, the D65 memfd + upload path stays. No vendor code in app processes. D65 step 2
(GPU rendering in the app) waits until an app needs it.

**D67 · 2026-12-14 · M4 starts with battery + status bar.**
The first phone basic is the battery: charge, charging state, health and temperature read from the kernel's
standard `power_supply` class (sysfs + its uevents), which every phone's kernel has (D15), shown in a status bar
with the clock, with a low-battery warning. Wi-Fi, audio, lock screen + notifications and calls/SMS follow; each
is agreed with the maintainer before it is built.

**D68 · 2026-12-14 · Always the best way, for all phones and manufacturers (rule for the whole project).**
Every choice takes
the way that gives the best result on every phone of every manufacturer: never a rough fallback because it is
simpler, never a way that only fits the reference phone. When a vendor's hardware gives its best result only
through the vendor's own driver code (a kernel driver plus its userspace half), Lumen uses that code, started
the generic way (D63: from the vendor's own init script, as the user, groups and caps it names, like the HALs),
picked from what the kernel reports, never from a phone list. Device safety rules stay absolute (never nvdata, persist, etc.).
First case (D67): MediaTek's battery driver reports no charge until its fuel-gauge daemon runs; the kernel says
it waits for one (`FG_daemon_*` on the battery device), so Lumen starts the vendor's gauge daemon (accurate
charge), not a voltage estimate. Its nvram helper (writes calibration to nvdata) is never started.

**D69 · 2026-12-14 · Change PIN on the boot PIN screen; the test phone's PIN is 1234.**
A "Change PIN" switch under the keypad (beside developer mode): the current PIN, then the new one twice; the same
data key is wrapped again under the new PIN (no data lost, no format). Wrong current PIN counts like any wrong PIN
(D61). The header's second copy is written first, so a power cut leaves the old or the new PIN working, never
neither. A copy of the old header taken before the change still opens with the old PIN (the key is the same; a
fresh key needs a reset). Settings later calls the same code. The reference phone's test PIN is 1234 (test data
only), kept in .private/test-pin for `lum pin`.

**D70 · 2026-12-15 · B1 step 2: screen sleep + suspend; screen off after 1 minute.**
With no touch the screen dims, then turns off after 1 minute (a setting later): backlight through the kernel's
LED/backlight class, panel off through the vendor composer's power mode. The power key turns it off and on. While
the screen is off the phone suspends to RAM through the kernel-standard `/sys/power/state` with the `wakeup_count`
handshake, and wakes on the power key, the charger or an alarm. Off-mode charging and power-off at empty come later.

**D71 · 2026-12-15 · B1 step 3: clean power-off; a short notice before turning off at empty.**
Holding the power key opens a menu with Power off and Restart. When the battery is empty (the kernel reports 0%
and no charger feeds it, as Android decides it) the phone turns itself off cleanly. Either way apps and services
are stopped, /data is synced and unmounted (its dm-crypt mapping removed), then the kernel powers off or
restarts. At empty a full-screen "Battery empty, turning off" shows for about 2 seconds while this happens. The
charging-while-off screen comes after this step (its own decision: it touches the boot path).

**D72 · 2026-12-15 · B1 step 4: a charging screen when plugged in while off.**
When the boot loader starts the phone because a charger was connected while it was off (the reason it passes the
kernel), Lumen does not start the full system: init shows a charging screen (battery level, charging animation),
starts only what charging needs (the battery's driver half), lets the screen sleep, and starts the full system
when the power key is held. Unplugged there, the phone turns off again.

**D73 · 2026-12-15 · The device's boot logo may be written.**
`logo` joins the partitions Lumen may write (with boot, recovery, super/system, userdata). xtask builds the
image from Lumen's artwork in the format the vendor's own logo partition uses (read from what the phone ships),
backs the partition up and verifies by read-back, as for boot. Each vendor's logo store is a backend (MediaTek
`logo` first; others when a phone of theirs is here).

**D74 · 2026-12-15 · A live home background drawn on the GPU.**
The home background is a modern abstract scene (soft light shapes in depth) drawn by Lumen's renderer each frame,
moving slowly, with parallax as the home screen scrolls and apps open. It moves only while it is seen: no frames
when nothing changes for a while, none with the screen off. The look may be designed and previewed in Blender.

**D75 · 2026-12-15 · Lumen's boot splash is animated in code.**
init draws Lumen's light mark itself (no image files): it blooms at start, breathes while the system starts, and
flows into the PIN screen. Sharp at every resolution, the same on every phone.

**D76 · 2026-12-16 · Wi-Fi (tasks/W1.md).**
(1) Bring-up by what works best for all phones and manufacturers, without Android: Lumen's own property service in
init. Vendor processes set properties the way their libc does; init stores them and runs the vendor scripts'
`on property:` blocks (the actions it already runs for boot events). Every maker chains connectivity (Wi-Fi, BT,
GPS, modem) this way; no Android program is involved (as with Lumen's own binder and service managers).
(2) The vendor's wpa_supplicant (a vendor HAL process, D63) is driven through hostap's control socket; Lumen starts
it and picks the socket path. The chip is powered through the vendor's Wi-Fi HAL (IWifi), IP through Lumen's own
DHCP, netlink and DNS code. (3) Step 1: the stack (on, scan, join, IP, DNS), a status icon and a network list;
passwords from the computer (`lum wifi`). Step 2: an on-screen keyboard (its own design, asked first).

**D77 · 2026-12-16 · Which vendor boot steps Lumen runs (W1).**
init runs the hardware setup of the vendor's scripts, on every phone: for the boot events (in Android's order) and
for `on property:` blocks when their condition holds: loading modules, writing settings, making folders, ownership
and modes, links, setting properties. It starts the vendor's early hardware class (`early_hal`: firmware loaders,
keymaster) at boot. Every other vendor service stays on demand (D3); programs on /system never run (D63); Android
-only steps (SELinux labels, mounts Lumen owns, `exec` of system tools) are skipped and logged once.

**D78 · 2026-12-16 · One vendor edge (chose the recommended option).**
Lumen's own code never uses Android names, properties or protocols. Everything Android-shaped sits in the vendor
edge, which translates for the vendor's drivers and HALs and for what the bootloader hands over: the crates
binder, composer, vintf, apex, sm, hwsm, vendorrc, props, gles (the vendor's GPU driver), and in init the modules
vendor, hal, vendorboot, propsvc, logsink, and the sensors crate's hal module (D130). Each says so in its first doc line ("Vendor edge (D78)"). The rest of
Lumen asks the edge in Lumen's terms (e.g. `props::Boot` for the serial, slot and charger boot; `system_up` for
what Android calls `sys.boot_completed`). Formats the hardware itself uses (boot image, LP metadata, AVB, evdev)
are not Android-shaped protocols and keep their own crates.

**D79 · 2026-12-16 · Vendor calibration data + vendor helpers (W1).**
(1) The vendor's own data partitions its fstab mounts under `/mnt/vendor/` (calibration and MAC addresses:
MediaTek nvdata, nvcfg, protect; Qualcomm persist) are mounted read-only at the `fs` event, for the vendor's drivers
and helpers. The block device is made read-only in the kernel first (BLKROSET) and the journal is never replayed
(`noload`): nothing is ever written there; the never-write list stays absolute. (2) In `on property:` blocks that
the vendor's own processes trigger (a set on init's property socket), `start`/`restart` of a program on /vendor
or /odm starts it: the vendor's chain reacting to its drivers (MTK: connsys ready → `wlan_assistant` hands the
Wi-Fi calibration to the driver). Never a program on /system (D63); USB stays Lumen's. Other vendor services stay
on demand (D77).

**D80 · 2026-12-17 · Clients of the vendor's HALs start once the drivers' helpers have reported (W1).** Lumen services of stage *Settled* (wifid) start when every service manager is ready, no
vendor one-shot of the boot still runs, and every **driver helper** has reported. A driver helper is read from the
vendor's scripts: a daemon started in the same `on` block that loads a kernel module (MTK: `wlan_assistant`, next to
the Wi-Fi driver's `insmod`). It has reported once it set a property (MTK: `vendor.mtk.nvram.ready=1` after handing
over the calibration) or ended. No names in code; a helper that never reports holds its clients back and is logged.
On Android the same order holds only because Wi-Fi comes on long after boot; the vendor's HAL waits for nothing.

**D81 · 2026-12-17 · The on-screen keyboard is the shell's own sheet (W1
step 2).** The keyboard is part of the shell, drawn with the UI toolkit like the power menu and the file picker
(D64): no keyboard process, no extra surface, no key events to apps. What is typed stays in the shell until it is
handed over as finished text (a Wi-Fi password goes only to wifid; apps get text through the app protocol later).
First layout: QWERTY with shift (once / lock), numbers + symbols pages covering printable ASCII, backspace that
repeats while held (toolkit `on_hold`), a show/hide toggle for passwords. Other languages and layouts later.

**D82 · 2026-12-18 · Who may set which property: the vendor's own SELinux policy, read, not run (AUDIT S11).** init's property service answers a vendor process as Android's SELinux would,
from the policy files the partitions ship (the platform's, its mapping for the vendor's version, the vendor's and
odm's): the program's label (`file_contexts`) and init's type transitions (or the script's `seclabel`) give the
domain, the policy's `property_service set` rules say which property types that domain may set, `property_contexts`
which type a name has. (1) The domain is recorded when init starts the service, kept by pid until init reaps it; a
process a service forked has its service's domain, or the transition for the program it runs. (2) Enforced from the
first version, each refusal logged. Lumen's own services are not in the vendor's policy: they keep the uid rule.

**D83 · 2026-12-18 · The shell is an init service in the image, with its own uid and measured limits.** The installed phone stopped at the background after the PIN: the shell was only ever pushed over USB.
Now it ships in the image (`/lumen/bin/`, the vendor linker namespace for Lumen programs) and init starts it once
/data is open and the vendor's boot has settled, restarted with the reason logged like every service (D39). It runs
as a Lumen uid (D38) with only the capabilities and system calls it is measured to use (`systrace`), and reaches
only what it needs: the GPU, input, the composer, the backlight, sleep, and the sockets of Lumen's own services it
talks to (power menu, Wi-Fi, apps), each granted to its uid by name, not by being root.

**D84 · 2026-12-18 · A lock screen on every wake, unlocked with the PIN.** When the screen comes on
after being off, the shell shows a lock screen (clock, date, battery, Wi-Fi) over the live sky; a swipe up shows the
PIN pad. The PIN is checked by lumen-init with the same guard as at boot (D56–D58: the same key derivation, about
1.7 s a try, the same wrong-PIN count and limit); the shell never holds or compares the PIN itself. Nothing behind
the lock (apps, Wi-Fi list, power menu other than off) is reachable until it opens.

**D85 · 2026-12-18 · Home screen: icons and a glass dock.** The home shows only installed apps, as
rounded icons with their name below, in a grid; a frosted-glass dock with four favourites at the bottom; the time in
the status bar and a slim clock/date line at the top; the live sky (D74) shows through. No placeholder apps.

**D86 · 2026-12-18 · An app ships a vector icon.** A `.lum` app (D54) may carry a small vector icon
(shapes and colours, our own compact format, read as foreign bytes) that the shell draws sharp at any size; an app
without one gets a coloured tile with its initial, its colour derived from its id.

**D87 · 2026-12-18 · Change PIN and developer mode move to Settings; the PIN after boot is typed in the shell.**
(1) The
boot PIN screen asks only for the PIN (or has a first PIN chosen); its "Change PIN" and "Developer mode" switches
go (amends D62 (1), D69). (2) Settings is a system screen inside the shell, opened from a Settings icon on the
home (like the Wi-Fi list, no app sandbox): Wi-Fi, Change PIN, Developer mode, About. (3) After boot the shell
draws the PIN pad (lock screen D84, Settings) and hands the typed digits once to lumen-init over a socket only the
shell's uid may use, then wipes them; init checks them with the boot guard, the same wrong-PIN count and limit
(D61), and changes the PIN with the same code (D69). Amends D59 for after boot: the shell sees the PIN while it is
typed. (4) Developer mode is turned on in Settings with the PIN and lasts until the next restart (as D62); the
computers asking to connect appear in Settings with Allow, in place of init's developer screen.

**D88 · 2026-12-18 · Everything an app does goes through the SDK, with a full-custom path.** An app
reaches the system only through the SDK (D49), and the SDK never limits an app to the system's ready-made parts:
for every capability it offers both a ready-made part and a way to do it all yourself, so games and unusual apps
can do anything. Text input: a system text field (the system's field and keyboard, the text sent to the app) and
the raw path (the keyboard's keys and the text they make, touch, own pixels, D65) for apps that draw their own.
Applies to every future SDK feature (calls, sound, sensors, …).

**D89 · 2026-12-18 · The app SDK: one SDK, two mixable layers.** (1) The UI
kit: the app describes its UI, the system draws, lays out and animates it (D49's tree; a slow app never drops a
frame), widened to a full set of parts (text field with the system keyboard, lists, images, toggles, sliders,
sheets, a page stack, tabs) and a declarative Rust API in the shell toolkit's style that sends only the changes.
(2) The surface: the app draws its own pixels (CPU now, D65/D66; GPU with OpenGL ES first, Vulkan next where the
vendor ships it), with raw input (every touch with ids and timestamps, keys, keyboard text on request, D88),
frame timing, full screen and keep-awake; sound and sensors as they arrive. A surface is a node of the tree, so
both mix in one app, over one connection, in the C ABI too. (3) Order: typing (system field + raw keys), then raw
touch and full screen, then the widget set and API, then GPU in apps; telephony later.

**D90 · 2026-12-18 · Lumen is the defence for the age of AI attackers (rule for the whole project).** Every design
assumes an attacker who finds bugs by machine, at scale: least code and least privilege, nothing reachable by
name, no secret stored unwrapped, verified new technology (post-quantum hybrids D16, hardware keys) wherever it
works, fast signed updates, and builds anyone can reproduce and check. A protection counts only when every phone
has at least a generic floor of it. So that later work keeps the same philosophy, the rules live in CLAUDE.md ("Built as the defence", "Honest status"), the open
work in AUDIT.md (audit 2026-12-18).

**D91 · 2026-12-18 · "All phones" is proven by a vendor corpus and a virtual phone (AUDIT U1).** Public firmware of about ten phones (Tensor, Qualcomm, Exynos, Unisoc, MediaTek; Android 8 to
16; one and two slots; HIDL, AIDL, APEX) is unpacked outside the repo; host tests run every vendor-edge reader
over it and report what each phone would get. The image also boots in an arm64 virtual phone (GKI + KMS path). A
step is done for all phones only when both pass.

**D92 · 2026-12-18 · Vendor code is confined by the vendor's own SELinux policy (AUDIT S15).** Lumen loads the policy the partitions ship into the kernel (a kernel feature; no Android
program runs, D63), compiled by our own compiler (D14) with Lumen's domains added, enforcing. Every HAL is held as
its maker tested it, on every phone.

**D93 · 2026-12-18 · Boot trust: Lumen's own AVB key where the phone accepts one (AUDIT S14; answers D56's open point).** xtask signs boot/vbmeta with Lumen's AVB key; on phones that
accept a user key the bootloader is relocked on it and the disk key is bound to the verified-boot state through
the hardware keystore. Phones that cannot (the reference phone: `seccfg` stays never-write) say so on the
dashboard (D23).

**D94 · 2026-12-18 · The signed system updater comes before M5 (AUDIT S19).**
A signed (D16), rollback-safe system update is built after the critical audit fixes and the GKI work, ahead of
the second-phone milestone; the dashboard shows the vendor patch level Lumen cannot fix.

**D95 · 2026-12-18 · An app image is proven plain before the kernel mounts it (AUDIT S27; adds to D54 (1)).** Before any mount, appd's own strict reader proves a `.lum`'s ext4 image is exactly
the plain shape Lumen's `ext4fmt` writes (no journal, no extent trees, no xattrs, no hashed directories, every
block accounted for); anything else is refused. The kernel's ext4 code never sees a shape a stranger chose.

**D96 · 2026-12-19 · The app life cycle is designed before more SDK is built (AUDIT FL5; goes before D89 (3)'s order).** The options for app states (shown, hidden, frozen, ended), what an app
is told and when, background work, notifications and the order apps end in when memory runs out are written up and
put to the maintainer before the next SDK step.

**D97 · 2026-12-19 · The shell is split (AUDIT FL6, with FL2 and FL3).** A
compositor library (frame loop on `lsys`'s event loop, app windows and surfaces), the system screens as modules on
it, the dev/test harness as a dev-only program. Proven by the same frame measurements as before.

**D98 · 2026-12-19 · Who does what after the audit.**
The audit's safety and low-level items (init, lsys, sandbox, storage, crypto use, boot, the event loop and frame
pipeline, build gates) are done first, by whoever leads the work, each with proof on a device. Higher-level work
(system screens, apps, SDK widgets, docs) is written up as task files in docs/tasks/ so that anyone, or a smaller
AI model, can pick it up.

**D99 · 2026-12-19 · At least as compatible as LineageOS (more is better).** Every phone model LineageOS
officially supports must run Lumen through the one generic image (D15: no per-model builds), and so must the
newer phones Lineage does not support. Lineage's device list is the checklist for the vendor corpus (D91). Order
: phones that shipped with or were updated to Android 8 or newer first;
phones from before 2017 without a vendor partition come as a later release. Support may arrive release by
release; a release says honestly which phones it was proven on.

**D100 · 2026-12-19 · A user or group name the phone states no id for gets a private one .** Makers compile names into their own Android (corpus: `aoad` on Pixel 6 and 9, `bridge_rw`
on a Samsung); no file on the phone gives the number. Lumen gives such a name an id from a block Android leaves
unused (4000-4999), worked out from the name alone, never one a file of the phone gives another name, and logs
it. The service that names the group and the device rule that names it still meet; nobody else holds it. Not
chosen: reading the number out of Android's C library (depends on its inner layout and ends when Android's
system partition goes), or skipping the rule or group.

**D101 · 2026-12-19 · `init_boot` may be written.** Phones that launched
with Android 13 or newer keep the generic ramdisk in `init_boot`, not in `boot`; Lumen's ramdisk goes there on
those phones. The may-write list is now `boot`, `init_boot`, `recovery`, `super`/`system`, `userdata`, `logo`.
`vendor_boot`, `vendor_kernel_boot` and everything else stay never-write: Lumen reads the vendor's ramdisks and
leaves them as they are. (The reference phone has no `init_boot`.)

**D102 · 2026-12-19 · One installer for every phone: `lumen-install` (maintainer asked for an easy, dedicated
installer and left the design open).** Lumen's image is the phone's own kernel plus Lumen's ramdisk, so a release
is two things: the signed ramdisk (the same file for every phone) and the installer. Nothing a maker wrote is
redistributed: the installer builds the phone's image on the user's computer from the phone's own boot image
(taken from the maker's factory download, or a backup). (1) A program of its own, `lumen-install`, with Lumen's
own fastboot client (the bootloader protocol every unlockable phone speaks), on Linux first, then macOS and
Windows. (2) Four steps a user can stop after: `check` reads the phone's identity and says what is known about
that model, writing nothing; `try` starts Lumen once from memory where the bootloader allows it, writing nothing,
with a time limit that returns to the old system; `install` writes `boot` or `init_boot` only on models marked
proven, after keeping the original image as the way back, and says plainly that user data is erased; `restore`
writes the original back. (3) The support level of a model (proven, try only, unknown) comes from `devices/` and
the firmware check, never from a guess. (4) The installer refuses a ramdisk that does not carry the project's
hybrid signature (D48); release files are signed on the maintainer's machine, never in CI (D16). (5) Unlocking
the bootloader stays the user's own explicit step: the installer explains it and what it erases. Not chosen: a
web page that flashes from the browser (WebUSB: a second code base in a language D2 excludes, and Chromium only);
prebuilt full images per model (would redistribute makers' kernels and need a build per model, against D15).

**D103 · 2026-12-19 · Lumen's programs live on the system partition, proven block by block (AUDIT U10).** The boot
image cannot hold all of Lumen on every phone (7.4 MiB today; some phones have under 2 MiB spare). (1) The
ramdisk keeps `lumen-init` and what it needs to reach storage. (2) Everything else is one read-only image on the
phone's system area: a logical partition in `super`, or the `system` partition on phones without `super`. (3) Init
opens it only through dm-verity with the root hash from the signed ramdisk (D48), before any program in it runs;
a block that does not match is an I/O error, never executed. Attacker stopped: one who can write the system area
but not forge the project's signature. (4) It is there before the PIN is typed. Not chosen: an image file on the
data partition (locked until the PIN, gone with a data wipe); both ways at once (two paths to keep secure).

**D104 · 2026-12-19 · Per-phone parts of the boot image: plain values from the installer, never code (AUDIT U14).**
One release file serves every phone (D102), so what differs per phone is read from the phone by the installer and
put in front of the signed archive (as the try settings are, D102). (1) Init takes from there only a short fixed
list of plain values (today: the hash-tree values of the maker's partitions, the restart-flag partition's name);
every other line is ignored. (2) Nothing executable comes from there: programs and kernel modules run only from
project-signed archives or the image of D103. (3) Without the front part the phone is as one without such
values (D47 (3)): the maker's partitions are mounted unverified and the log says so; a line that does not read
leaves its partition unmounted; values that describe another image than the partition holds (replaced since the
factory) count as none, and that is said. Attacker stopped: one who edits the unsigned part gains no code
execution and cannot widen what init accepts. Not chosen: a per-phone key made by the installer (protects only
where the bootloader can be locked again with an own key); a project-signed file per model (a phone would work
only after its model was submitted, against D15).

**D105 · 2026-12-19 · The programs image arrives through Lumen's own set-up mode (D103).** A bootloader's flashing
mode cannot write inside `super` on most phones. (1) When init finds no programs image that matches the signed
root, it starts set-up mode instead of the system: a screen that says so, and one receiver that takes the image
from `lumen-install` over USB. (2) The receiver makes room for a logical partition in `super` (or uses the place
D103 names), writes the image, reads it back against the signed root, and only then restarts into the system.
(3) It accepts nothing but an image whose hash tree ends in the root the signed ramdisk carries: the PC and the
cable are not trusted. Attacker stopped: one at the USB port during set-up cannot plant programs. (4) Updates
use the same path. Not chosen: flashing a whole new `super` from the PC (needs every maker's full factory
download, rewrites the maker's partitions); the maker's recovery tools (Android programs, D63; differ per maker).

**D106 · 2026-12-19 · First start: welcome, PIN, Wi-Fi, ready; in two parts with one look.** Shown once on a phone
whose data partition has no PIN yet. (1) Welcome and "choose a PIN" are drawn by `lumen-init` (it already owns
the PIN screen; the data partition cannot open before the PIN exists). (2) Joining Wi-Fi (can be skipped) and a
short "ready" screen run right after as a normal system screen in the shell, with its privileges only. (3) The
seam is not seen: same type, colours and motion. (4) Nothing that protects data can be skipped, nothing is sent
anywhere, everything else stays in Settings. Not chosen: all of it in init (Wi-Fi before the system is up, more
code at the highest privilege, against D90); a fuller flow with language and time zone (no system support yet).

**D107 · 2026-12-19 · Phones without `super`: Lumen's programs lie at the end of the data partition (changes
D103 (2)).** D103 put them on the `system` partition there, but that partition holds the maker's libraries the
phone's drivers load, so it cannot be overwritten. (1) On a phone with no table of logical partitions and no
partition named `lumen`, the last 64 MiB of `userdata` are kept for the programs image; the encrypted data ends
before them. (2) They are opened as everywhere: only through dm-verity with the root from the signed ramdisk,
before the PIN. (3) Lumen's own erase keeps them. A wipe of `userdata` from the bootloader removes them: the
phone then waits in set-up mode (D105) for the image again. (4) Set-up writes there only when no Lumen data
reaches into that room; on a phone coming from another system this is the first write to its data partition,
before a PIN is chosen, so the installer must say that installing erases the phone's data. Not chosen: `cache`
or the other slot's `system` (two ways to prove, and it destroys the maker's fallback system on two-slot
phones); everything in the boot image there (phones with a small boot partition could not be supported).

**D108 · 2026-12-19 · A try that can be written: only the start-up partition, everything else read-only (adds to
D102).** Most bootloaders start nothing from memory, so "try before you install" did not exist there: the first
start of Lumen was the install. Now: (1) `lumen-install try --write` writes Lumen's signed start-up to the
start-up partition (`boot`, or `init_boot`) with the try settings in front, and nothing else. (2) That start
runs in try mode (D102): every storage device read-only in the kernel, the data partition never opened; on
top, no program can hold CAP_SYS_RAWIO and the storage's raw-command nodes (`bsg`) are not made; Lumen's
programs are received into memory and proven against the signed root as always; the try ends at its time limit.
(3) It is allowed on a model Lumen was never tested on, with a plain warning: this is how a model gets tested.
(4) `restore` writes the phone's own start-up image back (the file given to the installer, kept beside it; on
two-slot phones to the slot it was kept for, which is made the starting one). `install` after a try is the step
that erases data; on an untested model it needs `--untested-model`. Attacker stopped: none new; it removes the
reason to install blind. Honest limits: the bootloader itself may write its own log partition while in fastboot
mode (seen on the reference phone); raw commands by the maker's kernel drivers are not covered; two-slot phones
are unproven. Not chosen: a try from the `recovery` partition (not every phone has one; kept as a later extra).

**D109 · 2026-12-19 · The boot-command block is on the may-write list, its first 32 bytes only (closes S26).**
A restart into recovery leaves "boot-recovery" in the bootloader's command partition (`misc`, `para` on
MediaTek; the name comes from the image's settings); left there, every later start goes to recovery. Init
clears it at start: it reads the first 32 bytes and writes 32 zero bytes only when they begin with
"boot-recovery". Nothing else in that partition is ever written, and not at all in try mode. The rule in
CLAUDE.md said otherwise; it now names this. Not chosen: never writing it (a phone sent to recovery would stay
there until another system clears the command).

**D110 · 2026-12-19 · The app kit: the system's style is data, apps name roles, parts are SDK code (builds D88,
D89).** (1) One style for the whole system (`crates/style`): typed tokens (colour roles, type scale, spacing,
radii, elevation, springs) and modifiers the user sets (dark/light, accent, contrast, text size, roundness,
motion); the shell, the PIN screen and every app resolve the same ones. (2) In the app protocol a colour, text
style or spring is a role the system resolves (restyled live, no message to the app) or a raw value: ready-made
and full custom mix per node. (3) The shell gets few primitives (box, label, image, surface, text field,
scroll list, gestures, state looks); buttons, toggles, sliders, sheets, tabs, page stacks are kit parts: SDK
code built from them, each replaceable. Why: least code in the trusted process (D90), and nothing the system's
parts can do that an app's own cannot (D88). (4) A declarative Rust API (`view` from state, keyed diff in the
app's process) over the retained protocol; the retained calls and the C ABI stay. (5) An app may ship token
overrides; the user's access choices (contrast, text size, reduced motion) always win. Plan and research:
docs/tasks/K1.md. Not chosen: widgets as shell primitives (every new widget would grow the trusted process and
the protocol); a web-style stylesheet language (an interpreter, D2).

**D111 · 2026-12-19 · Phone health: one dashboard for system and security, a system screen, protections first
(builds D23, D90).** (1) One screen, not two: a sentence on top, then every protection with what it is on this
phone, then the system's numbers; each protection opens in depth (what it is for and who it stops, what the
owner can do, the exact facts). Simple first, depth one tap away. (2) It says which protections the phone has
and which it has not: four levels (on, weak, missing, not known). What the system cannot read is "not known",
never "on". (3) A system screen now (Settings, Phone health), not an app: the facts come from one read-only
report lumen-init puts together from what it holds (`health` request on the PIN socket, the shell's uid only,
never while locked), so the shell gains no right. It can become a kit app later on the same report. (4) First
version: protections and system numbers. Activity (who talked to whom, sensor use, what was blocked) is shown
as not recorded until the event log exists (AUDIT FL8); it is the next step. Plan and research:
docs/tasks/H1.md. Not chosen: two dashboards; waiting for the app kit; the event log first.

**D112 · 2026-12-19 · The shell starts with the service managers, not behind a driver's helper (amends D80; speed audit).** Asked by the maintainer ("continue with the open speed items", docs/SPEED.md finding 2). D80's wait
(no vendor one-shot running, every driver helper reported) is for **clients of the driver being brought up**
(wifid). The shell uses only HALs started when asked for (composer, allocator), so it starts as soon as every
service manager is ready (stage *Managers*). Read from what the service is a client of, no names in code.

**D113 · 2026-12-19 · Vendor drivers are brought up as Android does it, or better; driver helpers start at boot (widens D68, D80).** Maintainer: do it as LineageOS does, no reinventing what is proven (docs/DRIVERS.md). Lumen's own
code gives the vendor's drivers what Android's init gives them: the service options of the vendor's scripts, the
control groups they name, the kernel settings a vendor kernel is tuned for. At boot Lumen starts the vendor
services that **feed a kernel driver** (thermal policy, sleep controller loader, calibration, battery data,
display tuning), read from the vendor's scripts, not only those the kernel reports waiting for. HALs stay on
demand. The maker's loggers and crash collectors are never started. No Android program runs (D63 holds).

**D114 · 2026-12-19 · Calibration partitions stay read-only; the vendor's daemons write to a copy.** The maker's calibration partitions (MTK: nvdata, nvcfg, protect) are mounted read-only and never written
(device safety). Daemons that save state there (calibration, battery learning) see a writable copy kept on
Lumen's encrypted data, made from the real partition; the real one is never at risk.

**D115 · 2026-12-19 · Installed: every partition but Lumen's own is read-only in the kernel.** From the moment
its node exists, each partition of the phone's storage is held read-only (BLKROSET), but Lumen's data and the
partition the logical partitions are mapped from. Lumen's own writers (the installer through the bridge, the
boot-command clear, the partition table) lift the hold for their one write. It stops the ordinary writes of a
vendor daemon running as root (the calibration daemon is made to write `nvram` and `proinfo`); it does not
stop an attacker who is root, who can lift it. Only then is the calibration daemon started.

**D116 · 2026-12-19 · As few maker programs as possible; Lumen's own code, with open source as example and proof.**
A maker's program runs on the phone only when a driver does not work without it and Lumen cannot do its job
itself; each one that runs has its need and its proof written down (docs/DRIVERS.md section 9). Where open
source (LineageOS device trees, kernel sources) shows the interface, Lumen does the job in its own small code.
And super secure (D90): a maker program that must still run gets the least it needs (user, capabilities, what
it can write), and Lumen's own replacement is foreign-bytes code like any other. Narrows D113: "the helpers Android starts" is not a reason to start one. The calibration daemon is not started
at boot.


**D117 · 2026-12-20 · Init: the kernel's device events and firmware requests have a thread of their own.**
Asked after the code audit found the stall: init's one loop (D39) both answered the kernel's requests for firmware
files and ran the maker's start-up steps, and a driver being loaded in such a step that asks for a firmware file
waited for a loop that was busy loading it (up to 60 s a file; seen once as 61 s). Maintainer: own thread. So one
thread in init reads the kernel's device events: it makes the nodes, answers firmware requests and wakes what
waits for a device; the loop is only told that something changed. Narrows D39: the loop stays the one place for
processes, services and shutdown; nothing the kernel may wait on is served from it.

**D118 · 2026-12-20 · A debug phone may run without a PIN.** Maintainer: "remove pin when debugging", so that a
phone debugged over Wi-Fi comes back by itself after a restart (the saved network is in the encrypted data, which
a PIN would keep closed until someone types it). Only a dev image can be told so: `pin=off` in its settings,
written by `xtask` when the developer's private file `.private/no-pin` exists; a release init never reads it.
After the PIN is typed one last time the data key is kept as it is; no PIN is asked for or chosen. Such an
image has an open root bridge on USB anyway, so its data was never protected from whoever holds the phone; the
boot log says "DEBUG PHONE" at every start. An image without the switch asks to choose a PIN again and moves the
key under it (D60). Narrows D56 ("every phone chooses a PIN") for debug images only.

**D62 (3), built 2026-12-20.** The bridge on a network: `lumd --net` (port 5039), `lum` with `LUM_NET`. Every
session there is encrypted (X25519 + ML-KEM-768 into HKDF-SHA-256, ChaCha20-Poly1305 records, all libcrux) and
must sign in with an approved key, in dev images too; the signature is tied to the session's key exchange, so
someone in the middle cannot pass it along. Dev images do not ask for the developer switch at each start on a
network session (their USB bridge is open anyway); release images do. Not built: a key of the phone's own, so the
computer does not yet know which phone answered.

**D119 · 2026-12-20 · A program in a crash loop is started again after a growing wait, never left stopped.**
Asked after the audit (O7): D39 stopped a service that ended 5 times within 60 s until the next start of the
phone; for the shell or the bridge that is a phone that shows nothing or cannot be reached. Chosen: from the
fifth such end on, init starts it after a wait of 1 s, 2 s, 4 s … up to 60 s, for Lumen's own programs and the
maker's alike, each time with a log line naming the ends; the waits go back to none once a run lasts 60 s. No
busy loop (D18: the wait is not a retry of a call, it is the rule for a program that keeps ending), no dead
phone. Replaces D39's "a crash loop stops".

**D120 · 2026-12-20 · Asleep, Wi-Fi stays connected and only packets for this phone wake it.**
Asked after the audit (O8): with the screen off and no cable the phone slept but was woken several times a
second, by every broadcast on the network, and lost and re-joined its link around those sleeps (41 sleeps in
100 s). Chosen over leaving the network during sleep: the phone stays joined, so messages and notifications
arrive, and Lumen tells the Wi-Fi driver what may wake the phone. First the kernel's own wake-on-wireless
interface (nl80211); a maker's driver command only on a phone that offers nothing else, in the vendor edge
(D78), picked from what the driver reports (D15). Lease times are counted across sleep. Until this is built a
debug image stays awake while its network bridge listens; a release image has the fault. Task: tasks/W2.md.

**D121 · 2026-12-20 · The look: living light (deepens D6).** Maintainer, asked as a prompt after research
(docs/tasks/V1.md). Panels are glass that bends what lies behind at its edges, with highlights that move as the
phone tilts; one light source lights the whole system and every app, so shadows and depth agree everywhere
(the system draws every app's tree, D49). The full effect runs where the GPU has room; a weaker GPU gets a
simpler glass picked by measurement, and 60 fps stays the floor (D5). Not chosen: calmer frosted glass only;
flat colourful shapes (Material 3 Expressive's way).

**D122 · 2026-12-20 · Navigation: the phone is one continuous space.** Home, open apps, the app switcher and
Settings are places in one depth, reached by zooming and swiping. Every motion can be caught and reversed
mid-way. What is tapped morphs into what it opens, across apps too: an app marks the node that stands for a
thing, and the system carries it into the next screen. Not chosen: separate screens with slides and fades.

**D123 · 2026-12-20 · Home: live cards above an app library (replaces D85).** The top of the home shows live
glass cards (next event, music, messages, timers). Apps send data only, in a fixed shape the system checks
(foreign bytes); the system draws the card, so no app code runs on the home (D90, battery). Below the cards all
apps as one scrollable library with search. The card protocol is designed with the app life cycle (D96). Not
chosen: D85's grid and dock restyled; cards with search only.

**D124 · 2026-12-20 · Feel: motion, haptics and sound from one token set.** Every spring, snap and state change
has a matching subtle haptic and an optional soft sound, made from the same tokens as its motion (style,
D110), so apps get them with no code and the three stay in step. Haptics come with the first vibrator backend
(kernel force-feedback or the vendor's vibrator HAL, D15); sounds when audio exists. Not chosen: haptics only;
visual only.

**D125 · 2026-12-20 · SDK: describe the screen, the system adds the rest; live reload for developers (builds
D89, D110 (4)).** An app is Rust state and a view function; motion, glass and light, morphs, haptics, dark and
light, and access needs come from the system with no extra code. In developer mode a changed app build on the
PC replaces the running one on the phone within a second, its state handed over, over the approved debug
session only (D62); a release phone has no such path. Not chosen: the SDK without live reload.

**D126 · 2026-12-20 · The first signature parts: morphing sheet, lifted context menu, large title into a glass
bar, glass tab bar.** All four, as SDK kit parts on the system's primitives (D110 (3)), each replaceable by an
app's own.

**D127 · 2026-12-20 · Living type.** Inter as a variable font: weight and size move on the same springs as
everything else (a label firms up under the finger, a title flows into the bar size), sizes picked for the
screen so text stays sharp. Lumen's own rasteriser (D31) reads the variable font. Not chosen: fixed regular and
semibold faces.

**D128 · 2026-12-20 · Colour follows light and time.** The live sky (D74) passes through dawn, day, dusk and night
with the real sun where the phone is, computed on the phone from the time zone or a place the owner gives (no
network, no location permission). The accent and glass tint come from the sky or the owner's photo, always at
the contrast D110 guarantees; a pinned accent stays possible. Not chosen: an accent picked by the user only.

**D129 · 2026-12-20 · A standing hunt for assembly wins (sharpens D2, D5).** Maintainer: "stuff may be rewritten
in assembly to get 10-100x improvements"; confirmed as a prompt. The hot CPU paths are profiled on the cheapest
supported phone (glyph rasteriser, the CPU path of blur and glass, image decode, the sky, memory copies, protocol
encode/decode) and rewritten in hand-written ARM NEON (SVE where present) wherever a measurement shows a gain of
2x or more (maintainer: "even for a 2x win we should do assembly").
Each keeps its Rust version as the reference: a test checks both give the same output on random and broken
input, and the timing goes in docs/BENCH.md. Extras are picked at runtime by HWCAP: one image for every phone
(D15). Never the crypto primitives: those stay verified libcrux/HACL* (D16). GPU-bound work is not a target.
Scope (maintainer, 2026-12-20: "only for topics i ask i want assembly. like UI and system"): UI and system code
(renderer, toolkit, text, shell, init, system services), not dev tools, tests or apps. Rewrites only at logical
steps and on the maintainer's request ("only assembly rewrites at logical steps and things i ask for"); the first
is an audit of all UI and system code, measured on the phone, after V1 step 1 (answered as a prompt, 2026-12-20).
That audit optimises the whole of it as far as it goes, not only by assembly (maintainer: "whole UI and system
needs to be optimized as much as possible since its always running"): CPU time per frame and when idle, wakeups,
memory and GPU time of every always-running part, each measured before and after.

**D130 · 2026-12-20 · Motion sensors: one service, two backends (chose the recommended option).** The light on
glass (D121) follows the phone's tilt. A small Lumen service, `sensors` (its own uid, no capabilities, a measured
syscall list), reads the accelerometer through one interface with two backends picked from what the phone has:
the kernel's IIO files (mainline and phones whose driver is IIO), and the maker's sensor HAL. The HAL backend
loads the vendor's legacy sensor module in its own process (`sensors.<board>.so`, picked as `hw_get_module`
does; fewest vendor programs, D116); the vendor's HIDL 2.x / AIDL sensor service is a later backend for phones
that ship no such module. The service gets the groups the vendor's sensor service runs with (read from its rc,
D15). It gives out one thing: the light direction on the screen, to the shell's uid alone, and only while the
screen is on (the sensor is off otherwise). No app sees raw motion (D90: motion data reveals typing and place).


**D131 · 2026-12-20 · Quick settings: a glass panel pulled down from the top edge (chose the recommended
options).** Maintainer: "can you also add a sliding top menu? where there are some quick settings". A finger
pulling down from the status bar, over the home or any app, draws down a glass panel lit by the one light
(D121); it follows the finger on a spring and can be caught and pushed back at any point (D122). It holds what
Lumen controls today: Wi-Fi on/off and its network, a brightness slider, the dark/light look, lock now, the time
and battery, and a way into Settings. The system draws it (D49); no app reaches it. Not chosen: a system-info
row (health, storage, developer mode), a minimal set, opening it on the home only.

**D132 · 2026-12-20 · Settings lies on the sky, its rows glass; Light keeps meaning light (chose the
recommended option).** Settings moves off its solid page onto the sky, as the home and quick settings are
(D121): the home's cards leave the tree while it is open, the sky stays. Dark look: clear glass rows with white
text, as on the home. Light look: near-white frosted rows with dark text over the dark sky; what sits on the
sky itself (the title, notes) is white in both. Not chosen: the home's clear glass in both looks (Light would
then change apps only), keeping Settings opaque (cheapest on the GPU).

**D133 · 2026-12-20 · Ready before it shows: the renderer paints ahead a screen past the screen, and the quick
panel waits above it (extends D36; maintainer on the X1 proposal: "whatever is best, do that").** A layer that
comes onto the screen with a finger must not be painted in the frame that brings it: that frame was late at
every pull of the quick panel (24 caches, 10.7 ms). So: (1) the renderer paints ahead, in frames that have room
and after the hidden layers of D36, every stale layer that lies within one screen of the screen on any side;
(2) the quick panel is always in the home's tree, parked above the screen, taking no touch and letting every
touch through, not under the lock screen or the first start (D84). The same rule readies a list's next rows.
The cost is memory (about 6 MiB of caches for the panel on the reference phone), named in BENCH.md.

**D134 · 2026-12-20 · Assembly: written in doubt, kept under 2x where it runs for everyone, and bounded by what
the loop itself computes (sharpens D129; maintainer: "rather too much assembly than not").** A NEON routine
that measures under D129's 2x stays when it runs in every start or every frame and gives the reference's bytes
(start-up light 1.3x, sky 1.2x, app icons 1.4x). Each routine: the Rust reference kept, a test on random and
broken input that runs as arm64 in the check, a BENCH line. From the security audit of all assembly (X1): the
Rust code that decides a row may go to the assembly proves every load and store with the same arithmetic the
loop does (a bound from one multiplication is not a bound on a loop that adds), leaves spare where rounding can
differ, treats NaN as outside, and has a test that walks the loop's own indices. Never for crypto (D16).

**D135 · 2026-12-21 · A phone being debugged stays awake.** Maintainer: the phone must stay reachable over Wi-Fi
with the cable off, "when developer mode is on for example". With its screen off such a phone does not suspend and
its radio is not set to sleep (D120): the screen and backlight still turn off. Being debugged means: developer
mode is on (D62, until restart; Settings says "The phone stays awake"), or the build is a development one, whose
bridge is open from the start (a debug phone without a PIN, D118, cannot turn developer mode on). A development
shell sleeps as a phone in use does when started with `--sleeps` or `--wake-after` (the sleep tests, W2). A
phone that ships with developer mode off sleeps exactly as before. Cost: the battery, on the owner's own choice.

**D136 · 2026-12-21 · The name is LumenOS; "Lumen" is its short form.** Maintainer chose it: the repository is
`lumenOS`, and where the project presents itself it says LumenOS (README title, CONTRIBUTING, the picture for
links, the phone's About and welcome screens). Running text, crate names, paths and programs keep "Lumen"
(`lumen-init`, `/lumen`): changing those changes what runs on the phone and gains nothing.

**D137 · 2026-12-21 · A finger's path is evened out where the panel reports it in fits.** Seen on the reference
phone (maintainer: "scrolling is laggy when scrolling slowly"; 0 late frames): its touch controller reports a slow
finger creeping a pixel per report, then catching up in jumps of 5 to 12. `input::steady` follows each finger at
the speed of its last tenth of a second, behind the reports by as much as they stray from a straight line (8 units
at most; nothing on a panel that reports evenly), never past the newest report, and not at all above 700 units a
second or in a touch's first 75 ms. A recorded slow scroll comes out under half as uneven. Generic: read from the
reports themselves, no panel is named. `lum swipe … fits` imitates such a panel. Not chosen: a low-pass or a
speed-adaptive (one-euro) filter (30 to 90 px behind for the same evenness), a predictor (overshoots a finger
that stops).

**D138 · 2026-12-21 · The owner picks a city: it sets the clock's time zone and the sky's sun (completes D128).**
Maintainer chose it as a prompt. Settings gets a Place page with a built-in, searchable list of cities (name,
latitude, longitude, time zone with its summer-time rule). One pick gives the clock its local time and the sky
the real sun there (D128). No network and no location permission; the list and the rules are Lumen's own data
(D14), today's rules only (a rule that changes comes with an update). Until a city is picked the clock is UTC
and the sky keeps its night. Not chosen: a time zone alone with the sun guessed from it (an hour off at a
zone's edges); typed coordinates.

**D139 · 2026-12-21 · The app life cycle (settles D96; AUDIT FL5).** Maintainer chose each as a prompt.
(1) *States.* An app is shown, hidden, frozen or ended. Leaving it hides it: it is told "you are hidden, save
now", and a few seconds later it is frozen (no CPU, it can watch nothing). Coming back thaws it at once. When
memory runs low the system ends the apps not used for longest; an ended app opens again from what it saved.
(2) *Background work: named system jobs only.* An app asks the system for a kind of job (finish a transfer,
play sound, an alarm at a time, stay connected for messages). The system runs and limits each job; there is no
other way to run unseen. (3) *The open apps (the maintainer's addition: "a task manager when swiping up an app
to close, so you can see all open apps").* The switcher is also the task manager: a swipe up from the bottom
edge that pauses shows every open app as a card (its last picture; frozen ones too); a tap goes to it, a card
swiped up ends that app, one control ends all. Each card says what the app is doing unseen (its job, by name)
and lets the owner stop that job. Nothing runs that this screen does not show. (4) *Notices.* An app hands the
system a notice (title, text, its icon, what a tap opens); the owner is asked once per app, at its first one;
notices show on the lock screen (text hidden until unlocked) and in a list pulled from the top. No Lumen
server: an app that needs messages from the internet holds a "stay connected" job. Attacker stopped (D90): an
app that works, listens or drains the battery unseen. Not chosen: apps that keep running freely; ending an app
on leave; notices allowed until turned off.
