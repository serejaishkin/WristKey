# Third-party notice: Portal-Windows / Portal-Android

WristKey incorporates and is derived from ideas, protocol design and code structure of
**Portal-Windows** (https://github.com/KoksMen/Portal-Windows) and **Portal-Android**
(https://github.com/xXMRK888YTXx/Portal-Android), licensed under the
**GNU General Public License v3.0**.

Because of that, WristKey as a whole is distributed under the GPL-3.0 (see `LICENSE`).
Files derived from Portal sources carry a header naming the original file. Ported parts:
- length-prefixed JSON transport framing and message set (`desktop/crates/core/src/transport.rs`)
- Wi-Fi (mTLS WebSocket + mDNS) and Bluetooth RFCOMM transports (planned, see `docs/PORTAL_PORT.md`)
- lock-screen tile behaviour (status, animated bar, retry/cancel, details)

Original copyright belongs to the Portal authors.
