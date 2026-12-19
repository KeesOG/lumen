# Lumen against LineageOS · 2026-12-19

Is Lumen good, held against an Android system with far more testing behind it? Short: **Lumen's design is
stronger where it is built; Lineage is far ahead in everything that only use on many phones gives.** Nothing here
is a side-by-side measurement: LineageOS was not run on the reference phone. Lineage's side is from its published
rules and release notes (links at the end; the copy of its charter found is an older one) and from what Android
is known to contain; Lumen's side is from this repository.

## 1. Testing and proof (the question asked)
| | LineageOS | Lumen |
|---|---|---|
| Phones it runs on | over 100 models per release, more than 20 makers (150+ reported for the newest) | **1** (a 2018 MediaTek phone); 14 phones' vendor files read by the corpus tool; one virtual phone |
| People using it daily | a very large number of phones, for years | none: no phone is used as a phone |
| Test base | Android's own suites (CTS, VTS) behind the code it inherits; a maintainer per model who must show the hardware works; nightly builds | 543 unit and host tests, `cargo xtask check` before every commit, device runs by hand on one phone |
| Fuzzing | Android's code is fuzzed continuously upstream | **none** (parsers have broken-input tests and lints that forbid panics, not fuzzers) |
| Outside review | public code, many readers, a security bulletin every month | two self-audits (docs/AUDIT.md); no outside reader |
| Regression record | issue tracker per model, years deep | this repository's task files |

What that means in practice, seen this very day: the speed audit's first finding (late frames come from the
processor's frequency) was wrong and stood for an hour until a second measurement; a week-old bug in shared code
was found only when a second kind of phone's files were read (AUDIT.md, verdict). With one phone and one reader,
mistakes like these are found late. This is Lumen's largest gap, and it is not a design gap.

## 2. Where Lumen is ahead (built and proven on the reference phone)
- **Size of what must be trusted.** About 67 000 lines of Rust for everything above the kernel, against tens of
  millions of lines of C++, Java and Kotlin. Memory-safe throughout; 4 pinned outside crates in what ships.
- **App sandbox.** About 40 system calls, no `ioctl`, no sockets, nothing reachable by name. Android apps reach
  several hundred system calls and the binder services of the whole system.
- **Signatures.** Hybrid ML-DSA-87 + Ed25519 on images and apps; Android's are classical only.
- **Speed on this phone.** First picture 48 ms after init starts, input ready about 9 s after the kernel starts
  (the PIN typed by a tool); 0 late frames in the measured page changes. Android on such a phone takes tens of
  seconds to start. **Not measured side by side.**
- **Honesty to the owner.** Phone health says what the phone lacks (no chip that counts guesses, unlocked
  loader); Android shows no such page.

## 3. Where Lineage is ahead (and what closes it)
| # | Gap | Lineage | Lumen today | Closes it |
|---|---|---|---|---|
| 1 | Phones proven | 100+ | 1 | one used phone per chip family (STATUS, open question); the corpus; the virtual phone |
| 2 | Mandatory access control | SELinux enforcing is required of every model | none: uids, namespaces and system-call filters per service (D83), no kernel-enforced policy over files and vendor processes | DECISION: a policy of our own for the vendor's processes, or accept the filter + uid model and say why |
| 3 | Guess limit in hardware | Gatekeeper/Weaver through the TEE where the phone has one | only the MediaTek chip-key path; TEE guards decided (D57, D60), not built | AUDIT S12 step 2 / U5 |
| 4 | Checked start | maker's verified boot is given up on an unlocked phone, as on Lumen; verity on vendor is recommended | Lumen's own programs image is verity-checked (D103); the state of the loader is not read ("Checked start: cannot tell") | read the state through the vendor edge (H1 open item) |
| 5 | Kernel fixes | merges Android's monthly security bulletins into each model's kernel tree | the phone's stock kernel as shipped (4.9.190), unpatched; Phone health says so | DECISION: own kernel builds per phone family, or mainline where it runs |
| 6 | Updates | built-in updater, over the air, documented recovery | `cargo xtask install` over USB; an updater is decided, not built | the updater task |
| 7 | What a phone does | calls, SMS, mobile data, camera, Bluetooth, GPS, NFC, sound, sensors, a browser, every Android app | screen, touch, Wi-Fi, battery, sleep, storage, 7 small apps. **No calls, SMS, mobile data, sound, camera, Bluetooth, GPS** | ROADMAP M4 onward |
| 8 | Accessibility, languages, right-to-left | complete | none; text shaping is the next toolkit step (D31) | G3 next steps |
| 9 | Fuzzing | upstream, continuous | none | cheap and worth doing now: a fuzz target per parser of foreign bytes (dev tool, D14 allows) |

## 4. Verdict
Good, for what exists: the parts that are built are small, measured and held to rules Android cannot hold itself
to. Not comparable yet as a phone system: Lineage is a complete system proven on a hundred models by years of
daily use; Lumen is a sound core proven on one. The honest claim today is "a stronger design, a small fraction of
the proof".

Three steps would move the comparison most, in this order: **fuzzers for every parser of foreign bytes** (days,
no hardware), **a second and third phone of other chip families** (the only cure for gap 1), and **the two
decisions above** (access control, kernel fixes), because they shape everything built after them.

## Sources
- LineageOS device requirements (charter, an older copy): https://www-preview.leafos.org/5539/charter
- LineageOS, submitting a port (SELinux enforcing): https://wiki.lineageos.org/submitting_device
- LineageOS, hardware-backed encryption: https://wiki.lineageos.org/quirks/hardware_encryption
- LineageOS home page (more than 20 makers): https://www.lineageos.org/
- Device counts per release (secondary reports): https://www.androidauthority.com/lineageos-22-1-3511791/ ·
  https://www.getdroidtips.com/download-lineageos-24-official-unofficial-device-list/
