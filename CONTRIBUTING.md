# Taking part in LumenOS

Thank you for looking. You do not need a phone, and you do not need to ask first for small things.

## Your first five minutes

```sh
git clone https://github.com/KeesOG/lumenOS && cd lumenOS
./setup.sh           # checks your PC and says what is missing; installs nothing but Rust targets
cargo xtask home     # the home screen in a window
cargo xtask check    # format, lints and every test; must end with "check: ok"
```

Linux and Rust (through `rustup`) are enough for this. The Android NDK is only needed to build for a real
phone, QEMU only for the virtual phone.

## What to work on

- **A phone model**: the most useful help, safe, and it needs no phone. [docs/PHONES.md](docs/PHONES.md)
- **A prepared job**: issues marked [good first issue](https://github.com/KeesOG/lumenOS/labels/good%20first%20issue)
  are small and explained; [help wanted](https://github.com/KeesOG/lumenOS/labels/help%20wanted) are bigger.
- **An app**: start from [crates/hello](crates/hello) and tell us where the SDK was hard.
- **Security**: read [docs/AUDIT.md](docs/AUDIT.md), try to break something, report in private
  ([SECURITY.md](SECURITY.md)).
- **Anything you tripped over**: a wrong sentence in a doc, an unclear error message. Those are real fixes.

Unsure, or just an idea? Ask in [Discussions](https://github.com/KeesOG/lumenOS/discussions).

## With an AI assistant

Lumen is largely written by AI agents, and yours is welcome. Open the repository in your tool and say what you
want, for example:

- "Add my phone to the firmware check. Its factory image is at ~/Downloads/….zip."
- "Pick a good first issue and do it."
- "Explain how an app's screen gets from the app to the display."

Most tools read [AGENTS.md](AGENTS.md) by themselves; it gives the assistant the commands, the rules and the
proof it has to show. You remain responsible for what you send, and no assistant may write to your phone.

## Where things are

| Area | Crates |
|---|---|
| First process, storage, PIN, services | `init`, `lsys`, `pinkey`, `crypto`, `dm`, `ext4fmt`, `power`, `battery` |
| Graphics and screens | `shell`, `render`, `ui` (toolkit), `text`, `glow`, `display`, `screen`, `input`, `sim` (window on the PC) |
| Apps | `appd`, `lumenapp` (Rust SDK), `lumenc` (C interface), `appproto`, `lumfile`, `lumicon`; apps `hello`, `calculator`, `phone`, `messages`, `reader`, `bounce` |
| The maker's side (the vendor edge) | `binder`, `sm`, `hwsm`, `vendorrc`, `props`, `vintf`, `apex`, `composer`, `gles`, `wifihal` |
| Boot images and phone layouts | `bootimg`, `avb`, `lp`, `imgsig`, `modlist`, `corpus` (the firmware check) |
| Wi-Fi | `wifid`, `wifiproto` |
| Developer link | `lum` (on the PC), `lumd` (on the phone), `lumproto`, `probe` |
| Build and test tool | `xtask` (`cargo xtask` lists its commands) |

[docs/DESIGN.md](docs/DESIGN.md) explains how these fit together, [docs/STATUS.md](docs/STATUS.md) is one page
on where things stand, and each larger piece of work has a task file in `docs/tasks/`.

## The rules the code follows

These are the short form. The full text, for people and AI agents alike, is [CLAUDE.md](CLAUDE.md).

- **Ground up.** Code that runs on the phone uses no third-party crates (verified cryptography is the one
  exception). Tools that run on the PC may.
- **Every phone.** No model names or per-phone exceptions in shared code. What differs between phones is read
  from the phone.
- **Outside data is hostile.** Code that reads bytes from another process, a file of another partition or the
  network returns an error on anything odd and must not panic: no indexing, no `unwrap`, checked arithmetic.
  A new reader comes with a test that feeds it broken input.
- **Fix causes.** No delays, retries or magic numbers to make a symptom go away.
- **Proof.** A change is done when a test, a device log, a measurement or a screenshot shows it. Say what was
  run and what was not. Docs say what is built and proven, never what is planned as if it were there.
- **Nothing personal in the repository.** No names of people, network names, serial numbers, hardware (MAC) or
  IP addresses in code, tests, docs, logs or screenshots. Use made-up values such as `02:00:00:00:00:01`.

## Sending a change

1. A fix or a small addition: just open a pull request. Anything that changes the design: open an issue first.
   Design choices are numbered decisions in [docs/DECISIONS.md](docs/DECISIONS.md); a change that goes against
   one needs a new decision.
2. One subject per pull request. `cargo xtask check` must print `check: ok`; the same check runs on every pull
   request.
3. In its text say what changed, why, and how you checked it: on the PC, on the virtual phone
   (`cargo xtask virt`) or on a phone.

Be kind and stay on the subject: [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). By sending a change you agree it is
licensed as the project is: MIT or Apache 2.0.
