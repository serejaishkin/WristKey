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
2. [ ] Daemon: `Transport` trait, link multiplexer feeding the hub (`Link::{Ble,Rfcomm,Wifi}`), per-link audit.
3. [ ] Wi-Fi server (rustls + tokio-tungstenite + mdns-sd), cert generation + pinning, rate limits (Portal: 20 req/10 s per IP, 5 auth failures -> 60 s ban).
4. [ ] RFCOMM server (windows crate, Windows-only), persistent connection per device, request-id correlation, stale-response guard.
5. [ ] Watch app: RFCOMM client, WebSocket client, transport selector, reconnect with backoff.
6. [ ] Settings UI: choose transport(s) per device, show active link in the dashboard and on the tile.
7. [ ] Tile: details line shows active link (Portal's "Wi-Fi: Active / Bluetooth: Connected").
8. [ ] Study Portal-Android (agent hit the rate limit) for the phone/watch side.

Ideas to take from the Portal study: early-unlock buffer (15 s) so an approval arriving before tiles exist is not lost;
`requestId` correlation + cancel message; emergency-cancel keyboard shortcut; fail-safe guard that unregisters the CP
after repeated LogonUI crashes.
