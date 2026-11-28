#[derive(Debug, thiserror::Error)]
pub enum CertError {
    #[error("no CERTIFICATE block found in PEM")]
    NoCertificate,
}

/// sha256 over the DER of the first CERTIFICATE block, lowercase hex without separators.
pub fn fingerprint_from_pem(pem: &str) -> Result<String, CertError> {
    use sha2::{Digest, Sha256};
    let block = pem::parse_many(pem)
        .map_err(|_| CertError::NoCertificate)?
        .into_iter()
        .find(|p| p.tag() == "CERTIFICATE")
        .ok_or(CertError::NoCertificate)?;
    Ok(hex::encode(Sha256::digest(block.contents())))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/krdp_test.crt");
    const EXPECTED: &str = "3fee04990c0ec440bc84a7542585dfda6c957b1fa162cb3892d72c937bfb897a";

    #[test]
    fn fingerprint_matches_openssl() {
        assert_eq!(fingerprint_from_pem(FIXTURE).unwrap(), EXPECTED);
    }

    #[test]
    fn rejects_non_certificate_pem() {
        let key = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n";
        assert!(fingerprint_from_pem(key).is_err());
    }

    #[test]
    fn rejects_garbage() {
        assert!(fingerprint_from_pem("hello").is_err());
    }
}
