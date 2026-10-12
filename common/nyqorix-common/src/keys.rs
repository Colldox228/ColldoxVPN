//! WireGuard key generation (Curve25519, as produced by `wg genkey`).

use crate::secret::{Key32, Secret32};

/// Generates a WireGuard private key (clamped Curve25519 scalar).
pub fn wg_generate_private() -> Secret32 {
    let mut s = Secret32::random();
    let mut b = *s.expose();
    b[0] &= 248;
    b[31] &= 127;
    b[31] |= 64;
    s = Secret32::new(b);
    zeroize::Zeroize::zeroize(&mut b);
    s
}

/// Public key for a WireGuard private key (`wg pubkey`).
pub fn wg_public_key(private: &Secret32) -> Key32 {
    let secret = x25519_dalek::StaticSecret::from(*private.expose());
    Key32(*x25519_dalek::PublicKey::from(&secret).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_wireguard_test_vector() {
        // RFC 7748 §6.1 Alice's key pair.
        let sk = Secret32::from_base64("dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXf7pR25LCo=").unwrap();
        assert_eq!(
            wg_public_key(&sk).to_base64(),
            "hSDwCYkwp1R0i33ctD73Wg2/Og0mOBr066SpjqqbTmo="
        );
    }

    #[test]
    fn generated_keys_are_clamped() {
        let k = wg_generate_private();
        assert_eq!(k.expose()[0] & 7, 0);
        assert_eq!(k.expose()[31] & 0xc0, 0x40);
    }
}
