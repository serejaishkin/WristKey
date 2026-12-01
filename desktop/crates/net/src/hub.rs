//! Keeps the newest authenticated Wi-Fi link and runs challenge/response rounds on it.

use crate::exchange::{request_signature, ExchangeError};
use crate::identity::Identity;
use crate::pairing::Pairing;
use crate::ratelimit::RateLimiter;
use crate::tls::{BoxStream, Conn, WifiServer};
use std::net::SocketAddr;
use wristkey_core::transport::Msg;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

type ServerConn = Conn<BoxStream>;

pub struct LinkHub {
    current: Arc<Mutex<Option<ServerConn>>>,
    addr: Option<SocketAddr>,
}

impl LinkHub {
    /// A hub without a listener of its own; transports (RFCOMM, tests) push links with `offer`.
    pub fn new() -> Self {
        Self { current: Arc::new(Mutex::new(None)), addr: None }
    }

    /// Replace the current link with a newer authenticated one.
    pub async fn offer(&self, conn: ServerConn) {
        *self.current.lock().await = Some(conn);
    }

    /// Bind and start accepting. `allow` = already-paired certificate fingerprints; a paired
    /// connection replaces the previous link (the watch reconnects after a drop). An unpaired
    /// one may only send `Msg::Pair` while `pairing` is open; on success `on_paired(fp, name)`
    /// is called (persist the peer) and the connection is closed -- the watch reconnects paired.
    pub async fn start(
        bind: &str,
        id: &Identity,
        allow: Arc<dyn Fn(&str) -> bool + Send + Sync>,
        pairing: Arc<Pairing>,
        on_paired: Arc<dyn Fn(&str, &str) + Send + Sync>,
    ) -> Result<Self, crate::tls::NetError> {
        let server = WifiServer::bind(bind, id, allow).await?;
        let addr = server.local_addr();
        let server_fp = id.fingerprint.clone();
        let current: Arc<Mutex<Option<ServerConn>>> = Arc::new(Mutex::new(None));
        let slot = current.clone();
        tokio::spawn(async move {
            let mut limiter = RateLimiter::new(20, Duration::from_secs(10));
            loop {
                match server.accept().await {
                    Ok((conn, true)) => {
                        if limiter.allow(conn.peer_fingerprint()) {
                            *slot.lock().await = Some(conn.boxed());
                        }
                    }
                    Ok((mut conn, false)) => {
                        // Unpaired: only a pairing attempt inside an open window is served.
                        if !pairing.active() || !limiter.allow(conn.peer_fingerprint()) { continue; }
                        let (pairing, on_paired, server_fp) = (pairing.clone(), on_paired.clone(), server_fp.clone());
                        tokio::spawn(async move {
                            let first = tokio::time::timeout(Duration::from_secs(10), conn.recv()).await;
                            let Ok(Ok(Msg::Pair { name, proof })) = first else { return };
                            let client_fp = conn.peer_fingerprint().to_string();
                            match pairing.verify(&client_fp, &server_fp, &proof) {
                                Ok(reply) => {
                                    on_paired(&client_fp, &name);
                                    let _ = conn.send(&Msg::PairResult { ok: true, proof: reply, reason: String::new() }).await;
                                }
                                Err(why) => {
                                    let _ = conn.send(&Msg::PairResult { ok: false, proof: String::new(), reason: why.into() }).await;
                                }
                            }
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await, // drop, keep listening
                }
            }
        });
        Ok(Self { current, addr: Some(addr) })
    }

    pub fn local_addr(&self) -> SocketAddr { self.addr.expect("hub has no TCP listener") }

    pub async fn connected(&self) -> bool { self.current.lock().await.is_some() }

    /// Run one round on the current link. `Err(Link)` drops the link so the caller can fall
    /// back to another transport; `None` means no watch is connected over Wi-Fi.
    pub async fn request(
        &self,
        request_id: &str,
        challenge: &[u8],
        timeout: Duration,
    ) -> Option<Result<Vec<u8>, ExchangeError>> {
        let mut guard = self.current.lock().await;
        let conn = guard.as_mut()?;
        let res = request_signature(conn, request_id, challenge, timeout).await;
        if matches!(res, Err(ExchangeError::Link(_))) {
            *guard = None;
        }
        Some(res)
    }
}

impl Default for LinkHub {
    fn default() -> Self { Self::new() }
}
