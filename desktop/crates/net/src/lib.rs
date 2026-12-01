//! Wi-Fi transport: mutual TLS over TCP carrying `wristkey_core::transport` frames.
//!
//! Design follows Portal-Windows `TlsUnlockService.cs` / `CertificateService.cs` (GPL-3.0, see
//! NOTICE-PORTAL.md): both sides use self-signed certificates and trust is decided by the
//! SHA-256 fingerprint pinned at pairing time, not by a CA chain. Every unlock request still
//! carries WristKey's ECDSA challenge/response on top of this link.

pub mod discovery;
mod exchange;
mod hub;
mod identity;
mod pairing;
mod peers;
mod ratelimit;
mod tls;

pub use exchange::{request_signature, ExchangeError};
pub use hub::LinkHub;
pub use identity::{fingerprint_of, Identity};
pub use peers::{Peer, PeerStore};
pub use pairing::{proof_for, Pairing, PAIRING_TTL};
pub use ratelimit::RateLimiter;
pub use tls::{connect, connect_unpinned, AsyncStream, BoxStream, Conn, NetError, WifiServer};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wristkey_core::transport::Msg;

    fn allow_only(fp: String) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
        Arc::new(move |f: &str| f == fp)
    }

    #[tokio::test]
    async fn pinned_client_exchanges_frames() {
        let server_id = Identity::generate("wristkey-pc").unwrap();
        let client_id = Identity::generate("watch-1").unwrap();
        let server = WifiServer::bind("127.0.0.1:0", &server_id, allow_only(client_id.fingerprint.clone())).await.unwrap();
        let addr = server.local_addr();

        let srv = tokio::spawn(async move {
            let (mut conn, trusted) = server.accept().await.unwrap();
            assert!(trusted);
            let msg = conn.recv().await.unwrap();
            assert_eq!(msg, Msg::Ping { seq: 7 });
            conn.send(&Msg::Pong { seq: 7 }).await.unwrap();
            conn.peer_fingerprint().to_string()
        });

        let mut c = connect(&addr.to_string(), &client_id, &server_id.fingerprint).await.unwrap();
        c.send(&Msg::Ping { seq: 7 }).await.unwrap();
        assert_eq!(c.recv().await.unwrap(), Msg::Pong { seq: 7 });
        assert_eq!(srv.await.unwrap(), client_id.fingerprint);
    }

    #[tokio::test]
    async fn unknown_client_is_flagged_untrusted() {
        let server_id = Identity::generate("wristkey-pc").unwrap();
        let stranger = Identity::generate("stranger").unwrap();
        let known = Identity::generate("watch-1").unwrap();
        let server = WifiServer::bind("127.0.0.1:0", &server_id, allow_only(known.fingerprint.clone())).await.unwrap();
        let addr = server.local_addr();
        let srv = tokio::spawn(async move { server.accept().await.map(|(_, t)| t) });
        let _c = connect(&addr.to_string(), &stranger, &server_id.fingerprint).await.unwrap();
        assert!(!srv.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn client_refuses_wrong_server_fingerprint() {
        let server_id = Identity::generate("wristkey-pc").unwrap();
        let client_id = Identity::generate("watch-1").unwrap();
        let impostor_fp = Identity::generate("other").unwrap().fingerprint;
        let server = WifiServer::bind("127.0.0.1:0", &server_id, allow_only(client_id.fingerprint.clone())).await.unwrap();
        let addr = server.local_addr();
        tokio::spawn(async move { let _ = server.accept().await; });
        assert!(connect(&addr.to_string(), &client_id, &impostor_fp).await.is_err());
    }

    #[test]
    fn rate_limiter_blocks_after_burst() {
        let mut rl = RateLimiter::new(3, std::time::Duration::from_secs(10));
        let t0 = std::time::Instant::now();
        assert!(rl.allow_at("1.2.3.4", t0));
        assert!(rl.allow_at("1.2.3.4", t0));
        assert!(rl.allow_at("1.2.3.4", t0));
        assert!(!rl.allow_at("1.2.3.4", t0));
        assert!(rl.allow_at("5.6.7.8", t0));
        assert!(rl.allow_at("1.2.3.4", t0 + std::time::Duration::from_secs(11)));
    }

    async fn pair() -> (Conn<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>, Conn<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>) {
        let server_id = Identity::generate("wristkey-pc").unwrap();
        let client_id = Identity::generate("watch-1").unwrap();
        let server = WifiServer::bind("127.0.0.1:0", &server_id, allow_only(client_id.fingerprint.clone())).await.unwrap();
        let addr = server.local_addr();
        let acc = tokio::spawn(async move { server.accept().await.unwrap().0 });
        let c = connect(&addr.to_string(), &client_id, &server_id.fingerprint).await.unwrap();
        (acc.await.unwrap(), c)
    }

    #[tokio::test]
    async fn exchange_returns_matching_signature_and_ignores_stale() {
        let (mut pc, mut watch) = pair().await;
        let watch_task = tokio::spawn(async move {
            let Msg::Challenge { request_id, .. } = watch.recv().await.unwrap() else { panic!() };
            // a stale answer to an older request first, then the real one
            watch.send(&Msg::Response { request_id: "old".into(), signature_b64: "AAAA".into() }).await.unwrap();
            watch.send(&Msg::Response { request_id, signature_b64: "AQID".into() }).await.unwrap();
        });
        let sig = request_signature(&mut pc, "r1", &[9, 9], std::time::Duration::from_secs(2)).await.unwrap();
        assert_eq!(sig, vec![1, 2, 3]);
        watch_task.await.unwrap();
    }

    #[tokio::test]
    async fn exchange_reports_reject() {
        let (mut pc, mut watch) = pair().await;
        tokio::spawn(async move {
            let Msg::Challenge { request_id, .. } = watch.recv().await.unwrap() else { panic!() };
            watch.send(&Msg::Reject { request_id, reason: "not on wrist".into() }).await.unwrap();
        });
        let err = request_signature(&mut pc, "r2", &[1], std::time::Duration::from_secs(2)).await.unwrap_err();
        assert_eq!(err, ExchangeError::Rejected("not on wrist".into()));
    }

    #[tokio::test]
    async fn exchange_times_out_and_sends_cancel() {
        let (mut pc, mut watch) = pair().await;
        let watch_task = tokio::spawn(async move {
            let _ = watch.recv().await.unwrap(); // challenge
            matches!(watch.recv().await.unwrap(), Msg::Cancel { .. })
        });
        let err = request_signature(&mut pc, "r3", &[1], std::time::Duration::from_millis(200)).await.unwrap_err();
        assert_eq!(err, ExchangeError::Timeout);
        assert!(watch_task.await.unwrap());
    }

    #[tokio::test]
    async fn hub_serves_requests_and_reports_absence() {
        let server_id = Identity::generate("wristkey-pc").unwrap();
        let client_id = Identity::generate("watch-1").unwrap();
        let hub = LinkHub::start("127.0.0.1:0", &server_id, allow_only(client_id.fingerprint.clone()), Arc::new(Pairing::new()), Arc::new(|_: &str, _: &str| {})).await.unwrap();
        assert!(hub.request("x", &[1], std::time::Duration::from_millis(50)).await.is_none());

        let mut watch = connect(&hub.local_addr().to_string(), &client_id, &server_id.fingerprint).await.unwrap();
        for _ in 0..50 { if hub.connected().await { break; } tokio::time::sleep(std::time::Duration::from_millis(20)).await; }
        let w = tokio::spawn(async move {
            let Msg::Challenge { request_id, .. } = watch.recv().await.unwrap() else { panic!() };
            watch.send(&Msg::Response { request_id, signature_b64: "AQID".into() }).await.unwrap();
            watch
        });
        let sig = hub.request("r1", &[7], std::time::Duration::from_secs(2)).await.unwrap().unwrap();
        assert_eq!(sig, vec![1, 2, 3]);
        drop(w.await.unwrap());
    }

    #[tokio::test]
    async fn hub_accepts_any_stream_via_offer() {
        let hub = LinkHub::new();
        let (pc_side, watch_side) = tokio::io::duplex(4096);
        hub.offer(Conn::from_stream(pc_side, "AA:BB:CC:DD:EE:FF").boxed()).await;
        let mut watch = Conn::from_stream(watch_side, "pc");
        let w = tokio::spawn(async move {
            let Msg::Challenge { request_id, .. } = watch.recv().await.unwrap() else { panic!() };
            watch.send(&Msg::Response { request_id, signature_b64: "BAU=".into() }).await.unwrap();
        });
        let sig = hub.request("q", &[1], std::time::Duration::from_secs(2)).await.unwrap().unwrap();
        assert_eq!(sig, vec![4, 5]);
        w.await.unwrap();
    }

    // ---- pairing flow through the hub ----
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    struct Rig { hub: LinkHub, pairing: Arc<Pairing>, peers: Arc<StdMutex<Vec<(String, String)>>>, server_id: Identity, addr: String }

    async fn rig() -> Rig {
        let server_id = Identity::generate("wristkey-pc").unwrap();
        let pairing = Arc::new(Pairing::new());
        let peers: Arc<StdMutex<Vec<(String, String)>>> = Arc::new(StdMutex::new(Vec::new()));
        let p2 = peers.clone();
        let p3 = peers.clone();
        let allow: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(move |fp: &str| p2.lock().unwrap().iter().any(|(f, _)| f == fp));
        let on_paired: Arc<dyn Fn(&str, &str) + Send + Sync> = Arc::new(move |fp: &str, n: &str| p3.lock().unwrap().push((fp.into(), n.into())));
        let hub = LinkHub::start("127.0.0.1:0", &server_id, allow, pairing.clone(), on_paired).await.unwrap();
        let addr = hub.local_addr().to_string();
        Rig { hub, pairing, peers, server_id, addr }
    }

    async fn try_pair(r: &Rig, watch: &Identity, code: &str) -> Msg {
        let (mut c, server_fp) = connect_unpinned(&r.addr, watch).await.unwrap();
        let proof = proof_for(b'c', code, &watch.fingerprint, &server_fp);
        c.send(&Msg::Pair { name: "My watch".into(), proof }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), c.recv()).await.unwrap().unwrap_or(Msg::Pong { seq: 0 })
    }

    #[tokio::test]
    async fn pairing_with_right_code_adds_peer_and_then_link_works() {
        let r = rig().await;
        let watch = Identity::generate("watch-1").unwrap();
        let code = r.pairing.start(Duration::from_secs(30));
        let Msg::PairResult { ok, proof, .. } = try_pair(&r, &watch, &code).await else { panic!() };
        assert!(ok);
        assert_eq!(proof, proof_for(b's', &code, &watch.fingerprint, &r.server_id.fingerprint));
        assert_eq!(r.peers.lock().unwrap().len(), 1);
        assert!(!r.pairing.active(), "window closes after success");

        // reconnect as a paired device: becomes the live link
        let mut c = connect(&r.addr, &watch, &r.server_id.fingerprint).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(r.hub.connected().await);
        let hub_req = tokio::spawn({
            let hub = std::sync::Arc::new(r.hub);
            async move { hub.request("q1", &[1, 2, 3], Duration::from_secs(2)).await }
        });
        let Msg::Challenge { request_id, .. } = c.recv().await.unwrap() else { panic!() };
        c.send(&Msg::Response { request_id, signature_b64: "AQID".into() }).await.unwrap();
        assert_eq!(hub_req.await.unwrap().unwrap().unwrap(), vec![1, 2, 3]);
    }

    #[tokio::test]
    async fn wrong_code_is_refused_and_does_not_pair() {
        let r = rig().await;
        let watch = Identity::generate("watch-1").unwrap();
        r.pairing.start(Duration::from_secs(30));
        let Msg::PairResult { ok, .. } = try_pair(&r, &watch, "000000x").await else { panic!() };
        assert!(!ok);
        assert!(r.peers.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unpaired_client_without_open_window_gets_nothing() {
        let r = rig().await;
        let watch = Identity::generate("watch-1").unwrap();
        let (mut c, server_fp) = connect_unpinned(&r.addr, &watch).await.unwrap();
        let _ = c.send(&Msg::Pair { name: "x".into(), proof: proof_for(b'c', "123456", &watch.fingerprint, &server_fp) }).await;
        let res = tokio::time::timeout(Duration::from_secs(2), c.recv()).await;
        assert!(!matches!(res, Ok(Ok(Msg::PairResult { ok: true, .. }))));
        assert!(r.peers.lock().unwrap().is_empty());
        assert!(!r.hub.connected().await);
    }

    #[test]
    fn pairing_window_closes_after_too_many_wrong_codes() {
        let p = Pairing::new();
        let code = p.start(Duration::from_secs(30));
        for _ in 0..5 { assert!(p.verify("c", "s", "bad").is_err()); }
        assert!(!p.active());
        assert!(p.verify("c", "s", &proof_for(b'c', &code, "c", "s")).is_err());
    }
}
