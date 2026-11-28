use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use jsonwebtoken::DecodingKey;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub email: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Jwk {
    pub kid: String,
    pub n: String,
    pub e: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("missing Cloudflare Access token")]
    MissingToken,
    #[error("invalid token: {0}")]
    Invalid(String),
    #[error("token signed with unknown key")]
    UnknownKey,
    #[error("JWKS unavailable: {0}")]
    JwksUnavailable(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
}

pub type JwksFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Jwk>, AuthError>> + Send + 'a>>;

pub trait JwksFetcher: Send + Sync + 'static {
    fn fetch(&self) -> JwksFuture<'_>;
}

/// Fetches Cloudflare Access signing keys from `https://<team>/cdn-cgi/access/certs`.
pub struct HttpJwksFetcher {
    url: String,
    client: reqwest::Client,
}

impl HttpJwksFetcher {
    pub fn new(team_domain: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("reqwest client");
        Self {
            url: format!("https://{team_domain}/cdn-cgi/access/certs"),
            client,
        }
    }
}

impl JwksFetcher for HttpJwksFetcher {
    fn fetch(&self) -> JwksFuture<'_> {
        #[derive(Deserialize)]
        struct JwkSet {
            keys: Vec<Jwk>,
        }
        Box::pin(async move {
            let unavailable = |e: reqwest::Error| AuthError::JwksUnavailable(e.to_string());
            let set: JwkSet = self
                .client
                .get(&self.url)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(unavailable)?
                .json()
                .await
                .map_err(unavailable)?;
            Ok(set.keys)
        })
    }
}

#[derive(Default)]
struct KeyCache {
    keys: HashMap<String, DecodingKey>,
    last_fetch: Option<Instant>,
}

pub struct AccessVerifier {
    issuer: String,
    aud: String,
    allowed_emails: Vec<String>,
    fetcher: Arc<dyn JwksFetcher>,
    refetch_interval: Duration,
    cache: Mutex<KeyCache>,
}

#[derive(Deserialize)]
struct Claims {
    email: String,
}

impl AccessVerifier {
    pub fn new(
        team_domain: String,
        aud: String,
        allowed_emails: Vec<String>,
        fetcher: Arc<dyn JwksFetcher>,
    ) -> Self {
        Self {
            issuer: format!("https://{team_domain}"),
            aud,
            allowed_emails,
            fetcher,
            refetch_interval: Duration::from_secs(60),
            cache: Mutex::new(KeyCache::default()),
        }
    }

    pub fn with_refetch_interval(mut self, d: Duration) -> Self {
        self.refetch_interval = d;
        self
    }

    pub async fn verify(&self, token: &str) -> Result<Identity, AuthError> {
        use jsonwebtoken::{Algorithm, Validation, decode, decode_header};

        let header = decode_header(token).map_err(|e| AuthError::Invalid(e.to_string()))?;
        let kid = header
            .kid
            .ok_or_else(|| AuthError::Invalid("missing kid".into()))?;
        let key = self.key_for(&kid).await?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.aud]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.leeway = 30;
        let data = decode::<Claims>(token, &key, &validation)
            .map_err(|e| AuthError::Invalid(e.to_string()))?;

        let email = data.claims.email.to_lowercase();
        if !self.allowed_emails.is_empty() && !self.allowed_emails.contains(&email) {
            return Err(AuthError::Forbidden(format!(
                "{email} not in ALLOWED_EMAILS"
            )));
        }
        Ok(Identity {
            email: data.claims.email,
        })
    }

    async fn key_for(&self, kid: &str) -> Result<DecodingKey, AuthError> {
        {
            let mut cache = self.cache.lock().unwrap();
            if let Some(k) = cache.keys.get(kid) {
                return Ok(k.clone());
            }
            // Rate-limits refetches so tokens with bogus kids can't hammer the JWKS endpoint.
            if cache
                .last_fetch
                .is_some_and(|t| t.elapsed() < self.refetch_interval)
            {
                return Err(AuthError::UnknownKey);
            }
            cache.last_fetch = Some(Instant::now());
        }

        let jwks = self.fetcher.fetch().await?;
        let mut cache = self.cache.lock().unwrap();
        cache.keys = jwks
            .into_iter()
            .filter_map(|j| {
                DecodingKey::from_rsa_components(&j.n, &j.e)
                    .ok()
                    .map(|k| (j.kid, k))
            })
            .collect();
        cache.keys.get(kid).cloned().ok_or(AuthError::UnknownKey)
    }
}

pub fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers
        .get("cf-access-jwt-assertion")
        .and_then(|v| v.to_str().ok())
    {
        return Some(v.to_string());
    }
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| {
            c.trim()
                .strip_prefix("CF_Authorization=")
                .map(str::to_string)
        })
}

/// Rejects cross-site WebSocket hijacking: the browser's Origin must name this same host.
pub fn check_origin(headers: &HeaderMap) -> bool {
    let get = |k| headers.get(k).and_then(|v| v.to_str().ok());
    let (Some(origin), Some(host)) = (get("origin"), get("host")) else {
        return false;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let default_port = match scheme {
        "https" => ":443",
        "http" => ":80",
        _ => return false,
    };
    let norm = |a: &str| {
        a.strip_suffix(default_port)
            .unwrap_or(a)
            .to_ascii_lowercase()
    };
    norm(authority) == norm(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KEY: &str = include_str!("../tests/fixtures/test_rsa.pem");
    const OTHER: &str = include_str!("../tests/fixtures/test_rsa_other.pem");
    const KEY_JWK: &str = include_str!("../tests/fixtures/test_rsa.jwk.json");
    const TEAM: &str = "t.cloudflareaccess.com";

    fn jwk(kid: &str) -> Jwk {
        let v: serde_json::Value = serde_json::from_str(KEY_JWK).unwrap();
        Jwk {
            kid: kid.into(),
            n: v["n"].as_str().unwrap().into(),
            e: v["e"].as_str().unwrap().into(),
        }
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn sign(kid: &str, pem: &str, claims: serde_json::Value) -> String {
        let mut h = Header::new(Algorithm::RS256);
        h.kid = Some(kid.into());
        encode(
            &h,
            &claims,
            &EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    fn claims(email: &str) -> serde_json::Value {
        serde_json::json!({
            "email": email,
            "iss": format!("https://{TEAM}"),
            "aud": ["AUD1"],
            "exp": now() + 600,
            "iat": now(),
        })
    }

    struct FakeFetcher {
        keys: Mutex<Result<Vec<Jwk>, String>>,
        count: AtomicUsize,
    }

    impl FakeFetcher {
        fn new(keys: Result<Vec<Jwk>, String>) -> Arc<Self> {
            Arc::new(Self {
                keys: Mutex::new(keys),
                count: AtomicUsize::new(0),
            })
        }
        fn set(&self, keys: Result<Vec<Jwk>, String>) {
            *self.keys.lock().unwrap() = keys;
        }
        fn count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    impl JwksFetcher for FakeFetcher {
        fn fetch(&self) -> JwksFuture<'_> {
            self.count.fetch_add(1, Ordering::SeqCst);
            let r = self
                .keys
                .lock()
                .unwrap()
                .clone()
                .map_err(AuthError::JwksUnavailable);
            Box::pin(async move { r })
        }
    }

    fn verifier(f: Arc<FakeFetcher>, allow: &[&str]) -> AccessVerifier {
        AccessVerifier::new(
            TEAM.into(),
            "AUD1".into(),
            allow.iter().map(|s| s.to_string()).collect(),
            f,
        )
    }

    #[tokio::test]
    async fn valid_token_ok() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &[]);
        let id = v
            .verify(&sign("k1", KEY, claims("me@x.com")))
            .await
            .unwrap();
        assert_eq!(
            id,
            Identity {
                email: "me@x.com".into()
            }
        );
    }

    #[tokio::test]
    async fn wrong_aud_rejected() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &[]);
        let mut c = claims("me@x.com");
        c["aud"] = serde_json::json!(["OTHER"]);
        assert!(matches!(
            v.verify(&sign("k1", KEY, c)).await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn wrong_iss_rejected() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &[]);
        let mut c = claims("me@x.com");
        c["iss"] = serde_json::json!("https://evil.cloudflareaccess.com");
        assert!(matches!(
            v.verify(&sign("k1", KEY, c)).await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn expired_rejected() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &[]);
        let mut c = claims("me@x.com");
        c["exp"] = serde_json::json!(now() - 120);
        assert!(matches!(
            v.verify(&sign("k1", KEY, c)).await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn bad_signature_rejected() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &[]);
        let t = sign("k1", OTHER, claims("me@x.com"));
        assert!(matches!(v.verify(&t).await, Err(AuthError::Invalid(_))));
    }

    #[tokio::test]
    async fn garbage_token_rejected() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &[]);
        assert!(matches!(
            v.verify("not.a.jwt").await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn unknown_kid_triggers_refetch() {
        let f = FakeFetcher::new(Ok(vec![jwk("k1")]));
        let v = verifier(f.clone(), &[]).with_refetch_interval(Duration::ZERO);
        v.verify(&sign("k1", KEY, claims("me@x.com")))
            .await
            .unwrap();
        assert_eq!(f.count(), 1);
        v.verify(&sign("k1", KEY, claims("me@x.com")))
            .await
            .unwrap();
        assert_eq!(f.count(), 1, "known kid must not refetch");
        f.set(Ok(vec![jwk("k1"), jwk("k2")]));
        v.verify(&sign("k2", KEY, claims("me@x.com")))
            .await
            .unwrap();
        assert_eq!(f.count(), 2);
    }

    #[tokio::test]
    async fn refetch_rate_limited() {
        let f = FakeFetcher::new(Ok(vec![jwk("k1")]));
        let v = verifier(f.clone(), &[]);
        let t = sign("kx", KEY, claims("me@x.com"));
        assert_eq!(v.verify(&t).await, Err(AuthError::UnknownKey));
        assert_eq!(v.verify(&t).await, Err(AuthError::UnknownKey));
        assert_eq!(f.count(), 1);
    }

    #[tokio::test]
    async fn jwks_down_then_recovers() {
        let f = FakeFetcher::new(Err("down".into()));
        let v = verifier(f.clone(), &[]).with_refetch_interval(Duration::ZERO);
        let t = sign("k1", KEY, claims("me@x.com"));
        assert!(matches!(
            v.verify(&t).await,
            Err(AuthError::JwksUnavailable(_))
        ));
        f.set(Ok(vec![jwk("k1")]));
        assert!(v.verify(&t).await.is_ok());
    }

    #[tokio::test]
    async fn email_allowlist() {
        let v = verifier(FakeFetcher::new(Ok(vec![jwk("k1")])), &["me@x.com"]);
        assert!(v.verify(&sign("k1", KEY, claims("ME@x.com"))).await.is_ok());
        assert!(matches!(
            v.verify(&sign("k1", KEY, claims("other@x.com"))).await,
            Err(AuthError::Forbidden(_))
        ));
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    }

    #[test]
    fn extract_token_header_then_cookie() {
        assert_eq!(
            extract_token(&headers(&[
                ("cf-access-jwt-assertion", "hdr"),
                ("cookie", "CF_Authorization=ck")
            ])),
            Some("hdr".into())
        );
        assert_eq!(
            extract_token(&headers(&[("cookie", "a=1; CF_Authorization=tok; b=2")])),
            Some("tok".into())
        );
        assert_eq!(
            extract_token(&headers(&[
                ("cookie", "a=1"),
                ("cookie", "CF_Authorization=t2")
            ])),
            Some("t2".into())
        );
        assert_eq!(extract_token(&headers(&[("cookie", "a=1")])), None);
        assert_eq!(extract_token(&HeaderMap::new()), None);
    }

    #[test]
    fn origin_checks() {
        let ok = |o: &str, h: &str| check_origin(&headers(&[("origin", o), ("host", h)]));
        assert!(ok("https://rdp.example.com", "rdp.example.com"));
        assert!(ok("https://RDP.example.com", "rdp.example.com"));
        assert!(ok("https://rdp.example.com", "rdp.example.com:443"));
        assert!(ok("http://127.0.0.1:8080", "127.0.0.1:8080"));
        assert!(!ok("https://evil.com", "rdp.example.com"));
        assert!(!ok("https://rdp.example.com.evil.com", "rdp.example.com"));
        assert!(!ok("http://127.0.0.1:9999", "127.0.0.1:8080"));
        assert!(!ok("null", "rdp.example.com"));
        assert!(!check_origin(&headers(&[("host", "rdp.example.com")])));
    }
}
