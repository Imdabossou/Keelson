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
            demo::seed(&state, email, password).await.map_err(|e| anyhow::anyhow!("{}", keelson::demo_more::detail(&e)))?;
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
        // Sample records on every screen of a company that has the demo year, leaving anything already there alone.
        "demo-fill" => {
            let id: uuid::Uuid = args.get(1).context("usage: keelson demo-fill <company id>").and_then(|s| s.parse().context("that is not a company id"))?;
            let pool = owner_pool(&cfg).await?;
            let admin: Option<(uuid::Uuid, String)> = sqlx::query_as(
                "select u.id, u.name from memberships m join users u on u.id = m.user_id join roles r on r.id = m.role_id and r.tenant_id = m.tenant_id
                 where m.tenant_id = $1 and m.active and r.name = 'Administrator' order by m.created_at limit 1",
            )
            .bind(id)
            .fetch_optional(&pool)
            .await?;
            let (user, name) = admin.context("no active administrator in that company")?;
            let state = state(cfg).await?;
            let problems = keelson::demo_more::fill(&state, id, user, &name).await.map_err(|e| anyhow::anyhow!("{}", keelson::demo_more::detail(&e)))?;
            for p in &problems {
                println!("skipped {p}");
            }
            println!("Filled what was empty; {} part(s) skipped.", problems.len());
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
                let (sender, sender_owner) = (st.clone(), owner.clone());
                tokio::spawn(async move {
                    let mut every = tokio::time::interval(std::time::Duration::from_secs(30));
                    loop {
                        every.tick().await;
                        let (s, o) = (&sender, &sender_owner);
                        step("webhook delivery", s, o, |s, o| async move { keelson::webhooks::deliver_due(&s, &o).await.map(drop) }).await;
                        step("EDI sending", s, o, |s, o| async move { keelson::edi_transport::send_due(&s, &o).await.map(drop) }).await;
                        step("EDI collecting", s, o, |s, o| async move { keelson::edi_transport::collect_due(&s, &o).await.map(drop) }).await;
                        step("schedules", s, o, |s, o| async move { keelson::data_io::schedules_due(&s, &o).await.map(drop) }).await;
                        step("HMRC polling", s, o, |s, o| async move { keelson::rti::poll_due(&s, &o).await.map(drop) }).await;
                        step("directory sync", s, o, |s, o| async move { keelson::identity::sync_due(&s, &o).await.map(drop) }).await;
                        step("shop fulfilment", s, o, |s, o| async move { keelson::shop::send_due(&s, &o).await.map(drop) }).await;
                    }
                });
                let sched = st.clone();
                tokio::spawn(async move {
                    let mut every = tokio::time::interval(std::time::Duration::from_secs(3600));
                    loop {
                        every.tick().await;
                        step("scheduled documents", &sched, &owner, |s, o| async move { processes::scheduler_tick(&s, &o).await.map(drop) }).await;
                    }
                });
            }
            let app = router(st);
            let listener = tokio::net::TcpListener::bind(&bind).await.with_context(|| format!("bind {bind}"))?;
            tracing::info!("listening on {bind}");
            axum::serve(listener, app).with_graceful_shutdown(told_to_stop()).await?;
        }
        other => bail!("unknown command '{other}'. Commands: serve, migrate, seed-demo, demo-fill, tenants, set-plan, suspend, unsuspend, set-password"),
    }
    Ok(())
}

/// One round of one kind of background work. It runs as a task of its own, so a fault in it is logged and the rest
/// carries on: without that, one bad record would stop every company's schedules until the server was restarted.
async fn step<F, W>(what: &str, st: &AppState, owner: &sqlx::PgPool, work: F)
where
    F: FnOnce(AppState, sqlx::PgPool) -> W,
    W: Future<Output = Result<()>> + Send + 'static,
{
    contained(what, work(st.clone(), owner.clone())).await;
}

/// Runs something as a task of its own and says whether it went well, whatever happens in it.
async fn contained(what: &str, work: impl Future<Output = Result<()>> + Send + 'static) -> bool {
    match tokio::spawn(work).await {
        Ok(Ok(())) => return true,
        Ok(Err(e)) => tracing::error!("{what}: {e:#}"),
        Err(e) => tracing::error!("{what} stopped unexpectedly: {e}"),
    }
    false
}

/// Ctrl+C at a terminal, or the signal containers and service managers send. The first process in a container ignores
/// that one unless it asks for it, and would be killed part way through its work ten seconds later.
async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_fault_in_one_job_goes_no_further() {
        let broken = async { if std::env::args().count() > 0 { panic!("a bad record") } else { Ok(()) } };
        assert!(!contained("broken", broken).await);
        assert!(!contained("refused", async { anyhow::bail!("no") }).await);
        assert!(contained("fine", async { Ok(()) }).await);
    }
}
