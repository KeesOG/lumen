# For AI coding assistants

You are helping someone contribute to Lumen, an open phone OS written from scratch in Rust on top of a phone's
own Linux kernel and drivers. This file is the entry point for any AI tool. The full rules are in
[CLAUDE.md](CLAUDE.md): read it completely before changing code (it is short).

## First steps in a fresh clone

```sh
./setup.sh              # says which tools this PC lacks; installs nothing but Rust targets
cargo xtask check       # format, lints, all tests, privacy scan; must end with "check: ok"
```

Then read [docs/STATUS.md](docs/STATUS.md) (one page), and [docs/DESIGN.md](docs/DESIGN.md) when you need the
whole picture. Decisions are numbered (D15, D90, …) in [docs/DECISIONS.md](docs/DECISIONS.md); never contradict
one, propose a new one in an issue instead.

## What your person can do without any risk to a phone

| Task | How |
|---|---|
| Test a phone model's firmware | `cargo xtask phone add <maker-codename> <factory-image.zip>`, see below |
| Ask a phone what it is | `cargo run -p installer -- check` with the phone in fastboot mode (reads only) |
| Start Lumen on the virtual phone | `crates/corpus/virt-fetch.sh <corpus folder>` once, then `cargo xtask virt` |
| See the home screen | `cargo run -p shell --features dev -- --host --seconds 6` |
| Pick up a prepared piece of work | the task files in `docs/tasks/`, the open items in `docs/AUDIT.md`, issues marked `good first issue` |

## Testing a phone model (the most useful contribution)

Lumen must run on phones of every maker, and nobody owns them all. The firmware check reads a model's real
firmware files on the PC with the same code the phone would run, and builds Lumen's boot image for it.

1. Get the phone's factory image from its maker's download page (a `.zip`). Do not use firmware from places
   you do not trust, and never commit firmware: it stays in the corpus folder outside the repository.
2. `cargo xtask phone add <maker-codename> <path-to.zip>` unpacks it, fills in what the phone says about itself,
   runs every reader and prints a report.
3. Read the report with your person. `ok` lines are fine. A `GAP` line is a real finding: Lumen cannot handle
   that phone there yet. Either fix it (see below) or report it.
4. To report: open an issue with the form "Firmware check of a phone" and paste the text the command printed
   (also saved in `.private/reports/<id>.md`).

Fixing a gap: find the reader named on the line (crates `bootimg`, `vendorrc`, `vintf`, `modlist`, `lp`, `avb`,
`props`; the check itself is `crates/corpus`), make it read what this maker ships, add a test built from a small
excerpt of the file (never a whole firmware file), and run the check over every phone you have: a fix for one
maker must not break another.

## Rules that matter most (all of them: CLAUDE.md)

- **Never write to a phone** on your own. Installing works only on the reference phone today. Do not run
  `fastboot flash`, `dd` to a block device, or any install command for your person's phone. Reading is fine.
- **No model names in shared code.** What differs between phones is read from the phone's own files or kernel.
- **No third-party crates** in code that runs on the phone. PC-side tools (`xtask`, tests) may use them.
- **Code that reads outside bytes cannot panic:** no indexing, `unwrap` or unchecked arithmetic; return an error.
  Every new reader gets a test with broken input.
- **Fix causes, not symptoms:** no sleeps, retries or magic numbers.
- **Nothing personal in the repository:** no names, messages, network names, serial numbers, hardware or IP
  addresses, in code, tests, docs, logs or screenshots. `cargo xtask check` scans for the common cases.
- **Say what was proven.** In the pull request state what ran: tests on the PC, the virtual phone, the firmware
  check over which phones, a real phone. Never write that something works on phones it has not run on.

## Sending the change

One subject per pull request, `check: ok` first, and fill in the pull-request form. Update `docs/STATUS.md` only
when the project's state changed; a new design choice needs an issue and a decision before code.
