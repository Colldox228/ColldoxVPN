//! Secrets that cannot leak into logs.
//!
//! [`Secret32`] serialises as base64 (profiles and config files need the
//! value), but its `Debug`/`Display` never print it, so `tracing` and panics
//! cannot leak it. Memory is wiped on drop.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct Secret32([u8; 32]);

impl Secret32 {
    pub fn new(bytes: [u8; 32]) -> Self {
        Secret32(bytes)
    }

    pub fn random() -> Self {
        let mut b = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b)
            .expect("system RNG");
        Secret32(b)
    }

    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }

    pub fn from_base64(s: &str) -> Option<Self> {
        let v = STANDARD.decode(s.trim()).ok()?;
        let arr: [u8; 32] = v.as_slice().try_into().ok()?;
        Some(Secret32(arr))
    }
}

impl fmt::Debug for Secret32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret32(<redacted>)")
    }
}

impl Serialize for Secret32 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for Secret32 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = zeroize::Zeroizing::new(String::deserialize(d)?);
        Secret32::from_base64(&s)
            .ok_or_else(|| serde::de::Error::custom("expected base64 of 32 bytes"))
    }
}

/// A 32-byte public value (WireGuard public key) in base64.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key32(pub [u8; 32]);

impl Key32 {
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }
    pub fn from_base64(s: &str) -> Option<Self> {
        let v = STANDARD.decode(s.trim()).ok()?;
        Some(Key32(v.as_slice().try_into().ok()?))
    }
}

impl fmt::Debug for Key32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Key32({})", self.to_base64())
    }
}

impl fmt::Display for Key32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64())
    }
}

impl Serialize for Key32 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for Key32 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Key32::from_base64(&s)
            .ok_or_else(|| serde::de::Error::custom("expected base64 of 32 bytes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_secret() {
        let s = Secret32::new([0xab; 32]);
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("ab") && !dbg.contains(&s.to_base64()));
        assert_eq!(dbg, "Secret32(<redacted>)");
    }

    #[test]
    fn serde_roundtrip() {
        let s = Secret32::random();
        let j = serde_json::to_string(&s).unwrap();
        let back: Secret32 = serde_json::from_str(&j).unwrap();
        assert_eq!(s, back);
        assert!(serde_json::from_str::<Secret32>("\"AAAA\"").is_err());
    }
}
