//! TLS 1.3 configuration for AVP: key pinning on both sides.
//!
//! * The client accepts the server only if the SHA-256 of the server's public
//!   key equals one of the pins from the device profile. Several pins allow
//!   rotating the server key without breaking existing profiles.
//! * The server requires a client certificate and lets the TLS layer verify
//!   the CertificateVerify signature (proof of possession of the device key).
//!   Whether that key is authorised is decided right after the handshake by the
//!   [`crate::server::DeviceRegistry`], so the client gets a precise error code.
//! * TLS 1.3 only, no session tickets, no 0-RTT, no SNI.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use avp_proto::consts::ALPN_AVP1;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, CryptoProvider};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

use crate::identity::{cert_pin, Identity, KeyPin};

pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Verifies the server by public-key pin. Records a pin mismatch so the
/// client can report "server identity changed" instead of a generic error.
#[derive(Debug)]
pub struct PinnedServerVerifier {
    pins: Vec<KeyPin>,
    provider: Arc<CryptoProvider>,
    pub(crate) mismatch: Arc<AtomicBool>,
}

impl PinnedServerVerifier {
    pub fn new(pins: Vec<KeyPin>) -> Self {
        Self {
            pins,
            provider: provider(),
            mismatch: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let pin = cert_pin(end_entity)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        // Check every pin without early exit.
        let ok = self.pins.iter().fold(false, |acc, p| acc | p.ct_eq(&pin));
        if ok {
            Ok(ServerCertVerified::assertion())
        } else {
            self.mismatch.store(true, Ordering::Relaxed);
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        // TLS 1.2 is disabled in the config; refuse defensively.
        Err(Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Requires a well-formed client certificate and a valid TLS 1.3 signature
/// with its key. Authorisation happens after the handshake.
#[derive(Debug)]
pub struct ClientKeyVerifier {
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for ClientKeyVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        cert_pin(end_entity)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// rustls server configuration shared by the QUIC and TLS/TCP bindings.
pub fn server_config(identity: &Identity) -> Result<rustls::ServerConfig, Error> {
    let provider = provider();
    let verifier = Arc::new(ClientKeyVerifier {
        provider: provider.clone(),
    });
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert()], identity.private_key_der())?;
    cfg.alpn_protocols = vec![ALPN_AVP1.to_vec()];
    cfg.max_early_data_size = 0;
    cfg.send_tls13_tickets = 0;
    cfg.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    Ok(cfg)
}

/// rustls client configuration. Returns the shared "pin mismatch" flag.
pub fn client_config(
    identity: &Identity,
    server_pins: Vec<KeyPin>,
) -> Result<(rustls::ClientConfig, Arc<AtomicBool>), Error> {
    let verifier = Arc::new(PinnedServerVerifier::new(server_pins));
    let mismatch = verifier.mismatch.clone();
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.cert()], identity.private_key_der())?;
    cfg.alpn_protocols = vec![ALPN_AVP1.to_vec()];
    cfg.enable_early_data = false;
    cfg.enable_sni = false;
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok((cfg, mismatch))
}
