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
    /// Running on your own machine: no plans, no trial and no limit on users.
    pub self_hosted: bool,
    pub db_connections: u32,
    pub smtp_url: Option<String>,
    pub mail_from: Option<String>,
    pub encryption_key: Option<String>,
    /// Lets customer-configured addresses reach private networks. For tests and closed deployments only.
    pub allow_private_urls: bool,
    /// Where to look up proof that a company owns a domain. Only changed by tests.
    pub dns_api_base: Option<String>,
    /// The assistant's model server, an OpenAI-compatible API such as the optional `ai` service. Unset, there is no assistant.
    pub ai_url: Option<String>,
    pub ai_model: Option<String>,
    /// The folder the engine reads models from, shared with this app so it can put downloaded ones there.
    pub ai_models_dir: Option<String>,
    pub stripe_secret_key: Option<String>,
    /// For tests only: where the mailbox providers are. Never read from the environment.
    pub mail_api_base: Option<String>,
    pub stripe_webhook_secret: Option<String>,
    pub stripe_api_base: Option<String>,
    pub stripe_price_team: Option<String>,
    pub stripe_price_business: Option<String>,
    pub hmrc_client_id: Option<String>,
    pub hmrc_client_secret: Option<String>,
    pub hmrc_api_base: Option<String>,
    /// How long to wait before reading back a tax calculation HMRC was asked for: HMRC says at least five seconds.
    pub hmrc_calc_wait_ms: Option<u64>,
    pub rti_url: Option<String>,
    pub rti_live: bool,
    pub rti_vendor_id: Option<String>,
    pub gocardless_secret_id: Option<String>,
    pub gocardless_secret_key: Option<String>,
    pub gocardless_api_base: Option<String>,
    /// Requests a minute per sign-in or token. Zero turns the limit off.
    pub api_rate_per_minute: u32,
}

fn opt(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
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
            self_hosted: flag("SELF_HOSTED", false),
            db_connections: std::env::var("DB_CONNECTIONS").ok().and_then(|s| s.parse().ok()).unwrap_or(20),
            smtp_url: std::env::var("SMTP_URL").ok().filter(|s| !s.is_empty()),
            mail_from: std::env::var("MAIL_FROM").ok().filter(|s| !s.is_empty()),
            encryption_key: opt("ENCRYPTION_KEY"),
            allow_private_urls: flag("ALLOW_PRIVATE_URLS", false),
            dns_api_base: None,
            ai_url: opt("AI_URL"),
            ai_model: opt("AI_MODEL"),
            ai_models_dir: opt("AI_MODELS_DIR"),
            stripe_secret_key: opt("STRIPE_SECRET_KEY"),
            mail_api_base: None,
            stripe_webhook_secret: opt("STRIPE_WEBHOOK_SECRET"),
            stripe_api_base: opt("STRIPE_API_BASE"),
            stripe_price_team: opt("STRIPE_PRICE_TEAM"),
            stripe_price_business: opt("STRIPE_PRICE_BUSINESS"),
            hmrc_client_id: opt("HMRC_CLIENT_ID"),
            hmrc_client_secret: opt("HMRC_CLIENT_SECRET"),
            hmrc_api_base: opt("HMRC_API_BASE"),
            hmrc_calc_wait_ms: None,
            rti_url: opt("RTI_URL"),
            rti_live: flag("RTI_LIVE", false),
            rti_vendor_id: opt("RTI_VENDOR_ID"),
            gocardless_secret_id: opt("GOCARDLESS_SECRET_ID"),
            gocardless_secret_key: opt("GOCARDLESS_SECRET_KEY"),
            gocardless_api_base: opt("GOCARDLESS_API_BASE"),
            api_rate_per_minute: std::env::var("API_RATE_PER_MINUTE").ok().and_then(|s| s.parse().ok()).unwrap_or(1200),
        })
    }
}
