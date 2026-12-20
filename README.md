<h1 align="center">Lumen</h1>

<p align="center">
  <b>An open, secure phone OS for every phone.</b><br>
  Fast, light and good to look at, with native apps anyone can write.
</p>

<p align="center">
  <img src="docs/screenshots/hero.png" width="860" alt="Lumen's lock screen, home screen, Calculator and Phone app">
</p>

<p align="center">
  <a href="#what-works-today">What works</a> ·
  <a href="#security">Security</a> ·
  <a href="#which-phones">Phones</a> ·
  <a href="#try-it-on-your-pc">Try it</a> ·
  <a href="#write-an-app">Write an app</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="#take-part">Take part</a>
</p>

Lumen is not Android and not a skin on top of it. It keeps the Linux kernel and the hardware drivers a phone
already has, because only the phone's maker can write those. Everything above them is new: the first process, the
graphics, the home screen, the app system. It is written from scratch in Rust, and the pictures above are taken
from a real phone running it.

> [!IMPORTANT]
> **Lumen is early.** It runs as the installed system on one reference phone, and starts on a virtual phone with
> Google's generic kernel. It cannot make calls yet, it is not ready for daily use, and there is no installer for
> other phones. This page keeps what works and what is planned apart.

## Why Lumen

- **Built as the defence.** AI now finds and exploits software bugs at scale. Lumen assumes that attacker from
  the first line: very little code, the least privilege everywhere, every app in its own sandbox, no secret stored
  unprotected.
- **Yours.** Open source. No account, no tracking, no ads.
- **Fast on cheap phones.** 60 frames per second on the cheapest supported phone is the floor. A dropped frame
  is treated as a bug and measured on the device.
- **Every phone, every maker.** One image for all 64-bit ARM phones. What differs between phones is read from
  the phone itself, never written into the code by model name.

## What works today

Each line in the middle column is proven on the reference phone with a test, a device log or a screenshot.

| | Works | Not yet |
|---|---|---|
| **Start-up** | Own first process, boot logo, splash, charging screen | |
| **Graphics** | Own GPU renderer with depth, blur and physics motion, drawn straight to the screen | Text in non-Latin scripts |
| **System screens** | Home, lock screen with PIN, status bar, power menu, Settings, on-screen keyboard | Notifications |
| **Apps** | Sandboxed native apps, signed app files, an SDK for Rust and C, 7 sample apps | Typing inside apps, an app store |
| **Your data** | Encrypted storage, unlocked by your PIN together with a key that never leaves the chip | Hardware key holders on chips other than MediaTek |
| **Network** | Wi-Fi: scan, join with a password, reconnect | Mobile data, Bluetooth |
| **Phone** | Battery, dimming, sleep and wake, clean power-off | Calls, SMS, sound, camera |
| **Updates** | Signed system images, install with backup and read-back | Updates on the phone itself |
| **Drivers** | The maker's drivers started by Lumen; 4 of the maker's helper programs replaced by Lumen's own code; firmware partitions locked against writing | The 2 helper programs that still run (battery gauge, Wi-Fi sign-in) |
| **Developer tools** | `lum`: run, push, pull, screenshot, tap and flash over USB, also as tools for AI agents | |

## Measured

| | |
|---:|---|
| **34 ms** | from the kernel handing over to Lumen's first process being up |
| **59.6 fps** | home screen straight to the display on a 2019-class low-cost chip (eight Cortex-A53 cores) |
| **7.4 MiB** | everything Lumen needs to start, home screen included |
| **1.69 s** | for one PIN guess, enforced by the phone's own chip; ten wrong guesses erase the key |
| **0** | third-party code in what runs on the phone, except formally verified cryptography |
| **557** | tests, run with one command; every reader of outside data is tested with broken input |
| **15** | phones from 9 makers whose real firmware Lumen's readers are checked against |
| **378** | LineageOS-supported devices whose start-up scripts and device rules Lumen reads without a warning |
| **35 of 37** | partitions of the reference phone the kernel refuses to write while Lumen runs |

About 71,000 lines of Rust in 67 small crates. Numbers come from [docs/BENCH.md](docs/BENCH.md) and
[docs/AUDIT.md](docs/AUDIT.md) and [docs/DRIVERS.md](docs/DRIVERS.md).

## How it is built

```
  Apps                Rust or C, each in its own sandbox. An app describes its screen; it does not draw it.
  ──────────────────────────────────────────────────────────────────────────────────────────────────────
  shell               home, lock screen, Settings, status bar, keyboard, the GPU renderer
  appd · wifid        installs and starts apps · Wi-Fi
  lumen-init          the first process: storage, encryption, PIN screen, services, power
  ──────────────────────────────────────────────────────────────────────────────────────────────────────
  vendor edge         the one layer that understands the files a maker wrote for Android
  ──────────────────────────────────────────────────────────────────────────────────────────────────────
  the maker's hardware drivers, and the few helper programs they still need, started by Lumen
  the phone's own Linux kernel
```

- **The kernel and drivers stay.** Lumen starts the maker's drivers the way they expect and talks to them
  through the standard interfaces every Android phone has to offer. That is how one image can serve phones from
  different makers.
- **As few of the maker's programs as possible.** Some drivers come with a small closed program that feeds
  them a table or a firmware file. Where open kernel source shows what such a program does, Lumen does the job
  itself in a few lines and the program is no longer started. On the reference phone that is four so far:
  the heat-limit table, the Wi-Fi and Bluetooth chip's start, that chip's firmware, and the Wi-Fi calibration. Each keeps the maker's
  program as a fallback. [docs/DRIVERS.md](docs/DRIVERS.md) lists every one that still runs and why.
- **Nothing of Android runs.** No Android services, no Java, no Android shell. Lumen only *reads* the files a
  maker wrote for Android (start-up scripts, partition tables, service lists), in one small and heavily tested
  layer.
- **Apps describe, the system draws.** An app sends a description of its screen and the shell draws and animates
  it on the GPU. An app that needs its own pixels, such as a game, is handed a surface with no copying.
- **One program per job.** Each system program runs as its own user with only the kernel calls it was measured
  to need.

The whole design as one story: [docs/DESIGN.md](docs/DESIGN.md). The reasoning behind each choice:
[docs/DECISIONS.md](docs/DECISIONS.md).

## Security

| Attack | What stands in the way |
|---|---|
| A hostile app | Its own user, its own empty view of the file system, a short list of allowed kernel calls. It can open nothing by name: a file or photo is handed to it one item at a time, by you. |
| A changed app or system image | Hybrid signatures (post-quantum ML-DSA-87 plus Ed25519). Apps are checked block by block while they run. |
| A stolen phone | Storage is encrypted with AES-256. The key needs your PIN *and* a key inside the chip, so guessing must happen on that phone, at the chip's pace, with a limit. |
| A prepared memory card or USB disk | Only the phone's own storage can provide system partitions. |
| A bug in one of the maker's closed helper programs | Fewer of them run at all. None can hold more rights than its own program file grants or, if it starts as root, than the maker's own policy allows it. |
| Something rewriting the phone's firmware or calibration | The kernel refuses writes to every partition but the two Lumen needs. The maker's programs save their data to a copy on encrypted storage instead. |
| Hostile data from a file, the USB cable or the network | Code that reads outside data must not crash on it: no unchecked indexing or arithmetic, enforced by the build. |
| Bugs in cryptography | No self-written cryptography: formally verified libraries, pinned. |
| A large attack surface | No Android services, no interpreters, no third-party code in the system. |

**Known limits, said plainly.** The security audit is public, open findings included:
[docs/AUDIT.md](docs/AUDIT.md). The reference phone's chip has a public boot-ROM weakness, so on that phone a long
PIN is the real protection against someone holding it. Phones without a usable hardware key get a software-only
PIN guard, and the phone says which protection it has. The partition lock and the replaced helper programs are
proven on the reference phone only. The maker's drivers are closed code that Lumen can fence
in but not fix.

Found a problem? See [SECURITY.md](SECURITY.md).

## Which phones

The goal is every 64-bit ARM phone with an unlockable bootloader, and at least every phone LineageOS supports.
Support grows step by step, and three kinds of proof are kept apart:

| Proof | What it shows | Today |
|---|---|---|
| **Runs on the phone** | Everything, with the real drivers | 1 phone: the reference phone (MediaTek) |
| **Virtual phone** | Lumen starts on Google's real generic kernel: the newer boot formats, driver modules, storage, the start-up screen | Passes |
| **Firmware check** | Lumen reads that model's real files, and its boot image builds and fits | 15 phones |
| **Configuration check** | Lumen reads the start-up scripts and device rules LineageOS publishes for a model. No firmware, so no boot image and no security policy | 378 devices, 0 warnings |

<details>
<summary><b>The 15 firmware-checked phones</b> (read and built on a PC, not booted)</summary>

<br>

| Maker | Phone | Chip | Android |
|---|---|---|---|
| Google | Pixel (2016) | Qualcomm Snapdragon 821 | 10 |
| Google | Pixel 3 | Qualcomm Snapdragon 845 | 12 |
| Google | Pixel 6 | Google Tensor | 16 |
| Google | Pixel 9 | Google Tensor G4 | 16 |
| Samsung | Galaxy A21s | Samsung Exynos 850 | 12 |
| Samsung | Galaxy A52 4G | Qualcomm Snapdragon 720G | 14 |
| Samsung | Galaxy S24 | Samsung Exynos 2400 | 17 |
| Xiaomi | Poco F1 | Qualcomm Snapdragon 845 | 10 |
| OnePlus | 8T | Qualcomm Snapdragon 865 | 14 |
| Sony | Xperia 1 V | Qualcomm Snapdragon 8 Gen 2 | 14 |
| Fairphone | Fairphone 5 | Qualcomm QCM6490 | 14 |
| Nothing | Phone (2) | Qualcomm Snapdragon 8+ Gen 1 | 16 |
| Motorola | moto e | Unisoc T700 | 11 |
| Realme | C-series | Unisoc T612 | 13 |
| Reference phone | low-cost phone | MediaTek Helio (MT6762) | 10 |

The Galaxy S24 was read from a locked phone, so only its configuration files are checked, not its boot image.

</details>

Lumen uses the kernel each phone already has, so the kernel version a phone shows is its own.

## Try it on your PC

You need Linux and Rust. `./setup.sh` checks your PC for everything below and says what is missing; it installs
nothing except the Rust targets.

```sh
./setup.sh
cargo xtask check                                         # format, lints, all tests; ends with "check: ok"
cargo run -p shell --features dev -- --host --seconds 6   # the home screen in a window
cargo xtask virt                                          # start Lumen on the virtual phone (needs QEMU)
cargo run -p installer -- check                           # read-only: what Lumen knows about a phone in fastboot mode
```

**Putting Lumen on a phone** works for the reference phone only. Please do not try another model yet: a phone
can be left unable to start. [docs/INSTALL.md](docs/INSTALL.md) explains the install as it works today, the safety
rules it keeps (a full backup first, a test slot before the real one, every write read back) and what an
installer for other phones still needs. The installer, `lumen-install`, has two steps: `check` reads a phone's
bootloader and changes nothing, and `try` asks the bootloader to start Lumen once from memory in a mode that
holds the phone's storage read-only (proven on the virtual phone and the reference phone's test slot; starting
from memory is not proven on a real phone yet).

## Write an app

An app is a small native program that tells the system what its screen looks like and waits for events. This is
the heart of the sample app [crates/hello](crates/hello), shortened:

```rust
let mut app = App::connect("hello")?;
let col = app.column(ROOT)?;
let count = app.text(col, "Tapped 0 times", 44.0)?;
app.button(col, "Add one", 1)?;
app.commit()?;

let mut n = 0u32;
loop {
    match app.wait()? {
        Event::Tapped(1) => n += 1,
        Event::Close => return Ok(()),
        _ => continue,
    }
    app.set_text(count, &format!("Tapped {n} times"), 44.0)?;
    app.commit()?;                       // the system animates the change
}
```

The same in C: [sdk/examples/counter.c](sdk/examples/counter.c). A bigger one:
[crates/calculator](crates/calculator). An app's name and icon live in [apps](apps).

```sh
cargo xtask app calculator     # build, package and sign the app file
```

## Roadmap

| | Step | State |
|---|---|---|
| 1 | Lumen starts as the phone's system, with its own developer link | Done |
| 2 | Hardening: every system program with the least rights | Done |
| 3 | Apps: sandbox, signed app files, SDK | Core done; typing and widgets next |
| 4 | Phone basics: Wi-Fi, lock screen, battery, then sound, calls, SMS | In progress |
| 5 | Second security audit: fixes, firmware check, virtual phone | In progress |
| 6 | Many phones: the shell on newer kernels' display path, one real phone per chip family, an installer | Started: start-up screens draw on newer kernels (virtual phone), installer `check` and `try` |
| 7 | Developer launch: SDK guide, app template, app store | Planned |
| 8 | For phone makers: mainline-kernel phones, signed over-the-air updates | Planned |

The working version, with every detail, is [docs/ROADMAP.md](docs/ROADMAP.md).

## Questions

<details>
<summary><b>Is this Android?</b></summary>

No. Lumen keeps the phone's Linux kernel and the maker's drivers, because nobody else can write those.
Everything you see and everything that runs your apps is Lumen's own.
</details>

<details>
<summary><b>Do Android apps run?</b></summary>

No, on purpose. Running them means carrying Android's whole attack surface. Lumen has its own small app format
and SDK.
</details>

<details>
<summary><b>Can I use it as my daily phone?</b></summary>

Not yet. Calls, SMS, sound, camera and mobile data are missing.
</details>

<details>
<summary><b>Will it work on my phone?</b></summary>

If its bootloader can be unlocked, that is the goal. Today it runs on one phone; see
[Which phones](#which-phones). Some phones cannot be unlocked at all.
</details>

<details>
<summary><b>Why Rust?</b></summary>

It rules out the most common kind of security bug, memory errors, before the program ever runs, at the speed
of C.
</details>

<details>
<summary><b>Why does a phone show an old kernel version?</b></summary>

Lumen runs on the kernel the phone came with. The parts that protect you sit above it and are the same on every
phone.
</details>

<details>
<summary><b>Is it written with AI?</b></summary>

Yes, largely, under rules that are in the repository: [CLAUDE.md](CLAUDE.md). Every claim needs a proof (a test,
a device log, a measurement), and the docs must say what is proven and what is not.
</details>

## Take part

- **Test your phone's model.** No need to risk the phone: `cargo xtask phone add <name> <factory-image.zip>`
  reads its firmware on your PC and prints a report to paste into an issue.
  [docs/INSTALL.md](docs/INSTALL.md#4-add-a-phone-to-the-firmware-check)
- **Bring your AI assistant.** [AGENTS.md](AGENTS.md) tells any AI coding tool how to build, test a phone and
  follow the project's rules.
- **Write an app** with the SDK and tell us where it was hard.
- **Send a change.** [CONTRIBUTING.md](CONTRIBUTING.md) has the rules the code follows.
- **Report a security problem** in private. [SECURITY.md](SECURITY.md)

## Find your way

| Where | What |
|---|---|
| [docs/INSTALL.md](docs/INSTALL.md) | Trying, installing, adding a phone |
| [docs/DESIGN.md](docs/DESIGN.md) | The design as one story |
| [docs/DECISIONS.md](docs/DECISIONS.md) | The numbered log of every design decision and its reason |
| [docs/AUDIT.md](docs/AUDIT.md) | Security audit: findings, fixes, what is still open |
| [docs/BENCH.md](docs/BENCH.md) | Measured speed |
| [docs/DRIVERS.md](docs/DRIVERS.md) | Which of the maker's programs run, which Lumen replaced, with the proof |
| [docs/STATUS.md](docs/STATUS.md), [docs/ROADMAP.md](docs/ROADMAP.md) | Working notes: where things stand today |
| `crates/` | The system, one small crate per job |
| `apps/`, `sdk/` | App names and icons; the C header and example |
| `devices/` | What is known about each phone Lumen runs on |
| `xtask/` | The build, image and test commands |

## Licence

MIT or Apache 2.0, your choice.
