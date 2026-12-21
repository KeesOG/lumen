# Roadmap

Where Lumen is going, in order. A step is marked done only with proof (a test, a device log, a measurement or a
screenshot); the details of each step are in its task file under `tasks/`. Today's exact state: [STATUS.md](STATUS.md).

| | Step | State | Details |
|---|---|---|---|
| M0 | Foundation: repository, build tool, device probe, renderer on the phone's own display path with no copying at 60 fps | Done | tasks/G1.md |
| M1 | Shell: renderer, text, toolkit, touch and gestures, the same code in a window on the PC | Done; open: text shaping for more scripts | tasks/G2.md, G3.md |
| M2 | Lumen starts as the phone's system: own first process, own developer link, a way back | Done | tasks/M2.md |
| M2.5 | Hardening before apps: service table and event loop, own user and limits per program, verified partitions, signed images | Done | tasks/I1.md to I7.md |
| M3 | Apps: sandbox, handles, the app protocol, own surfaces, signed `.lum` files, SDK for Rust and C | Core done; next: typing in apps, widgets, app life cycle (D89, D96) | tasks/A1.md to A5.md |
| M4 | Phone basics: battery, sleep, power-off, lock screen, Settings, Wi-Fi; then notifications, sound, calls and SMS | In progress: the first six are done; Phone health (D111) step 1, checked start read from the bootloader | tasks/B1.md, L1.md, L2.md, W1.md, S1.md, H1.md |
| M4.2 | Living light: the new look, one-space navigation, home cards + app library, living type, feel, colour from light; the declarative SDK with live reload and four signature parts (D121–D128) | Decided 2026-12-20; step 1: glass (2.5 ms GPU a step) and light from the tilt (D130) on the phone; step 4: new home with search and app library on the phone; audit X1 done (touch to glass 36.5 → 28–32 ms, no late frame in the script); steps 2 and 3 (2026-12-21): living type; windows and Settings grow out of their tiles, a home bar takes them back; step 6: haptics from the motion tokens (kernel vibrator paths; LED class proven on the phone); next: switcher, cards, SDK | tasks/V1.md, K1.md |
| M4.5 | Second security audit: fixes, firmware check over many phones, virtual phone, start-up on Google's generic kernel; start-up screens on newer kernels (KMS, F49); then the maker's security policy (D92), own boot key (D93), signed updater (D94) | In progress: fixes F24 to F50, firmware check (15 phones) and virtual phone done; code audit 2026-12-20 (S1 to S14 read, A1 to A36 fixed, O5 and O8 open); debugging over Wi-Fi (D62 (3)) | AUDIT.md |
| M5 | Many phones: one real phone per chip family, an installer for everyone | Started; installer (D102): all steps built, `install`/`restore`/`programs` proven on the reference phone only; a written try (D108, `try --write`) proven there too; tasks/I8.md (try notice) done, proven in a real try on the reference phone | INSTALL.md |
| M6 | Developer launch: SDK guide, app template, app store, release images built in the open | Planned | |
| M7 | For phone makers: mainline-kernel backend, brand packs, signed over-the-air updates | Planned | |
