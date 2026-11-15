//! Copies a company into a new test company, and deletes test companies. The copy is what makes a test company worth
//! having, so it has to be right: nothing leaves unless it is on the list below, secrets and pay never travel, and
//! the copy only happens if afterwards it provably matches what it came from.
//!
//! Records keep their ids. Every table but one is keyed by company and id together, so the same id in two companies
//! is two separate records, every link between records still holds, and nothing needs rewriting.
//!
//! This is the one place that works across companies, so it runs as the database owner, with triggers off for its
//! one transaction: rows are being placed as they already are, not created. The checks at the end stand in for them.
use crate::AppState;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection, Row};
use std::str::FromStr;
use uuid::Uuid;

/// Copied as they are. A table on neither this list nor `LEFT_OUT` stays behind, and a test fails until it is
/// put on one, so a new table can't quietly start travelling.
pub const COPIED: &[&str] = &[
    "account_defaults", "accounts", "activities", "allocation_lines", "allocation_rules", "allocation_runs", "applications",
    "approval_requests", "approval_rules", "asset_book_classes", "asset_book_entries", "asset_books", "asset_classes", "assets",
    "assignment_rule_people", "assignment_rules", "automation_rules", "automation_schedules", "bank_accounts", "bank_rules", "bank_statement_lines",
    "bank_transfers", "bin_moves", "bins", "blanket_lines", "blanket_orders", "bom_lines", "bom_revisions",
    "boms", "branches", "budget_months", "budgets", "business_accounts", "campaign_members", "campaigns", "cases",
    "cash_txns", "commission_entries", "configurator_options", "configurator_rules", "configurators", "contacts", "contract_bill_lines",
    "contract_bills", "contract_lines", "contract_usage", "contracts", "cost_centers", "cost_codes", "credit_refunds",
    "custom_fields", "custom_reports", "custom_values", "customer_classes", "customer_return_lines", "customer_returns", "customer_sites",
    "daily_reports", "dashboard_layouts", "dashboards", "deferral_entries", "deferrals", "demand_forecasts", "depreciation_entries", "disassemblies", "document_layouts",
    "dunning_letters", "dunning_levels", "email_templates", "employee_skills", "employees", "engineering_change_lines", "engineering_changes",
    "equipment", "exchange_rates", "expense_claim_lines", "expense_claims", "fiscal_periods", "fx_revaluation_lines", "fx_revaluations",
    "holiday_requests", "import_mappings", "data_imports", "invoice_adjustments", "invoice_interest", "invoice_lines", "invoice_tax_lines",
    "invoices", "item_classes", "item_substitutes", "item_uoms", "items", "journal_lines", "journals",
    "kb_articles", "kit_components", "landed_costs", "leads", "ledger_adjustment_lines", "ledger_adjustments", "ledgers",
    "machine_events", "machines", "maintenance_plans", "mfg_estimate_lines", "mfg_estimates", "minimum_wages", "non_working_days", "notes",
    "numbering", "opening_batches", "opportunities", "pay_groups", "payment_lines", "payment_run_lines", "payment_runs",
    "payment_terms", "payments", "payroll_rate_bands", "payroll_rates", "pick_waves", "pos_refund_lines", "pos_refunds",
    "pos_registers", "pos_sales", "pos_sessions", "price_list_lines", "price_lists", "production_operations", "production_orders", "production_outputs",
    "project_budgets", "project_changes", "project_drawings", "project_milestones", "project_rates", "project_rfis", "project_submittals",
    "project_tasks", "projects", "promotions", "purchase_order_lines", "purchase_orders", "reason_codes", "receipt_lines",
    "receipts", "recurring_templates", "requisition_lines", "requisitions", "rfq_lines", "rfqs", "role_layouts",
    "roles", "routing_steps", "sales_order_lines", "sales_orders", "scan_receipts", "service_appointments", "service_order_lines",
    "service_orders", "service_template_lines", "service_templates", "shipment_lines", "shipment_picks", "shipments", "shop_floor_logs",
    "skills", "statutory_rates", "stock_balances", "stock_count_lines", "stock_counts", "stock_doc_lines", "stock_docs",
    "stock_layers", "stock_locations", "stock_move_lots", "stock_moves", "tax_codes", "tax_components", "tax_returns", "income_tax_updates", "income_tax_update_lines",
    "tax_zone_rules", "tax_zones", "time_entries", "transfer_order_lines", "transfer_orders", "vehicles", "vendor_classes",
    "vendor_items", "vendor_statement_lines", "vendor_statements", "vendor_quote_lines", "vendor_quotes", "vendor_return_lines", "vendor_returns", "warehouses", "work_center_load",
    "work_center_shifts", "work_centers", "workflow_positions", "workflow_states", "workflow_transitions", "workflows",
];

/// Never copied: people's access, secrets and connections to the outside world, what individuals are paid, and files.
pub const LEFT_OUT: &[&str] = &[
    "scim_settings", "scim_groups", "scim_group_members", "scim_role_maps",
    "domain_claims", "ldap_configs", "ldap_role_maps",
    "api_tokens", "approval_delegates", "attachments", "audit_log", "branch_access", "custom_themes", "edi_messages",
    "edi_partners", "email_log", "email_routes", "data_exports", "holiday_adjustments", "intercompany_links", "invites",
    "job_runs", "mailboxes", "memberships", "online_payment_settings", "online_payments", "pay_run_amounts", "pay_run_lines",
    "pay_run_statutory", "pay_runs", "pension_letters", "print_agents", "print_jobs", "print_rules", "printers",
    "rti_submissions", "shop_connections", "shop_fulfilments", "shop_orders", "sso_configs", "sso_identities", "statutory_absences",
    "tax_connections", "unsubscribe_tokens", "user_favourites", "user_list_widths", "webhook_deliveries", "webhook_endpoints", "workflow_history",
];

/// Columns in copied tables that stay blank in the copy, and take their default: bank and tax details, and what
/// identifies or pays a member of staff. Also links to records that were left out.
pub const BLANKED: &[(&str, &[&str])] = &[
    ("bank_accounts", &["iban", "feed_requisition_id", "feed_account_id", "feed_synced_at"]),
    ("business_accounts", &["bank_name", "sort_code", "account_number", "iban", "bic", "bank_changed_by", "bank_changed_at", "bank_confirmed_by", "bank_confirmed_at", "cis_utr", "cis_verification"]),
    ("employees", &["annual_salary", "hourly_wage", "tax_code", "tax_reference", "date_of_birth", "gender", "address", "postcode", "student_loan_plan", "postgraduate_loan"]),
    ("time_entries", &["pay_line_id", "wage_run_id"]),
    ("holiday_requests", &["pay_line_id"]),
    ("automation_schedules", &["data_export_id", "email_to"]),
];

/// Copied from the company itself. Everything else about it, billing, filing logins, bank details on documents and
/// address limits, is left behind; a test fails if a new column is on neither list.
pub const COMPANY_COPIED: &[&str] = &[
    "base_currency", "plan_code", "trial_ends_at", "subscription_status", "require_2fa", "vrn", "small_employer", "employment_allowance", "doc_address", "doc_phone", "doc_email",
    "doc_tax_number", "doc_footer", "logo_jpeg", "levy_payer", "levy_allowance", "cis_against_paye", "session_idle_minutes", "hidden_modules", "menu_style", "assistant", "ownership_percent", "setup_dismissed", "default_tax_code_id",
    "year_start_month", "vat_scheme", "holiday_year_month", "working_days", "timesheet_approval", "retention_years", "portal_auto_confirm", "balance_branches",
];
pub const COMPANY_LEFT_OUT: &[&str] = &[
    "id", "name", "status", "created_at", "stripe_customer_id", "stripe_subscription_id", "paye_reference", "accounts_office_ref", "corporation_tax_ref", "nino", "itsa_business_id", "doc_bank_details", "rti_sender_id", "rti_password_enc",
    "allowed_ips", "theme", "kind", "copied_from_name", "copied_at",
];

async fn owner(st: &AppState) -> Result<PgConnection> {
    let Some(url) = st.cfg.admin_database_url.as_deref() else {
        return rule("Copying and deleting companies needs DATABASE_ADMIN_URL to be set on the server.");
    };
    let opts = PgConnectOptions::from_str(url).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(opts.connect().await.map_err(|e| anyhow::anyhow!("{e}"))?)
}

async fn columns(c: &mut PgConnection, table: &str) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar("select column_name::text from information_schema.columns where table_schema = 'public' and table_name = $1 order by ordinal_position").bind(table).fetch_all(&mut *c).await?)
}

fn quoted(names: &[String]) -> String {
    names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ")
}

/// Every link from a table into another must lead somewhere. Run on the copy with triggers off, this does the job
/// the database's own checks would have done, and catches a link into something left out.
async fn broken_links(c: &mut PgConnection, tenant: Uuid) -> Result<Option<String>> {
    let links = sqlx::query(
        "select con.conrelid::regclass::text as child, con.confrelid::regclass::text as parent,
           (select array_agg(a.attname::text order by k.ord) from unnest(con.conkey) with ordinality k(n, ord) join pg_attribute a on a.attrelid = con.conrelid and a.attnum = k.n) as child_cols,
           (select array_agg(a.attname::text order by k.ord) from unnest(con.confkey) with ordinality k(n, ord) join pg_attribute a on a.attrelid = con.confrelid and a.attnum = k.n) as parent_cols
         from pg_constraint con where con.contype = 'f' and con.connamespace = 'public'::regnamespace",
    )
    .fetch_all(&mut *c)
    .await?;
    for l in links {
        let child: String = l.get("child");
        if !COPIED.contains(&child.as_str()) {
            continue;
        }
        let parent: String = l.get("parent");
        let (cc, pc): (Vec<String>, Vec<String>) = (l.get("child_cols"), l.get("parent_cols"));
        let on = cc.iter().zip(&pc).map(|(a, b)| format!("p.\"{b}\" = c.\"{a}\"")).collect::<Vec<_>>().join(" and ");
        let filled = cc.iter().map(|a| format!("c.\"{a}\" is not null")).collect::<Vec<_>>().join(" and ");
        let sql = format!("select count(*) from \"{child}\" c where c.tenant_id = $1 and {filled} and not exists (select 1 from \"{parent}\" p where {on})");
        let bad: i64 = sqlx::query_scalar(AssertSqlSafe(sql)).bind(tenant).fetch_one(&mut *c).await?;
        if bad > 0 {
            return Ok(Some(format!("{bad} rows in {child} point at {parent}, which isn't there ({})", cc.join(", "))));
        }
    }
    Ok(None)
}

/// The ledger, account by account: what the copy adds up to has to be what the original adds up to.
const LEDGER: &str = "select l.account_id, sum(l.debit) as debit, sum(l.credit) as credit from journal_lines l where l.tenant_id = $1 group by l.account_id order by l.account_id";

/// Copies every listed table, checking each came across whole. Returns how many rows that was.
async fn copy_rows(c: &mut PgConnection, source: Uuid, target: Uuid) -> Result<i64> {
    let mut total = 0;
    for table in COPIED {
        let blanked = BLANKED.iter().find(|(t, _)| t == table).map_or(&[][..], |(_, cols)| *cols);
        let cols: Vec<String> = columns(c, table).await?.into_iter().filter(|n| n != "tenant_id" && !blanked.contains(&n.as_str())).collect();
        let list = quoted(&cols);
        let done = sqlx::query(AssertSqlSafe(format!("insert into \"{table}\" (tenant_id, {list}) select $2, {list} from \"{table}\" where tenant_id = $1"))).bind(source).bind(target).execute(&mut *c).await?;
        let there: i64 = sqlx::query_scalar(AssertSqlSafe(format!("select count(*) from \"{table}\" where tenant_id = $1"))).bind(source).fetch_one(&mut *c).await?;
        if i64::try_from(done.rows_affected()).unwrap_or(-1) != there {
            return Err(anyhow::anyhow!("copy of {table} came to {} rows, not {there}", done.rows_affected()).into());
        }
        total += there;
    }
    Ok(total)
}

/// A company's own themes have ids of their own, so they get new ones, and the choice of theme follows.
async fn copy_themes(c: &mut PgConnection, source: Uuid, target: Uuid) -> Result<()> {
    let current: String = sqlx::query_scalar("select theme from tenants where id = $1").bind(source).fetch_one(&mut *c).await?;
    if crate::themes::INCLUDED.contains(&current.as_str()) {
        sqlx::query("update tenants set theme = $2 where id = $1").bind(target).bind(&current).execute(&mut *c).await?;
    }
    let themes: Vec<Uuid> = sqlx::query_scalar("select id from custom_themes where tenant_id = $1").bind(source).fetch_all(&mut *c).await?;
    for old in themes {
        let new: Uuid = sqlx::query_scalar(
            "insert into custom_themes (tenant_id, name, font, light, dark, login_style, login_heading, login_message, login_image, login_image_type, motion)
             select $2, name, font, light, dark, login_style, login_heading, login_message, login_image, login_image_type, motion from custom_themes where id = $1 returning id",
        )
        .bind(old)
        .bind(target)
        .fetch_one(&mut *c)
        .await?;
        if current == old.to_string() {
            sqlx::query("update tenants set theme = $2 where id = $1").bind(target).bind(new.to_string()).execute(&mut *c).await?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct CopyBody {
    pub name: String,
}

pub async fn copy(ctx: Ctx, State(st): State<AppState>, headers: HeaderMap, Json(b): Json<CopyBody>) -> Result<Json<Value>> {
    let su = ctx::session_user(&st, &headers).await?;
    su.need_full_session()?;
    ctx.need("admin.write")?;
    if ctx.read_only || su.sso_tenant.is_some() {
        return Err(AppError::Forbidden("Your role does not allow this.".into()));
    }
    let name = b.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 120 {
        return rule("Give the test company a name of up to 120 characters.");
    }
    st.limiter.hit(&format!("company-copy:{}", ctx.user_id), 10, std::time::Duration::from_secs(3600))?;
    let source = ctx.tenant_id;
    let target = Uuid::new_v4();

    let mut c = owner(&st).await?;
    let mut tx = c.begin().await?;
    // One consistent moment of the original, whatever else people are doing in it.
    sqlx::query("set transaction isolation level repeatable read").execute(&mut *tx).await?;
    sqlx::query("set local session_replication_role = replica").execute(&mut *tx).await.map_err(|_| anyhow::anyhow!("the database owner may not switch triggers off"))?;
    let carried = quoted(&COMPANY_COPIED.iter().map(ToString::to_string).collect::<Vec<_>>());
    let done = sqlx::query(AssertSqlSafe(format!(
        "insert into tenants (id, name, kind, copied_from_name, copied_at, {carried}) select $2, $3, 'test', name, now(), {carried} from tenants where id = $1"
    )))
    .bind(source)
    .bind(target)
    .bind(&name)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Err(AppError::NotFound);
    }
    let rows = copy_rows(&mut tx, source, target).await?;
    copy_themes(&mut tx, source, target).await?;

    // The person copying it gets in, with their own role if it can run the company, otherwise a full one.
    let role: Option<Uuid> = sqlx::query_scalar(
        "select r.id from memberships m join roles r on r.tenant_id = m.tenant_id and r.id = m.role_id where m.tenant_id = $1 and m.user_id = $2 and ('*' = any(r.perms) or 'admin.*' = any(r.perms))",
    )
    .bind(source)
    .bind(ctx.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let role = match role {
        Some(r) => r,
        None => sqlx::query_scalar("select id from roles where tenant_id = $1 and ('*' = any(perms) or 'admin.*' = any(perms)) order by name limit 1").bind(target).fetch_one(&mut *tx).await?,
    };
    sqlx::query("insert into memberships (tenant_id, user_id, role_id) values ($1,$2,$3)").bind(target).bind(ctx.user_id).bind(role).execute(&mut *tx).await?;

    // Proof, before anything is kept.
    if let Some(why) = broken_links(&mut tx, target).await? {
        return Err(anyhow::anyhow!("company copy failed its check: {why}").into());
    }
    let ledger = |rows: Vec<sqlx::postgres::PgRow>| rows.iter().map(|r| (r.get::<Uuid, _>("account_id"), r.get::<rust_decimal::Decimal, _>("debit"), r.get::<rust_decimal::Decimal, _>("credit"))).collect::<Vec<_>>();
    let from = ledger(sqlx::query(LEDGER).bind(source).fetch_all(&mut *tx).await?);
    let to = ledger(sqlx::query(LEDGER).bind(target).fetch_all(&mut *tx).await?);
    if from != to {
        return Err(anyhow::anyhow!("company copy failed its check: the ledger doesn't match").into());
    }
    tx.commit().await?;
    c.close().await.ok();

    sqlx::query("update sessions set active_tenant_id = $1 where token_hash = $2").bind(target).bind(&su.token_hash).execute(&st.pool).await?;
    let mut tx = ctx.begin(&st).await?;
    crate::gl::audit(&mut tx, &ctx, "tenants", Some(source), "copied to a test company", None, Some(&json!({"name": name, "rows": rows}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"id": target, "rows": rows})))
}

#[derive(Deserialize)]
pub struct DeleteBody {
    /// Typed by the person, so the wrong company can't go by a slip.
    pub name: String,
}

/// Takes away a test company completely. Production companies can't be deleted this way, however it is asked.
pub async fn delete(ctx: Ctx, State(st): State<AppState>, headers: HeaderMap, Json(b): Json<DeleteBody>) -> Result<Json<Value>> {
    let su = ctx::session_user(&st, &headers).await?;
    su.need_full_session()?;
    ctx.need("admin.write")?;
    let tenant = ctx.tenant_id;
    let mut c = owner(&st).await?;
    let mut tx = c.begin().await?;
    let row = sqlx::query("select name, kind from tenants where id = $1 for update").bind(tenant).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("kind") != "test" {
        return rule("Only a test company can be deleted.");
    }
    if b.name.trim() != row.get::<String, _>("name") {
        return rule("Type the company's name exactly to delete it.");
    }
    sqlx::query("set local session_replication_role = replica").execute(&mut *tx).await.map_err(|_| anyhow::anyhow!("the database owner may not switch triggers off"))?;
    let tables: Vec<String> = sqlx::query_scalar(
        "select c.table_name::text from information_schema.columns c join information_schema.tables t using (table_schema, table_name) where c.column_name = 'tenant_id' and c.table_schema = 'public' and t.table_type = 'BASE TABLE'",
    )
    .fetch_all(&mut *tx)
    .await?;
    for table in tables {
        sqlx::query(AssertSqlSafe(format!("delete from \"{table}\" where tenant_id = $1"))).bind(tenant).execute(&mut *tx).await?;
    }
    // With triggers off the database won't follow these for itself.
    sqlx::query("update sessions set active_tenant_id = null where active_tenant_id = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from sessions where sso_tenant_id = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from sso_states where company = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from tax_oauth_states where company = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from login_links where company = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from managed_domains where company = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from scim_tokens where company = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("update users set managed_by = null where managed_by = $1").bind(tenant).execute(&mut *tx).await?;
    sqlx::query("delete from tenants where id = $1").bind(tenant).execute(&mut *tx).await?;
    tx.commit().await?;
    c.close().await.ok();
    Ok(Json(json!({"ok": true})))
}
