# Lumen bridge protocol (D22), version 1

`lum` (host) ↔ `lumd` (phone) over one reliable byte pipe: USB bulk (FunctionFS) or TCP port 5038.

## Frames
12-byte header, little endian, then `len` payload bytes (≤ 1 MiB accepted; senders use ≤ 16 KiB, the longest transfer every USB device
controller handles):

| off | size | field  |
|-----|------|--------|
| 0   | 2    | magic `LM` (0x4C 0x4D) |
| 2   | 1    | kind   |
| 3   | 1    | flags (0) |
| 4   | 4    | stream id (0 = connection) |
| 8   | 4    | len    |

On USB the header and the payload are separate bulk transfers (each side reads exact sizes).

| kind | name  | payload |
|------|-------|---------|
| 1 | HELLO | `key=value` lines. The host sends it first; lumd answers with its own. A host HELLO (re)starts the session: earlier streams end, and the host skips frames until lumd's HELLO. `proto=1`, `os=lumen`, `device=`, `kernel=`, `serial=`, `auth=open\|required`, `challenge=` (32 random bytes, hex, new each HELLO) |
| 2 | OPEN  | request: words separated by NUL, first word = service |
| 3 | DATA  | bytes (to the stream's input, or its output / stdout) |
| 4 | ERR   | bytes (stderr) |
| 5 | EOF   | none: the sender has no more DATA for this stream |
| 6 | EXIT  | i32 status, then UTF-8 message. Ends the stream on both sides |
| 7 | KILL  | none: host cancels the stream (lumd kills the child) |
| 8 | AUTH  | host → phone, stream 0: the signed challenge (below). Phone → host: `ok`, or `no <reason>` |

## Who may connect (D55, D62)
The dev bridge (dev images, D42) is open: `auth=open`, AUTH is optional. The release bridge runs only when the user
switched developer mode on at the PIN screen this boot, and says `auth=required`: an OPEN before a good AUTH ends at
once with EXIT 1. AUTH payload: Ed25519 public key (32) ‖ ML-DSA-87 verification key (2592) ‖ Ed25519 signature
(64) ‖ ML-DSA-87 signature (4627), both over `lumen-bridge-auth-v1 \0 challenge serial` (ML-DSA context
`lumen-bridge-auth-v1`); both must hold (D16). A challenge is answered once. The computer is its fingerprint,
SHA-256 over both public keys (shown as the first 16 bytes in groups of 4 hex digits, by `lum key` and on the
phone). It gets in when developer mode is on (`/dev/lumen-dev` exists) and the fingerprint is in
`/data/system/dev-keys`; an unknown one is named in `/dev/lumen-dev/pending` while init's developer screen shows,
where the user taps Allow. The host key lives in `~/.config/lumen/host-key` (or `LUM_KEY`); `lum --auth` signs in
on an open bridge too. On a network too, in its own encrypted session
(below).

## Over a network (D62 (3), `lumproto::secure`)
`lumd --net` listens on port 5039; `LUM_NET=<address> lum …` (or `lum --net <address>`) connects. USB reaches one
computer over one cable; a network reaches everyone on it, so:
- Key exchange first: the computer sends a fresh X25519 public key and a fresh ML-KEM-768 key (1220 bytes with
  the magic `LNS1`), the phone answers with its X25519 public key and the ML-KEM ciphertext (1120 bytes). Both
  secrets and both messages go through HKDF-SHA-256 into one key per direction.
- Then the usual frames, inside records: a length, then ChaCha20-Poly1305 over at most 16 KiB, the nonce a
  counter per direction. A changed, dropped, repeated or reordered record ends the session.
- A network session is never open, in dev images too: the computer signs the phone's challenge with its
  approved key, and what it signs includes a value derived from this key exchange. Someone in the middle has a
  different exchange with each side, so a signature passed along does not verify.
- Before a computer has signed in: 8 s to speak, at most 4 such sessions at once, and while no computer is
  approved every connection is closed unread.
- The phone stays awake for as long as a session lasts (the kernel's wakeup source of an epoll event, no
  maker's interface): asleep it is woken to receive, not to send an answer it owes. A computer that vanished
  is noticed by the kernel's keep-alive within a minute. A debug image stays awake for as long as the port
  listens, as with a cable in (AUDIT O8: until the Wi-Fi driver is told what may wake the phone).
- Writing a partition over a link that may drop: `lum flash` sends images up to 96 MiB to the `flash`
  service, which writes nothing until the whole image arrived and its SHA-256 matches, then writes and reads
  back on the phone. The streamed `write` stays for larger images (use a cable for those).
- Not built: the phone has no key of its own, so the computer does not know which phone answered (a false
  phone on the network could take what is pushed to it). Approving a computer needs USB or the phone's Settings.
Measured on the reference phone (2026-12-20): 8 MiB there and back identical in 2.3 s; `boot` written and read
back identical in 21.7 s (3.3 s on USB); an unapproved key refused.

Streams are opened by the host with fresh ids (1, 2, …) and run in parallel. A HELLO starts a new session: streams
of the earlier one get no further output frames (their sends fail and they end), so a new host program that reuses
ids never sees another program's output.

## Services
- `run <argv…>`: built-in command (`ls cat ps dmesg mount uname info rm mkdir mv kill`) or else exec of a binary;
  stdin = DATA, stdout = DATA, stderr = ERR, EXIT = exit status.
- `push <path> <mode octal>`: DATA = file bytes, EOF; written to `<path>.lum-tmp` then renamed. EXIT 0.
- `pull <path> [len]`: DATA = file bytes (at most `len`), EXIT 0.
- `write <path>`: DATA written in place into an existing file or block device, synced at EOF. Block devices
  only for partitions boot, recovery, super, system, userdata (device safety).
- `logs`: kernel log (/dev/kmsg) from the start, then live, until KILL.
- `shot [k]`: PNG of the visible screen, downscaled by the integer factor k (1-8).
- `reboot [bootloader|recovery]`.
- `tap <x> <y> [ms]`, `swipe <x1> <y1> <x2> <y2> [ms]`, `key <name|code> [down|up]` (D27): injected through
  lumd's uinput virtual touchscreen (axis range = display pixels) and key device, so they reach every reader
  like a finger. One gesture at a time. EXIT 0 with a summary, or 1 with the reason.
- `input [recent_ms]`: decoded touch/key events (lumd reads every evdev device from its start and keeps the last
  4096): the device list, events of the last `recent_ms`, then live ones until EOF or KILL. One line each:
  `<sec.usec> touch dev<N> #<id> <x>,<y> p<pressure>` (display pixels), `… touch dev<N> up`,
  `… key dev<N> <name> down|up`, `device <N> added: <path> "<name>" <class> [axes]`.
- Later: interactive shell. (The host's USB interface is claimed by one program at a time; MCP is `lum mcp` on
  the host, D26.)
