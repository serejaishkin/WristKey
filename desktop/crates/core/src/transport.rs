//! Transport-agnostic framing shared by every WristKey link (BLE stays GATT; Wi-Fi mTLS
//! WebSocket and Bluetooth RFCOMM use this). Port of the framing idea from Portal-Windows
//! `Portal.Common/Protocol/BtProtocol.cs` (GPL-3.0, see NOTICE-PORTAL.md): a 4-byte
//! big-endian length followed by a UTF-8 JSON object, capped at 64 KiB.
//!
//! Unlike Portal's Bluetooth path (which trusts MAC + OS pairing), every unlock request
//! here still carries WristKey's ECDSA challenge/response (see `Msg::Challenge`/`Response`).

use serde::{Deserialize, Serialize};

pub const MAX_FRAME: usize = 64 * 1024;

/// Bluetooth classic (RFCOMM/SPP) service id advertised by the PC; the watch connects to it.
pub const RFCOMM_SERVICE_UUID: &str = "b7a3f0d2-5c1e-4c8a-9f3b-77a1c2d4e6f8";

/// Which physical link a message travelled over (for audit and policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    Ble,
    Rfcomm,
    Wifi,
}

/// Messages exchanged between the PC service and the watch/phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    /// PC -> watch: sign this challenge (nonce16 + ts8 [+ flags]); `request_id` correlates.
    Challenge { request_id: String, challenge_b64: String },
    /// Watch -> PC: base64( raw R||S signature (64 bytes) || user_present (1 byte) ).
    Response { request_id: String, signature_b64: String },
    /// PC -> watch: abandon the pending request (timeout, typing, user cancel).
    Cancel { request_id: String },
    /// Watch -> PC: user rejected or watch refuses (not on wrist, no tap).
    Reject { request_id: String, reason: String },
    /// PC -> watch: lock-screen state hint (`locked`, `unlocked`, ...).
    State { state: String },
    /// Watch -> PC (first message of an unpaired connection): join using the pairing code shown
    /// on the PC. `proof` = hex SHA-256 over code + both certificate fingerprints (never the code).
    Pair { name: String, proof: String },
    /// PC -> watch: pairing outcome; on success `proof` lets the watch verify the PC knew the code.
    PairResult { ok: bool, proof: String, reason: String },
    /// Keep-alive / presence ping.
    Ping { seq: u64 },
    Pong { seq: u64 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum FrameError {
    TooLarge(usize),
    Incomplete,
    Json(String),
}

/// Encode one message into a frame.
pub fn encode(msg: &Msg) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(msg).map_err(|e| FrameError::Json(e.to_string()))?;
    if body.len() > MAX_FRAME {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Try to decode one frame from the start of `buf`.
/// Returns the message and how many bytes it consumed, or `Incomplete` if more data is needed.
pub fn decode(buf: &[u8]) -> Result<(Msg, usize), FrameError> {
    if buf.len() < 4 {
        return Err(FrameError::Incomplete);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    if buf.len() < 4 + len {
        return Err(FrameError::Incomplete);
    }
    let msg = serde_json::from_slice(&buf[4..4 + len]).map_err(|e| FrameError::Json(e.to_string()))?;
    Ok((msg, 4 + len))
}

/// Accumulates stream bytes and yields complete messages (RFCOMM / TLS streams deliver
/// arbitrary chunks).
#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Next complete message, `Ok(None)` if more bytes are needed. An oversized or corrupt
    /// frame is an error: the caller must drop the connection.
    pub fn next(&mut self) -> Result<Option<Msg>, FrameError> {
        match decode(&self.buf) {
            Ok((msg, used)) => {
                self.buf.drain(..used);
                Ok(Some(msg))
            }
            Err(FrameError::Incomplete) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge() -> Msg {
        Msg::Challenge { request_id: "r1".into(), challenge_b64: "AAEC".into() }
    }

    #[test]
    fn round_trip() {
        let bytes = encode(&challenge()).unwrap();
        let (msg, used) = decode(&bytes).unwrap();
        assert_eq!(msg, challenge());
        assert_eq!(used, bytes.len());
    }

    #[test]
    fn wire_uses_tagged_snake_case() {
        let bytes = encode(&Msg::Cancel { request_id: "x".into() }).unwrap();
        let text = std::str::from_utf8(&bytes[4..]).unwrap();
        assert!(text.contains("\"type\":\"cancel\""));
    }

    #[test]
    fn partial_then_complete() {
        let bytes = encode(&challenge()).unwrap();
        let mut r = FrameReader::default();
        r.push(&bytes[..3]);
        assert_eq!(r.next().unwrap(), None);
        r.push(&bytes[3..bytes.len() - 1]);
        assert_eq!(r.next().unwrap(), None);
        r.push(&bytes[bytes.len() - 1..]);
        assert_eq!(r.next().unwrap(), Some(challenge()));
        assert_eq!(r.next().unwrap(), None);
    }

    #[test]
    fn two_frames_in_one_chunk() {
        let mut bytes = encode(&Msg::Ping { seq: 1 }).unwrap();
        bytes.extend(encode(&Msg::Pong { seq: 1 }).unwrap());
        let mut r = FrameReader::default();
        r.push(&bytes);
        assert_eq!(r.next().unwrap(), Some(Msg::Ping { seq: 1 }));
        assert_eq!(r.next().unwrap(), Some(Msg::Pong { seq: 1 }));
    }

    #[test]
    fn oversized_length_is_rejected_before_buffering() {
        let mut r = FrameReader::default();
        r.push(&((MAX_FRAME as u32) + 1).to_be_bytes());
        assert!(matches!(r.next(), Err(FrameError::TooLarge(_))));
    }

    #[test]
    fn garbage_body_is_an_error() {
        let mut data = 3u32.to_be_bytes().to_vec();
        data.extend_from_slice(b"{x}");
        assert!(matches!(decode(&data), Err(FrameError::Json(_))));
    }
}
