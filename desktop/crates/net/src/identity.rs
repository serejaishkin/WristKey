use sha2::{Digest, Sha256};

/// A self-signed certificate + private key and its SHA-256 fingerprint (hex, lowercase).
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

impl Identity {
    pub fn generate(common_name: &str) -> Result<Self, rcgen::Error> {
        let key = rcgen::KeyPair::generate()?; // ECDSA P-256
        let mut params = rcgen::CertificateParams::new(vec![common_name.to_string()])?;
        params.distinguished_name.push(rcgen::DnType::CommonName, common_name);
        let cert = params.self_signed(&key)?;
        let cert_der = cert.der().to_vec();
        let fingerprint = fingerprint_of(&cert_der);
        Ok(Self { cert_der, key_der: key.serialize_der(), fingerprint })
    }
}

pub fn fingerprint_of(cert_der: &[u8]) -> String {
    hex::encode(Sha256::digest(cert_der))
}

impl Identity {
    /// Load `wifi_cert.der` / `wifi_key.der` from `dir`, creating them on first use.
    pub fn load_or_create(dir: &std::path::Path, common_name: &str) -> std::io::Result<Self> {
        let (c, k) = (dir.join("wifi_cert.der"), dir.join("wifi_key.der"));
        if let (Ok(cert_der), Ok(key_der)) = (std::fs::read(&c), std::fs::read(&k)) {
            let fingerprint = fingerprint_of(&cert_der);
            return Ok(Self { cert_der, key_der, fingerprint });
        }
        let id = Self::generate(common_name).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        std::fs::create_dir_all(dir)?;
        std::fs::write(&c, &id.cert_der)?;
        std::fs::write(&k, &id.key_der)?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn load_or_create_is_stable() {
        let dir = std::env::temp_dir().join(format!("wk-net-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = Identity::load_or_create(&dir, "pc").unwrap();
        let b = Identity::load_or_create(&dir, "pc").unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
