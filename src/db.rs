//! Connection setup, migrations and tenant-scoped transactions.
use crate::error::Result;
use sqlx::AssertSqlSafe;
use anyhow::{Context, bail};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool, Postgres, Transaction};
use std::str::FromStr;
use uuid::Uuid;

pub type Tx = Transaction<'static, Postgres>;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Runs migrations with the owner role and grants the application role only the data access it needs.
pub async fn migrate(admin_url: &str, app_url: &str) -> anyhow::Result<()> {
    let admin = PgPoolOptions::new().max_connections(2).connect(admin_url).await.context("connect as owner")?;
    MIGRATOR.run(&admin).await.context("run migrations")?;
    let opts = PgConnectOptions::from_str(app_url)?;
    let role = opts.get_username().to_string();
    if !role.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("application role name may only hold letters, digits and underscores");
    }
    let admin_role: String = sqlx::query_scalar("select current_user::text").fetch_one(&admin).await?;
    if admin_role == role {
        bail!("DATABASE_URL must use a separate, unprivileged role from DATABASE_ADMIN_URL");
    }
    // In one step: the app is never seen with a right it is about to lose, and two servers starting together take turns.
    let mut tx = admin.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('keelson:grants'))").execute(&mut *tx).await?;
    for stmt in [
        format!("grant usage on schema public to {role}"),
        format!("grant select, insert, update, delete on all tables in schema public to {role}"),
        format!("revoke update, delete on audit_log, stock_moves from {role}"),
        // Only to wipe a person's details from an entry. A trigger refuses anything else.
        format!("grant update (before, after) on audit_log to {role}"),
        format!("revoke insert, update, delete on plans, currencies from {role}"),
        format!("grant execute on all functions in schema public to {role}"),
        format!("grant usage on all sequences in schema public to {role}"),
    ] {
        sqlx::query(AssertSqlSafe(stmt.clone())).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    admin.close().await;
    Ok(())
}

pub async fn connect(url: &str, max: u32) -> anyhow::Result<PgPool> {
    // Postgres compiles a query to machine code once its estimated cost is high. Keelson's queries are many and short,
    // and the compiling cost more than it saved: half a second on the aged report of a three-year ledger.
    let opts = PgConnectOptions::from_str(url)?.disable_statement_logging().options([("jit", "off")]);
    let pool = PgPoolOptions::new().max_connections(max).connect_with(opts).await.context("connect to database")?;
    // RLS is the tenant boundary: a privileged role would silently bypass it, so refuse to run.
    let (sup, bypass): (bool, bool) =
        sqlx::query_as("select rolsuper, rolbypassrls from pg_roles where rolname = current_user").fetch_one(&pool).await?;
    if sup || bypass {
        bail!("DATABASE_URL role must not be a superuser or have BYPASSRLS: tenant isolation depends on it");
    }
    Ok(pool)
}

/// A transaction with no tenant selected. Use for sign-in flows only.
pub async fn user_tx(pool: &PgPool, user: Option<Uuid>) -> Result<Tx> {
    let mut tx = pool.begin().await?;
    sqlx::query("select set_config('app.user_id', $1, true)")
        .bind(user.map(|u| u.to_string()).unwrap_or_default())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// A transaction that can only see and change rows of one tenant.
pub async fn tenant_tx(pool: &PgPool, tenant: Uuid, user: Uuid) -> Result<Tx> {
    let mut tx = pool.begin().await?;
    // One company's heavy report must not hold a connection forever.
    sqlx::query("select set_config('app.tenant_id', $1, true), set_config('app.user_id', $2, true), set_config('statement_timeout', '120s', true)")
        .bind(tenant.to_string())
        .bind(user.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
