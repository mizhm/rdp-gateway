use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

/// Accepts exactly one server certificate: the one whose DER sha256 matches the pinned fingerprint.
/// KRDP uses a self-signed certificate, so pinning replaces chain validation.
#[derive(Debug)]
pub struct PinnedVerifier {
    fingerprint: String,
}

impl PinnedVerifier {
    pub fn new(fingerprint_hex: &str) -> Self {
        Self {
            fingerprint: fingerprint_hex.to_ascii_lowercase(),
        }
    }
}

fn provider() -> &'static rustls::crypto::CryptoProvider {
    static PROVIDER: std::sync::OnceLock<rustls::crypto::CryptoProvider> =
        std::sync::OnceLock::new();
    PROVIDER.get_or_init(rustls::crypto::ring::default_provider)
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        use sha2::{Digest, Sha256};
        if hex::encode(Sha256::digest(end_entity.as_ref())) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn client_config(fingerprint_hex: &str) -> Arc<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider().clone()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier::new(fingerprint_hex)))
        .with_no_client_auth();
    // CredSSP-style session binding does not support TLS resumption.
    config.resumption = rustls::client::Resumption::disabled();
    Arc::new(config)
}

/// The subject public key bytes, which connect_finalize binds the session to.
pub fn server_public_key(der: &[u8]) -> anyhow::Result<Vec<u8>> {
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(der)?;
    Ok(cert
        .tbs_certificate()
        .subject_public_key_info()
        .subject_public_key
        .raw_bytes()
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/krdp_test.crt");
    const FP: &str = "3fee04990c0ec440bc84a7542585dfda6c957b1fa162cb3892d72c937bfb897a";

    fn der() -> CertificateDer<'static> {
        CertificateDer::from(pem::parse(FIXTURE).unwrap().contents().to_vec())
    }

    fn verify(v: &PinnedVerifier) -> Result<ServerCertVerified, rustls::Error> {
        v.verify_server_cert(
            &der(),
            &[],
            &ServerName::try_from("krdp").unwrap(),
            &[],
            UnixTime::now(),
        )
    }

    #[test]
    fn accepts_pinned_cert() {
        assert!(verify(&PinnedVerifier::new(FP)).is_ok());
    }

    #[test]
    fn rejects_other_cert() {
        let r = verify(&PinnedVerifier::new(&"0".repeat(64)));
        assert!(
            matches!(r, Err(rustls::Error::InvalidCertificate(_))),
            "{r:?}"
        );
    }

    #[test]
    fn fingerprint_case_insensitive() {
        assert!(verify(&PinnedVerifier::new(&FP.to_uppercase())).is_ok());
    }

    #[test]
    fn public_key_extracted() {
        use x509_cert::der::Decode as _;
        let cert = x509_cert::Certificate::from_der(&der()).unwrap();
        let want = cert
            .tbs_certificate()
            .subject_public_key_info()
            .subject_public_key
            .raw_bytes()
            .to_vec();
        let got = server_public_key(&der()).unwrap();
        assert!(!got.is_empty());
        assert_eq!(got, want);
    }

    #[test]
    fn client_config_builds() {
        // Building must not panic (provider + protocol versions are valid).
        let c = client_config(FP);
        assert!(c.alpn_protocols.is_empty());
    }
}
