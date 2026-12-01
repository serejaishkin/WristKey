//! Pairing window (Portal-Windows `NetworkPairingService`: a short code shown on the PC, a
//! rate-limited `/pair` request, the device's certificate is stored on success; GPL-3.0, see
//! NOTICE-PORTAL.md). The code is never sent: both sides send a hash of it bound to the two
//! certificate fingerprints, so a man in the middle without the code cannot pair or be paired.

use rand::Rng;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const PAIRING_TTL: Duration = Duration::from_secs(120);
const MAX_ATTEMPTS: u32 = 5;

struct Window { code: String, until: Instant, attempts: u32 }

#[derive(Default)]
pub struct Pairing { inner: Mutex<Option<Window>> }

impl Pairing {
    pub fn new() -> Self { Self::default() }

    /// Open a window and return the 6-digit code to show to the user.
    pub fn start(&self, ttl: Duration) -> String {
        let code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32));
        *self.inner.lock().unwrap() = Some(Window { code: code.clone(), until: Instant::now() + ttl, attempts: 0 });
        code
    }

    pub fn stop(&self) { *self.inner.lock().unwrap() = None; }

    /// Seconds left in the open window (0 = closed).
    pub fn remaining_secs(&self) -> u64 {
        match &*self.inner.lock().unwrap() {
            Some(w) => w.until.saturating_duration_since(Instant::now()).as_secs(),
            None => 0,
        }
    }

    /// The code of the open window (shown on the PC only; never sent over the network).
    pub fn current_code(&self) -> Option<String> {
        match &*self.inner.lock().unwrap() {
            Some(w) if Instant::now() < w.until => Some(w.code.clone()),
            _ => None,
        }
    }

    pub fn active(&self) -> bool { self.remaining_secs() > 0 }

    /// Check a client's proof. One window allows `MAX_ATTEMPTS` tries and closes after a success.
    /// Returns the server's proof on success.
    pub fn verify(&self, client_fp: &str, server_fp: &str, proof: &str) -> Result<String, &'static str> {
        let mut g = self.inner.lock().unwrap();
        let w = g.as_mut().ok_or("pairing is not active")?;
        if Instant::now() >= w.until { *g = None; return Err("pairing window expired"); }
        w.attempts += 1;
        let ok = constant_eq(proof_for(b'c', &w.code, client_fp, server_fp).as_bytes(), proof.as_bytes());
        if ok {
            let reply = proof_for(b's', &w.code, client_fp, server_fp);
            *g = None;
            Ok(reply)
        } else {
            if w.attempts >= MAX_ATTEMPTS { *g = None; return Err("too many wrong codes"); }
            Err("wrong code")
        }
    }
}

/// `role` is b'c' (client proof) or b's' (server proof); fields are length-prefixed.
pub fn proof_for(role: u8, code: &str, client_fp: &str, server_fp: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"wristkey-pair-v1");
    h.update([role]);
    for f in [code, client_fp, server_fp] {
        h.update((f.len() as u32).to_be_bytes());
        h.update(f.as_bytes());
    }
    hex::encode(h.finalize())
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false; }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
