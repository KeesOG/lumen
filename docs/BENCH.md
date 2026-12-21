# Benchmarks (date · commit · device · numbers). Newest last.

## G1.1 fbdev + GLES readback (2026-12-12, after 533e097, s25clone GE8320 + mtkfb; host Intel UHD 630 Mesa 26.3)
`g1demo` home scene, 720×1560, 18 instanced cards + gradient pass (2 draw calls). p50 ms, warm-up excluded.
| Device | readback mode | draw | readback | copy→fb | present | frame | fps |
|---|---|---|---|---|---|---|---|
| s25clone | sync glReadPixels | 0.30 | 20.95 | 2.61 | 9.20 | 33.06 | 30.2 |
| s25clone | PBO async (map uncached) | 0.29 | 40.93 | 2.38 | 5.98 | 49.60 | 20.2 |
| host | PBO, memory display | 0.03 | 0.80 | 0.57 | 0 | 1.78 | 290 |
Cause (D18): the GPU renders in its tiled layout; the driver detiles 4.5 MB on readback (~215 MB/s); a mapped PBO
is uncached, so reading it costs another ~20 ms. Present waits for the flip (vsync). mtkfb offers no
FBIOGET_DMABUF (EINVAL), so the GPU can't render into scanout memory through fbdev: fbdev + GPU is capped near
30 fps here. Fix at the root = zero copy (G1.2): GPU renders into dma-bufs (EGL_EXT_image_dma_buf_import and
EGL_ANDROID_image_native_buffer present) that the composer HAL / KMS scans out.

## M2 native boot (s25clone, 2026-12-13, recovery image, kernel 4.9 stock)
| step | time |
|---|---|
| kernel → /init (lumen-init) | 1.35 s |
| init: mounts + /dev (266 nodes) + bcb + bridge started | 34 ms |
| USB gadget ready | 1.38 s |
| splash on screen (CPU, fbdev) | 1.64 s |
| bridge push / pull | 12.1 MB/s (8 MB, 16 KiB frames) |
| init storage: LP parse + 3 dm maps + 3 ro mounts | 23-24 ms (done at 1.39-1.40 s) |
| init vendor env: 555 properties + APEX binds + ld.config | 6 ms |

## G1 on native Lumen (2026-12-13, s25clone, recovery image; same g1demo as G1.1, p50 ms)
| Device | readback mode | draw | readback | copy→fb | present | frame | fps |
|---|---|---|---|---|---|---|---|
| s25clone native Lumen | sync glReadPixels | 0.30 | 33.10 | 2.62 | 14.27 | 50.36 | 20.0 |
Proof: docs/screenshots/g1-native.png. Slower than under Android (30.2 fps): readback 33 vs 21 ms, present 14 vs
9 ms. Cause not measured yet; the CPU sat at 900 MHz of 2001 MHz (governor `interactive`, nothing boosts it: under
Android the power HAL did). Not chased: G1.2 (zero copy) removes readback entirely, and a CPU/GPU frequency policy
is Lumen's own job (to plan). Firmware requests for absent `rgx.fw.22.87*` variants aborted in < 1 ms.

## G1.2 A: dma-buf render target on fbdev (2026-12-13, s25clone, Lumen on boot, 300 frames, p50 ms)
"wait" = glFinish (serial) or waiting for the previous frame's fence (pipelined); for readback it is glReadPixels.
| Scene | target | draw | wait | copy→fb | present | frame (p95) | fps |
|---|---|---|---|---|---|---|---|
| demo | readback | 0.30 | 33.16 | 2.63 | 14.29 | 50.36 (50.62) | 19.8 |
| demo | dma-buf, serial (glFinish) | 0.29 | 23.09 | 2.72 | 7.40 | 33.57 (33.82) | 29.7 |
| demo | dma-buf ×2, pipelined (fences) | 0.35 | 8.69 | 2.87 | 8.04 | 16.80 (33.86) | 48.5 |
| clear | readback | - | 16.81 | 2.61 | 13.96 | 33.57 (33.80) | 31.3 |
| clear | dma-buf ×2, pipelined | - | 0.79 | 3.71 | 12.11 | 16.79 (16.98) | 59.5 |
Legacy ION ion_mm_heap (id 10), pitch 2944 = fb pitch (one memcpy). CPU 900 MHz, GPU at its one listed OPP
(376 MHz, "real" 188 MHz; pinning it: 48.4 fps, no change). The demo scene is GPU fill-bound; the path holds 60.

## G1.2 B4: composer HAL, zero copy (2026-12-13, s25clone, Lumen on boot, p50 ms)
GPU renders into 3 vendor-allocator buffers (EGL native buffer), the vendor composer@2.1 scans them out as one
DEVICE layer; GPU done-fence handed to the composer, the caller paced by the previous present fence.
"present" = waiting for the previous frame on the glass + the command batch.
| Scene | frames | draw | present | copy | frame (p95) | fps | validate skipped | client-composed |
|---|---|---|---|---|---|---|---|---|
| demo | 300 | 0.41 | 16.39 | 0 | 16.83 (33.92) | 48.4 | 299/300 | 0 |
| clear | 600 | - | 16.58 | 0 | 16.79 (17.14) | 59.6 | 599/600 | 0 |
No CPU copy and no fbdev flip any more (G1.2 A spent 2.9 ms copy + 8–12 ms flip). Demo still GPU fill-bound
(G2 renderer work); the display path holds vsync. Frame: docs/screenshots/g1-2-composer.png (last presented buffer).

## G2 groundwork: where the demo's GPU time goes (2026-12-13, s25clone, GPU 188 MHz, composer path, 300 frames)
| Scene | what is drawn each frame | frame p50 (p95) | fps |
|---|---|---|---|
| demo | background shader (2 `exp` glows / pixel) + 18 SDF cards with shadows | 16.81 (34.02) | 48.5 |
| bg | background shader only | 16.81 (17.05) | 59.6 |
| cards | clear + the 18 cards | 16.80 (17.09) | 59.6 |
| cached | background drawn once into a texture, copied each frame + the 18 cards | 16.79 (17.13) | 59.4 |
Each half fits a frame alone, both together do not: the budget at 188 MHz is about two rich full-screen passes.
A texture copy instead of re-shading the background brings the same picture to vsync (1 late frame in 300:
little headroom left). Screenshot: docs/screenshots/g2-cached-bg.png. `g1demo --scene bg|cards|cached`.
| g2 (renderer, D30) | backdrop + 18 cards from cached layers, cards moved by placement | 16.80 (17.10), max 17.38 | 59.2 |
| g2 minimal | same, D23 Minimal | 16.80 (17.13), max 17.32 | 59.3 |
600 frames each, 19 layer paints in total. No frame over 17.4 ms: no dropped frame.

## G2.2: partial redraw (2026-12-13, s25clone, composer path, 600 frames, `--finish`: draw = GPU time)
| Scene | redraw | draw (GPU) p50 (p95) | screen drawn | fps |
|---|---|---|---|---|
| g2, one card floating | whole frame | 8.13 (8.27) | 100 % | 59.1 |
| g2, one card floating | buffer age + damage | 3.83 (4.33) | 25.1 % | 59.2 |

## G2.3: shadow layers (2026-12-13, s25clone, composer path, 600 frames)
| Scene | draw (GPU, `--finish`) p50 (p95) | frame max | paints | fps |
|---|---|---|---|---|
| g2, all tiles float + lift, whole frames | 10.67 (10.92) | 18.36 | 37 | 58.9 |
| g2, one card moving, partial | 4.87 (5.35) | — | 37 | 58.9 |

## G2.4: occlusion (2026-12-13, s25clone, composer path, 600 frames, `--finish`, GPU at OPP 0)
| Scene | compose | quads | draw (GPU) p50 |
|---|---|---|---|
| g2 home | uncut | 37 | 10.70 |
| g2 home | cut around covers, a draw per piece (dropped) | 255 | 12.36 |
| g2 home | cut around covers, batched (dropped) | 245 | 11.40 |
| g2 home + opaque app window | hidden layers left out (kept) | 1 | 4.99 |

## G2.5: text (2026-12-13, s25clone, composer path, 600 frames)
| Scene | draw (GPU, `--finish`) p50 (p95) | frame max | fps |
|---|---|---|---|
| g2 + clock, date, 16 tile labels (18 text layers), all moving | 11.49 (11.69) | 17.44 | 58.6 |
| same, one card moving, partial | 5.39 (5.77) | 17.75 | 58.6 |
CPU: 118 glyphs (Inter, 22–120 px) laid out + rasterized in 2.53 ms (PC 0.59 ms). First frame with all 55 layer
paints: 166 ms on the phone (9 ms PC), open in tasks/G2.md.

## G2.6: shared layer pages (2026-12-13, s25clone, composer path, 600 frames)
| Case | before | after |
|---|---|---|
| frame repainting 16 tiles (CPU + GPU, `--repaint --finish`), max | 33.50 ms (drop) | 15.50 ms |
| first frame, 55 layer paints (CPU) | 141–174 ms | 34 ms |
| home screen compose (GPU, `--finish`) p50 | 11.49 ms | 10.91 ms |
| one card moving, partial (GPU) p50 | 5.39 ms | 5.36 ms |
`--repaint` over 600 frames: 59.3 fps, worst frame 18.7 ms.

## G3.2: opening a full-screen window (2026-12-13, s25clone, GPU 188 MHz, composer path)
`shell --script --finish` (GPU time per frame); `g1demo --scene g2 [--repaint] [--finish] --frames 600`.

| | before | after |
|---|---|---|
| GPU, frame that opens the window | 44.1 ms | 11.8 ms (paint only; composed from the next frame) |
| GPU, frames while the window fades in | 14.3 ms | 12.6 ms |
| late frames (> 20 ms) per scripted run (open, close, fling) | 3 (max 34–46 ms) | 0 in 3 of 4 runs (1: clock repaint mid-fade, 33 ms) |
| same, cards drawn directly (D33, withdrawn by D34): fade frames | | 16.8–24 ms |
| G2 home compose (GPU) p50 | 10.91 ms | 10.19 ms |
| G2 16-tile repaint frame (CPU + GPU) max | 15.50 ms | 14.34 ms |
| G2 home fps (600 frames) | 59.2 | 59.4 |

## G3.3: scrolling a 500-message list (2026-12-13, s25clone, GPU 188 MHz, composer path)
`shell --script [--finish]`: open Mail, two flicks up its lazy list, close, fling a tile. 3 runs without `--finish`.

| | first try | after |
|---|---|---|
| damage per scroll frame | whole screen (viewport 62% > the 60% rule; empty rows snapped to 1 px strips) | the viewport (640x1268) |
| GPU per scroll frame (`--finish`) | 13.5 ms | 7.7–10 ms |
| lazy rebuild (CPU, new rows: view + layout + diff) | 5.7–6.4 ms | ~1 ms (text measured once, kept) |
| `Ui::frame` while gliding (CPU) | 0.25 ms | 0.25 ms |
| late frames while scrolling | every frame (33 ms) | 0 |
| late frames while the window fades in (now with ~27 row layers) | | 9 of ~20 (33 ms; GPU 16 ms); G3.4: 0 |

## G3.4: group layers for fading subtrees (D35) (2026-12-13, s25clone, GPU 188 MHz, composer path)
`shell --script [--finish]`: the G3.3 script. 3 runs without `--finish`, 3 with (GPU per frame); none late.

| | G3.3 | groups (D35) |
|---|---|---|
| window open, members painted (first frame, paced on its own fence) | | 27.8 ms (36 painted) |
| next frame: group painted from them at opacity 0 | | 13.0 ms (1 painted, 17 composed) |
| fade-in frames | 16 ms, 91 composed | 10.8 ms, 56 composed (home + group) |
| 3 frames after it (each buffer repaired) | | 8.8 ms, 12 composed (whole group covers the home); split into members: 13.4–14.7 ms, 47 composed |
| close: group painted (nothing changes on screen) / fade-out | | 13.7 ms (0 composed) / 10.8 ms, 56 composed |
| late frames, whole script | 9 (open) | 0 (max 17.4 ms) |

## G3.6–G3.7: press feedback, painting ahead (D36) (2026-12-13, s25clone, GPU 188 MHz, composer path)
Whole shell script (`cargo xtask run shell -- --script --seconds 13`: tap Mail, two list flings, tap to close, fling a
tile), frames while moving:

| build | late frames (> 20 ms) | max |
|---|---|---|
| G3.4 (no press) | 0 | 17.4 ms |
| G3.6 press, first cut (whole window sinks; leaving group repainted each frame) | 12 | 33.8 ms |
| + leaving groups fade a snapshot, only controls sink | 1 (the open frame: 36 layers painted) | 33.6 ms |
| G3.7 paint ahead within 0.6 screen a frame (D36), 5 runs | 0 | 17.3–17.4 ms |

## A5 step 1: an app's own surface, CPU drawn (D65) (2026-12-14, s25clone, GE8320, composer path)
`cargo xtask run shell -- --play Bounce --watch --seconds 10`: open Bounce (own 638×829 surface), three taps, close.

| what | result |
|---|---|
| upload of one 638×829 frame (glTexSubImage2D) | 2.8 ms CPU in the call + 1.7 ms GPU = 4.5 ms |
| frames presented by the app in ~8 s | 475 (one per screen frame) |
| late frames (> 20 ms), 3 runs | 0 (max 17.2 ms) |
| before the toolkit fixes (settled spring off its target; leaving group hid nothing) | 1–11 late, max 33.9 ms |

## A5 step 1b: zero-copy CPU surface (D66) (2026-12-14, s25clone, GE8320, legacy ION heap 10)
Same build and scene as above, `--finish` (glFinish after each frame), per screen frame while Bounce runs.

| path | CPU in `frame()` | GPU (glFinish) | total |
|---|---|---|---|
| copy (sealed memfd + glTexSubImage2D, D65) | 4.9 ms | 4.5 ms | 9.4 ms |
| zero-copy (dma-buf imported as a texture, D66) | 0.35 ms | 4.9 ms | 5.2 ms |

3 runs `--play Bounce --watch --seconds 10`: 475/475/464 frames presented, 0 late frames (max 17.2 ms).

## L1: live home sky (D74) (2026-12-16, s25clone, GE8320 at 188 MHz, composer path)
`shell --seconds 12 --awake --finish` on the home screen while the sky moves; one step = the sky repainted and the
screen recomposed (59 layers).

| sky paint | GPU per step (glFinish) | frames |
|---|---|---|
| full resolution, every frame | 32.7 ms | 20 fps: every frame late |
| 4 px per texel (a sixteenth), 20 steps a second | 9.0 ms | 0 late, 20 steps a second, idle between |

Whole shell script (`--script --seconds 13`), the sky stepping only after the UI was still for two frames
(otherwise a step on top of a window opening cost 5 late frames a run): 8 runs alternating with the sky off: sky on
0 late in 8, sky off 1 late in 8. Over all 40 runs with this rule a single late frame shows now and then with or
without the sky (sky on 3/24, off 1/16), never within 450 ms of a sky step: not the sky's. Open (watch).
Still home, untouched: 510 frames in 40 s (the sky's 20 s after start plus its ease-out), then none.

## D43 / audit P1: scene bookkeeping per frame (2026-12-16, `scenebench`, no GPU; s25clone MT6765 + host i7)
`History::clip` (= `Scene::record` + `damage`) per frame, p50 / p99 µs. Scene: background, clipped list rows,
groups of 10 (10%), one moving card. `1 card` = one layer moves; `scroll` = every row moves 3 px.
Run: `cargo run --release -p scenebench` (host), `cargo xtask run scenebench` (phone).

| layers | frame | phone before | phone after | host before | host after |
|---|---|---|---|---|---|
| 100 | 1 card | 216 / 286 | 48 / 100 | 19 / 50 | 5 / 14 |
| 100 | scroll | 79 / 115 | 62 / 104 | 18 / 48 | 6 / 22 |
| 1000 | 1 card | 8184 / 8363 | 347 / 636 | 1258 / 1385 | 54 / 116 |
| 1000 | scroll | 6405 / 6594 | 419 / 813 | 1255 / 1442 | 58 / 125 |
| 5000 | 1 card | 233244 / 234452 | 4322 / 6283 | 33028 / 34140 | 258 / 444 |
| 5000 | scroll | 236320 / 237837 | 5982 / 7598 | 41005 / 42756 | 284 / 468 |

Before: every lookup scanned the layers (O(n²) a frame): half the frame budget at 1000 layers on the phone. After:
id → position index, group members listed once per scene change, `damage` indexed by id: linear.


## K1 step 2: a change of style, painting ahead by what a frame can do (D36) (2026-12-19, s25clone, GE8320, composer path)
Settings open, Appearance tapped (every colour on the screen changes). GPU time per frame with `--finish`
(`cargo xtask run shell -- --finish --show settings --seconds 9 --tap-at 3:360,375 --tap-at 6:360,375`):

| frame | GPU time | painted / composed |
|---|---|---|
| Settings at rest, wallpaper stepping | 6.0–7.5 ms | 1 / 25 |
| the page in its new colour, painted ahead alone | 10.5 ms | 1 / 8 |
| the 22 small layers (rows, labels), painted ahead | 12.7 ms | 22 / 8 |
| the frame they take their places (nothing painted) | 7.5 ms | 0 / 47 |
| the old colours fading out over the new | 10.4–10.9 ms | 0 / 48 |

From these: a screen of cards painted costs 8 ms, a screen composed 3 ms, each painted layer 0.36 ms beside its
area; fade frames of 10.9 ms were on time in the system shell, the 12.7 ms frame was not. The budget for painting
ahead is now those numbers (`render::gl` `CAPACITY`, `COMPOSE`, `EACH`), counting what the frame composes anyway.

Late frames (> 20 ms) per switch in the system shell, from its log:

| build | late frames per switch |
|---|---|
| each changed layer painted twice in the frame of the change | 2 (50 ms, 33 ms: 49 painted) |
| new colours painted ahead, budget by painted area (0.6 screen) | 2–3 (33–34 ms) |
| budget by what the frame can do | 0 (5 switches) |

## The sky rests under Settings (2026-12-20, reference phone, installed shell)
The live sky stepped under the opaque Settings page (1 painted, 25 composed, 6-7 ms GPU a step: K1 step 2,
"seen"). `Home::sky_seen` now counts Settings (unless the lock screen has taken its place) as covering it.
Shell CPU over 20 s with Settings open and the screen on (`/proc/<pid>/stat` utime+stime, 100 per second):

| build | ticks in 20 s | PC host, frames in 10 s at rest |
|---|---|---|
| before (I8) | 118 | 179 and 386 |
| after | 14 | 1 |

## V1 step 1: living glass (D121) (2026-12-20, reference phone, GE8320, dma-buf path)
Home with the try notice as one glass pane (600×120 px, blur 18 units, bend 10) over the moving sky: every sky step
(20 a second) changes what lies behind the pane, so its backdrop is made again each step (the layers under it
composed at 1/4 size, then two blur passes). GPU time per sky step with `--finish`
(`cargo xtask run shell -- --finish --awake --seconds 12 --show try`), same scene, the pane as glass or as a fill:

| notice | GPU per sky step | frames while moving |
|---|---|---|
| plain translucent fill | 6.2–6.8 ms | p50 16.55 ms, 1 over 20 ms (the first) |
| living glass | 8.9–9.2 ms | p50 16.54 ms, 1 over 20 ms (the first) + the screenshot's |

One pane costs 2.5 ms a step while the sky moves; when the sky rests the backdrop is kept and the pane costs what
any composed layer does. Proof: `docs/screenshots/v1-glass-phone.png`, the frosted notice with its lit rim, taken in the
shell on the phone (cropped below the status bar). Open: more panes at once and the cheaper tier chosen by measured
GPU time (V1 step 1).


## D129 audit, first step: the UI was stuck at 30 fps (2026-12-20, reference phone, installed shell, composer path)
Moving frames (quick panel pulled and pushed, home) took 33.5 ms each, panel moves 66 ms; CPU 1–4 ms a frame at
2001 MHz (the top: the processor was not capped). Cause: after one pause, `Presenter::present` waited for each new
frame to reach the glass (two periods here) and then took that frame's own signal as the next pause, for ever.
Now a pause counts only when the caller was away longer than the display's period (from the composer).
Also: a glass backdrop is made in 2 render passes instead of 5 (one 5×5 blur), nested glass reads its parent's
backdrop, and a pane's middle takes a cheap shader (only its edge ring the full lens).

| same moves (pull panel down, push up) | frames over 20 ms | worst |
|---|---|---|
| before | every moving frame (33.5 ms; panel 66 ms) | 117 ms |
| after | 3 | 28.5 ms |
GPU time per frame (`xtask run shell -- --finish`, lock screen, fbdev path): 7.8–8.4 ms, 60 fps.

## D129 audit, second step: GPU time of moving frames, and the first NEON pass (2026-12-20, reference phone)
Measured per phase on the installed shell (`FrameStats.cpu_us`, slow log) and per frame with a temporary end-of-frame
`glFinish` (a finish mid-frame is no measure on a tiled GPU: it stores and reloads the whole target, ~2 ms each).
The processor part of a moving frame is 4–6 ms; the GPU part was the problem: panel moves needed **19.3 ms** of GPU
a frame (p90 23.1) at the GPU's 188 MHz (HARDWARE.md, K4), over the 16.7 ms a frame has.
Cause: the wallpaper and the full-screen dim under the quick panel are drawn blended, so the GPU shades every pixel
of them, and the panel shades its own again. PowerVR removes hidden pixels only between opaque layers (why G2.4's
cutting did not pay); a blended layer in between ends that.

| change, same 3 pulls + 3 pushes (frames with ≥ 25 layers) | GPU per frame, mean | p90 |
|---|---|---|
| before | 19.3 ms | 23.1 ms |
| glass reads its backdrop at a coordinate from the vertex stage (no dependent read) | -0.6 ms (median 12.6 → 12.0, lock screen) | |
| an opaque glass pane cuts the blended layers under it (≥ 32 768 px hidden) | 14.8 ms (two runs: 14.8, 14.8) | 17.3 ms |
| + its full-width band hides what lies wholly behind it (no backdrops kept for hidden cards) | 14.4 ms | 16.4 ms |
| tried, dropped: backdrop region = whole screen (a slid pane keeps it) | median 13.7 but rebuilds of 4 at 30 ms | 30.3 ms |
After: 3 late frames (24–27 ms, the first of a pull) in ~300 moving frames. A dragged view (the panel under the
finger) now follows the finger with no spring (toolkit rule), so it no longer trails behind.

| NEON (D129) | Rust | NEON | gain |
|---|---|---|---|
| glyph coverage sum, 64×64 (`speedbench`) | 0.056 ms | 0.024 ms | 2.3x |
Drawing 95 glyphs at 58 px: 2.81 → 2.00 ms.

Tried, dropped: all panes due in a frame in one atlas, made in 2 passes in total instead of 2 per pane. Same
home + pulls, GPU left after the processor's part (end-of-frame finish): frames making 3 backdrops 12.3 ms without
it, 13.8 ms with it; frames making none 12.5 ms. The backdrop passes run while the processor builds the frame's
compose, so they cost about nothing at the end; the atlas's bigger targets cost more (load and store of the tiles).
Earlier per-backdrop numbers (2.3 ms) came from finishes in mid-frame and overstated them.

### D129 audit, third step: the glass shader (2026-12-20)
The quick panel open over the home's moving sky made 2 backdrops per sky step at 17.3 ms of GPU, over the 16.7 ms
frame (a slider drag at the same time drops every third frame). No GPU timer queries on the GE8320's driver, so
measured by leaving parts out (end-of-frame finish, same scene): the panel's edge ring with the full glass shader
4.5 ms, its middle 0.8 ms, the 5 nested panes 3.0 ms. The GPU is ALU-bound, not read-bound.

| GPU per sky-step frame | panel open | home (3 cards) |
|---|---|---|
| before | 17.3 ms | 12.4 ms |
| lens ends where its shift is under 1/8 texel (eased, no seam); one lens read where the colour split is under half a texel; the plain read at the varying (fetched ahead) | 15.8 ms | 12.4 ms |
| straight edges in their own shader (straight-line distance, normal and light facing worked out on the processor; the same pixels within 1, tested) | **12.8 ms** | **10.2 ms** |

Also: a pane's textures have room to grow (a pulled panel no longer makes new ones each frame: glass processor
time in those frames 2.3–3.2 → 1.0 ms), and the textures of a pane that went serve the next one. 3 pulls: 2 late
frames left (present waits 24–27 ms at a pull's end), was 3.

### Glass backdrops: thin things no longer streak behind frosted glass (2026-12-20)
Behind the quick panel (blur 32, backdrop at 1/8) the status bar's icons showed as streaks and blocks, flickering as
they moved. Two causes: a layer thinner than a backdrop texel got a quad that covered no texel's middle (not drawn,
or drawn whole where it did), and the blur's 9-tap kernel spread by √2 read past whole texels (one bright thing
came out as separate copies). Now each layer's quad covers every backdrop texel it touches, four reads average a
texel's footprint, and the blur is the plain 9-tap kernel (no holes, sigma 2 texels) on texels of blur/2.83
pixels (down 8 → 11 for the panel, 3 → 4 for the home cards), so it blurs as far as before. Test: a 3 px line
behind frosted glass blurs to one soft hump (fails with either old part). A 13-tap kernel in 7 × 7 reads instead
cost 3 ms more a frame and was dropped.

| GPU per frame (home + 3 panel pulls, end-of-frame finish) | 2 backdrops | 3 backdrops |
|---|---|---|
| before | 12.6 ms | 10.1 ms |
| 13-tap kernel, 7 × 7 reads (dropped) | 15.9 ms | 13.8 ms |
| 9-tap kernel without holes, bigger texels, footprint reads | **11.4 ms** | **8.8 ms** |

Also: a frame whose layers changed nothing is no longer drawn or shown (the shell waits for the next vsync
instead); after each gesture ~0.3 s of such frames were composed and presented.

### A touch after a pause: the first frame no longer waits for itself on the glass (2026-12-20)
The first frame after a pause waited until it was itself on the glass, 1.5–2 periods after it was sent (13–25 ms
measured in the presenter), so the frame after it started late and, needing processor 3.4 + GPU ~13 ms, often
missed its vsync. Now the presenter waits only for the next vsync (the composer's last vsync time and the period),
the next frame starts on it and waits for the first on the glass as every frame does; its GPU work starts a period
earlier. Late frames (over 20 ms) in panel pulls, open + close, same script:

| | pulls | late frames in the pulls |
|---|---|---|
| waits for itself on the glass | 6 | 3 |
| waits for the next vsync | 6 + 12 | 2 + **0** |

A first build slept with `clock_nanosleep`: the shell's system call filter ended it (signal 31); the wait is a
`poll` without descriptors, rounded up to the millisecond.

### GPU time from fence timestamps; the simpler glass (D121, 2026-12-20)
Each frame's GPU time now comes from the kernel: the signal time of its done-fence, minus the later of when it was
sent and when the frame before it ended. Home + panel pulls (open, close) ×3, mean GPU ms by backdrops made in the
frame (about 1170 frames each):

| backdrops made in the frame | 0 | 1 | 2 | 3 |
|---|---|---|---|---|
| full glass | 8.3 | 9.3 | 10.6 | 8.2 |
| simpler glass (no lens, 1.5x backdrop texels) | 8.1 | 9.5 | 10.1 | 7.7 |

Frames that make no backdrop cost as much as those that do: composing the screen at full size is the GPU's work
here, not the glass. The full glass fits on the GE8320 (worst frame 13.7 ms) and the switch keeps it. The
end-of-frame finish probe read 1–2 ms more (it also counts the driver's own flush).

Where a home frame's GPU time goes (moving sky, 3 glass panes; parts left out in turn, 150 frames each, GE8320 at
its one clock, 188 MHz, HARDWARE.md K4):

| frame | GPU ms |
|---|---|
| everything | 8.0 |
| sky not painted again (its cache kept) | 7.75 |
| only the sky composed (no backdrops, no panes, no text) | 4.5 |
| nothing composed (clear, write out the 720 × 1560 frame) | 2.5 |
| panel open: everything / panes not drawn / no backdrops | 9.3 / 6.2 / 5.4 |

So ~2.5 ms is the frame's own write-out, ~2 ms the sky scaled up to full size, ~3.5 ms panes and text, 0.25 ms the
sky's painting; making backdrops costs almost nothing. With panes over the sky, leaving the sky out saved nothing
(8.3 ms): handing the sky to a display plane (D30's later fast path) would not pay here.


## X1 audit: the felt lag was latency, not frame rate (2026-12-20, reference phone, installed shell, composer path)
A per-gesture trace in the shell (`shell/src/frames.rs`, one `frames` line a run of 8+ frames in the kernel log)
times each frame from the touch sample it shows to the glass (the kernel time of its present fence). Script:
quick-panel pulls and pushes (`lum swipe`, 900 ms and 150 ms), Settings open and close. Before: frames were on
time (gap 16.8 ms, 0–1 late a run), but each finished frame then sat 13.5–15 ms in `present` waiting for the frame
before it to reach the glass: the picture was built from a finger position a whole frame older than needed.

| run (ms, mean / max) | held before start | wait in present | touch to glass | late |
|---|---|---|---|---|
| before: pull down, 67 frames | 0 | 14.0 | 36.5 / 45.5 | 0–1 |
| late start + resampled touch: pull down, 55 frames | 5.0 / 10.9 | 8.2 | 31.9 / 36.8 | 0 |
| same: push up, 76 frames | 8.9 | 5.6 | 28.8 / 33.9 | 0 |
| same: fast pull (150 ms), 12 frames | | | 33.5 | 0 |
| same: Settings opens, 29 frames | | | 30.4 (before 26–29 from the tap) | 1 (32.0 ms gap) |

- **Late start (`screen/src/pace.rs`).** A frame starts so that its processor part ends 2 ms before the vsync it is
  sent on and its GPU part 4 ms before the vsync it is shown on, from the largest of the last 12 frames (×1.25
  for the processor part); a late frame adds 2 ms of room, given back 5 µs a frame. The next vsync is the kernel
  time of the last frame's present fence plus a period. (Written here first: "the composer's vsync times are
  not in phase with the glass on this phone". Measured in the second pass below: they are, within 0.5 ms.)
- **Touch at frame time (D27, `input/src/resample.rs`).** The shell had the resampler but gave the toolkit raw
  samples. Moves now go through it: the position at the frame's time, at most 8 ms past the newest sample.
- Floor on this phone: a frame sent at a vsync is on the glass a period later (sent to glass 16.7 ms), the GPU
  needs 9–11 ms of the period before that. 28–32 ms is ~5 ms above that floor; the margins are the rest.

### Second pass: no late frame left in the script (2026-12-20, 37 runs after the last install)
The same script, five times: slow and fast pulls and pushes of the quick panel, Settings opened by a tap,
scrolled and closed. The trace now also says how long the glass showed each frame (present fence to present
fence): that is what "late" means, a frame shown for more than a period.

| run | runs | late | on the glass, mean / worst | touch to glass, mean (worst) | painted in the run |
|---|---|---|---|---|---|
| pull down, 900 ms | 5 | 0 | 16.8 / 17.3 | 28.9–29.9 (41.6) | 0–1 |
| push up, 900 ms | 5 | 0 | 16.8 / 17.3 | 27.8–28.9 (47.0) | 0–2 |
| pull down, 150 ms | 5 | 0 | 16.8 / 17.2 | 29.8–32.9 (41.7) | 0 |
| push up, 150 ms | 5 | 0 | 16.8 / 17.2 | 30.9–32.2 (38.2) | 0 |
| Settings scrolled | 5 | 0 | 16.8 / 17.3 | 29.7–31.0 (44.3) | 0–1 |
| Settings opened or closed by a tap | 11 | 0 | 16.8 / 17.6 | not a follow-the-finger run | 18–24 |

What was late before, and why:
- **The first frame of every pull painted the panel's 24 caches** (draw 10.7 ms, gap 32.5 ms). The closed panel
  now waits above the screen and the renderer paints ahead what lies within a screen of the screen (D133):
  a pull paints 0–1 layers. Cost: home caches 13.9 MiB on the phone with the panel ready; in the host window
  (the phone's size) 8.0 MiB without the panel in the tree, 14.1 with it open: about 6 MiB, of which the
  full-screen shade is 4.3 (a flat colour kept at full size: open, see tasks/X1.md).
- **The frame that opens Settings was held 12 ms for a frame expected to take 2 and taking 7.** Only frames that
  follow a moving finger start late now (`Ui::following`); a press, a tap and motion nobody holds start at once.
  Each gesture's first 4 frames are measured, not held (`Pacer::gesture`): a panel pull costs the GPU 11 ms
  where the home at rest cost 5.
- **After a pause the presenter waited for the next vsync before returning.** The second frame of every gesture
  was then handed to the GPU 5–6 ms into its period; with 11 ms of GPU work it missed its vsync (3 of 6 pulls).
  The first frame now returns at once and the second waits in `present` for it, as every frame of a stream
  does: handed over at the start of a period. A touch's first frame is sent 3.5–7 ms after it where the
  finger was at rest before (was ~15).
- **"Late" was judged by how long a frame took from sent to shown.** Two frames sent within one period made the
  third look late, and each such case moved every later frame's start 2 ms earlier (the room reached 9 ms and
  the latency gain was gone). Judged now by the glass: shown more than a period after the frame before it.
- The composer's vsync times and the glass are in step on this phone: 0.0–0.5 ms apart in every run (measured
  from each present fence; the shell's `frames` line prints it). The presenter corrects by the measured step
  where a phone's are not.

### NEON, fourth pass: app icons (D129, `lumicon`, `speedbench` on the phone)
| | Rust | NEON | gain |
|---|---|---|---|
| app icon, 104 px, 6 shapes (once per icon at the shell's start) | 1.13 ms | 0.82 ms | 1.4x |
Two loops in NEON, four pixels a step (a shape laid over the picture by its coverage; the picture to bytes), and
each shape laid over its own rows only. The reference's bytes on random icons, sizes that are not whole groups
of 4, and broken numbers (tests run as arm64). The rest of an icon's time is the edge accumulation of seven
rasters, which is scalar work.

### NEON, second and third pass: the start-up light and the sky (D129, `glow`, `speedbench` on the phone)
| | Rust | NEON | gain |
|---|---|---|---|
| start-up light, one frame, blooming | 8.17 ms | 6.37 ms | 1.3x |
| start-up light, one frame, ripple far out | 10.99 ms | 8.53 ms | 1.3x |
| sky with halo, the whole picture (once a start) | 38.6 ms | 31.5 ms | 1.2x |
Byte for byte the reference's picture (tests run as arm64 under QEMU in `cargo xtask check`). Under D129's 2x
bar: each pixel reads five table entries one at a time, which NEON on an A53 cannot gather faster. Kept because
both run in the first process's start-up frames; a 2x there needs the tables gone (a closed form), not assembly.

### What the toolkit and first paints cost (`speedbench` on the phone, one A53 core)
| | ms |
|---|---|
| home rebuilt, nothing changed (view + layout + diff, 73 layers) | 0.49 |
| Settings opens, first frame (96 layers) | 1.32 |
| Settings rebuilt, nothing changed | 0.20 |
| a frame of its springs | 0.04 |
| renderer: what changed (record + damage) | 0.01 |
| read 95 glyph outlines from the font | 0.38 |
| draw 95 glyphs at 26 px / 58 px | 1.13 / 2.01 |
| variable font (D127), 95 glyphs at 36 px: at rest / moved along weight and size | 1.41 / 3.06 |
| draw an app icon, 104 px, 6 shapes | 1.13 (0.82 in NEON, above) |
