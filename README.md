<h1 align="center">LumenOS</h1>

<p align="center">
  <b>An open, secure phone OS for every phone, made for the age of AI.</b><br>
  Not Android. The phone's own kernel and drivers, and everything above them written new in Rust.
</p>

<p align="center">
  <img src="docs/screenshots/hero.png" width="860" alt="LumenOS: lock screen, home screen, Calculator and Phone app">
</p>

<p align="center">
  <a href="#what-works-today">What works</a> ·
  <a href="#try-it-in-five-minutes">Try it</a> ·
  <a href="#take-part">Take part</a> ·
  <a href="#test-your-phone">Test your phone</a> ·
  <a href="#security">Security</a> ·
  <a href="#write-an-app">Write an app</a>
</p>

> [!IMPORTANT]
> **LumenOS (Lumen for short) is early.** It runs as the installed system on one reference phone and starts on a
> virtual phone. It cannot make calls yet and is not ready for daily use. This page keeps what works and what is
> planned apart.

## AI changed the rules, so Lumen starts from them

AI now finds and exploits software bugs faster than people can fix them. A phone OS with tens of millions of
lines cannot be defended against that. Lumen takes AI as the starting point, in two ways:

- **Built against AI attackers.** Very little code (about 71,000 lines, no third-party code on the phone), the
  least privilege everywhere, every app in its own sandbox, no secret stored unprotected, and post-quantum
  signatures. Code that reads outside data is not allowed to crash on it, and the build enforces that.
- **Built with AI, in the open.** Most of Lumen is written by AI agents working under short written rules
  ([CLAUDE.md](CLAUDE.md)). The rule that makes this safe: nothing counts until a test, a device log, a
  measurement or a screenshot proves it, and the docs must say what is proven and what is not. The repository is
  set up so that **your AI assistant can contribute too**: open it in any AI coding tool and say what you want
  ([Take part](#take-part)).

The rest follows the goal in the first line: yours (no account, no tracking, no ads), fast on cheap phones
(60 frames per second on the cheapest supported phone is the floor), and one image for phones of every maker.

## What works today

Each line in the middle column is proven on the reference phone with a test, a device log or a screenshot.

| | Works | Not yet |
|---|---|---|
| **Start-up** | Own first process, boot logo, splash, charging screen | |
| **Graphics** | Own GPU renderer with glass, depth, blur and physics motion, drawn straight to the screen | Text in non-Latin scripts |
| **System screens** | Home, lock screen with PIN, status bar, quick settings, power menu, Settings, keyboard | Notifications |
| **Apps** | Sandboxed native apps, signed app files, an SDK for Rust and C, 7 sample apps | Typing inside apps, an app store |
| **Your data** | Encrypted storage, unlocked by your PIN together with a key that never leaves the chip | Hardware key holders on chips other than MediaTek |
| **Network** | Wi-Fi: scan, join with a password, reconnect | Mobile data, Bluetooth |
| **Phone** | Battery, dimming, sleep and wake, clean power-off | Calls, SMS, sound, camera |
| **Updates** | Signed system images, install with backup and read-back | Updates on the phone itself |
| **Drivers** | The maker's drivers started by Lumen; 4 of the maker's helper programs replaced by Lumen's own code | The 2 helper programs that still run |
| **Developer tools** | `lum`: run, push, pull, screenshot, tap and flash over USB or Wi-Fi, also as tools for AI agents | |

A few numbers, all measured ([docs/BENCH.md](docs/BENCH.md), [docs/AUDIT.md](docs/AUDIT.md)): **34 ms** from the
kernel to Lumen's first process being up · **7.4 MiB** for everything Lumen needs to start, home screen
included · **1.69 s** per PIN guess, enforced by the phone's chip · **0** third-party code on the phone except
formally verified cryptography.

## Try it in five minutes

You need Linux and Rust ([rustup.rs](https://rustup.rs)). No phone.

```sh
git clone https://github.com/KeesOG/lumenOS && cd lumenOS
./setup.sh           # checks your PC and says what is missing; installs nothing but Rust targets
cargo xtask home     # the home screen in a window: click and drag as a finger would
cargo xtask check    # format, lints and every test; ends with "check: ok"
```

Further: `cargo xtask virt` starts Lumen on a virtual phone with Google's generic kernel (needs QEMU).
[docs/INSTALL.md](docs/INSTALL.md) has every step, and the install on the reference phone.

## Take part

You do not need a phone, and you do not need to ask first for small things. Pick the row that fits you:

| You have | You can | Time |
|---|---|---|
| **An AI coding assistant** | Open the repository in it and say "pick a good first issue and do it". [AGENTS.md](AGENTS.md) gives it the commands, the rules and the proof it must show. | Minutes |
| **A phone's factory image** | [Test your phone's model](#test-your-phone) on your PC. Nothing is written to any phone. | 15 minutes |
| **A phone with fastboot mode** | `cargo xtask phone ask` reads what its bootloader says and changes nothing. Paste the output into an issue. | 5 minutes |
| **A PC** | Fix a bug, add a test, improve a doc: [good first issues](https://github.com/KeesOG/lumenOS/labels/good%20first%20issue). | An evening |
| **An app idea** | Write it with the SDK, starting from [crates/hello](crates/hello), and tell us where it was hard. | An evening |
| **A security eye** | Read [docs/AUDIT.md](docs/AUDIT.md), try to break something, report in private: [SECURITY.md](SECURITY.md). | |
| **A question or an idea** | [Discussions](https://github.com/KeesOG/lumenOS/discussions). | |

[CONTRIBUTING.md](CONTRIBUTING.md) is one page: where things are in the code, the rules, how to send a change.

## Test your phone

Lumen has to run on phones of every maker, and nobody owns them all. This is the most useful thing you can do,
and it is safe: the check runs on your PC with the same code the phone would run.

```sh
cargo xtask phone add fairphone-fp5 ~/Downloads/FP5-factory.zip    # a name you choose, the maker's download
```

It unpacks the firmware, runs every reader of Lumen over it, builds Lumen's boot image for that model and prints
a report. Paste the report into [a new issue](https://github.com/KeesOG/lumenOS/issues/new?template=phone.yml).
A line that says `GAP` is a real finding: a place where Lumen cannot handle that phone yet. The whole guide,
also for phones without a factory download: [docs/PHONES.md](docs/PHONES.md).

Where support stands, with three kinds of proof kept apart:

| Proof | What it shows | Today |
|---|---|---|
| **Runs on the phone** | Everything, with the real drivers | 1 phone: the reference phone (MediaTek) |
| **Virtual phone** | Lumen starts on Google's generic kernel: newer boot formats, driver modules, storage, the start-up screen | Passes |
| **Firmware check** | Lumen reads that model's real files, and its boot image builds and fits | 15 phones from 9 makers |
| **Configuration check** | Lumen reads the start-up scripts and device rules LineageOS publishes for a model | 378 devices, 0 warnings |

The goal is every 64-bit ARM phone with an unlockable bootloader, and at least every phone LineageOS supports.
**Installing works on the reference phone only.** Please do not try it on another model yet.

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

## Security

| Attack | What stands in the way |
|---|---|
| A hostile app | Its own user, its own empty view of the file system, a short list of allowed kernel calls. It can open nothing by name: a file or photo is handed to it one item at a time, by you. |
| A changed app or system image | Hybrid signatures (post-quantum ML-DSA-87 plus Ed25519). Apps are checked block by block while they run. |
| A stolen phone | Storage encrypted with AES-256. The key needs your PIN *and* a key inside the chip, so guessing happens on that phone, at the chip's pace, with a limit. |
| Hostile data from a file, the USB cable or the network | Code that reads outside data must not crash on it: no unchecked indexing or arithmetic, enforced by the build, each reader tested with broken input. |
| A bug in one of the maker's closed helper programs | Fewer of them run at all, each with no more rights than its own file grants. The kernel refuses writes to 35 of the reference phone's 37 partitions. |
| Bugs in cryptography | No self-written cryptography: formally verified libraries, pinned. |

**Known limits, said plainly.** The audit is public, open findings included: [docs/AUDIT.md](docs/AUDIT.md). The
reference phone's chip has a public boot-ROM weakness, so on that phone a long PIN is the real protection against
someone holding it. Phones without a usable hardware key get a software-only PIN guard, and the phone says which
protection it has. The partition lock and the replaced helper programs are proven on the reference phone only.
The maker's drivers are closed code that Lumen can fence in but not fix.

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

- **The kernel and drivers stay**, because only the phone's maker can write those. Lumen starts them the way
  they expect and talks to them through the interfaces every Android phone has to offer. That is how one image
  can serve phones of different makers.
- **Nothing of Android runs.** No Android services, no Java, no Android shell. Lumen only *reads* the files a
  maker wrote for Android, in one small and heavily tested layer.
- **Apps describe, the system draws.** An app sends a description of its screen; the shell draws and animates it
  on the GPU. An app that needs its own pixels, such as a game, is handed a surface with no copying.
- **One program per job**, each as its own user with only the kernel calls it was measured to need.

**What it is written in.** GitHub's bar above folds everything small into "Other"; this is what is in it:

| Language | Share of the code | What it is |
|---|---|---|
| Rust | about 98.9% | everything, from the first process to the apps |
| C | about 0.4% | the header and example for apps written in C |
| Assembly (ARM NEON) | about 0.3% | five hot loops (glyphs, icons, the light, the sky), in `crates/*/src/neon/*.S`, each with a Rust twin that tests compare it to |
| Shell, Python | about 0.4% | the set-up script and the scripts that fetch other phones' files for the tests |

The design as one story: [docs/DESIGN.md](docs/DESIGN.md). The reason behind each choice, numbered:
[docs/DECISIONS.md](docs/DECISIONS.md).

## Write an app

An app is a small native program that tells the system what its screen looks like and waits for events. The
heart of the sample app [crates/hello](crates/hello), shortened:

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
[crates/calculator](crates/calculator). `cargo xtask app calculator` builds, packages and signs the app file.
The SDK is being reworked into a declarative one with live reload; expect this API to change.

## Roadmap

| | Step | State |
|---|---|---|
| 1 | Lumen starts as the phone's system, with its own developer link | Done |
| 2 | Hardening: every system program with the least rights | Done |
| 3 | Apps: sandbox, signed app files, SDK | Core done |
| 4 | Phone basics: Wi-Fi, lock screen, battery, then sound, calls, SMS | In progress |
| 5 | The new look ("living light") and the declarative SDK | In progress |
| 6 | Many phones: one real phone per chip family, an installer for everyone | Started |
| 7 | Developer launch: SDK guide, app template, app store | Planned |
| 8 | For phone makers: mainline-kernel phones, signed over-the-air updates | Planned |

Every detail: [docs/ROADMAP.md](docs/ROADMAP.md). Where things stand this week: [docs/STATUS.md](docs/STATUS.md).

## Questions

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

If its bootloader can be unlocked, that is the goal. Today it runs on one phone. You can find out now how far
Lumen gets with your model, without touching the phone: <a href="#test-your-phone">Test your phone</a>.
</details>

<details>
<summary><b>Can code written by AI be trusted?</b></summary>

Not on its word, and neither can code written by people. That is why every claim here needs a proof that
anyone can run again: 550+ tests behind one command, every reader of outside data tested with broken input, a
public audit with its open findings, measurements taken on the phone, and builds anyone can reproduce bit for
bit. Design choices are made by the maintainer and recorded with their reasons.
</details>

<details>
<summary><b>Why does a phone show an old kernel version?</b></summary>

Lumen runs on the kernel the phone came with. The parts that protect you sit above it and are the same on every
phone.
</details>

## Find your way

| Where | What |
|---|---|
| [CONTRIBUTING.md](CONTRIBUTING.md) | Taking part: the code map, the rules, sending a change |
| [AGENTS.md](AGENTS.md), [CLAUDE.md](CLAUDE.md) | The same for AI assistants; the project's full rules |
| [docs/PHONES.md](docs/PHONES.md) | Testing a phone model |
| [docs/INSTALL.md](docs/INSTALL.md) | PC set-up, the virtual phone, installing |
| [docs/DESIGN.md](docs/DESIGN.md), [docs/DECISIONS.md](docs/DECISIONS.md) | The design as one story; every decision and its reason |
| [docs/AUDIT.md](docs/AUDIT.md), [docs/BENCH.md](docs/BENCH.md) | Security audit with open findings; measured speed |
| [docs/DRIVERS.md](docs/DRIVERS.md) | Which of the maker's programs run, which Lumen replaced |
| `crates/` · `apps/`, `sdk/` · `devices/` · `xtask/` | The system, one small crate per job · apps and the C header · what is known per phone · build and test commands |

## Licence

MIT or Apache 2.0, your choice.
