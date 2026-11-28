use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Cloudflare,
    None,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub listen_addr: SocketAddr,
    pub rdp_target: String,
    pub auth_mode: AuthMode,
    pub team_domain: Option<String>,
    pub aud: Option<String>,
    pub allowed_emails: Vec<String>,
    pub static_dir: PathBuf,
    pub cert_fingerprint: Option<String>,
    pub max_sessions: usize,
    pub selftest_only: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required setting {0}")]
    Missing(&'static str),
    #[error("invalid value for {0}: {1}")]
    Invalid(&'static str, String),
    #[error("unsafe configuration: {0}")]
    Unsafe(String),
}

impl Config {
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let get = |k: &str| {
            get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let listen_addr: SocketAddr = parse_or(&get, "LISTEN_ADDR", "0.0.0.0:8080")?;
        let auth_mode = match get("AUTH_MODE").as_deref() {
            None | Some("cloudflare") => AuthMode::Cloudflare,
            Some("none") => AuthMode::None,
            Some(other) => return Err(ConfigError::Invalid("AUTH_MODE", other.to_string())),
        };
        let selftest_only = parse_or(&get, "SELFTEST_ONLY", "false")?;
        let rdp_target = match get("RDP_TARGET") {
            Some(t) => t,
            None if selftest_only => String::new(),
            None => return Err(ConfigError::Missing("RDP_TARGET")),
        };
        let max_sessions: usize = parse_or(&get, "MAX_SESSIONS", "2")?;
        if max_sessions == 0 {
            return Err(ConfigError::Invalid("MAX_SESSIONS", "0".into()));
        }
        let allowed_emails = get("ALLOWED_EMAILS")
            .map(|s| {
                s.split(',')
                    .map(|e| e.trim().to_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let cert_fingerprint = match (get("RDP_CERT_FINGERPRINT"), get("RDP_CERT_PATH")) {
            (Some(fp), _) => Some(fp.to_lowercase()),
            (None, Some(path)) => Some(read_fingerprint(&path)?),
            (None, None) => None,
        };

        // The gateway refuses to talk to an unpinned KRDP in every mode.
        if cert_fingerprint.is_none() && !selftest_only {
            return Err(ConfigError::Missing("RDP_CERT_PATH"));
        }

        let team_domain = get("CF_ACCESS_TEAM_DOMAIN");
        let aud = get("CF_ACCESS_AUD");
        match auth_mode {
            AuthMode::Cloudflare => {
                if team_domain.is_none() {
                    return Err(ConfigError::Missing("CF_ACCESS_TEAM_DOMAIN"));
                }
                if aud.is_none() {
                    return Err(ConfigError::Missing("CF_ACCESS_AUD"));
                }
            }
            AuthMode::None => {
                if !listen_addr.ip().is_loopback() && !selftest_only {
                    return Err(ConfigError::Unsafe(format!(
                        "AUTH_MODE=none would expose the RDP bridge on {listen_addr}; \
                         bind to loopback or set SELFTEST_ONLY=true"
                    )));
                }
            }
        }

        Ok(Config {
            listen_addr,
            rdp_target,
            auth_mode,
            team_domain,
            aud,
            allowed_emails,
            static_dir: get("STATIC_DIR")
                .unwrap_or_else(|| "/app/static".into())
                .into(),
            cert_fingerprint,
            max_sessions,
            selftest_only,
        })
    }
}

fn parse_or<T: std::str::FromStr>(
    get: &impl Fn(&str) -> Option<String>,
    key: &'static str,
    default: &str,
) -> Result<T, ConfigError> {
    let raw = get(key).unwrap_or_else(|| default.to_string());
    raw.parse().map_err(|_| ConfigError::Invalid(key, raw))
}

fn read_fingerprint(path: &str) -> Result<String, ConfigError> {
    let invalid = |e: String| ConfigError::Invalid("RDP_CERT_PATH", format!("{path}: {e}"));
    let pem = std::fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
    crate::cert::fingerprint_from_pem(&pem).map_err(|e| invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn load(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    #[test]
    fn defaults_applied() {
        let c = load(&[
            ("RDP_TARGET", "h:3389"),
            ("RDP_CERT_FINGERPRINT", "ab"),
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "127.0.0.1:8080"),
        ])
        .unwrap();
        assert_eq!(c.max_sessions, 2);
        assert_eq!(c.static_dir, PathBuf::from("/app/static"));
        assert!(!c.selftest_only);
        assert_eq!(c.auth_mode, AuthMode::None);
        assert_eq!(c.rdp_target, "h:3389");
    }

    #[test]
    fn default_listen_addr_is_public_8080() {
        let c = load(&[
            ("RDP_TARGET", "h:3389"),
            ("CF_ACCESS_TEAM_DOMAIN", "t.cloudflareaccess.com"),
            ("CF_ACCESS_AUD", "AUD1"),
            ("RDP_CERT_FINGERPRINT", "ab"),
        ])
        .unwrap();
        assert_eq!(c.listen_addr, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(c.auth_mode, AuthMode::Cloudflare);
    }

    #[test]
    fn none_on_public_addr_rejected() {
        let r = load(&[
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "0.0.0.0:8080"),
            ("RDP_TARGET", "h:1"),
            ("RDP_CERT_FINGERPRINT", "ab"),
        ]);
        assert!(matches!(r, Err(ConfigError::Unsafe(_))));
    }

    #[test]
    fn none_on_public_addr_ok_when_selftest_only() {
        let c = load(&[
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "0.0.0.0:8080"),
            ("SELFTEST_ONLY", "true"),
        ])
        .unwrap();
        assert!(c.selftest_only);
    }

    #[test]
    fn rdp_target_required_unless_selftest() {
        let r = load(&[("AUTH_MODE", "none"), ("LISTEN_ADDR", "127.0.0.1:8080")]);
        assert_eq!(r.unwrap_err(), ConfigError::Missing("RDP_TARGET"));
    }

    #[test]
    fn cloudflare_requires_team_aud_fp() {
        let r = load(&[
            ("RDP_TARGET", "h:1"),
            ("RDP_CERT_FINGERPRINT", "ab"),
            ("CF_ACCESS_TEAM_DOMAIN", "t.cloudflareaccess.com"),
        ]);
        assert_eq!(r.unwrap_err(), ConfigError::Missing("CF_ACCESS_AUD"));

        let r = load(&[
            ("RDP_TARGET", "h:1"),
            ("CF_ACCESS_AUD", "AUD1"),
            ("RDP_CERT_FINGERPRINT", "ab"),
        ]);
        assert_eq!(
            r.unwrap_err(),
            ConfigError::Missing("CF_ACCESS_TEAM_DOMAIN")
        );

        let r = load(&[
            ("RDP_TARGET", "h:1"),
            ("CF_ACCESS_TEAM_DOMAIN", "t.cloudflareaccess.com"),
            ("CF_ACCESS_AUD", "AUD1"),
        ]);
        assert_eq!(r.unwrap_err(), ConfigError::Missing("RDP_CERT_PATH"));
    }

    #[test]
    fn allowed_emails_parsed() {
        let c = load(&[
            ("RDP_TARGET", "h:1"),
            ("RDP_CERT_FINGERPRINT", "ab"),
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "127.0.0.1:8080"),
            ("ALLOWED_EMAILS", " A@x.com, b@y.com ,"),
        ])
        .unwrap();
        assert_eq!(c.allowed_emails, vec!["a@x.com", "b@y.com"]);
    }

    #[test]
    fn invalid_auth_mode() {
        let r = load(&[("RDP_TARGET", "h:1"), ("AUTH_MODE", "foo")]);
        assert!(matches!(r, Err(ConfigError::Invalid("AUTH_MODE", _))));
    }

    #[test]
    fn cert_path_yields_fingerprint() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/krdp_test.crt");
        let c = load(&[
            ("RDP_TARGET", "h:1"),
            ("CF_ACCESS_TEAM_DOMAIN", "t.cloudflareaccess.com"),
            ("CF_ACCESS_AUD", "AUD1"),
            ("RDP_CERT_PATH", path),
        ])
        .unwrap();
        assert_eq!(
            c.cert_fingerprint.as_deref(),
            Some("3fee04990c0ec440bc84a7542585dfda6c957b1fa162cb3892d72c937bfb897a")
        );
    }

    #[test]
    fn cert_path_missing_file_is_invalid() {
        let r = load(&[
            ("RDP_TARGET", "h:1"),
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "127.0.0.1:8080"),
            ("RDP_CERT_PATH", "/nonexistent/krdp.crt"),
        ]);
        assert!(matches!(r, Err(ConfigError::Invalid("RDP_CERT_PATH", _))));
    }

    #[test]
    fn fingerprint_required_in_none_mode() {
        let r = load(&[
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "127.0.0.1:8080"),
            ("RDP_TARGET", "h:1"),
        ]);
        assert_eq!(r.unwrap_err(), ConfigError::Missing("RDP_CERT_PATH"));
    }

    #[test]
    fn selftest_needs_no_fingerprint() {
        let c = load(&[("AUTH_MODE", "none"), ("SELFTEST_ONLY", "true")]).unwrap();
        assert!(c.cert_fingerprint.is_none());
    }

    #[test]
    fn invalid_max_sessions() {
        let r = load(&[
            ("RDP_TARGET", "h:1"),
            ("AUTH_MODE", "none"),
            ("LISTEN_ADDR", "127.0.0.1:8080"),
            ("MAX_SESSIONS", "0"),
        ]);
        assert!(matches!(r, Err(ConfigError::Invalid("MAX_SESSIONS", _))));
    }
}
