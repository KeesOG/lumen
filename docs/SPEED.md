# Speed audit · 2026-12-19

What takes the time on the reference phone (s25clone: MT6762V, 4 × Cortex-A53 at 0.9–2.0 GHz, PowerVR GE8320
fixed at 188 MHz, kernel 4.9.190), measured, and what assembly could gain (D5: asm where a measurement shows a
significant gain). Tools: the boot log's timestamps, the shell's frame log, `cargo xtask run speedbench` (new,
dev only: best of several runs on the phone), `perf` on the PC. Nothing here is proven on a second phone.

## 1. Where the time goes

### Start-up (installed system, one boot)
| step | time |
|---|---|
| the maker's loaders, before the kernel (from the kernel's own `bootprof`: preloader 4.5 s, lk 3.6 s, logo 1.0 s) | about 8 s, not Lumen's to change (never-write partitions) |
| kernel until it starts lumen-init | 1.38 s |
| lumen-init: up, /dev, storage, first picture on screen | 0.18 s (first frame 142 ms after init starts) |
| start-up light: 22 frames in 0.7 s, **7 late** | drawn on the processor: 16.2 ms a frame |
| PIN typed to data open | 1.78 s (the PIN stretch, by design: chip chain + Argon2id) |
| data open to the vendor's drivers started | 0.84 s (vendor rules 0.27 s, policy 0.15 s) |
| waiting for the Wi-Fi chip's firmware before wifid **and the shell** are started | **1.4 s** (0.4 s + 1.0 s) |
| shell start to first frame | 0.55 s (GPU firmware 0.2 s, composer 0.2 s) |

### A frame (shell)
- At rest nothing is drawn. Moving frames: toolkit 0.2–0.4 ms, draw 0.5–2 ms of processor, the rest is the GPU.
- A page that appears: toolkit 3.9–4.5 ms + draw 5.5 ms (12 layers painted), then 24 ms in present, and the
  frame is late (33 ms), at any processor frequency (finding 1: the first reading, that frequency was the
  cause, was wrong).
- The first time a page's text shows, draw is 12.2 ms instead of 5.5: about 7 ms of new glyphs.
- PC profile of the shell opening pages 30 times (`perf`, own code only): no function stands out. The largest
  are the frame loop 1.0 %, the renderer's frame 0.6 %, SipHash of the standard hash maps 0.8 %, springs 0.5 %.

### Processor-heavy parts (`speedbench` on the phone, 2.0 GHz)
| part | time | rate |
|---|---|---|
| copy one frame (4.3 MiB) | 2.5–3.3 ms | 1.3–1.7 GiB/s (libc's own assembly) |
| fill one frame | 0.6 ms | 7 GiB/s |
| SHA-256 of 8 MiB (libcrux, portable) | 77.8 ms | **103 MiB/s**; the chip has SHA-2 instructions (`sha2` in /proc/cpuinfo), unused |
| Ed25519 verify | 0.50 ms | |
| ML-DSA-87 verify | 0.83 ms | |
| Argon2id, 64 MiB, 1 pass (portable) | 220 ms | 291 MiB/s |
| draw 95 glyphs at 26 px / 58 px | 1.12 / 2.00 ms (coverage sum in NEON, D129) | 12 / 21 µs a glyph |
| lay out a 190-character paragraph | 0.19 ms | 1.05 µs a character |
| open a font | 0.50 ms | |
| start-up light, the whole picture | 126 ms | |
| start-up light, one moving frame | **16.2 ms** | a 60 Hz frame is 16.7 ms |
| PNG of one frame (dev tool) | 103 ms | |

## 2. Findings, largest gain first

1. **Processor frequency (built; the audit's first reading was wrong).** The audit first said the late frame at
   every page change came from cores resting at 900 MHz (0 late of 6 with governor `performance`). **That did
   not reproduce:** with the floor built (below) and the frequency logged with every slow frame, opening Phone
   health is late in 20 of 20 tries at a confirmed 2001 MHz, under `schedplus` and under `performance` alike
   (toolkit 3.9, draw 5.7, present 24 ms; 12 layers painted, 18 composed). The cause is the frame itself: 9.6 ms
   of processor work and then 12 layers for the GPU in one frame. **Fixed in the renderer:** its room for
   painting ahead (D36) counted GPU work only, so the frame in which the toolkit built the page also painted the
   page's hidden layers. Processor time the frame has already used (told by the shell, `Renderer::used`, plus
   the renderer's own) now comes off that room; the layers are painted in the next frames, as meant. On the
   reference phone: opening Phone health **0 late in 8** (before: 8 in 8); over 21 more changes (protection
   pages, Settings and Hello opened and closed) 1 late frame (a page of long text shown the first time: 1
   layer painted, draw 6.4 ms; open).
   What the floor does give, measured: the start-up light **7 late frames of 22 -> 2**; a new page's toolkit
   time 4.5 -> 3.9 ms. Built: `power::Floor` has three levels (rest; the busy floor while frames are made; the
   top from a touch until 300 ms after the last one), the loop wakes to lower it, and `power::TopHold` holds the
   top while init's start-up light plays and while a PIN is checked. Backends as before (cpufreq's
   `scaling_min_freq`, or the vendor's limit owner where the kernel ignores that); the shell logs which one it
   found, or that none can be held. Proven on the reference phone only.
2. **The shell starts after the Wi-Fi chip is ready.** In the boot log 1.4 s pass between the vendor's
   drivers being started and wifid and the shell being started, filled by the Wi-Fi chip's firmware load; the
   shell needs no Wi-Fi to draw. If the order in init is the cause (read from the log, not yet from the
   code), starting the shell when the display's services are up shows the lock screen about 1.4 s sooner.
   Not assembly: start order.
3. **The start-up light is drawn too slowly** (16.2 ms a frame: 7 of 22 frames late; the first picture takes
   126 ms). **Assembly candidate A.** It is our own per-pixel arithmetic (`glow::light`, `glow::base`: floats,
   gamma tables, one pixel at a time). NEON does four pixels at once; a 3–4× gain is usual for such loops,
   which would put a frame near 5 ms and the first picture near 40 ms. Not measured yet: an estimate.
4. **Glyphs** (7 ms the first time a page of text shows). **Assembly candidate B.** The rasterizer's last pass
   (running sum of coverage, absolute value, clamp to a byte: `text::raster::Raster::finish`) is the textbook
   NEON loop; lines and curves stay Rust. Expect the glyph cost down by a third to a half, not more: the
   outline walk is the rest. Before that, cheaper: draw the glyphs of a page that is about to show over
   several frames (the stashed renderer change does this).
5. **SHA-256 at 103 MiB/s on a chip that has SHA-2 instructions.** They give about ten times that. Used where
   Lumen's own programs hash: app installs, image and update checks, the bridge's read-back. **Not ours to
   write (D16):** crypto is never self-written, so this is a choice of verified implementation, not an
   assembly task. The kernel's own (`AF_ALG`) is not offered by this kernel, so it is no generic way either.
   **DECISION**: a verified SHA-2 with the ARMv8 path, picked by HWCAP at run time, when one can be pinned.
6. **Argon2id at 291 MiB/s.** The same rule (D16, D51): a pinned implementation with a NEON BLAKE2b would
   raise the memory a guess must fill in the same time, which is security, not speed for the owner (the PIN
   wait is set by calibration, not by this). **DECISION** with 5.
7. **Text layout, 1 µs a character**, and the toolkit's 4.5 ms for a new page: algorithm, not assembly. A
   page's strings are each laid out once (cached after), with kerning looked up per pair. The standard
   hash maps (SipHash) are the largest single item in the shell's own profile: the id hasher the renderer
   already has (`render::IdHasher`) fits the toolkit's maps too.
8. **Not worth assembly:** copies and fills (libc's assembly already, 1.3–7 GiB/s), Ed25519 and ML-DSA checks
   (under 1 ms each, once per install), scene bookkeeping (BENCH D43), PNG (dev only).

## 3. Seen on the way, not speed of our code
- The kernel is started with `slub_debug=OFZPU page_owner=on`: debugging of every kernel allocation, which
  costs time and memory in all kernel work. Where the line comes from (the boot image's header, which Lumen
  writes, or the maker's loader) is **not checked yet**.
- The kernel's command line says `androidboot.bootreason=kernel_panic` on a normal restart through `lum
  reboot`: how the phone is restarted should be looked at.
- `androidboot.verifiedbootstate=orange` is on the command line: the fact Phone health's "Checked start" lacks
  (through the vendor edge, D78).
- The GPU's single 188 MHz step (HARDWARE.md, task K4) stays the largest limit on drawing; nothing in this
  audit changes it.

## 4. Order proposed
1 is built; next the late frame of a new page (H1), 2 (start order), then candidate A (start-up light in NEON, with the Rust
loop kept as the generic path and the check that both give the same picture), then B. 5 and 6 wait for a
verified implementation.

## 5. Done since the audit (2026-12-19, reference phone only)
| item | before | after |
|---|---|---|
| a new page (finding 1) | 8 late frames in 8 | 0 in 8 (paint-ahead room counts processor time) |
| shell start (finding 2, D112) | input ready 2.55 s after the data opens | 1.35 s: the shell starts with the service managers, not behind Wi-Fi's helper; every service's directories are made first, so the shell still watches wifid's status |
| start-up light, a frame (finding 3) | 16.2 ms, 7 late of 22 | 9.0 ms (12.2 with the ripple far out), **0 late of 22**: only the pixels the light reaches are worked out. Plain Rust; no assembly was needed |
| first picture of a start (finding 3) | 118 ms to draw, shown 142 ms after init starts | 54 ms, shown after **48 ms**: the halo from a table, rows it does not reach filled |
| the kernel's `slub_debug`, `page_owner` (section 3) | suspected cost | none: they come from the stock device tree's `bootargs`, and this kernel is built without slab debugging (no debug attributes under /sys/kernel/slab, caches merged) |

Both drawing changes are held to the every-pixel version by tests (at most one step of a colour off).
| the first showing of a page after a start (finding 4) | 1 late frame at every start (Settings opened the first time) | **0 in 3 fresh starts** with every page opened once, 0 in 24 changes after: text is laid out and its glyphs drawn only for the layers a frame paints, and the room for painting ahead counts the renderer's own processor cost per layer (0.3 ms painted, 0.1 ms composed), read again before each layer |

Still open: SHA-2 and Argon2 (5, 6), text layout and SipHash (7), `bootreason=kernel_panic` after a normal
restart. The glyph pass in assembly (candidate B) is no longer needed for a frame to be on time.

