//! Paired Wi-Fi devices (Portal-Windows keeps a device list with their certificates; this is the
//! same idea): fingerprint + display name, stored as JSON next to the PC's own certificate.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub fingerprint: String,
    pub name: String,
    pub added_unix: u64,
}

pub struct PeerStore {
    path: PathBuf,
    peers: Mutex<Vec<Peer>>,
}

impl PeerStore {
    /// Load `path` (missing or unreadable = empty list).
    pub fn open(path: PathBuf) -> Self {
        let peers = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path, peers: Mutex::new(peers) }
    }

    pub fn list(&self) -> Vec<Peer> { self.peers.lock().unwrap().clone() }

    pub fn contains(&self, fingerprint: &str) -> bool {
        self.peers.lock().unwrap().iter().any(|p| p.fingerprint.eq_ignore_ascii_case(fingerprint))
    }

    /// Add (or rename) a device and persist.
    pub fn add(&self, fingerprint: &str, name: &str) {
        let mut g = self.peers.lock().unwrap();
        let name: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
        if let Some(p) = g.iter_mut().find(|p| p.fingerprint.eq_ignore_ascii_case(fingerprint)) {
            p.name = name;
        } else {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            g.push(Peer { fingerprint: fingerprint.to_lowercase(), name, added_unix: now });
        }
        self.save(&g);
    }

    /// Returns true if something was removed.
    pub fn remove(&self, fingerprint: &str) -> bool {
        let mut g = self.peers.lock().unwrap();
        let before = g.len();
        g.retain(|p| !p.fingerprint.eq_ignore_ascii_case(fingerprint));
        let removed = g.len() != before;
        if removed { self.save(&g); }
        removed
    }

    fn save(&self, peers: &[Peer]) {
        if let Some(dir) = self.path.parent() { let _ = std::fs::create_dir_all(dir); }
        if let Ok(json) = serde_json::to_vec_pretty(peers) { let _ = std::fs::write(&self.path, json); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_list_rename_remove_persist() {
        let dir = std::env::temp_dir().join(format!("wk-peers-{}", std::process::id()));
        let path = dir.join("wifi_peers.json");
        let _ = std::fs::remove_file(&path);
        let s = PeerStore::open(path.clone());
        assert!(!s.contains("AB12"));
        s.add("AB12", "Watch\n1");
        s.add("ab12", "Watch 2");
        assert_eq!(s.list().len(), 1);
        assert!(s.contains("ab12"));
        assert_eq!(s.list()[0].name, "Watch 2");
        let again = PeerStore::open(path.clone());
        assert_eq!(again.list(), s.list());
        assert!(again.remove("AB12"));
        assert!(!again.remove("AB12"));
        assert!(PeerStore::open(path).list().is_empty());
    }
}
