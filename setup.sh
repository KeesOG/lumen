#!/bin/bash
# Checks this PC for what Lumen's commands need and says what is missing. Installs nothing but the Rust targets
# the toolchain file names. Run from the repo: ./setup.sh
cd "$(dirname "$0")" || exit 1
missing=0
have() { command -v "$1" >/dev/null 2>&1; }
need() { # need <group> <tool> [<what it is for>]
    if have "$2"; then printf '  ok       %s\n' "$2"; else printf '  MISSING  %s  (%s)\n' "$2" "${3:-$1}"; missing=$((missing + 1)); fi
}

echo "Basics (tests, the home screen in a window)"
need basics rustup "install Rust from https://rustup.rs"
need basics cargo
need basics cc "a C compiler and linker, e.g. the gcc package"
if have rustup; then
    rustup show active-toolchain >/dev/null 2>&1 || true   # installs the pinned toolchain and its targets
    rustup target add aarch64-unknown-linux-musl >/dev/null 2>&1 && echo "  ok       Rust target aarch64-unknown-linux-musl"
fi

echo "Building for a phone"
need phone zstd
ndk=${ANDROID_NDK_HOME:-$(ls -d "$HOME"/Android/Sdk/ndk/* 2>/dev/null | tail -1)}
if [ -n "$ndk" ] && [ -d "$ndk" ]; then echo "  ok       Android NDK at $ndk"; else echo "  MISSING  Android NDK (set ANDROID_NDK_HOME; only its compiler and linker are used)"; missing=$((missing + 1)); fi

echo "Firmware check (cargo run -p corpus)"
for t in unzip simg2img debugfs lz4 gzip curl; do need corpus "$t"; done
have fsck.erofs || [ -x .private/corpus/.tools/erofs-utils/fsck/fsck.erofs ] && echo "  ok       fsck.erofs" || { echo "  MISSING  fsck.erofs (erofs-utils)"; missing=$((missing + 1)); }

echo "Virtual phone (cargo xtask virt)"
if have qemu-system-aarch64 || [ -x .private/corpus/.tools/qemu/root/usr/bin/qemu-system-aarch64 ]; then echo "  ok       qemu-system-aarch64"; else echo "  MISSING  qemu-system-aarch64"; missing=$((missing + 1)); fi
for t in sfdisk mke2fs truncate; do need virt "$t"; done
[ -s .private/corpus/.virt/dl/kernel-6.6-lz4 ] && echo "  ok       virtual phone parts" || echo "  note     virtual phone parts not fetched yet: crates/corpus/virt-fetch.sh <corpus folder>"

echo
if [ "$missing" -eq 0 ]; then echo "Everything is here. Next: cargo xtask check"; else echo "$missing missing. The basics are enough for: cargo xtask check"; fi
