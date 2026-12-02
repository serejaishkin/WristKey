# WristKey Protocol v1.0.0

## Crypto
- ECDSA P-256 (SHA-256withECDSA), ключ в AndroidKeyStore.
- Public key: SEC1 uncompressed `04 || X(32) || Y(32)`.
- Signature: raw `R || S` (64 байта), из Android DER-сигнатуры конвертится на часах.

## GATT Service
- Service UUID: `a1b2c3d4-e5f6-7890-abcd-ef1234567890`
- CHALLENGE (write) — PC sends 16-byte nonce
- RESPONSE (notify) — Watch sends ECDSA signature
- STATUS (read/notify) — connection health

## Flow (BLE)
1. PC writes nonce to CHALLENGE
2. Watch signs `nonce || timestamp || user_present_flag`
3. Watch notifies signature on RESPONSE
4. PC verifies against stored public key

## Wi-Fi (LAN) and Bluetooth-classic links
The old MSA relay (`server/crates/msa`, HTTP binding + `lan` mode) was removed. Wi-Fi is now a
direct watch <-> PC link, derived from Portal-Windows (see `docs/PORTAL_PORT.md`):
- Transport: TCP port 29170 (default), mutual TLS with self-signed ECDSA certificates, both sides
  pinned by SHA-256 fingerprint. Frames = 4-byte big-endian length + UTF-8 JSON (<= 64 KiB),
  messages in `desktop/crates/core/src/transport.rs`.
- Discovery: UDP `WRISTKEY-DISCOVER?` broadcast to the same port; reply `WRISTKEY-PC <port> <name>`.
- Pairing: 6-digit code shown on the PC (2 min, 5 tries). The watch sends `pair{name, proof}`, the PC
  answers `pair_result{ok, proof}`; proofs are SHA-256 over code + both certificate fingerprints.
- Unlock: the PC sends `challenge` (same 24 bytes [+ flags] as BLE), the watch answers
  `response` = base64(raw R||S signature + user_present). The PC verifies it against the paired
  watch key, exactly like the BLE path. The link never replaces the signature.
- RFCOMM (optional, Windows build feature `rfcomm`) carries the same frames.

## Auto-Lock
- RSSI < baseline - 15dBm for 30s → lock
