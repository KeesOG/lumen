#!/bin/bash
# Dev tool (D91): turns a factory image zip into a corpus phone folder.
#   unpack.sh <corpus dir> <phone id> <factory.zip>
# Needs unzip, simg2img, debugfs and fsck.erofs (erofs-utils; FSCK_EROFS names another one).
# Keeps the boot-chain images whole and, of the file systems, the vendor and odm trees and the `etc` folders
# and build.prop of the system partitions: what the vendor-edge readers read.
set -euo pipefail
corpus=$(realpath "$1"); id=$2; zip=$(realpath "$3")
erofs=${FSCK_EROFS:-$(command -v fsck.erofs || echo "$corpus/.tools/erofs-utils/fsck/fsck.erofs")}
dir=$corpus/$id; work=$dir/.work
mkdir -p "$dir/images" "$dir/root" "$work/zip" "$work/img"
unzip -qo "$zip" -d "$work/zip"
inner=$(find "$work/zip" -name 'image-*.zip' | head -1)
if [ -n "$inner" ]; then unzip -qo "$inner" -d "$work/img"; else mv "$work/zip"/*/*.img "$work/img"/ 2>/dev/null || mv "$work/zip"/*.img "$work/img"/; fi
rm -rf "$work/zip"

for n in boot init_boot vendor_boot vendor_kernel_boot dtbo super_empty super; do
    [ -f "$work/img/$n.img" ] && mv "$work/img/$n.img" "$dir/images/"
done
mv "$work/img"/vbmeta*.img "$dir/images/" 2>/dev/null || true

magic() { od -An -tx1 -j "$2" -N "$3" "$1" | tr -d ' \n'; }
for part in vendor odm vendor_dlkm odm_dlkm system_dlkm system system_ext product; do
    img=$work/img/$part.img
    [ -f "$img" ] || continue
    if [ "$(magic "$img" 0 4)" = 3aff26ed ]; then simg2img "$img" "$img.raw"; mv "$img.raw" "$img"; fi
    out=$work/tree/$part; mkdir -p "$out"
    if [ "$(magic "$img" 1024 4)" = e2e1f5e0 ]; then
        "$erofs" --extract="$out" --no-preserve --overwrite "$img" >/dev/null
    elif [ "$(magic "$img" 1080 2)" = 53ef ]; then
        debugfs -R "rdump / $out" "$img" >/dev/null 2>&1
    else
        echo "$part: neither erofs nor ext4, skipped"; continue
    fi
    chmod -R u+rwX "$out"
    rm -f "$img"
    case $part in
        vendor|odm|vendor_dlkm|odm_dlkm|system_dlkm) rm -rf "$dir/root/$part"; mv "$out" "$dir/root/$part" ;;
        *)
            # A system image holds the root directory (its files under /system) or the partition itself.
            top=$out; [ -d "$out/system/etc" ] && top=$out/system
            mkdir -p "$dir/root/$part"
            rm -rf "$dir/root/$part/etc"
            [ -d "$top/etc" ] && mv "$top/etc" "$dir/root/$part/etc"
            [ -f "$top/build.prop" ] && mv "$top/build.prop" "$dir/root/$part/build.prop"
            ;;
    esac
done
rm -rf "$work"
[ -f "$dir/phone.txt" ] || printf 'name=%s\nsoc=\nandroid=\nsource=%s\n' "$id" "$(basename "$zip")" > "$dir/phone.txt"
du -sh "$dir"
