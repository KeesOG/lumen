#!/bin/bash
# Dev tool (D91): makes a corpus phone folder from the public dump archive: only the
# files the vendor-edge readers read, fetched one by one. Not an official source: the files are data to read.
#   fetch.sh <corpus dir> <phone id> <maker/codename> <branch>
set -euo pipefail
corpus=$(realpath "$1"); id=$2; repo=$3; branch=$4
base="https://dumps.tadiphone.dev/dumps/$repo/plain"
dir=$corpus/$id
mkdir -p "$dir/images" "$dir/root"
get() { curl -sfL --retry 3 -m 600 --get --data-urlencode "h=$branch" "$base/$1" -o "$2"; }
get all_files.txt "$dir/files.txt"

# Where a path of the dump lands under root/ (the phone's mount points), or nothing when it is not read.
place() {
    local p=$1
    case $p in
        system/system/system_ext/*) p=system_ext/${p#system/system/system_ext/} ;;
        system/system/product/*) p=product/${p#system/system/product/} ;;
        system/system/*) p=system/${p#system/system/} ;;
        system/vendor/*) p=vendor/${p#system/vendor/} ;;
        vendor/odm/etc/*) p=odm/${p#vendor/odm/} ;;
    esac
    case $p in
        vendor/etc/init/*|odm/etc/init/*|vendor/etc/fstab*|odm/etc/fstab*|vendor/fstab*) ;;
        */etc/selinux/*|*/etc/vintf/*|*/etc/passwd|*/etc/group) ;;
        vendor/manifest.xml|system/manifest.xml|odm/etc/manifest.xml) ;;
        vendor/build.prop|vendor/default.prop|odm/etc/build.prop|system/build.prop) ;;
        vendor/ueventd*.rc|vendor/etc/ueventd*.rc|odm/ueventd*.rc|odm/etc/ueventd*.rc) ;;
        */lib/modules/modules.*) ;;
        vendor/bin/hw/*) ;;
        *) return 1 ;;
    esac
    case $p in system/etc/init/*|*.apk|*.jar|*/..*) return 1 ;; esac
    echo "$p"
}

n=0
while IFS= read -r path; do
    to=$(place "$path") || continue
    mkdir -p "$dir/root/$(dirname "$to")"
    get "$path" "$dir/root/$to" || echo "missing: $path"
    n=$((n + 1))
done < "$dir/files.txt"
for img in boot.img init_boot.img vendor_boot.img dtbo.img vbmeta.img vbmeta_system.img vbmeta_vendor.img super_empty.img; do
    grep -qx "$img" "$dir/files.txt" && { get "$img" "$dir/images/$img" || echo "missing: $img"; }
done
[ -f "$dir/phone.txt" ] || printf 'name=%s\nsoc=\nandroid=\nsource=dump archive %s %s\n' "$id" "$repo" "$branch" > "$dir/phone.txt"
echo "$id: $n files"; du -sh "$dir"
