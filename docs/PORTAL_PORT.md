# Porting Portal's Wi-Fi and Bluetooth modes into WristKey

Decision (owner, 2026-11-29): copy/port Portal code, WristKey becomes GPL-3.0-or-later; both modes at once.
Sources: Portal-Windows (C#/.NET, `src/Portal.CredentialProvider`, `Portal.Common`) and Portal-Android (not yet studied).

## Architecture (ours stays: service in LocalSystem + CP over a pipe, ECDSA challenge-response)
Portal runs everything inside LogonUI. We keep the service, so transports live in `wristkey-daemon`, and every
transport feeds the same `unlock_session` hub. **Portal's Bluetooth path has no per-request crypto (MAC + OS pairing);
we keep our signed challenge on every link.**

| Mode | Portal origin | WristKey plan |
|---|---|---|
| BLE GATT | -- | unchanged (needs the GATT-cache fixes) |
| Bluetooth RFCOMM | `BluetoothUnlockService.cs`, `BtProtocol.cs` | Rust: WinRT `RfcommServiceProvider` + `StreamSocketListener` in the daemon; Wear OS: `BluetoothSocket` client; same `transport.rs` frames |
| Wi-Fi | `TlsUnlockService.cs`, `WebSocketConnectionManager.cs`, `CertificateService.cs`, `MdnsAnnouncer.cs` | Rust: rustls mTLS WebSocket server + mDNS announce; certificate-hash pinning at pairing; Wear OS: OkHttp WebSocket + NSD discovery |

## Steps
1. [x] License switch, NOTICE, `core/src/transport.rs` (framing + message set + tests).
2. [~] Daemon: Wi-Fi tried first in `try_do_ble_unlock`, falls back to BLE (`WIFI` hub, `start_wifi`; Config `wifi_enabled`, `wifi_port`=29170, `wifi_peers`). UNBUILT on Windows. TODO: per-link audit, RFCOMM in the same slot.
3. [~] Wi-Fi: `wristkey-net` crate DONE (self-signed certs, fingerprint pinning both ways, framed mTLS link, rate limiter; 4 tests pass on Linux). TODO: mDNS announce, pairing handshake that exchanges fingerprints, wiring into the daemon hub.
4. [~] RFCOMM server: `daemon/src/rfcomm_win.rs`, behind cargo feature `rfcomm` (default off) + Config `rfcomm_enabled`; bridges WinRT streams to `LinkHub::offer`. Service UUID `b7a3f0d2-5c1e-4c8a-9f3b-77a1c2d4e6f8` (`transport::RFCOMM_SERVICE_UUID`). UNBUILT: build with `cargo build -p wristkey-daemon --features rfcomm` on Windows, expect compile fixes.
5. [~] Watch app: `wear-os/.../net/LinkClient.kt` (mTLS pinned Wi-Fi + RFCOMM, framing, backoff) wired into `WristKeyBleService` (`configureLinks`, `activeLinkReply`; challenges over a link reuse the on-wrist/motion/tap gating). Configured via intent `com.wristkey.CONFIGURE_LINKS` (extras `wifi_host`, `wifi_port`, `pc_fp`, `rfcomm_addr`); no UI yet. UNBUILT. The watch's TLS client cert is the AndroidKeyStore cert of `WristKeyECDSA`; its SHA-256 (hex of cert DER) must be added to the PC's `wifi_peers`.
6. [ ] Settings UI: choose transport(s) per device, show active link in the dashboard and on the tile.
7. [ ] Tile: details line shows active link (Portal's "Wi-Fi: Active / Bluetooth: Connected").
8. [ ] Study Portal-Android (agent hit the rate limit) for the phone/watch side.

Ideas to take from the Portal study: early-unlock buffer (15 s) so an approval arriving before tiles exist is not lost;
`requestId` correlation + cancel message; emergency-cancel keyboard shortcut; fail-safe guard that unregisters the CP
after repeated LogonUI crashes.

## Using Wi-Fi mode today (manual, until the pairing UI exists)
1. In `config.toml` set `wifi_enabled = true` and `wifi_peers = ["<watch cert sha256 hex>"]`, restart the service.
2. The PC fingerprint is written to `<data dir>\wifi_fingerprint.txt`; the watch must pin it.
3. `wristkey-net` tests (`cargo test -p wristkey-net`) cover TLS pinning, framing, stale-response handling, rate limit.


### Wi-Fi (LAN) server — how it works now (Portal-style)
- Default port **29170** (TCP for the link, UDP for discovery). Enable it in the PC app: *Wi-Fi (LAN) link* -> Enable (UAC; it starts without a service restart; disabling / changing the port needs one).
- The server accepts only **paired** devices (mutual TLS, certificates pinned both ways, SHA-256 fingerprints). Unpaired clients may only try to pair, and only while a pairing window is open.
- Pairing: PC app -> *Pair a new device* (UAC) shows a 6-digit code for 2 minutes (5 tries). Watch -> *Wi-Fi link* -> finds the PC by UDP broadcast -> type the code. The code is never sent: both sides send a SHA-256 over code + both certificate fingerprints, so a man in the middle cannot pair or be paired.
- Paired devices are listed (and removable) in the PC app; stored in `wifi_peers.json` next to the PC certificate. `wifi_peers` in config.toml is still honoured as an extra list of fingerprints.
- Unlock still needs the ECDSA signature of the BLE-paired watch key, over every link.
- Files in the data dir: `wifi_config.json` (enabled, port; written by the service), `wifi_status.json` (published every second for the app), `wifi_peers.json`, `wifi_fingerprint.txt`.

### Bluetooth (RFCOMM) link — how it works now
- Daemon builds with feature `rfcomm` **by default** (Windows only); the PC app has a *Bluetooth link* switch (UAC; enabled by default; turning it off needs a service restart).
- The PC advertises the RFCOMM service `b7a3f0d2-5c1e-4c8a-9f3b-77a1c2d4e6f8` and accepts only devices paired with Windows (encrypted + authenticated socket).
- Watch: main screen -> *Bluetooth link* -> pick the PC among paired devices. Pair watch and PC in the OS Bluetooth settings first.
- Frames, challenge/response and signature checks are identical to Wi-Fi; unlock needs the ECDSA signature of the BLE-paired watch key on every link. Link order on the PC: Wi-Fi, Bluetooth RFCOMM, then BLE.
- UNBUILT: `daemon/src/rfcomm_win.rs` was written without a Windows toolchain; if the daemon fails to build, send the compiler output (workaround: `cargo build --no-default-features`).
