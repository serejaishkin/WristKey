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
