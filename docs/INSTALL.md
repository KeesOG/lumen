# Trying and installing Lumen

Lumen is early. This page says what you can do today, on which hardware, and how each step keeps a phone safe.

## 1. Set up your PC

Linux, with Rust installed through `rustup` (the toolchain and targets are pinned in `rust-toolchain.toml`).
Run `./setup.sh` from the repo: it checks for each tool below and says what is missing. It installs nothing but
the Rust targets.

| For | You need |
|---|---|
| Tests and the home screen in a window | Rust, a C linker |
| Building for a phone | The Android NDK (only its compiler and linker are used; `ANDROID_NDK_HOME` or `~/Android/Sdk/ndk`), `zstd` |
| The firmware check | `unzip`, `simg2img`, `debugfs`, erofs-utils (`fsck.erofs`), `lz4`, `gzip`, `curl` |
| The virtual phone | `qemu-system-aarch64`, `sfdisk`, `mke2fs`, and the parts `crates/corpus/virt-fetch.sh` fetches |

## 2. Try it on the PC

```
cargo xtask check                                        # everything must end with "check: ok"
cargo run -p shell --features dev -- --host --seconds 6  # the home screen in a window
```

## 3. The virtual phone

A virtual arm64 phone built from real parts: Google's prebuilt generic kernel 6.6 in a `boot` image, the module
ramdisk of Google's own virtual device in a `vendor_boot` image, Lumen's ramdisk in `init_boot`.

```
mkdir -p ~/lumen-corpus && ln -s ~/lumen-corpus .private/corpus   # any folder outside the repo
crates/corpus/virt-fetch.sh ~/lumen-corpus                         # about 70 MB from Google's kernel prebuilts
cargo xtask virt
```

It passes when Lumen's first process loads the 147 driver modules, waits for a disk that is plugged in late,
mounts the booted slot's partitions, ignores a second disk that carries the same partition names, and draws its
start-up light on the virtual screen (a picture is saved in `.private/logs/virt-screen.png`).

## 4. Add a phone to the firmware check

The firmware check reads a model's real files with the same code the phone runs, and builds Lumen's boot image
for it. You do not need the phone.

```
cargo xtask phone add <maker-codename> <factory-image.zip>          # a maker's full factory image
cargo xtask phone add <maker-codename> --dump <maker/codename> <branch>   # or: config files from a public dump
cargo xtask phone report <maker-codename>                           # the report again
cargo xtask phone list                                              # every phone you have, with its gaps
```

The first command unpacks the image into the corpus folder (`.private/corpus`, or `$LUMEN_CORPUS`), fills in what
the phone's files say about it (`phone.txt`: name, chip, Android version), runs every reader and prints a report
ready to paste into an issue with the form "Firmware check of a phone". `cargo run -p corpus` reports all phones. Firmware is the maker's: it stays outside the repo and is only read, never run.
A `GAP` line is a real finding: please open an issue with the report's lines for that phone.

## 5. Install on the reference phone

This is the only phone Lumen runs on today (a low-cost MediaTek MT6762 phone, profile `devices/s25clone`).

What the install does, and why each step is there:

1. **A full backup of the stock phone first**, every partition, with checksums. Without it there is no way back.
2. **The bootloader is unlocked** (this erases the phone, by the maker's design).
3. **A test slot before the real one.** `cargo xtask image && cargo xtask flash-recovery --boot` writes Lumen to
   the `recovery` partition and starts it once. The normal start-up is untouched; the test image restarts into it
   by itself after a time limit.
4. **Then the real install.** `cargo xtask install` backs up `boot`, writes Lumen's image, reads it back and
   compares, and restarts.

Rules the tools keep on every phone:

- Only `boot`, `init_boot`, `recovery`, `super`/`system`, `userdata` and `logo` are ever written. The bootloader,
  the radio's calibration data and the phone's identity partitions are never touched.
- Every write is preceded by a backup of that partition and followed by a read-back.
- Every image is signed when it is built (ML-DSA-87 plus Ed25519); the install step refuses one that is unsigned
  or wrongly signed.
- The way back is the phone's own fastboot mode (Vol Up + Power on the reference phone) and the stock backup.

## 6. The installer for everyone (D102)

A dedicated program, `lumen-install`, is the way onto any phone. All its steps are built: `check`, `try`,
`install`, `restore`, and `programs` (it sends Lumen's programs to a phone that started Lumen and waits in
set-up mode; the phone keeps them only if they are the ones its signed start-up names). `install`, `restore`
and `programs` are proven on the reference phone only. `check` only reads; try
it on any phone with a bootloader in fastboot mode, it cannot change anything:

```
cargo run -p installer -- check
```

`try` asks the bootloader to start Lumen once from the phone's memory, in **try mode**: Lumen holds every storage
device of the phone read-only in the kernel, never opens the data partition, keeps its own data in memory, and
restarts into the phone's own system when the time is up.

```
cargo xtask image                       # writes Lumen's ramdisk, its signature and your key under .private/
cargo run -p installer -- try --boot <the phone's boot.img> \
    --ramdisk .private/boot/lumen-ramdisk.cpio --key .private/keys/image.pub --limit 300
```

What is proven and what is not:

- Try mode itself: on the virtual phone the whole disk, with a stand-in for another system's data on it, is
  byte for byte the same after the try. On the reference phone 41 storage devices were held read-only, the home
  screen came up, the phone restarted itself at the limit, and its data opened with the PIN afterwards.
- Starting from memory: **not proven on any real phone.** The reference phone's bootloader takes the request
  and then starts the installed system (the installer knows this model and refuses there). Some bootloaders do
  this without saying so, which is why the installer tells you what to look for and never claims it worked.
- If the try settings were ever dropped on the way, Lumen could not start at all: they sit in front of Lumen's
  own files in the ramdisk, so a ramdisk cut short has no program to start.
- The lock is the kernel's read-only flag: mounts and writes are refused. A maker's own program that sends raw
  commands to the storage chip or the secure chip is not stopped by it. Lumen starts the maker's driver
  helpers in try mode as always, with their data partitions read-only.
- No release exists yet, so no project key is built in: `try` takes the key of your own build.

**A try on a phone whose bootloader starts nothing from memory (D108):** `try --write` writes Lumen to the
start-up partition only and runs it in try mode; your system and data stay as they are, nothing you do in Lumen
is kept, and it is allowed on models Lumen was never tested on (it says so first).

```
cargo run -p installer -- try --write --boot <the phone's boot.img> \
    --ramdisk .private/boot/lumen-ramdisk.cpio --key .private/keys/image.pub \
    --vbmeta <vbmeta.img> --programs .private/boot/lumen-system.img
cargo run -p installer -- restore       # back to the phone's own system, or `install` to keep Lumen
```

Proven on the reference phone: of its 37 partitions, 35 had the same fingerprint before and during the try;
`boot` was written on purpose, and `expdb` is the maker's bootloader's own log, which it writes while in fastboot
mode whatever is installed. `restore` writes back the boot image **you gave with `--boot`**: give the one that
is on the phone. Not proven: two-slot phones, `init_boot`, any untested model.

The whole install is one command (the phone in fastboot mode):

```
cargo xtask image --limit 0 --base boot --phone-values --split   # your own build: ramdisk, signature, programs
cargo run -p installer -- install --boot <the phone's boot.img> \
    --ramdisk .private/boot/lumen-ramdisk.cpio --key .private/keys/image.pub \
    --vbmeta <vbmeta.img> --programs .private/boot/lumen-system.img
```

The steps:

| Step | What happens | Written to the phone |
|---|---|---|
| `lumen-install check` (built) | Finds the phone in fastboot mode, reads its model, lock state, slot and partition sizes, and says what is known about that model | Nothing |
| `lumen-install try` (built; from memory not proven on a real phone) | Asks the bootloader to start Lumen once from memory in try mode, with a time limit that returns to your old system | Nothing |
| `lumen-install install` (built; reference phone only) | Only on models marked proven: checks the ramdisk's signature, keeps the phone's own image on your computer, tells you that the phone's data is erased and asks, writes Lumen's image, then sends Lumen's programs when the phone asks for them | `boot` or `init_boot`; the phone itself then writes its programs partition |
| `lumen-install restore` (built; proven only by writing an earlier Lumen image back, not the maker's) | Puts the phone's own image back from where `install` kept it | `boot` or `init_boot` |

A release is the installer plus one signed file that is the same for every phone. The installer builds your
phone's image on your computer from the phone's own boot image, which you take from the maker's factory
download. It refuses anything that does not carry the project's signature.

What is still missing before it can serve other phones:

| Piece | State |
|---|---|
| Boot image for every format (old and new) | Built and checked on the PC for 14 phones (a 15th has config files only) |
| Start-up on Google's generic kernel | Passes on the virtual phone |
| Screen on newer kernels (KMS) | Start-up screens (splash, PIN) built and shown on the virtual phone; the shell's GPU path on KMS is not built |
| A real phone of each chip family | Only MediaTek so far |
| Hardware key holders other than MediaTek's | Not built; such phones get the software-only PIN guard |
| The installer itself | `check` and `try` built; `check` run on the reference phone, whose bootloader does not start images from memory; `install`, `restore` not built (the reference phone installs through `xtask`) |
| One ramdisk for every phone | Not yet: the ramdisk still carries the reference phone's partition check values and its restart-flag partition |
| Signed updates on the phone | Not built |

Samsung phones are a special case: they have no fastboot mode, unlocking the bootloader erases the phone and
permanently marks it (Knox), and some models cannot be unlocked at all.
