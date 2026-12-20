# Audit 2026-12-20 (the code itself: what it does, and whether it can be better)

Asked by the maintainer after the maker-program work (D116): read the core systems' code, the firmware-related
code most closely, fix what is worth fixing, prove it. This section is that audit; the older audits follow below.
Each finding says what the code did, what it does now, and what proves it. "Phone" = the reference phone.

## Read so far, system by system
| System | Read | Result |
|---|---|---|
| init: start-up, loop, hand-over between threads (`main.rs`) | whole | 4 fixed (A1–A4) |
| init: stand-ins for maker programs (`standin.rs`, `connsys.rs`) | whole | 1 reshaped (A5), 3 fixed earlier |
| init: firmware requests, device events (`vendor.rs`, `devnodes.rs`) | whole | 3 fixed (A1, A6, A7) |
| init: the maker's start-up scripts (`vendorboot.rs`) | whole | 3 fixed (A8–A10) |
| init: property socket, log socket (`propsvc.rs`, `logsink.rs`) | whole | 1 fixed (A11); log socket sound |
| init: supervisor (`services.rs`) | start, holds, driver halves | 2 fixed (A9, A12); rest open (O1) |
| property area (`props`) | whole | 2 fixed (A13, A14) |
| `lsys` (kernel calls) | panic sites, path calls, plain-file opens | 2 fixed (A15, A16); 96 unsafe blocks open (O2) |
| device-mapper (`dm`), battery, crypto wrapper | whole | no fault found; now under the no-panic lints |
| display: framebuffer backend (`display/fbdev.rs`) | whole | 1 fixed (A17) |
| drawing (`render`, `ui`, `text`), start-up light (`glow`) | panic sites | under the lints (A34–A36) |
| input (`input`) | event reading | no fault found; made panic-free by type (A18) |
| thermal table (`power/thermal_table.rs`) | whole | 1 fixed (A19); reader sound |
| vendor policy reader, script reader (`vendorrc`) | policy capabilities, mount table | 1 fixed (A10) |
| PIN: key guard, service after boot, wrong-PIN count (`pinkey`, `keyguard.rs`) | whole | 1 fixed (A21) |
| Wi-Fi daemon (`wifid`): DHCP, DNS, supplicant control, netlink | whole | 3 fixed (A22–A24) |
| bridge (`lumd`, `lumproto`, `lumlink`) | session start, sign-in, the new network path | built new (D62 (3)) |
| service managers, composer, app daemon, ION | every index, unwrap and unchecked sum | no fault found (S1) |

## Fixed
- **A1 Init could not answer the kernel while it was busy (D117).** One loop both answered the kernel's requests
  for firmware files and ran the maker's start-up steps. A driver loaded in such a step that asks for a file
  waited for the loop that was loading it: up to 60 s a file (seen once as 61 s). Now the kernel's device events
  and firmware requests have a thread of their own. Proof: phone boots, requests answered during the Wi-Fi
  driver's load; decision D117.
- **A2 A panic in init is a kernel panic, and nothing held the rule.** Init, and the crates it links (`lsys`,
  `props`, `dm`, `display`, `input`, `battery`, `crypto`), are now under the lints that forbid indexing, slicing
  and unwrap outside tests. 60 spots rewritten with checked access. `glow` and `text` followed (A34, A36).
- **A3 The battery was read on the loop** at every power event: the read goes into the maker's gauge driver,
  which may take its time. Now on a thread; an event during a read makes it read once more.
- **A4 Three copies of "send work to the loop and wake it"** became one (`post`).
- **A5 Three near-copies of the stand-in flow** in the supervisor became one table and one path
  (`standin.rs`): 113 lines fewer, decisions are plain functions with tests, and the hold no longer depends on
  the order a script names its programs in.
- **A6 Firmware files were read whole into init's memory**, with no bound. Now handed to the kernel piece by
  piece. A hand-over that fails half-way ends the request instead of marking half a file whole. Proof: test
  (300 KB image, broken request). No request on the phone has a file to hand over (the kernel loads them itself).
- **A7 A firmware name could lead to a pipe or device.** Makers link calibration files into their data
  partitions, where their programs can write; a pipe there would have held the serving thread for good. Now only
  a plain file is taken, opened without waiting. Names with a `..` part, absolute or empty: refused. Test.
- **A8 A pipe in the place of a `write` or `copy` target held init for good** (the open of a pipe nobody reads
  never returns). Now the open does not wait and a pipe or socket is refused; `copy` takes plain files up to
  16 MiB. Test with a real pipe.
- **A9 A maker's program was started by its path alone.** A script entry, or a link on the maker's partition
  that leads to an Android program, would have been run (against D63). Now the path is resolved and must be a
  file on the maker's own partitions that the kernel runs itself. Test. Phone: same programs run, none refused.
- **A10 A mount place from the maker's table went unchecked into a mount's option text** (the writable copy's
  layers): a `,` in it would have added options. Places and names with `,` `:` `=` `\` are not taken. Test.
- **A11 A process connecting without pause to the property socket held the loop** (accept until empty). Now at
  most 32 a turn.
- **A12 A boot could wait forever on a device the kernel lacks** (a stand-in's hold); a hold is now taken only
  when the kernel has announced the device. (Fixed 12-20 before this section was written.)
- **A13 Init trusted the shared property file.** To change a property it read offsets back from the file every
  process maps, with unchecked indexing and a walk without an end. The file is read-only for all but root, but
  a maker's program running as root with the right to override file permissions could damage it: init would
  panic (a kernel panic) or spin. Now init's truth is a private copy; the shared file is only written, in the
  order its readers need. No offset init follows and no value it acts on comes from shared bytes. Tests: file
  overwritten three ways while open; rings and wild links at open.
- **A14 A failed property add left half-made entries linked** while the count of used bytes was not moved: the
  next add was written over them. A failed add now takes back what it made. Test.
- **A15 A NUL byte in a path panicked `lsys`** (mount, unmount, make node, restart target): such text comes from
  the maker's mount table and scripts, and from the power socket. Now an error.
- **A16 Files a maker's program could have replaced are opened only as plain files** (`open_plain`,
  `read_plain`): no link, pipe or device, with a size bound. (12-20, before this section.)
- **A17 The framebuffer backend could place a buffer past the mapped memory.** With padded buffers and less
  memory than the driver's virtual size claims, the second buffer started half-way and ran past the end: a
  panic in init's splash. Buffers are now counted a slot apart and each must end inside the memory; a report
  where not even one frame fits is refused (the next backend is tried). Test with broken reports. Phone: 3
  buffers as before.
- **A18 Input events are parsed from a fixed-size array**, so no place in an event can be missing by type.
- **A19 The thermal table's writes ran on init's loop** (they go into the maker's driver). Now on a thread.
  (12-20, before this section.)
- **A20 The virtual phone's splash sometimes found the screen's card before its panel** and gave up (seen once
  in the check). A card without a panel is now waited for by the kernel's hotplug event, within the same limit.

- **A21 A changed PIN record could ask for a gigabyte** (the limit on the stretch's memory was 1 GiB): init would
  be out of memory, a kernel panic at every start. The limit is now what Lumen ever writes (128 MiB), and the
  memory is asked for, not assumed. The PIN service and the wrong-PIN count were read: no fault found.

- **A22 Any lease a DHCP server sent was taken**: an address of 0.0.0.0, a loopback or multicast one, a mask
  of no bits (the whole Internet as "local") or a router that is no host. Any machine on a network can answer
  DHCP; such an answer is now skipped. Tests.
- **A23 A lease of a few seconds kept the Wi-Fi daemon asking without pause** (renewal at half the lease, each
  one a blocking exchange). Renewal is now never sooner than the retry time (60 s).
- **A24 The DNS question's id was the process id** (the clock part of it was always zero), so an answer could
  be forged by someone who cannot see the question. Now from the kernel's random source, and an answer must
  repeat the question byte for byte. Tests. Wi-Fi daemon now under the no-panic lints.
- **A25 The calibration file's folders could be links.** Only the file itself was checked; a maker's program
  that can write the calibration folder could put a link in a folder's place and lead init to another file.
  The path is now walked from the mount point down, each folder opened as a folder that is no link
  (`lsys::open_plain_under`). Test with links in a folder's and the file's place.
- **A26 A program that ended 5 times in 60 s stayed stopped until the next start of the phone** (the shell or
  the bridge: a dead phone). Asked, decided D119: started again after a wait that doubles from 1 s to 60 s,
  logged each time. Tests.
- **A27 The bridge, now reading from the network, could be ended by a small frame**: a screenshot narrower
  than the asked scale factor gave a side of zero (a panic in the image writer). The factor now gives way;
  the bridge is under the no-panic lints; set-up mode lets any computer in at the USB port only. Tests.
- **A28 A session over Wi-Fi stopped half-way when the phone went to sleep** (cable out, screen off): asleep
  the phone is woken to receive, not to send, so a partition read back hung for ever (a write to `boot` was
  left unverified; a fresh read showed it identical). A network session now holds the phone awake
  (`lsys::event::Awake`, the kernel's own way), and a vanished computer is dropped by keep-alive. Proven on
  the phone: no sleep attempt during a read; three 32 MiB reads complete.
- **A29 A partition write over the bridge streamed straight into the partition**: a link lost half-way left
  it half new, and a phone with one boot slot would not start again (seen coming: an install over weak Wi-Fi
  hung, that time after the write). New `flash` service: the phone takes the whole image into memory, checks
  its length and SHA-256 against what the computer announced, and only then writes, syncs and reads back
  itself. `lum flash` uses it for images up to 96 MiB. Tests with cut, long, changed and cancelled streams.
  Reference phone, over Wi-Fi: `boot` written whole and read back on the phone in 7.6 s; it started from it.
  (The first build answered "unknown service": the service was missing from those that take input. Fixed,
  with a test through a real session.)
- **A30 A maker's service named as one of Lumen's own was taken for it**: asked for on demand, Lumen's
  program was started in its place (or the maker's driver helper was never started). Services are now looked
  up among the maker's only.
- **A31 A maker script's `writepid` paths were opened by init with a waiting open**: a pipe at such a path
  (where a maker's program can write) held init for ever at the next start of that service. Opened without
  waiting now, and only a plain file is kept. Test with a pipe nobody reads.
- **A32 A glyph asked for at an absurd size overflowed the sums for its bitmap's edges** (an app's text may
  ask for any size; the shell clamps what apps send, so this was not reachable from an app today). The sums
  now stop at the ends of the number range and such a glyph is not drawn. Test with huge, infinite and
  not-a-number sizes, for the rasteriser and the layout.

## Read and found sound
- S1 Service managers (`hwsm`, `sm`), composer, app daemon, ION helper: each flagged index, `expect` and
  unchecked sum was read. All are guarded by a check just before, or stand on the binder call's own contract
  (a two-way call has a reply). Two made plainer (the registered name's log line, the screen-copy size).
- S2 Wi-Fi daemon: packets parsed with checked reads; a network's name goes to the supplicant as hex, a
  password only as 8 to 63 plain characters, so neither can add a command; only root, the daemon's own user
  and the shell may ask it.
- S3 PIN service: one request at a time, the wait after wrong PINs is init's, the count is written before the
  check, the key is erased at the 20th.
- S4 Boot-image reader (`bootimg`, used on the computer only: installer, xtask, corpus): every part of a
  phone's image is cut with a checked range after the size and page checks; its index spots are in the
  packers and the header writer, on our own buffers.
- S5 Shell and composer, every index and `expect`: an app's buffer number is checked against what the app
  holds before it is used; the composer's `expect` on a reply rests on the binder code's own rule (a two-way
  call returns a reply or an error). The rest index Lumen's own tables.
- S6 Partition-table and verified-boot readers (`lp`, `avb`), the disk-key reader and header code in init:
  no unchecked sum on a number from the disk; a zero group size is refused before it divides.
- S7 Text (`text`): the rasteriser clamps every edge onto its bitmap before indexing and keeps two spare
  cells for the right border; a bitmap is at most 4096 x 4096; shaping indexes lists it built itself. The
  font is Lumen's own (from the signed image), not an app's.
- S8 Drawing (`render`, `ui`), read in part: where an app can steer a number (a layer's size, the count of
  glows, a glyph's place in the atlas) there is a bound before the index. Their other 70 index and `expect`
  spots rest on the crates' own bookkeeping and were not each proven.
- S9 `lsys`, its calls into the kernel and the C library (O2): every declaration checked against the real
  layout (the event structure packed on x86-64 only, the message header and its control area, the 128-byte
  child-status buffer, the file-system statistics buffer); a control area too small for a passed file
  descriptor, so none can be planted in init; every variadic call's arguments (five passed 32-bit literals
  where the C library reads a whole word: made whole words, no fault seen); shared-memory slices are used
  only where this process is the writer, or for one copy.
- S10 The sandbox (`lsys/sandbox.rs`) and the kernel-crypto socket code (closes O2). The filter, jump by
  jump: a call from another instruction set ends the thread; `clone` runs only without any namespace flag
  and, for all but the app daemon, only to make a thread; each listed call jumps to the allow, everything
  else traps. The base list is 24 calls; an app gets 17 more (its connection and files under its own
  handles): no socket, no ioctl, no ptrace, no mount, no unshare, no clone3. The order on entry (bounding
  set, user, no-new-privileges, filter last) is right. The crypto code sends one message and refuses a
  short answer.
- S11 The app client library (`lumenc`, runs inside an app): a buffer number from the shell is checked
  to be one of the two before it indexes; the others come from its own bookkeeping. A fence that never
  signals would hold that app alone.
- A33 (was O6) `probe hal`, a dev tool, wrote the property area from a second process, which init no longer
  sees since A13. It now asks init's property socket as every program does. Not run on the phone: the
  tool starts a second hwbinder manager, which a running Lumen already has.
- S12 `glow` (the start-up light, drawn inside init): no unsafe code. Every framebuffer access is a checked
  range (`get`, whole-pixel chunks) clipped to the screen first; tables are read with `get`; the only plain
  indexing is into fixed arrays of 3, 4 and 256 with indexes that cannot leave them. The screen's
  description comes from the display crate, which checks sizes before use. Position sums could wrap only
  at absurd sizes, and then the checked range refuses them.
- S13 `binder` (speaks to the maker's programs; under the no-panic and no-plain-arithmetic lints since
  12-13), its unsafe code read: a call's bytes are read where the kernel, not the peer, says they lie and
  only until the buffer is freed; kernel commands are cut by checked lengths; a shared queue's counters
  are read once, checked against the ring's size, and no copy leaves the ring. Known limit, kept: a queue
  whose memory is shorter than its description faults the reader, and the kind of memory the makers use
  reports no length to check against. The only such queue Lumen opens is the maker's composer's, which
  the shell depends on in any case.
- A34 (half of O3) `glow`, drawn inside init, is under the no-panic lints. Its 15 index spots were colour
  lanes and a 256-entry table: now combined lane by lane with no index, the table read with `get`. Host
  measurement, 720×1600, 400 frames: same pixels (same checksum) and same time as before (base 11.3 ms,
  light and ring 3.11 ms a frame), so D2 costs nothing here. Tests: glow's 5.
- A35 (was O9) `render` and `ui` are under the no-panic lints. The frame's lists of layers to paint hold the
  layers, not places in another list; touch works on the views under the finger, not their numbers; the
  axis and padding picks are named helpers; the glyph atlas upload takes a checked slice (before, its
  unsafe call read from an unchecked offset); a cache, page or view not found is skipped for that frame.
  A first rewrite of the damage merge cost 55 % at 5000 layers (scenebench, host: 263 to 412 µs); the
  original order of work was kept instead (258 to 301 µs, as before). Phone (installed on `boot`):
  scenebench as recorded (5000 layers: 4.1 and 5.5 ms; 1000: 0.43 ms); Settings and Phone health
  opened by touch, a list flung and settled, closed, home: one shell process throughout. Tests: render's
  31, ui's 32.
- A36 (was O3) `text` (linked by init for the PIN screen, and by the shell) is under the no-panic lints. The
  rasterizer takes each row as a slice and adds to cells through one checked helper, the run between two
  cells as one checked range; the font's contour points, its ligature match and the line breaker read with
  `get` and iterators. Host (`cargo run --release -p text --example textbench`, back to back): identical
  output (2200 lines, same coverage checksum), layout 69–72 µs a paragraph (80–85 before), rasterizing
  35.6–36.0 ms (36.1–37.3 before). Phone (installed on `boot`): it starts; Phone health's text drawn as
  before. Tests: text's own.
- S14 The installer (`installer`, `usbhost`; runs on the computer, read 12-20). No index, unwrap or plain
  arithmetic on what a device sends: the bootloader's words come through `fastboot` (bounded, control
  characters removed, under the strict lints since F48); sizes through its checked number reader. Only
  `init_boot`/`boot` (with a slot letter) can be the target: the names come from the bootloader but are
  matched against those words, so a bootloader cannot steer a write elsewhere, nor out of the folder the
  phone's own image is kept in (product and serial are cut to letters, digits, `-`, `_`). The ramdisk is
  read once and its signature checked on that copy before the phone is asked anything. One fix: the
  phone's answer to `programs` reached the terminal as sent; anything answering on USB as a phone could
  write escape sequences (rewrite what the person reads, set the terminal's title or clipboard). Now cut to
  text and line breaks (test). Known limit, kept: a bootloader that tells no serial number shares the
  kept-image folder with other phones of its model; every bootloader asked so far tells one.

## Open (found, not fixed yet)
- **O8 Wi-Fi and sleep (decided: D120, task W2; first part built, see the task).** With the screen off and no cable the phone sleeps and
  is woken again several times a second: the Wi-Fi driver is told nothing about what may wake the phone, so
  every broadcast does, and the link is lost and joined again around those sleeps (measured: 41 sleeps in
  100 s, 3 joins). Costs battery and reach. Needs: wake only for packets to this phone (the kernel's
  wake-on-wireless interface first, a maker's driver command where a phone has only that), the lease clock
  counted across sleep. Until then a debug image stays awake while its network bridge listens.
- O5 A wiped calibration folder (read again 12-20: narrower than it sounded). Init's own calibration step
  then fails with the reason in the log, the start goes on, and the maker's helper is started in its
  place; that helper waits for the maker's calibration keeper, which Lumen never runs (it writes
  partitions Lumen must not write). So nothing hangs but Wi-Fi stays without calibration on such a phone.
  The cure would be reading the factory copy from the read-only backup partition; it cannot be proven on
  the reference phone (its calibration folder may not be wiped). Left open, not a start-up fault.

# Audit 2026-12-18 (whole project: is this the right way to an open, secure OS for every phone?)

Read: every doc, all 89 decisions, the workspace and build, and the code that decides safety and reach (init,
lsys sandbox, appd launch, crypto/pinkey/imgsig, userdata, storage, bootimg, the display/screen split, wifid's
network readers, the shell's app limits). `cargo xtask check`: ok (411 tests). Not re-read: what the 12-13 audit
covered line by line. The lens for this audit: **AI will find and exploit bugs at scale; Lumen is meant to
be the defence**, with new, working technology.

## Verdict
The base is sound and unusually disciplined: memory-safe code with 4 pinned outside crates in what ships (libcrux ×3, argon2), readers
that cannot panic on input, an app sandbox tighter than Android's (about 40 system calls, no `ioctl`, no sockets,
nothing reachable by name), a daemon per uid with a measured system-call list, hybrid post-quantum signatures on
images and apps, and decisions that are written down and kept. Keep all of that.

The weak point is the distance between the two big promises and what is proven. "Every phone" and "secure" are
both true today on one 2018 MediaTek phone with an unlocked bootloader and no TEE. The paths most phones need are
decided but not built, and nothing but the reference phone tests the generic code. The first bug below sat in
shared code for a week because no second kind of phone ever ran it.

## Fixed in this audit
| # | Where | What was wrong | Fix |
|---|-------|----------------|-----|
| F25 | `pinkey`, `init/userdata.rs`, `pinscreen` (S12) | With no chip-key engine the disk key was stored as it is. | D56 built: `PinGuard` (header guard 3) wraps the key under the PIN alone, Argon2id 3 passes over 1/16 of RAM (wiped after); the boot asks every phone to choose a PIN; a phone whose chip key appears later moves the key under it at the next right PIN; the PIN screen says "to guess from a copy" with a stated attacker speed. Host tests; on the reference phone (test image, 2026-12-19) the chip-key path still opens /data at try 1. **The PIN-only path itself has run on no phone** (the reference phone has the chip key): generic path untested on a phone without `lumen_hacc`. |
| F26 | `pinproto`, `init/keyguard.rs`, `services.rs`, `shell` (FL1) | The lock lived in the shell's memory: a shell that ended came back open. | init holds the lock: locked from power-on until the boot PIN, on `lock` (screen off) and whenever the shell ends; opened only by a right `check`. While locked init answers only `check`, `state`, `lock`. The shell asks before its first frame; no answer reads as locked. Host tests; reference phone (test image, 2026-12-19): after the boot PIN the shell logs `pin open`; the shell ended by a signal starts again with `pin locked: the lock screen first` and shows the lock screen; the right PIN on its pad opens the home screen. |
| F27 | `init/harden.rs` (S16) | No kernel hardening switch was set. | Set first thing at boot, each with the attacker it stops; a switch the kernel lacks is named in the log, a refused one is an error line. Reference phone: `harden: 15 kernel switches set, not in this kernel: net/core/bpf_jit_harden kernel/unprivileged_userns_clone kernel/kexec_load_disabled kernel/yama/ptrace_scope` (kptr 2, dmesg 1, perf 3, user namespaces 0, mmap_rnd_bits 24); vendor HALs, Wi-Fi and the shell came up as before. Open: `modules_disabled=1` needs init to know every module is loaded (vendor Wi-Fi drivers load late). |
| F28 | `lsys/sandbox.rs`, `init/services.rs`, `appd/launch.rs` (S17 (1), (3)) | `clone` ran with any flags; apps had no limits. | The filter gives `clone` its own block: any namespace flag traps, and all but appd (which starts apps) may only make threads; tests run the emitted program as the kernel would. Apps start with no core dump, 256 threads, 1024 descriptors (hard) and `oom_score_adj` 900. Reference phone (test image, 2026-12-19): every service up, no seccomp line; Calculator runs with `Seccomp: 2`, uid 8107, limits 0/256/1024, score 900. Open: (2) `pivot_root` is refused by the kernel while the system's root is the ramdisk's rootfs (the app's root stays a chroot inside its own mount namespace until the root moves, U3); memory budgets come with the life cycle (D96); (4) W^X argument checks. |
| F29 | `ext4fmt/image.rs` `check`, `appd/image.rs` (S27, D95) | The kernel mounted an ext4 image a stranger made. | Before every mount appd proves, through the verity map, that the image is exactly what `ext4fmt` writes: the tree is read strictly, then every block the kernel interprets (superblock, descriptors, bitmaps, every inode, every directory block) is made again by the writer and compared, at the writer's own placement. Tests: writer images pass (also 3000 entries, 130 MiB file); every single-byte change of every interpreted block is refused; other shapes (journal filesystem, noise, cut, longer) are refused without a panic. Reference phone (test image, 2026-12-19): the 7 installed apps pass and mount, apps start. Not read: file contents and unused blocks. Open: a hostile `.lum` has not been installed on a phone (host tests only). |
| F30 | `appproto/conn.rs` `send_now`, `shell/main.rs` (FL2 (a)) | A blocking send to an app could hold the shell for good. | Everything the shell tells an app is sent without waiting; an app whose queue is full or gone is closed at the next frame. Test: a peer that never reads gives `WouldBlock`, never a wait. Reference phone: apps start, are welcomed and stop as before. Open: (b) message budget per frame and (c) appd answers as events come with the shell's loop (FL3, D97); the deaf-app path has not run on a phone. |
| F31 | `crypto`, `pinkey`, `init/userdata.rs` (S13) | The PIN wrap was a construction of our own, the wrapped key unauthenticated. | `pinkey` blob version 2 from standard, verified parts: HKDF-SHA-256 (libcrux-hkdf, pinned) for the chain steps and the wrapping key, ChaCha20-Poly1305 (libcrux, pinned) sealing the key with the blob's header and salt as associated data. Version 1 is still read and renewed at the next right PIN; every new wrap (renewal, PIN change, first format) is proven to open before a header is written. Tests: RFC 5869 and RFC 8439 vectors; any changed bit of a blob refuses; a real version 1 blob opens and is renewed. Reference phone (2026-12-19): `key wrap renewed (pinkey v2)`, next boots open in 1.79 s (as before), build installed on `boot`. Open (a decision, UX against RFC shape): with the chip key the Argon2id stretch is still 1 pass over 1/16 of RAM (the chip chain is the cost there); without it 3 passes. |
| F32 | `shell` `dev` feature, `xtask` (S29) | Test options were live in the shell that ships. | A shell built without `dev` refuses every option (init starts it with none); dev images build it with `dev`. Checked on the PC: the plain build refuses `--host`, the dev build runs it. The code behind the options is still compiled in; it leaves with the dev harness of D97. |
| F33 | 16 parser crates (S22) | "Total on input" was held by reading the code. | `indexing_slicing`, `unwrap_used`, `expect_used` and `arithmetic_side_effects` are compile errors (tests exempt) in appproto, lumproto, lumfile, avb, vintf, imgsig, wifiproto, shotproto, pinproto, pinkey, lumicon, lp, apex, binder, vendorrc, ext4fmt; about 440 places rewritten to `get`/checked/saturating forms. `cargo xtask check` holds it; the ext4 writer's images for the 7 apps are byte-identical before and after. Not under it: props' writer and dm (they build our own buffers; props' reader is total), and the daemons that call these crates. |
| F34 | `shell/appdlink.rs`, `shell/budget.rs`, `shell/main.rs` (FL2 (b)(c)) | An app that sends without pause starved frames and grew the shell's memory; the shell waited for appd inside its frame loop (start, stop, file list, pick, the app list before the first frame). | (b) The thread reading an app's socket spends one unit per message, 32 per frame, given back once per frame: more waits in the app's own socket. (c) One worker owns the line to appd; questions never wait, answers are events, in order; an app that started after its window closed is stopped; one ask per app at a time. Tests: the budget holds against a reader that never stops; a silent appd holds nobody up, a gone appd is an error. Reference phone: the app list arrives as an event, Calculator starts through appd in 17 ms, takes taps, stops, twice, no process left. Not run on a phone: a flooding app, a slow appd (no hostile test app yet). Open: FL3 (the shell still has a thread per source). |
| F35 | `shell/main.rs` `Sources`, `shell/appdlink.rs`, `lsys/question.rs`, `input` `fd()`, `init/services.rs` (FL3) | The shell had a thread per source and guessed with two counters whether an input event was on its way before suspend. | One wait (epoll) for everything: the phone's input devices, kernel power events, the Wi-Fi status, the screenshot socket, the running app's socket (read as far as the frame's budget goes, then not watched until the next frame), appd's socket (answers put together as they come) and the questions to init and the Wi-Fi service (sent at once, the reply read as it comes, "no answer" after the protocol's time). The shell holds CAP_BLOCK_SUSPEND, so the kernel keeps the phone awake from an input event until the shell has handled it (EPOLLWAKEUP); the counters are gone. One thread stays: the suspend handshake, because reading `wakeup_count` cannot be polled (plus the writer of a screenshot, and dev/PC glue). Tests: questions, the appd link (slow, gone, wrong answers), the budget. Reference phone (test image): touch, app start, taps and stop, `lum shot`, power key off and on, the lock screen opened by a PIN question; the kernel shows the stay-awake flag on all 7 input devices. Cable out, normal boot, shell as its service: `PM: suspend entry`, `Suspended for 8.593 seconds`, woken by the power key, screen on 0.4 s after resume; the shell's `eventpoll` wakeup sources fire and let go (total time 0). Installed on `boot`. (From the test image on `recovery` the phone never sleeps: the MediaTek USB driver keeps `USB suspend lock` in that boot mode even with the cable out, so sleep is tested from `boot` only.) Not run: a Wi-Fi scan from the screen. |
| F36 | `crates/corpus` (new, dev tool), `vendorrc` `Scripts::load_in`, `Names::under`, `ueventd::Rules::load_in`, `fstab::find_in` (U1 step 1) | "All phones" had no proof beyond one phone. | `cargo run -p corpus`: each phone folder of the corpus (outside the repo, `.private/corpus`) is read by the phone's own readers under a root (the phone's path calls the same code with `/`): boot image, `super`, vbmeta, fstab, names, scripts, ueventd rules, VINTF, SELinux files, vendor APEX; each line is ok, GAP (with the audit item) or absent. | One phone so far, the reference phone's stock firmware: all readers ok. Not done: other makers' firmware (none in the corpus yet), the linker config and init's script commands (they live in the init binary), the virtual phone. |
| F37 | `bootimg/gki.rs` (new; U3 step 1) | Boot image header v3/v4, `init_boot` and `vendor_boot` (every phone from 2021 on) could not be read at all. | Total readers under the strict lints: kernel, ramdisk, signature; vendor ramdisks by name and kind, DTB, bootconfig; the corpus report uses them and takes the hardware name from bootconfig. | Tests: sections found in made-up v3/v4 images, every cut and every size field at its largest refused without a panic. Not run on a real phone's image (none in the corpus yet). Not done: building or booting such an image, kernel modules, KMS in init (rest of U3, U4). |
| F38 | `vendorrc/ids.rs`, `init/storage.rs` `super_node`/`partition_node`/`mount_name`, `props/boot.rs`, `lp` `slot_suffixed` (found by the corpus) | Pixel 1: `oem_2901` and `net_bt_stack` were unknown names (a service and two device rules lost). Pixel 3: the partition table is on `system_<slot>`, not on a partition named `super`, and its block devices are named without the slot: nothing would have been mounted. Pixel 6: Android 16's new ids missing. | `oem_<id>` names (vendor ranges only), `net_bt_stack`, `cros_ec`, `mmd`, `virtualmachine`; init takes the table's partition from the bootloader (`super_partition` + slot), adds the slot to block devices the table marks so, lets the bootloader's slot word decide a name's slot, and refuses names that are not plain partition names. | Tests for each; corpus: Pixel 1, 3, 6 scripts and rules resolve except the item below. Host only: none of these phones is here to boot. |
| F39 | `crates/modlist` (new; U3 step 2), `vendorrc/script.rs` `logical_lines` (found by the corpus) | Nothing worked out which kernel modules a GKI phone loads at boot, or in what order. Pixel 9: a quoted script value over several lines (`write … "166666⏎333333⏎…"`) was cut at the first line and the rest read as commands. | `modlist::plan`: Android's first-stage rules over the vendor's `modules.load/dep/softdep/blocklist/options`; loops and endless chains end. The script reader keeps a quoted value whole, line breaks included. | Tests incl. broken lists. Corpus: Pixel 3 15 modules, Pixel 6 312, every file found. Not done: the modules in the `vendor_boot` ramdisk (not unpacked yet), loading them in init, any run on a phone. |
| F40 | `crates/corpus/fetch.sh`, `unpack.sh`, `init/vendorboot.rs` fstab names (U1 step 2) | The corpus had one maker. | 14 phones now: the reference phone; Pixel 1, 3, 6, 9 from Google's factory images (whole partitions and boot images); Samsung A52 (Qualcomm) and A21s (Exynos), Poco F1, Fairphone 5, Nothing Phone (2), OnePlus 8T, Sony Xperia 1 V, Realme and Motorola on Unisoc from the public dump archive (config files and boot images only, no `super` or vbmeta). init tries the bootloader's `fstab_suffix` before the hardware names (Samsung, Fairphone: `fstab.default`). | `cargo run -p corpus`: on all 14, fstab, names, scripts, ueventd rules, VINTF, SELinux files and module lists read; 15 gaps left: the boot image format on 5 phones (U3), no `super` on Pixel 1 (U2), a compiled-in group on 3 (U8). Hardware names and fstab suffix of archive phones are set by hand in `phone.txt` where the boot image does not carry them (what their bootloaders pass is assumed). This is reading, not booting: no phone but the reference one has run Lumen. |
| F41 | `bootimg/gki.rs` `with_ramdisk`/`Packing`, `lz4.rs`, `lz.rs`, `gzip.rs` `pack`, `cpio.rs` `entries`, `xtask image` (U3 step 3) | No v3/v4 image could be built; the ramdisk was always a plain archive. | The phone's own `boot` or `init_boot` with Lumen's ramdisk in place of the generic one, packed as the phone's ramdisks are (own LZ4 and gzip packers, total LZ4 and archive readers). v0-v2: plain when it fits the partition, else packed as the phone's own. | Tests incl. broken input; the system `lz4` and `gzip` read what is packed. Corpus: built and read back for all 14 phones. Virtual phone: with plain or gzip behind an LZ4 vendor ramdisk the kernel says `Decoding failed` and panics; as LZ4 it starts. |
| F42 | `init/kmods.rs` (new), `modlist` `first_stage_folders` + command-line parameters, `init/storage.rs` wait, `devnodes::wait_for_any` (U3 step 4) | Init loaded no vendor module and looked for `super` once, at once. | Ramdisk modules before storage by Android's first-stage rules, the `*_dlkm` lists after; storage waits for the partition's uevent (10 s bound), then takes the whole disk from sysfs. | Virtual phone (`cargo xtask virt`, Google's 6.6 kernel): 147 modules loaded, 0 failed; a USB disk plugged in after the modules: `appeared after 1047 ms`, then mounted. Reference phone: storage as before (37 ms), services and shell start. Not run: a real GKI phone; `exec … modprobe` lines in vendor scripts are still not understood. |
| F43 | `init/storage.rs` `PLAIN`/`mount_at` (U2) | A phone without `super` got nothing mounted. | Plain `system`, `vendor`, `odm`, `product`, `system_ext` of the booted slot by name, verity pins the same way. | Virtual phone: `system_a` and `vendor_a` mounted, `vendor_b` left alone, slot from bootconfig. No real phone of that layout run. |
| F44 | `vendorrc/ids.rs` `private` (U8, D100) | A name the phone states no id for lost its rule or group. | A private id from 4000-4999, from the name alone, never one a file gives another name; logged by init. `system_ext` and `product` passwd/group files are read too. | Tests; corpus: `aoad` (Pixel 6, 9), `bridge_rw` (A21s) resolved. |
| F45 | `bootimg/kernel.rs` (new; U9 found by this work), `lz4` frames + xxHash32 | Phones with two slots from before Android 10: the bootloader's `skip_initramfs` makes the kernel leave the ramdisk unread. | The word is renamed in the kernel copy of Lumen's image (raw and LZ4-packed kernels; packed again as it was, device trees kept). `xtask image`: profile key `boot.skip_initramfs`. | Tests; Pixel 1 kernel: the original's checksum verified, 4 bytes differ after, the system `lz4` reads it. Not booted. gzip-packed kernels: not handled (open, U9). |
| F46 | `xtask` `build_as` strip (U10 found by this work) | The shell went into the ramdisk with 8.6 MiB of debug data; the image did not fit Pixel 1 and Galaxy A21s. | Debug data stripped from every phone program: ramdisk 15.2 → 7.4 MiB. | Corpus: fits all 14 (A21s through gzip: 35258K of 36864K). Reference phone: stripped shell starts. |
| F47 | `props/boot.rs` `boot_devices`, `init/devnodes.rs` `on_boot_device` | Any disk's partition got a by-name link: a card or USB disk with a partition named `vendor` or `userdata` could stand in for the phone's own (attacker: someone with the phone in hand and a prepared card). | Links only for partitions on the controllers the bootloader names (`androidboot.boot_devices`); a bootloader that names none leaves it as before. | Tests; virtual phone, third run: a USB disk with the same partition names is seen first, `vendor_a` is mounted from the phone's own disk. Reference phone (test image, 2026-12-19): 37 by-name links as before, all partitions mounted, /dev in 33.6 ms (a first version walked each device's path and cost 9 ms more; the link is now read in one step). Seen and not explained: storage took 47-49 ms in these two runs against 37 ms earlier the same day. Open: phones whose bootloader names nothing (before Android 10) still take any disk. |
| F48 | `crates/fastboot` (new), `crates/installer` (`lumen-install check`), `crates/usbhost` (D102 step 1) | No installer; Lumen had no way to talk to a bootloader. | Lumen's own fastboot client (the bootloader's replies are foreign bytes: bounded, never a panic) and the installer's read-only step: model, lock state, slot, sizes of `boot`/`init_boot`/`recovery`, what Lumen knows of the model. | Tests incl. a misbehaving bootloader (wrong sizes, endless lines, payload asked twice). Reference phone in fastboot mode: `k62v1_64_bsp`, unlocked, one slot, boot and recovery 32 MiB, known as proven; restarted by `lumen-install reboot`. Found there: MediaTek's bootloader writes sizes in hex without `0x`. Not built: `try`, `install`, `restore`; no other phone's bootloader has been asked; Linux only. |
| F49 | `display/kms.rs` (new), `init/devnodes.rs` `open_display` (U4) | On kernels without fbdev (Google's generic kernel) init could draw nothing: no splash, no boot PIN screen. | A mode-setting backend with plain (dumb) buffers behind the same `Display` trait: connector, mode and CRTC read from the driver. Init's screens wait for the display's device by its uevent (its driver is a module), 10 s bound. | Tests (request numbers, mode and CRTC choice). Virtual phone, all three runs: `display: /dev/dri/card0 appeared after 488 ms`, `splash: first frame shown on kms … 720x1560`; QEMU's picture of the screen shows the light (docs/screenshots/u4-virt-splash.png; a first version of the test took QEMU's own notice for a picture and was fixed). Reference phone: fbdev as before, PIN screen and shell ✅. Open: see U4. |
| F50 | `xtask phone` (new), AGENTS.md | Testing a phone's firmware took three hand steps and a hand-written description. | `cargo xtask phone add <id> <factory.zip>`: unpack, describe from the phone's own files, report as issue text; AGENTS.md tells AI tools how to do it and which rules hold. | Tests; `phone report` over a corpus phone. `add` with a fresh factory image not run again since the scripts it calls were last used. |
| F51 | `bootimg/phone.rs` (new) | The phone's image was built in three places (`xtask image`, the firmware check, the virtual phone), each with its own copy of the steps. | One routine for every header version: `phone::image` (packing, skip-word rename, fit in the partition as an error). `xtask image` and the firmware check use it; the installer too. | 7 tests incl. cut and wild stock images. Firmware check output for 15 phones identical before and after; the reference phone's image byte for byte identical. |
| F52 | init try mode (D102): `main.rs` `settings`/`try_mode`, `devnodes.rs` `lock`, `userdata.rs` gate | Lumen formats a data partition that has no Lumen header once a PIN is chosen: a `try` on a phone holding another system would erase its owner's data. **Stops:** the installer's user losing their phone's data by trying Lumen. | Try mode: every hardware block device read-only in the kernel (BLKROSET, read back with BLKROGET) as its node is made; one gate in front of all three paths to the data partition; /data in memory; restart flag left; a limit that cannot be turned off. The installer's file can only turn on try mode and shorten the limit. | Tests (settings rules, which devices count). Virtual phone, 4th run: 6 of 6 devices locked, no PIN asked, restart at the limit, the disk (with a stand-in data partition) sha256-identical after. Reference phone, try image on `recovery`: 41 devices locked, /data tmpfs, shell at 4.1 s (docs/screenshots/try-mode-device.png), restart at 150 s, data opened with the PIN after. Not stopped: raw storage commands of a maker's program (RPMB, SCSI pass-through). Not run on a phone holding Android data. From the test slot the try image came back after its restart (the restart flag is cleared only by a write): left through the bootloader. |
| F53 | `installer` `try` (D102), `imgsig::RAMDISK_CONTEXT`, `xtask image --try` | No way to start Lumen on a phone without writing it. | `lumen-install try`: the ramdisk's hybrid signature checked first (its own context: an image signature does not pass), the image built on the PC from the phone's own boot image, sent to memory, `boot`. Settings in front of the signed archive: cut short, there is no init. Refuses a locked bootloader, the recovery's fastboot, an image over the download limit, and models seen not to start from memory. | Tests: no, wrong-purpose, wrong-key and changed-byte signatures refused. Reference phone: the bootloader took the image and started the installed system (init on the phone was not the one sent): recorded in its profile (`boot_from_memory = "no"`), the installer now refuses there and never claims a start. **Starting from memory is proven on no real phone** (U13). |
| F54 | `usbhost::open`, `lum` `greet`, `lumproto` nonce, `lumd` `Out.current`, `lumd` `cat`, `lumd` `usb::State` (U11) | Three faults behind "the bridge goes deaf", all in the dev bridge. (1) Every open by `lum` sent CLEAR_FEATURE(ENDPOINT_HALT) to both endpoints; with a reply still queued on the phone for a killed `lum`, the phone's USB controller lost that transfer and `lumd`'s writer waited on it for ever. (2) `lumd` read a file whole into memory before sending it: one `cat /dev/zero` took 1.4 GB in a second (measured), and it went on after the PC program was gone; a few in a row and the phone restarted (the next `lum` got a protocol error, the phone left USB and came back freshly started; nothing was left in pstore, so the last step, what the kernel did when memory ran out, is not read from a log). (3) When a session's endpoint files died, `lumd` set "link down" itself and waited for the next "link up". A PC resets the link right after plugging in; when that "link up" was recorded before the old session noticed, the flag was cleared after it and the bridge waited for an event that had already come: deaf from the start, until the cable was pulled or the phone restarted (seen once, right after a start). | (1) No endpoint reset at open. Being out of step costs one transfer at most, and the greeting survives that: `lum` sends a nonce, takes only the HELLO that carries it back, and asks again (new nonce, 4 tries of 1.5 s). A stream of an earlier session stops at its next frame when a new session begins. (2) `cat` sends a file as it reads it, one frame of memory, and stops when the session is gone. (3) "Link up" events are counted; a session belongs to the one it was opened under, and the next session waits only when no newer one has come. | Tests: left-over frames and a HELLO for another nonce skipped, silence asked again, an older `lumd` still understood, nonce echoed only as 16 hex digits, a 5-frame send cut after 1, `cat` of a file larger than a frame and of `/dev/zero` (ends with the session), the reset-right-after-plugging-in order of events. Reference phone, test image at the PIN screen, `lum` killed at 5 ms to 0.4 s over uploads, screenshots, log reads, `cat /dev/zero` and plain requests: before (2) the phone restarted after 56, 101 and 16 kills (3 of 3 runs); after, 700 kills in 200 s, every next request answered (97 after one 1.5 s retry: the killed program's half frame swallows the first greeting), free memory the same before and after; the log shows case (3) happening at that start and the bridge answering. |
| F55 | `init` `storage::Pins`, `avb::Hashtree::fits`, `bootimg::phone::phone_archive`, `xtask image --phone-values` (U14, D104 step 1) | The dm-verity values of the maker's partitions were only in the signed ramdisk, so an image fitted one phone; and whether a partition still was the factory's image was judged on the PC when the image was built (an image built with the phone not answering took old values and left `system` unmounted). | Init also reads the values from the installer's part in front of the signed archive (`verity=` lines, plain values, nothing else taken), the signed file winning; it judges on the phone whether a partition can be the described image: if not, it is mounted unverified and the log says it was replaced. | Tests: signed wins, installer's values used, a smaller partition = replaced, a broken line = not mounted, a value with a line break cannot add a setting. Reference phone (test image, no values in the signed part, the factory's three lines in front): `product` and `vendor` under verity, `system` (replaced) unverified and named as replaced, vendor policy read in full. Open: the installer's `install` does not exist yet, so nothing but `xtask` writes this part; restart-flag partition name and kernel modules are still per-phone in the signed part. |
| F56 | `avb::Hashtree::build`, `init` `storage` (`PROGRAMS`), `xtask image --split`, `xtask virt` (U10, D103 step 1) | All of Lumen sat in the ramdisk (7.4 MiB), more than some phones' boot partitions can take. | The programs of `/lumen/bin` (the services moved there: `hwsm`, `sm`, `appd`, `wifid`, with `shell`) can be built as one read-only ext4 image with a dm-verity hash tree (`lumen-system.img`, the same bytes for the same programs); its root goes into the signed pin file. Init opens a partition named `lumen` (logical or plain) only through dm-verity with that signed root, never on the installer's values, and mounts it at `/lumen/bin`. Ramdisk with the split: 2.6 MiB. | Tests: the built tree and root equal `veritysetup format`'s for two and three levels; init never takes the programs' values from the installer's part. Virtual phone (generic 6.6 kernel): mounted through verity in four runs, try mode included (disk unchanged); with one byte of the tree changed, refused and not mounted. Reference phone: the services run from `/lumen/bin` (image without the split). Open: no phone has a `lumen` partition yet: making it and writing the image is set-up mode (D105), not built; a changed data block is the kernel's to refuse at read time (not tested here); phones without `super` need a place that leaves the maker's `system` files (D103 (2) to be looked at again). |
| F57 | `lp::add_partition` (D105 step 1) | Lumen could only read the table of logical partitions in `super`; set-up mode has to add Lumen's own partition to it. | `add_partition` edits a table's bytes (entries keep their sizes and every field this code does not know), adds one read-only partition on sectors no slot's table uses (by the block device's alignment), in every metadata slot, and returns what to write where: each slot's primary copy, then its backup. It writes nothing itself, and hands out no copy that its own reader does not read back as the old table plus the new partition. | Tests: free-run choice, every slot, asked twice = nothing to write, power lost at any point of the write sequence still leaves a table that reads (old or new), no room / full slot / bad names / broken and cut-short input refused, no two extents overlap. Real tables: the reference phone's live one and Pixel 3, 6, 9 (`super_empty.img`, versions 10.0 and 10.2). The reference phone's new table (a file on the PC) is also read by an independent reader (`lpunpack.py --info`): the maker's three partitions unchanged, `lumen` behind them. Open: nothing was written to a phone; only 4 of 15 corpus phones ship a table to test with. |
| F58 | `init` `setup`, `storage::setup_node`, `lumd` `setup` (`--setup`, service `system-image`), `lum setup` (D105 step 2, D103) | A phone could not get Lumen's programs partition: nothing made it or filled it. | Set-up mode. Init, finding the signed start-up names a programs image the phone does not hold: adds the partition to `super`'s table (F57; each copy on storage before the next), maps a writable device of exactly its sectors, and waits. The bridge takes one thing, the image: written, read back, the hash tree built again from what was read; kept only when its root is the signed one. Init then opens the partition the only way it does, through dm-verity with the signed root, and waits again if that fails. `lumd --setup` (non-dev images) refuses every other request. Never in try mode. | Tests: the named image is kept; one changed bit in a program or in the tree, another image, too short, too long, no end, cancelled, a too-small partition are refused, and nothing is written past the image's length. Reference phone (test image on `recovery`, dev build): partition `lumen` added (4 table copies; 592 bytes of the table area changed, nothing else in the first MiB; our reader and an independent one show the maker's three partitions as before); a tampered image and a wrong-size file refused; the right image proven, mounted through verity, the five services running from it; the next start opens it at once without set-up. Open: `lumd --setup` in a release image not run on a device (the dev bridge took the image); the screen says nothing yet (task I9); a larger image later needs the partition resized (not built); phones without `super`: only if they have a partition named `lumen`; `lumen-install` does not send the image yet (`lum setup` does). |
| F59 | `init` `pinscreen` (welcome), `userdata` first-start mark, `pinproto` (`first-start`, `welcomed`), `shell` `system::FirstStart` (D106) | A new phone went straight to "Choose a PIN" with no word of what Lumen is or why the PIN matters, and nothing after it. | First start, once: init draws a welcome before the PIN is chosen (not after an erase, which has its own note); when the new PIN opened the data, init leaves a mark on the data partition and says `first-start on` in its state; the shell then shows Wi-Fi (the list Settings opens; can be skipped) and "ready", and tells init at the end, which removes the mark. Never over a locked phone; `welcomed` is refused while locked like every request but the lock screen's. | Tests: welcome renders at three sizes with its button on screen and over 48 px; the state line round-trips and is absent otherwise; the shell opens the pages once, not over a lock, keeps its place when the state is asked again, and tells init at the end. Reference phone (test image, data partition erased for it with the maintainer's yes): welcome, the PIN chosen twice (new key, formatted), mark written, Wi-Fi page, skipped, ready, Start, home; the mark is gone afterwards. Shots from the phone: `docs/screenshots/d106-first-start-*.png`. Open: joining a network from the first-start page was not gone through on the phone (the list is Settings' own, proven there); the shell's pages do not draw the light of init's screens; one phone only. |
| F60 | `lumlink` (new), `lumen-install programs`, `lp::add_partition` (resize), `xtask image --release` (shell), `lumd` set-up receiver (D105 step 3, S29, D90) | (1) Only the developer tool `lum` could send the programs image. (2) A programs partition too small for a newer image was refused. (3) A `--release` image carried the development shell, the one that takes options (found while testing set-up on a release image). (4) The set-up receiver made virtual input devices and read the phone's input, which it has no use for. | (1) The PC's side of the bridge connection is one library, used by `lum` and by `lumen-install programs --image FILE`. (2) A one-piece partition that is too small gets a larger run in every slot (only its extent entry changes; read back as the old table with that one change; a partition in pieces is refused). (3) The shell's build follows the image's, the development shell names itself and `xtask image --release` refuses it. (4) In a release image's set-up mode `lumd` makes and reads no input device. Reference phone, release-type image on `recovery`: partition grown in place (13488 → 13504 sectors, then used at its size), `lum info`, `run`, `pull`, `reboot` all refused, a too-long image refused, the right image "written and proven", the receiver gone from USB afterwards. Open: a wrong image of the right size was sent to the dev bridge only (same code); a partition that must move was tested on the PC only; one phone; the phone's screen said nothing while it waited (done since: F63). |
| F61 | `init` `storage` (`PROGRAMS_RESERVE`, `reserve_start`, `data_reserve`, `data_end`), `userdata` (payload end, `look`), `xtask virt` (D107, U10) | A phone without `super` had no place for Lumen's programs (D103 named the maker's `system` partition, which the drivers need). | On such a phone the last 64 MiB of the data partition hold the image: mapped read-only and opened through dm-verity with the signed root; set-up mode gets the same room writable, refused when Lumen data reaches into it or (for writing) the data header does not read; a newly formatted data partition ends before it, and Lumen's erase leaves it. Virtual phone, two new runs: the image at the end of a 160 MiB data partition mounts through verity; with nothing there it is not mounted, set-up gets the reserve and waits, and the disk is byte for byte unchanged. Unit test for the reserve's place (odd sizes, too small). Open: no real phone without `super` here; receiving the image into the reserve and formatting data in front of it have not run anywhere (the virtual phone has no USB device side and no PIN entry). |
| F62 | `lumen-install install`, `restore` (D102 steps 3 and 4, D104) | The installer could look and try, not install. | `install`: the ramdisk's signature checked first; only on a model marked proven, an unlocked bootloader, not the recovery's fastboot; the partition is `init_boot` where the bootloader lists one, else `boot`, the booted slot's, and the image is fitted to the size the bootloader states (no size told: refused); the maker's dm-verity values from `--vbmeta` files go in as plain values (D104); the phone's own image is kept on the PC and read back before anything is sent (an earlier copy stays); the data-erase notice, then the word `erase` (or `--erase-my-data`); after the write the phone restarts and `--programs` is sent when it asks. `restore` writes the kept image (or `--image`) back after checking it is a boot image that fits. Reference phone, through its bootloader: a changed ramdisk, a file that is no boot image and the answer `no` each stopped with nothing written; the install wrote `boot` (read back from the running phone: byte for byte the image `xtask` builds from the same parts), the phone asked for its programs, got them, product and vendor opened through dm-verity from the installer's values, data opened with the PIN; `restore --image` wrote the earlier Lumen image back and it started; a second install on a phone that has its programs says so. Open: `restore` with the maker's own image was not run (the phone would leave Lumen and need a key press to come back); `init_boot` and two-slot phones only in unit tests; no model but the reference phone is marked proven; no release key built in. |
| F63 | `init` `setup` (`Shown`, `Painter::draw_setup`), `lumd` `setup::receive` (reports), `lumproto::setup_said`, `lumen-install` `verdict` (D105 (1), D102 (2), task I9) | (1) During set-up the phone showed only the start-up light: nobody could see what it was doing or that it was waiting. (2) The installer said whether it would write only by refusing. | (1) Set-up has its own screen: four steps (room for the programs, programs from the computer with percent and a bar, every block checked, Lumen starts), what to do (keep the cable in), a wrong image said in plain words, and the reason when set-up cannot be done on this phone. The receiver reports one byte at a time over the pipe init already had; init shows it and acts on none of it ("Lumen starts" can only come from init's own verified mount: unit test over all 256 bytes). (2) `check` ends with, and `install` begins with, a plain answer to "Can Lumen be installed on this phone?": yes with the partition and what happens, or no with the reason (locked, the recovery's fastboot, model not tested yet, model unknown, size not told), before anything is sent. Reference phone: installed through the bootloader with one bit of the programs partition changed first; the screen showed waiting, then "that was not Lumen's programs" for a wrong image of the right size (refused by the hash tree root), then went through to the PIN screen with the real image. Open: receiving, checking and starting pass in about a second with a 7 MiB image and were looked at as PC renders only; while the phone is in its bootloader the screen is the maker's and Lumen cannot draw there; no screen for set-up while the charging screen is up. |
| F64 | `lumen-install` `try --write`, `install --untested-model`, `restore` (slot), `fastboot::set_active`; `init` try mode (`storage::memory_node`, capability, `bsg`), `lumd` `fingerprint` (D108) | On phones whose bootloader starts nothing from memory, the first start of Lumen was the install: nobody could find out whether Lumen runs on a phone without giving up its system and data. | A try written to the start-up partition only; programs into memory through dm-verity; all storage read-only, no CAP_SYS_RAWIO, no `bsg` nodes. | Reference phone: fingerprint of all 37 partitions before and during the try: 35 identical, `boot` (written on purpose) and `expdb` differ; `expdb` did not change over a restart inside the try and did change after a pass through the bootloader's fastboot mode with Lumen read-only before and after (the maker's bootloader writes it). Home screen: screenshots/d108-try-written-home.png. `restore` started the phone's earlier system; `install` afterwards opened the data with the PIN. 2 new installer tests. Not proven: two-slot phones, `init_boot`, an untested model. |
| F65 | `init` `main` (`/dev/urandom` first, `asks_try`) | A dev change asked for try mode while `/dev` was still empty; that built a `HashMap`, and on kernels before 5.6 the standard library takes its random seed from `/dev/urandom` when the kernel's pool is not ready: PID 1 panicked 3 ms after start and the phone restarted in a loop (the virtual phone's kernel is newer and did not show it). Never in a commit. | The node is made before any other code; the early try question uses no map; a failing dev image now ends in a kernel panic so the crash record keeps the reason. | Crash record read from the phone (`random/linux.rs`), same build with the fix reaches set-up and runs; test that the early answer equals the full settings. Open: the virtual phone has no old-kernel run (U15). |
| F66 | `init` `propsvc::Pending`, main loop (FL10) | A property request was read inline with a 250 ms wait per connection: a vendor process that connects and says nothing, again and again, held up reaping, supervision and power-off in PID 1. | No read waits. A request that is whole at accept is answered at once; others wait as descriptors on the loop, at most 32; when all are taken the longest-waiting one is given a last read, answered and closed. | Test with 37 silent clients, one honest and one in two pieces: all in under 200 ms, never more than 32 open. Reference phone: vendor property sets arrive and are answered as before (11 in a start, Wi-Fi HAL up). |
| F67 | `appd` `store::Entry.version`, `goes_back`, `mount_file` (S30) | The downgrade check read the version of the mounted app: an app whose file failed to mount (or was removed) could be replaced by an older, signed version with known bugs. | The app list keeps the highest version ever installed; installs are checked against the list; a file older than the list says is not mounted. Old lists read as version 0 and take the mounted version at the next start. | Reference phone: v4 installed; v3 refused over it, refused after the app's file was removed and appd restarted, and not mounted when put in place by hand; v4 installs again. Tests for the list format and the rule. |
| F68 | `xtask` `build_as` (path remap), `repro`, `rust-toolchain.toml`, CI job `repro` (S18) | Shipped programs held the builder's own paths (home folder, source folder) and the compiler was whatever `stable` meant that day: nobody could rebuild a signed program and get the same bytes, and a release would have carried its builder's user name. | Compiler pinned to 1.100.1; the source and cargo folders are replaced by fixed names in every device build; `cargo xtask repro` copies the tracked source to another path, builds the 7 release programs there and compares. | `repro: ok`: all 7 the same bytes from another path, none holds a path of the machine. Open: a second machine (the CI job is the first try), the ramdisk and image as a whole. |
| F24 | `init/storage.rs` | Phones with two slots (most phones since 2019) name logical partitions `vendor_a`/`vendor_b`; both slots were mounted, at `/vendor_a` and `/vendor_b`, so `/vendor` never existed and no vendor script, linker path or HAL would be found. `metadata_slot_count - 1` was unchecked. | `mount_name`: the booted slot's partitions mount at the plain name, the other slot's are left alone; slotted or not is read from `super` (both twins present). Host test; **not proven on a two-slot phone** (none here). |

## Open findings: reach (every phone, every maker)
- **U1 → D91 · the proof gap.** One test phone cannot prove a whole-project rule. Build a **vendor corpus**:
  the public firmware of about ten phones (Pixel/Tensor, Qualcomm, Exynos, Unisoc, MediaTek; Android 8 to 16;
  one-slot and two-slot; HIDL, AIDL, APEX), unpacked once, never in the repo. Host tests run every vendor-edge
  reader over it (`lp`, `avb`, fstab, rc scripts, ueventd rules, VINTF, sepolicy, APEX, linker config) and print
  what each phone would get: partitions mounted, services known, names owned, lines skipped. Second: boot the
  image in an arm64 virtual phone (Cuttlefish or QEMU `virt`) in `check`, which proves the GKI + KMS path with
  no hardware. A step is "done for all phones" only when the corpus passes, not when the reference phone does.
- **U2 · Phones without `super`**: done in init (F43), proven on the virtual phone only. Open: the fstab in the
  device tree is not read (partitions are found by Treble's names), no real phone of that layout has run.
- **U3 · GKI phones (Android 12+)**: images, module loading and the storage wait are done (F41, F42) and proven on
  the virtual phone with Google's kernel; no real GKI phone has run. Open: `exec … modprobe` and Pixel's
  `insmod.sh` lists in vendor scripts (Lumen loads the `*_dlkm` load lists instead; per-model lists are not read);
  parallel loading. Phones whose bootloader names no `boot_devices` still link any disk's partitions (F47): read
  the controller from the fstab in the device tree there.
- **U4 · Screen on modern kernels**: init's screens are done (F49), proven on the virtual phone. Open: a real
  phone's panel (a connector that reports connected only after the panel driver's deferred probe needs the
  hotplug uevent, not just the card's node); panel power and backlight through KMS properties; touch on such
  phones in init's PIN screen (not run); most splash frames were late in emulation (not measured on hardware);
  the shell's GPU path on KMS (GBM/EGL through the vendor's driver, or the composer HAL where the vendor ships
  one); `composer` and `kms` behind the one `Display` trait in `screen`.
- **U5 · Hardware key holders.** Only MediaTek's HACC has a backend. KeyMint/Keymaster, Gatekeeper and Weaver
  (D51 (3), D57) are what nearly every other phone has. See S12 for what happens without one.
- **U6 · Docs said more than the code.** Done 2026-12-19: DESIGN.md §2 says which blocks are traits (display, input,
  key guard) and that no mainline backend exists; ROADMAP.md rewritten to say what is.
- **U7 · Not checked here, worth a look with the corpus:** vendors with 32-bit HALs on a 64-bit kernel, 16 KiB
  page kernels (Android 15+), erofs/f2fs vendor partitions with compression the kernel lacks.
- **U8 · Names a phone compiles into its system**: done (F44, D100).
- **U9 · `skip_initramfs` phones with a gzip-packed kernel** (most Qualcomm phones with two slots from 2017-18):
  the skip word can only be renamed in raw and LZ4-packed kernels (F45). Needs an inflate reader of our own in
  `bootimg/gzip.rs`, total on broken input; until then such a phone gets an error at image build, never a
  phone that starts the wrong system. GitHub issue 3.
- **U10 · The ramdisk holds all of Lumen** (7.4 MiB; Galaxy A21s has 1.6 MiB to spare, Pixel 9's `init_boot`
  3.6): every new program makes the boot image larger, and some phones' partitions are nearly full. Decided
  (D103): a read-only image on the system area, opened through dm-verity with the root from the signed ramdisk.
  Built (F56 image and init's side, F57/F58 set-up mode, F60 the installer sends it and a partition can grow);
  phones without `super` keep it at the end of the data partition (D107, F61: virtual phone only).
  `lumen-install install` does the whole install (F62).
- **U11 · `lum` killed in the middle of a request left the bridge deaf**: fixed (F54, three causes). Open: the same test
  on a second USB controller (only MediaTek's so far); `lum logs` still never ends by itself; a greeting after a
  killed `lum` can cost 1.5 s (a link reset the phone's controller survives would make it free).
- **U12 · The virtual phone in `check`**: `cargo xtask check` runs all its cases on a PC that has its parts
  (`crates/corpus/virt-fetch.sh`), and says so when it does not. Open: CI has no parts and no QEMU, so the
  check on GitHub still skips it.
- **U13 · `try` from memory on a real phone** (F53): needs a phone whose bootloader does it (Pixels do). Also
  open: phones with `init_boot`, where the image sent is `boot` with Lumen's ramdisk in it and the bootloader
  decides which ramdisk it uses; a notice on screen in try mode (task I8); a maker's program with raw storage
  access in try mode (not starting the key and secure-storage helpers there would close most of it).
- **U15 · no old-kernel run of the virtual phone** (F65): its kernel is 6.6; a fault that only kernels before 5.6
  show (the reference phone runs 4.19) passes there. Until one exists, a start-up change is run from the
  reference phone's `recovery` before it goes to `boot`.
- **U14 · One ramdisk for every phone** (D102 says the release file is the same for all): today the ramdisk
  carries the reference phone's verity values (`lumen/verity`), its restart-flag partition (`bcb=`) and Lumen's
  kernel modules built for its kernel. These have to come from the phone (read at install, or put in front of
  the signed archive the way the try settings are). Decided (D104): the installer adds plain values only,
  never code. Step 1 built (F55: dm-verity values); open: the restart-flag partition, modules, the installer's `install`.
- **S12 CRITICAL → F25 (step 1 built; step 2 = TEE guards, U5) · The disk key is stored in the clear on every phone without HACC.** `userdata::NoGuard::wrap`
  returns the key itself; it is the guard whenever `/dev/lumen-hacc` is absent. D56 decided that such phones wrap
  the key under an Argon2id stretch of the PIN and ask for the PIN before /data opens: not built. On any Qualcomm,
  Exynos, Tensor or Unisoc phone today the encryption protects nothing. Step 1 (inside D56, small): a PIN guard
  with the Argon2id stretch and no chip rounds, the floor on every phone. Step 2: the TEE guards (U5).
- **S13 → F31 · The PIN wrap is a construction of our own** (`pinkey`): labels hashed with bare SHA-256, the key XORed
  with a pad, a 16-byte check value, no authentication of the wrapped key. Each call is to verified code, but the
  protocol is self-designed, which D16/D19 mean to avoid. Use standard parts from libcrux: HKDF-SHA-256 for the
  labels, an AEAD (ChaCha20-Poly1305 or AES-256-GCM) for the wrap, blob version 2, old blobs rewrapped at the next
  right PIN. Also: Argon2id runs with t=1 (RFC 9106's second profile is t=3, 64 MiB); its memory is not wiped.
- **S14 → D93 · Nothing checks what boots.** On an unlocked bootloader anyone with the phone for a minute can
  write a `boot` that records the PIN (D48 says so). The generic answer exists: phones that accept a user key
  (`avb_custom_key`: Pixels, Fairphone, others) can be relocked on Lumen's own key, and KeyMint keys can be bound
  to the verified-boot state so a changed boot cannot open the disk. Build AVB signing in xtask and that binding
  as the generic path; say plainly on the dashboard which phones can never have it (seccfg stays never-write).
- **S15 → D92 (way (a)) · Vendor code runs unconfined.** Lumen runs no SELinux, so a vendor HAL (old, closed, the first
  thing an AI-driven attacker will fuzz) is held only by its uid and capabilities, on a vendor kernel that gets no
  patches. Two ways: (a) load the vendor's own SELinux policy into the kernel (a kernel feature, not an Android
  program; the policy is already parsed for D82) with Lumen's domains added, which confines every HAL exactly as
  its maker tested it; (b) Lumen's own mount/network namespaces and seccomp per HAL from measured profiles, which
  will break on phones nobody measured. (a) is the universal one.
- **S16 → F27 · Kernel hardening switches are never set.** init writes no sysctl but `printk_devkmsg`. Set at boot
  where the kernel has them: `kptr_restrict=2`, `dmesg_restrict=1`, `perf_event_paranoid=3`,
  `unprivileged_bpf_disabled=1`, `unprivileged_userns_clone=0`/`user.max_user_namespaces=0`, `yama.ptrace_scope`,
  `protected_symlinks/hardlinks/fifos/regular`, `mmap_rnd_bits` at its maximum, `kexec_load_disabled`,
  `modules_disabled=1` once boot settled. Small, universal.
- **S17 → F28 for (1) and (3) · App sandbox gaps.** (1) `clone` is allowed with any flags: filter to thread flags so an app cannot make
  a user namespace (kernel attack surface). (2) `chroot`, not `pivot_root` + unmounting the old root. (3) No
  limits on memory, processes or CPU: one app can exhaust the phone; there is no cgroup, rlimit or
  memory-pressure policy at all (who dies first when RAM runs out: `oom_score_adj` per role, then a pressure
  watcher). (4) The filter is a linear list; fine, but argument checks (mmap/mprotect W^X where an app needs no
  JIT) need a small BPF assembler in `lsys`.
- **S18 · D19 is half built.** Done (F68): pinned toolchain, `cargo xtask repro`, CI. Open: no advisory check
  in `xtask check` (D19 (3)), no constant-time check (D19 (4)), no key list with rotation and revocation
  (D19 (5)); `repro` compares two paths on one machine, not two machines or the whole image. A signed image should be rebuildable bit for bit by anyone: that is what makes an
  open OS checkable.
- **S19 → D94 (before M5) · Updates come last (M7).** When bugs are found by machines in hours, the defence is the time to
  a fix on every phone. A signed, rollback-safe system update (the image is one ramdisk: small and atomic) should
  move ahead of M5, and the dashboard should show the vendor patch level Lumen cannot fix.
- **S20 · Build-time defences not used:** pointer authentication and BTI (no-ops on older CPUs, so still one
  image), stack protector or shadow call stack for the `unsafe`-heavy crates, memory tagging (MTE) by HWCAP for
  the processes that host vendor libraries. Each needs a measurement against the 60 fps floor first.
- **S21 · Testing against a machine attacker.** The seeded mutator is good; add coverage-guided fuzzers for every
  foreign reader and Miri over `lsys`/`binder`/`appproto` (351 `unsafe` sites, 109 in `lsys`) as dev-only tools,
  and run them continuously, not only in `check`.
- **S22 → F33 · Make "total on input" mechanical.** The rule is checked by reading. Deny `clippy::indexing_slicing`,
  `unwrap_used`, `expect_used`, `arithmetic_side_effects` in the crates that read foreign bytes (tests exempt), so
  the compiler holds the rule.
- **S23 · The shell is a large trusted process:** it hosts the vendor GPU library, reads every app's tree and
  pixels, and since D87 sees the PIN as it is typed. Later: PIN entry in a small process of its own; the
  compositor apart from system UI.
- **S24 · Network.** DNS is plain; no TLS exists; the D16 key exchange (X25519 + ML-KEM-768) is used nowhere yet.
  Before any app gets a network handle: TLS 1.3 with the hybrid group from verified code, encrypted DNS, per-app
  allow lists (D23), MAC randomisation.
- **S25 · Write the threat model** (docs/SECURITY.md, one page): the attackers (network, a hostile app, USB,
  a thief, a minute alone with the phone, the supply chain, a machine that finds bugs at scale) and what holds
  against each on each class of phone. Every security step then names the row it closes.
- **S26 · Rule and code disagree** (init clears the boot command in `misc`/`para`): done, the rule names it (D109).

- **S27 HIGH → D95 (way (a)) → F29 · Installing an app hands the kernel a filesystem made by a stranger.** A `.lum`'s image is
  ext4 that appd mounts with the kernel's driver. The signature only proves which developer made it, and anyone
  may be a developer (D54): a deliberately broken ext4 image reaches the kernel's ext4 code (a deep source of
  bugs, unpatched on vendor kernels) at install, outside every sandbox. dm-verity does not help: it proves the
  bytes are the signed ones. Ways: (a) appd accepts only the exact, plain shape our `ext4fmt` writes, proven by
  our own strict reader before any mount (no journal, no extent trees, no xattrs, no hashed directories; every
  block accounted for); (b) no kernel filesystem at all: our own flat format served by appd as file descriptors.
  (a) keeps D54 and zero-copy mapping.
- **S28 · The bridge is authenticated, not protected.** After the signed challenge nothing binds or encrypts the
  session (D62 says later): something between the computer and the phone (a hub, a charger) can take over an
  approved session. Build the X25519 + ML-KEM-768 session D62 names before the bridge leaves USB.
- **S29 → F32 · Test paths ship in the trusted shell:** `--script`, `--app`, `--demo`, `--play` and their scripted input
  are compiled into the release shell. Put them behind the `dev` feature, as D42 did for the bridge.
- **S30 · Small:** appd's downgrade check: done (F67). Open: `lumen_hacc` has one kernel's struct layouts in code (right
  for a per-kernel module, and never loaded with force); it needs a build per kernel line, or it stays this
  phone's only.

- **S31 · Small, from the last reads.** The fscrypt layer (D52's second choice) uses version 1 policies
  (key by descriptor in a session keyring); kernels from 5.4 have version 2 (HKDF, keys checked and removable by
  the kernel): use it where the kernel has it. `lumicon` (icons, an app's bytes) and `diskcrypt` (the layer
  self-test and its ext4 reads) were read line by line: every number checked, nothing found. The rasterizer under
  the icons clamps and has a test for it, but indexes its buffer directly: it is the kind of code S22's lints
  are for, since a panic there ends the shell (FL1).

## Open findings: how the OS flows (third pass, 2026-12-19)
How work moves through the system: boot, a frame, a touch, an app's life, a failure, a build. What is good: the
boot sequence is one readable, timed sequence; services are supervised from one table; the app protocol is
generated from one schema with versioned fields; every on-disk format carries a version; app images are checked
page by page. What is missing or fragile:

- **FL1 HIGH → F26 · The lock lives only in the shell's memory.** `Home` starts with `lock: None`; the lock is set when
  the screen goes off. init restarts a shell that ended, and the new shell starts unlocked: anything that ends
  the shell (a bug an app can reach, memory running out) opens the phone. The locked state belongs to init,
  which already holds the PIN truth: the shell asks at start and shows the lock unless init says "open"; only a
  right PIN check changes it.
- **FL2 HIGH → F30 (a), F34 (b)(c) · One app can freeze the whole screen.** The shell's one thread (a) sends to an app with a blocking
  `sendmsg`: an app that stops reading while the user taps blocks the shell for good, lock screen included;
  (b) drains every waiting app message before it draws, from an unbounded queue: an app that sends without pause
  starves frames and grows the shell's memory; (c) asks appd and waits for the answer (start an app, list files)
  inside the frame loop. Needed: sends that never block (a small queue per app; an app that does not read is
  closed), a message budget per frame with back-pressure (stop reading its socket), appd answers as events.
- **FL3 → F35 · Two ways of waiting for things.** init runs one event loop (D39). The shell has a thread per source
  (input, app reader, battery events, Wi-Fi status, suspend, screenshots, one per Wi-Fi/PIN question) feeding a
  channel, with timeouts and a pair of counters to guess whether input is "on its way" before suspend. Move the
  shell onto `lsys`'s loop: input devices, app sockets and timers as descriptors. One model, no races to reason
  about, and FL2 falls out of it.
- **FL4 · A frame has no clock.** The loop draws when something changed and is paced only by `present` blocking;
  animation time is "when the loop started", not when the frame will be on the glass; the touch resampler (D27
  (1)) is written and tested but used nowhere; refresh rates other than the panel's default are not read or
  chosen. Build the pipeline once: vsync from the display (composer callback, KMS event) → predicted show time →
  touches resampled to it → toolkit → render → present, with every frame's times kept (today a slow frame is a
  printed line). This is what 90/120 Hz phones and "a dropped frame is a bug" need.
- **FL5 → D96 · Apps have no life cycle.** One app at a time; closing its window kills it; nothing runs or is
  remembered in the background; there is no switcher, no "you are hidden, save now", no notification, no way
  for one app to hand something to another, no rule for who is ended first when memory runs out. D89 widens the
  SDK next: the states (shown, hidden, frozen, ended), what an app is told and when, and the memory order
  should be designed before more SDK is built on the current shape.
- **FL6 → D97 · The shell is five programs in one.** Compositor, home, lock, Settings, Wi-Fi screens, keyboard,
  file picker and the dev/test harness (scripts, fake battery and Wi-Fi, shots; about 40% of `main.rs`) share a
  process and a 1 650-line file. Split into a `compositor` library (scene, frame loop, app windows and surfaces),
  system screens as modules on it, and the dev harness as a dev-only program (S29). S23's separate PIN entry
  becomes possible after that.
- **FL7 · No way out of a failure.** A shell that ends 5 times in a minute is "STOPPED … not started again this
  boot": a dark phone. An init panic restarts, forever if it repeats. Nothing survives a restart to say why
  (pstore is only in `probe`). Needed: init's own fallback screen (restart, safe start without apps, erase),
  a count of failed boots, and the last boot's kernel log read from pstore into a file at boot.
- **FL8 · No log pipeline.** Everything goes to the kernel's ring buffer: no levels, no per-service file, lost at
  restart, shared with the kernel's own lines. D23's dashboard needs an event log anyway. One pipeline: services
  write lines to init's sink (exists for vendor code), init keeps a bounded ring on /data, `lum logs` and the
  dashboard read it.
- **FL9 · Time.** UTC only; no time zone, no setting the clock from the network, nothing keeps the RTC right.
  Signature dates, TLS later and alarms all need it.
- **FL10 · PID 1 can be made to wait**: done (F66): every property connection is its own non-blocking descriptor on the loop.
- **FL11 · The build pipeline stops at the PC.** `check` builds and tests for the host only. Not in any gate:
  building what ships for the phone's two targets, building a release image, comparing screenshots (the 62 in
  docs/screenshots are looked at by hand; ROADMAP's "host screenshot tests" compare nothing), a boot-and-run
  test on the phone, a benchmark that fails on a regression. Proposed gates: `check` (host) → `check --device`
  (cross-build every shipped crate in both shapes, release image dry build) → `smoke` (test slot: boot, `lum
  info`, scripted shell run, 0 late frames, shot compared) → release (reproducible build, sign). Also: xtask
  `run`/`shell` and `device.toml` still carry adb and Pulsar-takeover paths (dead; against D22 and D63).
- **FL12 · Memory is nobody's.** The shell allocates an app's surfaces (up to 4 × 2 × 32 MiB) on the app's word;
  nothing is counted against the app (S17 (3)). Bound surfaces by the screen and charge them to the app.
- **FL13 · The kernel boundary is written many times.** `lsys` is meant to be it, but `appd::launch`,
  `appproto::conn`, `shell`, `init` each declare their own libc functions and constants (`MS_RDONLY` in five
  places): 351 `unsafe` sites where one audited layer would do. Move them into `lsys`; other crates then need
  `#![forbid(unsafe_code)]`.
- **FL14 · Small stores are each their own.** The app list, saved networks, approved computers each write
  "temp file, sync, rename, sync the folder" by hand. One `lsys` helper.

## What this audit did not read (say so, do not assume)
Read line by line over the three passes: init `main`, `storage`, `keyguard`, `devmode`, `services`, `propsvc`,
`vendorboot` (first half), the header and PIN parts of `userdata`; `lsys` `sandbox`, `event`, `become_user`;
`appd` `launch`, `main` (install), `image`; `appproto` `conn`, `wire`; `shell` `main`, `surface`, `remote`
(head); `crypto`, `pinkey`, `imgsig`, `lumfile::read`; `lumproto::auth`, `lumd::gate`; `kmod/hacc`; `display`,
`screen` (present), `ui::frame`; `lumicon`, `diskcrypt`, `text::raster::line`; xtask `check`/`run`. Searched, not read: `wifid`, `home`, `system`, `vendorrc`.
Not opened by this audit: `binder`, `composer`, `sm`, `hwsm`, `lumd::session` (those five were read line by line
on 12-13), `gles`, `render::gl`, the rest of `ui`, `text`, `ext4fmt`, `input`, `power`,
`pinscreen`, `charger`, `splash`, `lum`, `sim`, the apps. The drawing code (`render::gl`, `ui`, `text`) holds only
our own data; `ext4fmt` gets its read when D95's strict reader is written against it.

## Order proposed
S12 step 1 → FL1 → FL2 (with FL3) → S27 (D95) → S16, S17 (1)(3), S22, S29 → U1 corpus → U3 + U4 (GKI: modules, v4 images, KMS in init) → U2 → S13 →
S15, S14 (after the decisions) → S19 updater → U5 TEE guards when a phone is here. FL4, FL7, FL8, FL11 fit between; FL5 and FL6 after the decisions. Apps (D89) continue beside
it, but no new phone basic counts as done before the corpus exists.

# Audit 2026-12-13 (whole system: safer, faster, better)

Scope read line by line: `lumd`, `lumproto`, `binder` (parcel, driver, fmq, handle/AIDL readers), `sm`, `hwsm`,
`lsys`, `props`, `init`, `lp`, `dm`, `render` core. Second pass, the byte-reading parts only (every index, length
and allocation checked): `vendorrc::elf`, `apex` zip reader, `vintf::xml`, `bootimg`, `text::font` outlines: no
reachable panic or out-of-bounds found in release builds (notes under N3). Not read line by line: `composer`
(gralloc, aimapper, composer3), `binder::inproc`, `gles`, `render::gl`, `ui`, `input`, `vendorrc::script`/`ueventd`,
`shell`, `sim`, `lum`, `xtask` (see N1).

One fact shapes everything below: release builds use `panic = "abort"`. A panic reachable from another
process's bytes ends the whole daemon; in `lumen-init` it is a kernel panic. "Cannot panic on input" is
therefore a safety property, not style.

## Fixed in this audit (`cargo xtask check` ok; all proven on the phone 2026-12-13, see below)
| # | Where | What was wrong | Fix |
|---|-------|----------------|-----|
| F1 | `binder/fmq.rs` | Ring counters are shared with the other process. A counter pair that is not a ring's (`w - r > size`) made `read`/`write` copy past the mapping: out-of-bounds read and write driven by a HAL. | Counters checked (`used`), such queues move nothing; grantor offset must be 8-aligned (atomics), extent bounded. Tests added. |
| F2 | `binder/hidl.rs` `Handle::parse` | Counts from the sender went into `Vec::with_capacity` (negative → abort); fd numbers were duplicated before checking that the kernel installed them, so a handle without a matching fd array named *our own* fds (which we could then hand on). | Counts checked against the buffer; fds duplicated only when the parcel carries this buffer's fd array for exactly those fds (count, parent, offset); negative fds refused. |
| F3 | `binder/parcel.rs` `Reader::take` | `pos + n` could wrap for a peer-chosen length → slice panic → abort. `object()` indexed without a check. | `checked_add`; header read through `get`. |
| F4 | `binder/driver.rs` `serve_one` | Single `fd` objects the handler did not read stayed open for ever (the kernel only takes back fd arrays): any caller could fill a service manager's fd table. | `Reader::close_unread_fds` after every served call (as libbinder's Parcel does). Unchecked `target - 1` and `body[..16]` made total. |
| F5 | `init/main.rs` reaper | With no child at that moment PID 1 parked for ever: later children were never reaped, and a vendor service that ended could never be started again (`RUNNING` kept it). | Spawners wake the reaper (`child_started`). |
| F6 | `init/main.rs` | `bridge=` (empty) indexed `argv[0]` → PID 1 abort → kernel panic. | Empty value = no bridge. |
| F7 | `init/main.rs` (was S4) | A panic on any init thread ended PID 1: kernel panic, no line saying why. | Panic hook: logs the panic to the kernel log, then restarts the phone. |
| F8 | `init/storage.rs` (was S6) | A logical partition is mounted at `/<its name>`; `super` is unverified, so one named `dev`, `proc`, `lumen` went over ours. | A mount point must be an empty directory. dm-verity with pinned values: I6 (D41, D47) ✅. |
| F9 | workspace (was S9) | 7 `unsafe` blocks had no reason written down. | Comments written; `clippy::undocumented_unsafe_blocks = "deny"` in the workspace lints. |
| F10 | `vendorrc/elf.rs`, `bootimg` (was N3) | File-chosen numbers added unchecked (wrap in release, panic in debug). | `checked_add`. |
| F11 | `binder/src/broken.rs` (part of N2) | No reader was tested with broken bytes. | Seeded mutation tests: flat AIDL/HIDL readers and native handles return on any bytes (130 000 inputs per run of `check`). |
| F12 | `lsys::become_user` (was S5) | A service with a `capabilities` line kept the full bounding set (a root one kept everything), so root's exec rule or a file capability could give back more than the line allows. | As AOSP: the bounding set is cut to the line's capabilities (end of the kernel's list read from its EINVAL), for root services too; non-root without a line also loses inheritable ones. `PR_SET_NO_NEW_PRIVS` deliberately not set for vendor services (AOSP doesn't; vendor fs_config may grant file capabilities): it comes with seccomp in D38 for our daemons. |
| F13 | `init/storage.rs` (was S10) | Logical partitions were mounted without `MS_NOSUID`. | Stock images scanned (every file's mode and xattrs): no setuid/setgid file anywhere; file capabilities only on system's `run-as` and `simpleperf_app_runner`. `MS_NOSUID` also turns file capabilities off, and AOSP's fs_config lets a vendor give its binaries file capabilities, so: `nosuid` on every partition except the vendor side (`vendor*`, `odm*`). Test added. |
| F14 | `lumd/session.rs` (was S8) | One unbounded channel per stream: a fast host `push` to a slow disk grew memory without limit; streams were not capped. | Bounded queue per stream (64 frames, 1 MiB): a full one blocks the reader, so the host waits (back-pressure). Services that take no input drop their queue at once (their frames are refused, never queued). At most 32 open streams; ended streams are pruned. Tests added. Left as it is: the connection is one ordered pipe, so while one stream is full the others wait; a child that never reads its stdin can hold the bridge until it ends. Per-stream credits in `lumproto` would fix that; not worth it for a dev-only bridge (D42). |
| F15 | `shell/main.rs` (was P2) | The script slept 400 ms "for the input thread to see the new device": a wait for a state (D18). | The script waits for the input stack's `Added` event for its own touchscreen (bounded only to turn a missing device into an error). The other sleeps are script pacing (tap hold, 120 Hz sample interval, pauses between gestures): fine. |
| F16 | `init/devnodes.rs` hotplug (N1) | Uevents were read with a plain `read`: any process with CAP_NET_ADMIN (vendor HALs get it from their `capabilities` line) can send on the uevent group, and PID 1 obeyed: `DEVNAME=../x` made a node of any device with any mode anywhere, `remove` deleted any file, `DEVPATH=/../x` wrote firmware outside /sys. | `lsys::uevent_recv`: only messages from netlink port 0 (the kernel; as AOSP's ueventd). Names checked even then: no empty/`.`/`..` component in DEVNAME, no `/` in PARTNAME, no `..` in DEVPATH, no absolute firmware name. Forged messages logged at 1, 2, 4 … (no log flood). A bad entry no longer stops the whole /dev scan. Tests added. |
| F17 | `vendorrc::ueventd::apply`, `apply_ownership` (N1) | chown/chmod by path follow a symlink in the last component; `apply` also runs on hotplug, when daemons owning directories under /dev run: a swapped-in symlink made PID 1 chown its target. | `lsys::set_owner_mode`: `O_PATH|O_NOFOLLOW` open, type checked on the handle (device nodes only for ueventd rules), change made through `/proc/self/fd/N` (as AOSP's `lchown`/`fchmodat(AT_SYMLINK_NOFOLLOW)`). Found on the phone: std's `OpenOptions::custom_flags` masks with `!O_ACCMODE`, and musl's O_ACCMODE contains O_PATH, so in init (musl) the devices were really opened and one driver blocked boot for 2 minutes; `open(2)` is called directly, and a FIFO test (a real open blocks) runs on host and as musl on the phone. |
| F18 | `vendorrc::script` (N1) | `ownership` (`c[0]`), `apply_ownership` (`l[0]`, `l[len-1]`), `Service::command` (`argv[0]`) indexed vendor-derived lines unchecked. | Slice patterns; any other shape is an error line, never a panic. Test added. |
| F19 | `input` decode/evdev (N1) | A uinput device's creator (group uhid) picks its ranges: `ABS_MT_SLOT.max + 1` sized an allocation (and overflowed at i32::MAX); `max - min + 1` overflowed i32. | Slots bounded (64) before anything is sized by them; axis maths in i64. Test added. |
| F20 | `binder::inproc` `HandleRef::parts` (N1) | Native handle counts (`i32`) became slice lengths unchecked: a negative one is a read over all memory. | Counts outside libcutils' 0..=1024 give an empty handle. |
| F21 | `init/logsink.rs`, `composer::commands::replies` (N1) | Peer bytes read with guarded `[i]` (safe, but against the rule). | Slice patterns. |
| F22 | `lp` + `init/storage.rs` (N2, found by the new test) | `super`'s geometry sizes (two u32s) were multiplied unchecked: `parse` overflowed on `slot_count + slot`, and `needed_bytes` (up to 2^65) sized PID 1's read buffer before any check: a wrong `super` was a kernel panic (allocation abort). | Checked slot offsets; a geometry whose slots don't fit in an address is refused; `read_head` refuses a size larger than the block device before allocating. Tests: broken geometry/header/tables with correct checksums, and the overflowing sizes. |
| F23 | N2 | Readers of foreign bytes without broken-input tests. | Dev-only crate `broken` (seeded mutator, never shipped) used by every reader: `lp`, `apex` (zip, manifest), `lumproto` (stream and USB packet readers, now pattern-based), init's log sink, `vendorrc` rc and ueventd text, composer replies, binder (F11). The FMQ descriptor reader is index-free. 20 000 inputs per reader per `check`. |

**F22–F23 on the phone (2026-12-13, test image):** storage maps product, system and vendor through the bounded
read (31.5 ms), permissions unchanged, the bridge works over USB through the new packet reader.

**F16–F21 on the phone (2026-12-13, test image):** permissions as before (82 nodes, 273 of 905 vendor lines,
57 ms), node modes as the rules say, the script's uinput touchscreen hotplugged through the kernel-only path,
`shell --script` 0 frames over 20 ms, HALs up.

**F1–F15 on the phone (2026-12-13, test image in `recovery`):** init up in 35 ms, storage, service managers and
vendor drivers as before, allocator + composer started on demand; `shell --script` twice: 0 frames over 20 ms,
taps landed. `/proc/mounts`: system, product, APEXes `nosuid`, vendor not. Allocator and composer (uid 1000,
`capabilities SYS_NICE`): CapPrm = CapEff = CapBnd = CapAmb = `0x800000` (bounding set was full before).


## Open findings (ordered by value; each is a small step unless marked DECISION)
Numbers keep their first names; S4, S6, S9, N3, S5, S10, S8 and P2 were fixed (F7–F10, F12–F15); N1 gave F16–F21, N2 F22–F23.

**Safety**
- S1 ✅ **D37 + D46, task I4 (init answers who owns a name; proven on the phone)** Service managers have no access control (`sm`, `hwsm`: "Not done"). Any process on a binder
  device can register or replace any name (service hijack). Without SELinux the natural rule, read from what the
  vendor ships: a name may be registered only by the service whose init script declares it (`interface` line or
  its binary's registrations, already parsed by `vendorrc`), running as that script's uid (`Caller.euid` is
  already passed to every handler).
- S2 ✅ **D38/D45, done 2026-12-13 (tasks/I3.md)** Every Lumen daemon runs as root with all capabilities (`sm`, `hwsm`, `lumd`, `shell`). Give each
  its own uid, the few capabilities it needs and a seccomp filter. This is the D10 sandbox built once in `lsys`
  and used on our own daemons first, before apps (M3) depend on it.
- S3 ✅ **D39, done 2026-12-13 (tasks/I2.md)** Nobody restarts a daemon that ended. `hal::run_manager` logs "output ended" and returns; with
  `panic = abort` one bad input ends hwbinder for the whole boot. Init needs a small service table: restart with
  the reason logged (a crash loop stops after N and is reported, no silent retry, D18).
- S7 ✅ **D42, task I5 (dev feature; `xtask image --release` refuses dev parts)** `lumd` (dev bridge, no auth by D22): make it impossible to ship by accident: a compile-time `dev` feature
  that release images are built without, checked by `xtask image`. Same for `/tmp/lumen/` in
  `vendor::PROGRAM_DIRS` (a world-writable directory gets the vendor linker namespace).
- S11 ✅ **D82, done 2026-12-18 (`vendorrc::sepolicy`, `vendorrc::pathre`, `init/src/propsvc.rs`)** Property
  service permissions. Was: init checked the caller by uid only. Now a vendor process is answered as Android's
  SELinux would, from the policy the partitions ship (platform CIL + mapping for the vendor's version + vendor/odm
  CIL, file and property contexts), without running SELinux: domain recorded at start (`seclabel` or init's
  `typetransition` for the program's `file_contexts` type), forked processes followed through `/proc`, the
  policy's `property_service set` rules through attributes, value kinds checked; enforced, refusals logged. Phone:
  881 set rules, 1436 file labels, 1496 contexts read in 147 ms on a thread of its own during the PIN wait; all 8
  vendor sets of a boot allowed with their domains (wmt_loader, mtk_wmt_launcher, wlan_assistant, mtk_hal_wifi);
  tests for the refusals and broken policy text, patterns and `/proc` stat.

**Speed**
- P1 ✅ **D43, done 2026-12-16 (BENCH.md "D43 / audit P1"): 1000 layers 8.2 → 0.35 ms a frame on the phone,
  5000 233 → 4.3 ms; linear now.** Was: `render::Scene` looks layers up by scanning (`get`/`place`); `grouped`, `members`, `record`, `version_of`
  and `damage` call those per layer, so a frame costs O(n²) in the layer count, plus several `Vec`s and a
  `HashMap` allocated every frame. Fine at today's ~100 layers (0 late frames measured), a wall later. Step 1:
  a host benchmark of `record` + `damage` at 100 / 1000 / 5000 layers in BENCH.md. Step 2 if it shows:
  id → position index (ids are sequential), members list per group, reuse the frame's vectors.
- P3 `lumd` shot: `downscale` and PNG encode run on the full frame in one thread; only matters for agents.

**Not audited yet**
- N1 Read 2026-12-13: `vendorrc::script`/`ueventd`, `init` devnodes/logsink/firmware, `input`, `binder::inproc`,
  `composer` (fence and handle fds: every one owned once, closed on every path; nothing found) → F16–F21. Left:
  `gles`, `render::gl`, `ui`: our own data only, so a question of speed (per-frame allocations, P1-type scans),
  which D43's benchmark answers.
## Better ways to build the core
Answers (2026-12-13): 1+2 → D39, 3+4 → D40 (built at M3), 5 → D41 (before M3), 6 → the rule in CLAUDE.md,
7 → D43. Order of work (small items done 2026-12-13):
D39 (init) → D38 (daemon users; needs D39's table) → D37 (name owners; needs the uid from D38's table) → D42 →
D41; D43's benchmark any time. Each gets a task file in docs/tasks/ when started.
1. **One event loop instead of a thread per thing.** `lsys` gets an epoll reactor (fds, timers, pidfd/signalfd
   for children). Init, `lumd` and the service managers become single-threaded state machines: less memory, no
   lock order to get wrong, deterministic tests, and F5-type bugs cannot exist (children are just another fd).
2. **Supervision as a first-class part of init** (S3 + S2 together): a declared table of services (binary, uid,
   capabilities, seccomp profile, restart rule, what it must be ready before). Vendor HALs already run this way
   from their scripts; our own daemons should use the same mechanism, not ad-hoc `thread::spawn` + `Command`.
3. **Lumen's own IPC for apps (M3) should not be binder.** Binder stays the language we speak to vendor code.
   For app ↔ system: Unix sockets with fd passing + sealed memfd rings (`F_SEAL_SHRINK|GROW` makes the F1 class
   of bug impossible: the peer cannot change the size under us), one schema file that generates both sides,
   every message length-checked by generated code. Peer identity from `SO_PEERCRED`.
4. **Capabilities as file descriptors.** An app gets nothing by name: no global service lookup. What it may use
   arrives as an fd from the system (a socket to the compositor, a directory fd for its storage). This makes
   D23's "Ultra secure" mode a property of the design (nothing to deny, because nothing was reachable) and the
   security dashboard exact (every grant is one fd handed over, logged in one place).
5. **Verified boot first, then everything trusts the layer below** (D19): vbmeta → dm-verity tables for the
   logical partitions → signed Lumen ramdisk. Today nothing between the bootloader and our code is checked.
6. **"Total on input" as a rule in CLAUDE.md**: code that reads bytes from another process, a file of another
   partition or the wire returns `Result` and contains no index, `unwrap`, unchecked arithmetic or allocation
   sized by those bytes. N2's fuzz tests enforce it.
7. **Frame pipeline scaling** (P1) and, when measured, moving layer painting off the compose thread (paint ahead,
   D36, already has the shape: a worker paints, the compose thread only composites).
