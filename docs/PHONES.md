# Test your phone

Lumen has to run on phones of every maker, and nobody owns them all. You can find out today how far Lumen gets
with your model, and tell the project. **Nothing on this page writes to a phone.** For most of it you do not
even need the phone, only its firmware as the maker publishes it.

What you need: a Linux PC, Rust, and the tools `./setup.sh` lists under "Firmware check". About 1 to 3 GB of
disk space per phone.

## 1. The firmware check (15 minutes, no phone needed)

The check reads a model's real files with the same code the phone would run, and builds Lumen's boot image for
it.

1. **Get the firmware.** Download the factory image (a `.zip`) for your exact model from the maker's own
   download page. Do not use firmware from a place you do not trust.
2. **Run the check.** Choose a short name, maker first:

   ```sh
   cargo xtask phone add fairphone-fp5 ~/Downloads/FP5-factory.zip
   ```

   No factory download for your phone? If its files are in the public firmware dump archive, this reads the
   configuration files from there (no boot image is built then):

   ```sh
   cargo xtask phone add <name> --dump <maker/codename> <branch>
   ```

3. **Read the report.** It is printed, and saved in `.private/reports/<name>.md`.

   | Line | Meaning |
   |---|---|
   | `ok` | Lumen reads this part of the phone |
   | `GAP` | A real finding: Lumen cannot handle this phone here yet |

4. **Share it.** Open [a new issue with the form "Firmware check of a phone"](https://github.com/KeesOG/lumenOS/issues/new?template=phone.yml)
   and paste the report. A report without gaps is as welcome as one with: it adds a phone to the list.

`cargo xtask phone list` shows every phone you have checked; `cargo xtask phone report <name>` prints a report
again. The firmware stays in the corpus folder (`.private/corpus`, or `$LUMEN_CORPUS`), outside the repository.
It is the maker's: never commit it or attach it to an issue.

## 2. Ask the phone itself (5 minutes, reads only)

With the phone in fastboot mode and on a USB cable:

```sh
cargo xtask phone ask
```

It reads what the bootloader says (model, lock state, slots, partition sizes) and what Lumen knows about that
model. It sends no command that changes anything. Paste the output into the same issue, with the serial number
removed if one is shown.

How to reach fastboot mode differs per maker; usually: power off, then hold Volume Down and Power. Samsung
phones have no fastboot mode.

## 3. Fix a gap (optional, and a fine job for an AI assistant)

A `GAP` line names the reader that failed. The readers are small crates: `bootimg`, `vendorrc`, `vintf`,
`modlist`, `lp`, `avb`, `props`; the check itself is `crates/corpus`.

1. Make the reader understand what this maker ships. No model names in the code: read the difference from the
   file itself.
2. Add a test built from a small excerpt of the file, and one with broken input. Never a whole firmware file.
3. Run the check over every phone you have (`cargo run -p corpus`): a fix for one maker must not break another.
4. `cargo xtask check` must end with `check: ok`. Then send the change ([CONTRIBUTING.md](../CONTRIBUTING.md)).

With an AI coding tool: "The firmware check shows a GAP for my phone. Find the cause and fix it."

## What a passing check does and does not mean

It shows that Lumen reads the model's files and that its boot image builds and fits. It does **not** show that
Lumen runs there: only a phone that started it shows that, and today that is the reference phone alone.
**Do not install Lumen on another model yet**: a phone can be left unable to start. The road to more phones,
and the installer's safe try mode, are in [INSTALL.md](INSTALL.md#6-the-installer-for-everyone-d102).
