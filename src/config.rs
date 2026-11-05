//! Settings, read from the environment.
use anyhow::{Context, Result};

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub database_url: String,
    pub admin_database_url: Option<String>,
    pub bind: String,
    pub public_origin: Option<String>,
    pub secure_cookies: bool,
    pub allow_signup: bool,
    pub trust_proxy: bool,
    pub db_connections: u32,
    pub smtp_url: Option<String>,
    pub mail_from: Option<String>,
    pub encryption_key: Option<String>,
}

fn flag(name: &str, default: bool) -> bool {
    std::env::var(name).map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")).unwrap_or(default)
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Config {
            database_url: std::env::var("DATABASE_URL").context("DATABASE_URL is required")?,
            admin_database_url: std::env::var("DATABASE_ADMIN_URL").ok().filter(|s| !s.is_empty()),
            bind: std::env::var("BIND").unwrap_or_else(|_| "127.0.0.1:8080".into()),
            public_origin: std::env::var("PUBLIC_ORIGIN").ok().filter(|s| !s.is_empty()),
            secure_cookies: flag("SECURE_COOKIES", true),
            allow_signup: flag("ALLOW_SIGNUP", true),
            trust_proxy: flag("TRUST_PROXY", false),
            db_connections: std::env::var("DB_CONNECTIONS").ok().and_then(|s| s.parse().ok()).unwrap_or(20),
            smtp_url: std::env::var("SMTP_URL").ok().filter(|s| !s.is_empty()),
            mail_from: std::env::var("MAIL_FROM").ok().filter(|s| !s.is_empty()),
            encryption_key: std::env::var("ENCRYPTION_KEY").ok().filter(|s| !s.is_empty()),
        })
    }
}
