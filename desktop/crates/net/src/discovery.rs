//! LAN discovery so the watch does not need an IP typed in (Portal-Windows advertises over
//! mDNS; this is the dependency-free equivalent): the watch broadcasts `WRISTKEY-DISCOVER?` to the
//! server's UDP port, the PC answers `WRISTKEY-PC <tcp-port> <name>` to the sender. No secrets are
//! exchanged -- anyone on the LAN can learn that a WristKey PC exists, nothing more.

use tokio::net::UdpSocket;

pub const DISCOVER_REQUEST: &[u8] = b"WRISTKEY-DISCOVER?";

/// Answer discovery probes on UDP `port` forever.
pub async fn serve(bind: &str, tcp_port: u16, name: String) -> std::io::Result<()> {
    let sock = UdpSocket::bind(bind).await?;
    let reply = format!("WRISTKEY-PC {} {}", tcp_port, name);
    let mut buf = [0u8; 64];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf).await else { continue };
        if &buf[..n] == DISCOVER_REQUEST {
            let _ = sock.send_to(reply.as_bytes(), from).await;
        }
    }
}

/// Parse a reply into (tcp_port, name).
pub fn parse_reply(data: &[u8]) -> Option<(u16, String)> {
    let s = std::str::from_utf8(data).ok()?;
    let rest = s.strip_prefix("WRISTKEY-PC ")?;
    let (port, name) = rest.split_once(' ').unwrap_or((rest, ""));
    Some((port.parse().ok()?, name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn probe_gets_port_and_name() {
        // find a free UDP port, then serve on it
        let probe = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let tmp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = tmp.local_addr().unwrap();
        drop(tmp);
        tokio::spawn(serve(Box::leak(addr.to_string().into_boxed_str()), 29170, "DESKTOP-1".into()));
        tokio::time::sleep(Duration::from_millis(100)).await;
        probe.send_to(DISCOVER_REQUEST, addr).await.unwrap();
        let mut buf = [0u8; 64];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), probe.recv_from(&mut buf)).await.unwrap().unwrap();
        assert_eq!(parse_reply(&buf[..n]), Some((29170, "DESKTOP-1".to_string())));
        probe.send_to(b"hello", addr).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), probe.recv_from(&mut buf)).await.is_err());
    }

    #[test]
    fn parse_rejects_garbage() {
        assert_eq!(parse_reply(b"nope"), None);
        assert_eq!(parse_reply(b"WRISTKEY-PC x y"), None);
    }
}
