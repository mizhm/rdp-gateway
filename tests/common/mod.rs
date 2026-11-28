#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rdp_gateway::auth::{AuthError, Jwk, JwksFetcher, JwksFuture};

pub const TEAM: &str = "t.cloudflareaccess.com";
pub const AUD: &str = "AUD1";
pub const KEY: &str = include_str!("../fixtures/test_rsa.pem");
const KEY_JWK: &str = include_str!("../fixtures/test_rsa.jwk.json");

pub fn jwk(kid: &str) -> Jwk {
    let v: serde_json::Value = serde_json::from_str(KEY_JWK).unwrap();
    Jwk {
        kid: kid.into(),
        n: v["n"].as_str().unwrap().into(),
        e: v["e"].as_str().unwrap().into(),
    }
}

pub fn token(email: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "email": email, "iss": format!("https://{TEAM}"), "aud": [AUD],
        "exp": now + 600, "iat": now,
    });
    let mut h = Header::new(Algorithm::RS256);
    h.kid = Some("k1".into());
    encode(
        &h,
        &claims,
        &EncodingKey::from_rsa_pem(KEY.as_bytes()).unwrap(),
    )
    .unwrap()
}

pub struct FakeFetcher(pub Mutex<Result<Vec<Jwk>, String>>);

impl FakeFetcher {
    pub fn ok() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Ok(vec![jwk("k1")]))))
    }
    pub fn down() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Err("down".into()))))
    }
}

impl JwksFetcher for FakeFetcher {
    fn fetch(&self) -> JwksFuture<'_> {
        let r = self
            .0
            .lock()
            .unwrap()
            .clone()
            .map_err(AuthError::JwksUnavailable);
        Box::pin(async move { r })
    }
}
