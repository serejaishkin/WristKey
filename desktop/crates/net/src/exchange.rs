//! One challenge/response round over any framed link (Wi-Fi mTLS now, RFCOMM next).
//! Behaviour taken from Portal-Windows' host-initiated flow (`PortalWinTile.cs`,
//! `BluetoothUnlockService.cs`, GPL-3.0, see NOTICE-PORTAL.md): responses are matched by
//! request id, stale tails from an earlier request are ignored, and a timeout sends `cancel`.

use crate::tls::{Conn, NetError};
use base64::Engine;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use wristkey_core::transport::Msg;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ExchangeError {
    #[error("timed out waiting for the watch")]
    Timeout,
    #[error("watch refused: {0}")]
    Rejected(String),
    #[error("link error: {0}")]
    Link(String),
    #[error("bad signature encoding")]
    BadSignature,
}

/// Send `challenge` and wait up to `timeout` for the matching signature (raw bytes).
pub async fn request_signature<S>(
    conn: &mut Conn<S>,
    request_id: &str,
    challenge: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, ExchangeError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let b64 = base64::engine::general_purpose::STANDARD;
    conn.send(&Msg::Challenge { request_id: request_id.into(), challenge_b64: b64.encode(challenge) })
        .await
        .map_err(|e| ExchangeError::Link(e.to_string()))?;

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let msg = match tokio::time::timeout(left, conn.recv()).await {
            Err(_) => {
                let _ = conn.send(&Msg::Cancel { request_id: request_id.into() }).await;
                return Err(ExchangeError::Timeout);
            }
            Ok(Err(NetError::Closed)) => return Err(ExchangeError::Link("connection closed".into())),
            Ok(Err(e)) => return Err(ExchangeError::Link(e.to_string())),
            Ok(Ok(m)) => m,
        };
        match msg {
            Msg::Response { request_id: id, signature_b64 } if id == request_id => {
                return b64.decode(signature_b64).map_err(|_| ExchangeError::BadSignature);
            }
            Msg::Reject { request_id: id, reason } if id == request_id => return Err(ExchangeError::Rejected(reason)),
            Msg::Ping { seq } => {
                let _ = conn.send(&Msg::Pong { seq }).await;
            }
            _ => {} // stale response / other request / state hint: ignore
        }
    }
}
