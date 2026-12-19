#!/bin/bash
# Dev tool (D91): fetches the parts of the virtual phone `cargo xtask virt` starts, from Google's public kernel
# prebuilts, into <corpus>/.virt/dl. Downloads are data: only read, never run on this PC.
#   virt-fetch.sh <corpus dir>
#  - kernel-6.6-lz4: the generic arm64 kernel as a phone's `boot` image carries it.
#  - gki/*.ko: the generic kernel's own modules, signed by that kernel's build (the kernel takes no other copy).
#  - initramfs.img: the module ramdisk of Google's virtual device (its storage driver is a module).
set -euo pipefail
dl=$(realpath "$1")/.virt/dl; mkdir -p "$dl/gki"
base=https://android.googlesource.com/kernel/prebuilts
get() { [ -s "$2" ] || curl -sfL --max-time 600 "$base/$1?format=TEXT" | base64 -d > "$2"; }
get 6.6/arm64/+/refs/heads/main/kernel-6.6-lz4 "$dl/kernel-6.6-lz4"
get 6.6/arm64/+/refs/heads/main/prebuilt-info.txt "$dl/prebuilt-info.txt"
get common-modules/virtual-device/6.6/arm64/+/refs/heads/main/initramfs.img "$dl/initramfs.img"
curl -sfL --max-time 60 "$base/6.6/arm64/+/refs/heads/main/?format=JSON" | tail -n +2 | tr ',' '\n' \
    | sed -n 's/.*"name": *"\([A-Za-z0-9_.-]*\.ko\)".*/\1/p' | while read -r ko; do
    get "6.6/arm64/+/refs/heads/main/$ko" "$dl/gki/$ko"
done
ls "$dl/gki" | wc -l; du -sh "$dl"
