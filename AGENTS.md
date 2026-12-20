# For AI coding assistants

You are helping someone contribute to Lumen: an open phone OS written from scratch in Rust on top of a phone's
own Linux kernel and drivers, largely by AI agents like you. This file is your entry point. The full rules are
in [CLAUDE.md](CLAUDE.md): read it completely before you change code (it is short).

## Start

```sh
./setup.sh           # says which tools this PC lacks; installs nothing but Rust targets
cargo xtask check    # format, lints, all tests, privacy scan; must end with "check: ok"
```

Then read [docs/STATUS.md](docs/STATUS.md) (one page). Read [docs/DESIGN.md](docs/DESIGN.md) when you need the
whole picture. Decisions are numbered (D15, D90, …) in [docs/DECISIONS.md](docs/DECISIONS.md): never contradict
one; propose a new one in an issue instead.

## What your person may ask, and where it is

| They want to | Do this |
|---|---|
| Test their phone's model | Follow [docs/PHONES.md](docs/PHONES.md): `cargo xtask phone add <name> <factory-image.zip>`, read the report with them, help them open the issue. Reads files on the PC only. |
| Fix a `GAP` from that report | PHONES.md, section 3: the reader named on the line, a test from a small excerpt, the check over every phone they have. |
| Ask a phone what it is | `cargo xtask phone ask`, phone in fastboot mode. Reads only. |
| See Lumen | `cargo xtask home` (a window); `cargo xtask virt` (virtual phone, after `crates/corpus/virt-fetch.sh <corpus folder>`). |
| A job to do | `gh issue list --label "good first issue"`, the task files in `docs/tasks/`, the open items in `docs/AUDIT.md`. |
| Write an app | Start from `crates/hello`; `cargo xtask app <name>` packages it. |

## Rules that matter most

- **Never write to a phone on your own.** Installing works on the reference phone only. Do not run
  `fastboot flash`, `dd` to a block device, or any install command for your person's phone. Reading is fine.
- **No model names in shared code.** What differs between phones is read from the phone's own files or kernel.
- **No third-party crates** in code that runs on the phone. PC-side tools (`xtask`, tests) may use them.
- **Code that reads outside bytes cannot panic:** no indexing, `unwrap` or unchecked arithmetic; return an
  error. Every new reader gets a test with broken input.
- **Fix causes, not symptoms:** no sleeps, retries or magic numbers.
- **Nothing personal in the repository:** no names, network names, serial numbers, hardware or IP addresses, in
  code, tests, docs, logs or screenshots. Never commit firmware. `cargo xtask check` scans for the common cases.
- **Say what was proven.** In the pull request state what ran: tests on the PC, the virtual phone, the firmware
  check over which phones, a real phone. Never write that something works on phones it has not run on.

## Sending the change

One subject per pull request, `check: ok` first, and fill in the pull-request form. A new design choice needs
an issue and a decision before code. Update `docs/STATUS.md` only when the project's state changed.
