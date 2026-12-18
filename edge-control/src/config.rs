//! Runtime configuration, read from environment variables.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    pub jwt_secret: String,
    pub cookie_secure: bool,
    pub token_ttl: Duration,
    /// Password for the three seeded demo users. Teaching setup only.
    pub demo_password: String,
    /// Shared secret between the proxies and this control plane.
    pub internal_token: String,
    /// The registry the control plane starts from.
    pub registry_seed: PathBuf,
    /// Optional: when set, admin changes are saved here and loaded again on restart.
    pub registry_file: Option<PathBuf>,
    /// How the proxies reach this control plane (`host:port`). Published in every route table.
    pub control_addr: String,
    pub manifest_interval: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid value for {name}: {reason}")]
    Invalid { name: &'static str, reason: String },
    #[error("JWT_SECRET must be set and at least 32 characters long")]
    WeakSecret,
    #[error("INTERNAL_TOKEN must be set and at least 16 characters long")]
    WeakInternalToken,
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn parse<T: std::str::FromStr>(name: &'static str, default: &str) -> Result<T, ConfigError>
where
    T::Err: std::fmt::Display,
{
    env_or(name, default).parse().map_err(|e: T::Err| ConfigError::Invalid { name, reason: e.to_string() })
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let jwt_secret = std::env::var("JWT_SECRET").map_err(|_| ConfigError::WeakSecret)?;
        if jwt_secret.len() < 32 {
            return Err(ConfigError::WeakSecret);
        }
        let internal_token = std::env::var("INTERNAL_TOKEN").map_err(|_| ConfigError::WeakInternalToken)?;
        if internal_token.len() < 16 {
            return Err(ConfigError::WeakInternalToken);
        }
        Ok(Self {
            bind: parse("BIND", "127.0.0.1:9000")?,
            jwt_secret,
            cookie_secure: env_or("COOKIE_SECURE", "false") == "true",
            token_ttl: Duration::from_secs(parse("TOKEN_TTL_SECS", "3600")?),
            demo_password: env_or("DEMO_PASSWORD", "aarambh123"),
            internal_token,
            registry_seed: PathBuf::from(env_or("REGISTRY_SEED", "config/registry.json")),
            registry_file: std::env::var("REGISTRY_FILE").ok().filter(|v| !v.is_empty()).map(PathBuf::from),
            control_addr: env_or("CONTROL_ADDR", "127.0.0.1:9000"),
            manifest_interval: Duration::from_secs(parse("MANIFEST_INTERVAL_SECS", "10")?),
        })
    }
}
