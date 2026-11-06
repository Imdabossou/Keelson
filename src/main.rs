use anyhow::{Context, Result, bail};
use keelson::{AppState, auth, config::Config, db, demo, mail, processes, router, secrets};
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into())).init();
    let cfg = Config::from_env()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("serve");
    match command {
        "migrate" => {
            let admin = cfg.admin_database_url.as_deref().context("DATABASE_ADMIN_URL is required to migrate")?;
            db::migrate(admin, &cfg.database_url).await?;
            println!("Database is up to date.");
        }
        "seed-demo" => {
            let email = args.get(1).context("usage: keelson seed-demo <email> <password>")?;
            let password = args.get(2).context("usage: keelson seed-demo <email> <password>")?;
            let state = state(cfg).await?;
            demo::seed(&state, email, password).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("Demo company created. Sign in as {email}.");
        }
        // Operator commands. They run as the database owner, across all companies.
        "tenants" => {
            let pool = owner_pool(&cfg).await?;
            let rows: Vec<(uuid::Uuid, String, String, String, i64)> = sqlx::query_as(
                "select t.id, t.name, t.plan_code, t.status, (select count(*) from memberships m where m.tenant_id = t.id and m.active) from tenants t order by t.created_at",
            )
            .fetch_all(&pool)
            .await?;
            for (id, name, plan, status, users) in rows {
                println!("{id}  {plan:<9} {status:<10} {users:>4} users  {name}");
            }
        }
        "set-plan" => {
            let (id, plan) = (args.get(1).context("usage: keelson set-plan <company id> <trial|team|business>")?, args.get(2).context("missing plan")?);
            let pool = owner_pool(&cfg).await?;
            let done = sqlx::query("update tenants set plan_code = $2 where id = $1::uuid").bind(id).bind(plan).execute(&pool).await?;
            if done.rows_affected() == 0 {
                bail!("no company with id {id}");
            }
            println!("Plan changed.");
        }
        "suspend" | "unsuspend" => {
            let id = args.get(1).context("usage: keelson suspend <company id>")?;
            let pool = owner_pool(&cfg).await?;
            let status = if command == "suspend" { "suspended" } else { "active" };
            let done = sqlx::query("update tenants set status = $2 where id = $1::uuid").bind(id).bind(status).execute(&pool).await?;
            if done.rows_affected() == 0 {
                bail!("no company with id {id}");
            }
            println!("Company is now {status}.");
        }
        "set-password" => {
            let email = args.get(1).context("usage: keelson set-password <email>, with the new password in NEW_PASSWORD")?;
            let pw = std::env::var("NEW_PASSWORD").context("put the new password in NEW_PASSWORD, so it stays out of shell history")?;
            if pw.chars().count() < 10 {
                bail!("use a password of at least 10 characters");
            }
            let hash = auth::hash_password(pw).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            let pool = owner_pool(&cfg).await?;
            let done = sqlx::query("update users set password_hash = $2 where lower(email) = lower($1)").bind(email).bind(hash).execute(&pool).await?;
            if done.rows_affected() == 0 {
                bail!("no user with email {email}");
            }
            sqlx::query("delete from sessions where user_id in (select id from users where lower(email) = lower($1))").bind(email).execute(&pool).await?;
            println!("Password changed, and that user's sessions ended.");
        }
        "serve" => {
            if let Some(admin) = &cfg.admin_database_url {
                db::migrate(admin, &cfg.database_url).await?;
            }
            keelson::system::mark_started();
            let bind = cfg.bind.clone();
            let admin = cfg.admin_database_url.clone();
            let st = state(cfg).await?;
            // Raises recurring documents when they fall due, for as long as the server runs.
            if let Some(url) = admin {
                let owner = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await?;
                let sender = st.clone();
                let sender_owner = owner.clone();
                tokio::spawn(async move {
                    let mut every = tokio::time::interval(std::time::Duration::from_secs(30));
                    loop {
                        every.tick().await;
                        if let Err(e) = keelson::webhooks::deliver_due(&sender, &sender_owner).await {
                            tracing::error!("webhook delivery: {e:#}");
                        }
                        if let Err(e) = keelson::edi_transport::send_due(&sender, &sender_owner).await {
                            tracing::error!("EDI sending: {e:#}");
                        }
                        if let Err(e) = keelson::edi_transport::collect_due(&sender, &sender_owner).await {
                            tracing::error!("EDI collecting: {e:#}");
                        }
                        if let Err(e) = keelson::scenarios::schedules_due(&sender, &sender_owner).await {
                            tracing::error!("schedules: {e:#}");
                        }
                        if let Err(e) = keelson::rti::poll_due(&sender, &sender_owner).await {
                            tracing::error!("HMRC polling: {e:#}");
                        }
                        if let Err(e) = keelson::identity::sync_due(&sender, &sender_owner).await {
                            tracing::error!("directory sync: {e:#}");
                        }
                        if let Err(e) = keelson::shop::send_due(&sender, &sender_owner).await {
                            tracing::error!("shop fulfilment: {e:#}");
                        }
                    }
                });
                let sched = st.clone();
                tokio::spawn(async move {
                    let mut every = tokio::time::interval(std::time::Duration::from_secs(3600));
                    loop {
                        every.tick().await;
                        if let Err(e) = processes::scheduler_tick(&sched, &owner).await {
                            tracing::error!("scheduled documents: {e:#}");
                        }
                    }
                });
            }
            let app = router(st);
            let listener = tokio::net::TcpListener::bind(&bind).await.with_context(|| format!("bind {bind}"))?;
            tracing::info!("listening on {bind}");
            axum::serve(listener, app).with_graceful_shutdown(async { let _ = tokio::signal::ctrl_c().await; }).await?;
        }
        other => bail!("unknown command '{other}'. Commands: serve, migrate, seed-demo, tenants, set-plan, suspend, unsuspend, set-password"),
    }
    Ok(())
}

async fn owner_pool(cfg: &Config) -> Result<sqlx::PgPool> {
    let url = cfg.admin_database_url.as_deref().context("DATABASE_ADMIN_URL is required for operator commands")?;
    Ok(sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(url).await?)
}

async fn state(cfg: Config) -> Result<AppState> {
    let pool = db::connect(&cfg.database_url, cfg.db_connections).await?;
    let mailer = mail::Mailer::from_settings(cfg.smtp_url.as_deref(), cfg.mail_from.as_deref())?;
    let vault = secrets::Vault::from_hex(cfg.encryption_key.as_deref())?;
    Ok(AppState { pool, cfg: Arc::new(cfg), limiter: Arc::new(auth::Limiter::default()), mailer, vault })
}
