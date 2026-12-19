# Hardware facts (probed 2026-11-13 over adb as root)

> Carried over from Pulsar (D3: knowledge only). Probed 2026-11-13/14 on stock Android; still valid. Do not re-probe.


Probed facts, so nobody has to probe again. Re-probe only to change a line, and date the change.

## Identity
| Item | Value |
|---|---|
| Marketing | fake "S25 Ultra" (odm/vendor `alps/S25_Ultra`), board `k62v1_64_bsp` |
| SoC | MediaTek **MT6762V/CN** (Helio P22 family), platform string `mt6765` |
| CPU | **4 online** Cortex-A53 (part 0xd03), `possible=0-3`, single cpufreq policy0, 900 MHz–2.001 GHz (16 steps). Stock DTB has 8 cores, but lk reads efuse segment 0x8 (= **MT6762V/CN**, a quad-core bin) and deletes cluster 1 at boot: **plan for 4 cores** (tasks/K3.md). |
| GPU | PowerVR Rogue **GE8320**, blob `OpenGL ES 3.2 build 1.11@5425693`, plus Vulkan blob `vulkan.mt6765.so`. **Only one OPP: 376 MHz**, and var_dump says "real freq = 188000". Spec sheets say 650 MHz. **Task K4.** Under native Lumen the reclock through `gpufreq_fixed_freq_volt` hangs the phone (HW watchdog, twice, Lumen tasks/P1.md P1.2): **188 MHz it is**. |
| RAM | 3.96 GB (≈2.2 GB available with stock GSI running) |
| Storage | eMMC 29.1 GiB (`mmcblk0`), userdata 23.6 GiB ext4, **FBE-encrypted** |
| Keystore | **No TEE reachable**: the kernel has no TEE driver (no tee/trusty/mobicore/geniezone node or major). Vendor Keymaster 4.0 HIDL links AOSP's software `libkeymaster4`, Gatekeeper 1.0 is `libSoftGatekeeper`. eMMC RPMB exists (`mmcblk0rpmb`). So no hardware-bound keys (D51 (4) fallback). |
| Disk crypto | `CONFIG_DM_CRYPT=y`, `xts(aes)` = `xts-aes-ce` (CPU AES), `CONFIG_EXT4_ENCRYPTION=y` (fscrypt v1), no Adiantum, no dm-integrity; `CONFIG_DM_BOW=y`. No AF_ALG (`CONFIG_CRYPTO_USER_API_SKCIPHER` unset). MediaTek patches (source: mt6765 4.9 tree; proven on the device 2026-12-13): `CONFIG_MTK_HW_FDE=y`: dm-crypt's `crypt_dev_id()` routes by the backing device's path: "bootdevice" → hardware FDE (key sent to the secure world via `mt_secure_call`, dm-crypt's offset ignored, ciphertext not standard XTS under the key), "vold"/"externdevice" → stock software dm-crypt (no `CONFIG_MTK_HW_FDE_AES`), anything else (major:minor) refused with EPERM. `CONFIG_HIE=y`: once the eMMC inline engine is ready, `fscrypt_data_crypt_mode()` turns every contents mode into 0x7F (hardware, raw master key, 512-byte units, IV ino<<32 \| unit); its output did not match that formula as XTS. So Lumen maps userdata through `/dev/block/vold/userdata` (D53). |
| Secure world | **No TEE** (2026-12-14, S1): `tee1`/`tee2` hold only ARM Trusted Firmware (MTK image "atf", BL31) + two certificates, `gz1`/`gz2` empty, no TEE driver in the kernel, no TEE memory reserved; vendor init's `keymaster-3-0-trustonic` entry points at nothing and the Keymaster that answers is software (level 0). ATF has `rpmb_hmac` (it holds the eMMC RPMB key; `/dev/rpmb0` exists). **HACC** (`mediatek,hacc` at 0x1000a000, clock always on): AES whose `BK2C` key comes from the chip and is never visible; no ioctl reaches it (only the modem driver), so Lumen's `kmod/hacc` module drives it (D58): 256 bytes in ~31 µs, deterministic, not AES under a zero/FF/vendor-constant key. Fuses as lk hands them over (`chosen/atag,devinfo`, `atag,masp`, 2026-12-19): the chip's identity words are set and look random (factory-programmed, not blank), secure boot and the download lock are off. That the HACC key itself differs per phone is still **unproven** (one phone; it is not readable). Kernel takes unsigned modules (`CONFIG_MODULE_SIG` unset, MODVERSIONS on). MT6765 has a public boot-ROM exploit. |
| Display | 720×1560 @ 60 Hz, 320 dpi, fbdev `/dev/graphics/fb0` virtual 736×4704 (3 buffers, 32 bpp) |
| Touch | `fts_ts` (FocalTech, i2c0 0x38) on `/dev/input/event3`, plus `mtk-tpd` event4 |
| Keys | `mtk-kpd` event1, `gpio-keys` event2, `ACCDET` event0 (headset jack) |
| Connectivity | MTK CONSYS "soc1_0": `wmt_drv`, `wlan_drv_gen4m`, `bt_drv`, `gps_drv`, `fmradio_drv` (loadable modules) |
| Battery | `/sys/class/power_supply/battery` (+ `ac`, `usb`, `charger`); MTK gauge: `capacity` is -1 until the vendor's `fuelgauged` (vendor init: `class core`, user system) runs, then 0–100 (kernel switch `devices/platform/battery/FG_daemon_disable` = 0). Runs without nvram (`nv_fail(1)`, embedded defaults); nvdata is not mounted under Lumen |
| Sleep | Light `/sys/class/leds/lcd-backlight` (max 255; no backlight class). `/sys/power/state` "freeze mem", `wakeup_count`; no debugfs until mounted. Composer blanks via `/dev/graphics/fb0`. MTK USB holds `USB suspend lock` while a host is connected; off the cable `mem` suspend works, RTC `wakealarm` and the power key wake it |

## Boot chain / partitions
- Bootloader **unlocked** (`flash.locked=0`, verifiedbootstate orange). Magisk root (`/sbin/su`, context `u:r:magisk:s0`).
- **A-only** layout with dynamic partitions (`super` = 4.5 GiB at mmcblk0p32). There are no `_a`/`_b` slots, so a bad flash has no fallback slot. Recovery is fastboot, the `recovery` partition, or mtkclient (BROM).
- Partitions (by-name): preloader in `mmcblk0boot0/1`, `lk lk2`, `boot` (32 MiB), `dtbo`, `vbmeta vbmeta_system vbmeta_vendor`, `super`, `recovery`, `logo`, `tee1/2`, `md1img` (modem), `spmfw sspm_1/2 scp?`, `gz1/2`, and IMEI/calibration data in **`nvram nvdata nvcfg persist proinfo protect1/2`**.
- Current system: TrebleDroid/LineageOS 20 GSI (Android 13, `lineage_arm64_bgN`, userdebug). Vendor is the stock Android 10 BSP `alps-mp-q0.mp1-V9.196.1`, VNDK 33 shim, first_api 29.
- Kernel: **4.9.190** prebuilt, SMP PREEMPT, HZ=250, modules enabled (unsigned). We have no source for this exact kernel. **Task K1.**
- Kernel config **has**: binder, ION/MTK_ION, SYNC_FILE/SW_SYNC, DRM (PowerVR node `/dev/dri/card0`, `renderD128`), MTK_FB, uinput, uhid, HID_GENERIC/SONY, USB_HID, SND_USB_AUDIO, CFG80211, OVERLAY_FS, FUSE, ZRAM, UCLAMP, SCHED_TUNE, BPF_SYSCALL, IKCONFIG.
- Kernel config **lacks**: SYSVIPC, USER_NS, VT, **DEVTMPFS**, FHANDLE, MEMCG, CGROUP_DEVICE, PSI, EROFS, **in-kernel Bluetooth (CONFIG_BT)**. So systemd distros (Droidian, Ubuntu Touch) cannot boot without a rebuilt kernel. A custom init still can.

## Graphics blobs (vendor)
- `hwcomposer.mt6765.so` is a **legacy HWC2 module** (`hwc2_device`, `hwcGetFunction`, `HWCMediator`). `android.hardware.graphics.composer@2.1-impl.so` is a passthrough wrapper. **We can `hw_get_module("hwcomposer")` in-process.**
- `gralloc.mt6765.so` is a **gralloc1 module** (`Gralloc1CreateDescriptor` …), wrapped by allocator@2.0 / mapper@2.0-impl-2.1.
- EGL/GLES: `/vendor/lib64/egl/libEGL_mtk.so`, `libGLESv2_mtk.so`, `libGLES_meow.so` (the GSI-renamed wrapper), and core `libIMGegl.so`. GPU firmware is `/vendor/firmware/rgx.fw`.
- HWC dependencies: libui, libion_mtk, libdpframework, libgralloc_extra, libged, libpq_prot, libhwbinder/hidl. They come from the vendor and VNDK.
- Services running: `vendor.hwcomposer-2-1`, `vendor.gralloc-2-0`, `surfaceflinger`, `audioserver`, `vendor.audio-hal-2-0`.

## Other HALs present (vendor/lib64/hw)
audio.primary.mt6765 (legacy audio HAL behind audio@5.0), sensors.mt6765, lights.mt6765, power.mt6765, thermal.mt6765, memtrack.mt6765, gnss@2.0, bluetooth@1.0 (over `/dev/stpbt`), wifi@1.0-lazy, camera provider@2.4, vibrator@1.0 and vendor.mediatek.* (pq, mtkpower, gpu, nvram, mms).

## USB (probed 2026-11-14, F7.5)
- configfs gadget `/config/usb_gadget/g1`, UDC `musb-hdrc` (high speed only), VID:PID 0e8d:201c in `adb` config.
- adb function = FunctionFS at `/dev/usb-ffs/adb` (ep0, then ep1 OUT / ep2 IN). Android init binds the gadget on
  `sys.usb.ffs.ready=1` (+ `sys.usb.config=adb`); kernel 4.9.190.

## Perf knobs (root)
- CPU: `/sys/devices/system/cpu/cpufreq/policy0/` with governors `schedplus ondemand userspace powersave interactive performance`. MTK PPM is `/proc/ppm/*`, with policies PTPOD/UT/FORCE_LIMIT/PWR_THRO/THERMAL/DLPT/USER_LIMIT/SYS_BOOST.
- GPU: `/proc/gpufreq/*` (`gpufreq_opp_freq` to fix the OPP, `gpufreq_power_limited`), plus `fpsgo` module and `/dev/mtk-perf`.
- Memory: zram0 2.1 GB, `/dev/mtklmk`.
