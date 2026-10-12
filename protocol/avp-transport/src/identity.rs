//! Device and server identities.
//!
//! Every AVP endpoint has an Ed25519 key. The key is wrapped in a self-signed
//! X.509 certificate only because TLS 1.3 transports public keys that way; the
//! certificate contents other than the public key are ignored. Peers are
//! identified by the **pin**: SHA-256 of the DER-encoded SubjectPublicKeyInfo
//! (the same construction as HPKP / RFC 7469 pins).

use std::fmt;

use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use ring::digest;
use ring::rand::SecureRandom;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use thiserror::Error;
use x509_parser::prelude::{FromDer, X509Certificate};
use zeroize::{Zeroize, Zeroizing};

/// SHA-256 of a SubjectPublicKeyInfo.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyPin(pub [u8; 32]);

impl KeyPin {
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 64 || !s.is_ascii() {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
            let hex = std::str::from_utf8(chunk).ok()?;
            out[i] = u8::from_str_radix(hex, 16).ok()?;
        }
        Some(KeyPin(out))
    }

    /// Constant-time comparison (pins are not secret, but this avoids any
    /// timing side channel debate in verifiers).
    pub fn ct_eq(&self, other: &KeyPin) -> bool {
        use subtle::ConstantTimeEq;
        self.0.ct_eq(&other.0).into()
    }
}

impl fmt::Debug for KeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyPin({})", &self.to_hex()[..16])
    }
}

impl fmt::Display for KeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("invalid key material: {0}")]
    Key(String),
    #[error("certificate generation failed: {0}")]
    Cert(String),
    #[error("certificate could not be parsed")]
    BadCertificate,
}

/// RFC 8410 PKCS#8 v1 prefix for an Ed25519 private key; followed by the
/// 32-byte seed.
const ED25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// RFC 8410 SubjectPublicKeyInfo prefix for Ed25519; followed by the 32-byte key.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Pin of an Ed25519 public key (no certificate needed).
pub fn ed25519_pin(public_key: &[u8; 32]) -> KeyPin {
    let mut spki = Vec::with_capacity(44);
    spki.extend_from_slice(&ED25519_SPKI_PREFIX);
    spki.extend_from_slice(public_key);
    KeyPin(
        digest::digest(&digest::SHA256, &spki)
            .as_ref()
            .try_into()
            .unwrap(),
    )
}

/// Pin of the public key inside a DER certificate.
pub fn cert_pin(cert: &CertificateDer<'_>) -> Result<KeyPin, IdentityError> {
    let (rest, parsed) =
        X509Certificate::from_der(cert.as_ref()).map_err(|_| IdentityError::BadCertificate)?;
    if !rest.is_empty() {
        return Err(IdentityError::BadCertificate);
    }
    let spki = parsed.tbs_certificate.subject_pki.raw;
    Ok(KeyPin(
        digest::digest(&digest::SHA256, spki)
            .as_ref()
            .try_into()
            .unwrap(),
    ))
}

/// An Ed25519 key with its self-signed certificate, ready for rustls.
pub struct Identity {
    seed: Zeroizing<[u8; 32]>,
    public_key: [u8; 32],
    cert: CertificateDer<'static>,
}

impl Identity {
    /// Generates a fresh random identity.
    pub fn generate() -> Result<Self, IdentityError> {
        let mut seed = [0u8; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| IdentityError::Key("RNG failure".into()))?;
        let id = Self::from_seed(&seed, "aethervpn");
        seed.zeroize();
        id
    }

    /// Re-creates an identity from a stored 32-byte Ed25519 seed. A new
    /// certificate is generated each time; only the key matters for pinning.
    pub fn from_seed(seed: &[u8; 32], common_name: &str) -> Result<Self, IdentityError> {
        let pkcs8 = pkcs8_from_seed(seed);
        let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(pkcs8.as_slice()),
            &PKCS_ED25519,
        )
        .map_err(|e| IdentityError::Key(e.to_string()))?;
        let public_key: [u8; 32] = key_pair
            .public_key_raw()
            .try_into()
            .map_err(|_| IdentityError::Key("unexpected public key size".into()))?;
        let params = CertificateParams::new(vec![common_name.to_string()])
            .map_err(|e| IdentityError::Cert(e.to_string()))?;
        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| IdentityError::Cert(e.to_string()))?;
        Ok(Identity {
            seed: Zeroizing::new(*seed),
            public_key,
            cert: cert.der().clone(),
        })
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public_key
    }

    pub fn pin(&self) -> KeyPin {
        ed25519_pin(&self.public_key)
    }

    pub fn cert(&self) -> CertificateDer<'static> {
        self.cert.clone()
    }

    pub(crate) fn private_key_der(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8_from_seed(&self.seed)))
    }

    /// The 32-byte seed, for persisting. Handle as a secret.
    pub fn seed(&self) -> Zeroizing<[u8; 32]> {
        self.seed.clone()
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("pin", &self.pin())
            .finish_non_exhaustive()
    }
}

fn pkcs8_from_seed(seed: &[u8; 32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(48);
    v.extend_from_slice(&ED25519_PKCS8_PREFIX);
    v.extend_from_slice(seed);
    v
}

// Note: rustls/rcgen copy the PKCS#8 bytes into their own key objects; those
// copies live as long as the TLS configuration (process lifetime for a node).

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_from_cert_matches_pin_from_key() {
        let id = Identity::generate().unwrap();
        assert_eq!(cert_pin(&id.cert()).unwrap(), id.pin());
    }

    #[test]
    fn seed_is_deterministic_for_key_but_not_cert() {
        let seed = [42u8; 32];
        let a = Identity::from_seed(&seed, "a").unwrap();
        let b = Identity::from_seed(&seed, "b").unwrap();
        assert_eq!(a.pin(), b.pin());
        assert_eq!(a.public_key(), b.public_key());
        assert_ne!(a.cert().as_ref(), b.cert().as_ref());
    }

    #[test]
    fn hex_roundtrip_and_validation() {
        let p = Identity::generate().unwrap().pin();
        assert_eq!(KeyPin::from_hex(&p.to_hex()), Some(p));
        assert_eq!(KeyPin::from_hex("zz"), None);
        assert_eq!(KeyPin::from_hex(&"g".repeat(64)), None);
        assert_eq!(KeyPin::from_hex(&"é".repeat(32)), None);
    }

    #[test]
    fn garbage_cert_is_rejected() {
        assert!(cert_pin(&CertificateDer::from(vec![0x30, 0x03, 0x01, 0x01, 0xff])).is_err());
    }
}
