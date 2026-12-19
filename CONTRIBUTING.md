# Taking part

Thank you for looking. You do not need a phone, and you do not need to ask first for small things.

## Your first 15 minutes

```sh
git clone https://github.com/KeesOG/lumen && cd lumen
./setup.sh              # checks your PC and says what is missing; installs nothing but Rust targets
cargo xtask check       # format, lints and all tests; must end with "check: ok"
cargo run -p shell --features dev -- --host --seconds 6    # the home screen in a window
```

Linux and Rust (through `rustup`) are enough for all of this. The Android NDK is only needed to build for a real
phone, QEMU only for the virtual phone.

## Ways to help

| You have | You can |
|---|---|
| A PC | Fix a bug, add a test, improve a doc. Issues marked `good first issue` are small and explained. |
| A PC and a phone's factory image | Test that phone model: `cargo xtask phone add <maker-codename> <factory-image.zip>` prints a report you paste into an issue. Nothing is written to any phone. See [docs/INSTALL.md](docs/INSTALL.md#4-add-a-phone-to-the-firmware-check). |
| Any phone with fastboot mode | `cargo run -p installer -- check` reads what its bootloader says (model, lock state, partition sizes) and changes nothing. Paste the output into the same issue. |
| An idea for an app | Write one with the SDK (start from [crates/hello](crates/hello)) and tell us where it was hard. |
| A security eye | Read [docs/AUDIT.md](docs/AUDIT.md), try to break something, report it in private: [SECURITY.md](SECURITY.md). |

## Finding your way in the code

| Area | Crates |
|---|---|
| First process, storage, PIN, services | `init`, `lsys`, `pinkey`, `crypto`, `dm`, `ext4fmt`, `power`, `battery` |
| Graphics and screens | `shell`, `render`, `ui` (toolkit), `text`, `glow`, `display`, `screen`, `input`, `sim` (window on the PC) |
| Apps | `appd`, `lumenapp` (Rust SDK), `lumenc` (C interface), `appproto`, `lumfile`, `lumicon`; apps `hello`, `calculator`, `phone`, `messages`, `reader`, `bounce` |
| The maker's side (the vendor edge) | `binder`, `sm`, `hwsm`, `vendorrc`, `props`, `vintf`, `apex`, `composer`, `gles`, `wifihal` |
| Boot images and phone layouts | `bootimg`, `avb`, `lp`, `imgsig`, `modlist`, `corpus` (the firmware check) |
| Wi-Fi | `wifid`, `wifiproto` |
| Developer link | `lum` (on the PC), `lumd` (on the phone), `lumproto`, `probe` |
| Build and test tool | `xtask` |

[docs/DESIGN.md](docs/DESIGN.md) explains how these fit together. [docs/STATUS.md](docs/STATUS.md) is one page on
where things stand. Each larger piece of work has a task file in `docs/tasks/`.

## The rules the code follows

- **Ground up.** Code that runs on the phone uses no third-party crates (verified cryptography is the one
  exception). Tools that run on the PC may.
- **Every phone.** No model names or per-phone exceptions in shared code. What differs between phones is read
  from the phone.
- **Outside data is hostile.** Code that reads bytes from another process, a file of another partition or the
  network returns an error on anything odd and must not panic: no indexing, no `unwrap`, checked arithmetic.
  A new reader comes with a test that feeds it broken input.
- **Fix causes.** No delays, retries or magic numbers to make a symptom go away.
- **Proof.** A change is done when a test, a device log, a measurement or a screenshot shows it. Say what was
  run and what was not.
- **Honest words.** Docs say what is built and proven, never what is planned as if it were there.
- **Nothing personal in the repository.** No names of people, private messages, home network names, serial
  numbers, hardware (MAC) addresses or IP addresses in code, tests, docs, logs or screenshots. Use made-up values
  such as `02:00:00:00:00:01`.

## Sending a change

1. For a fix or a small addition, just open a pull request. For anything that changes the design, open an issue
   first: design choices are recorded as numbered decisions in [docs/DECISIONS.md](docs/DECISIONS.md), and a
   change that goes against one needs a new decision.
2. Keep a pull request to one subject. `cargo xtask check` must print `check: ok`; the same check runs
   automatically on every pull request.
3. In its text say what changed, why, and how you checked it: on the PC, on the virtual phone
   (`cargo xtask virt`) or on a phone.

## Working with an AI assistant

Welcome, and prepared for: [AGENTS.md](AGENTS.md) is read automatically by most AI coding tools (Claude Code reads
[CLAUDE.md](CLAUDE.md), which holds the full rules). Open the repository in your tool and say what you want, for
example:

- "Add my phone to the firmware check. Its factory image is at ~/Downloads/….zip."
- "Pick a `good first issue` and do it."
- "The firmware check shows a GAP for my phone. Find the cause and fix it."

The assistant will find the commands, the rules and the proof it has to give. You remain responsible for what
you send, and no assistant may write to your phone.

Be kind and stay on the subject: [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

By sending a change you agree it is licensed as the project is: MIT or Apache 2.0.
