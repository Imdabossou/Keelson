//! What a new company starts with: roles, chart of accounts, default accounts, tax codes, periods.
use crate::actions;
use crate::error::{AppError, Result, rule};
use chrono::Datelike;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

const TRIAL_DAYS: i32 = 30;

pub const ROLE_TEMPLATES: &[(&str, &[&str])] = &[
    ("Administrator", &["*"]),
    ("Accountant", &["gl.*", "ar.*", "ap.*", "cash.*", "assets.*", "expenses.*", "inventory.read", "sales.read", "purchasing.read", "projects.read"]),
    ("Sales", &["sales.*", "crm.*", "ar.read", "inventory.read", "screen:customers=edit"]),
    ("Purchasing", &["purchasing.*", "ap.read", "inventory.read", "screen:vendors=edit"]),
    ("Warehouse", &["inventory.*", "manufacturing.*", "sales.read", "purchasing.read"]),
    ("Projects", &["projects.*", "ar.read"]),
    ("Payroll", &["payroll.*", "projects.read"]),
    ("Service", &["service.*", "inventory.read", "ar.read"]),
    ("Customer portal", &["portal.read"]),
    ("Viewer", &["gl.read", "ar.read", "ap.read", "cash.read", "inventory.read", "sales.read", "purchasing.read", "projects.read", "crm.read", "manufacturing.read", "assets.read", "service.read"]),
];

/// Code, name, type, report section, control account, and the default-account roles it fills.
type ChartLine = (&'static str, &'static str, &'static str, &'static str, Option<&'static str>, &'static [&'static str]);

const CHART: &[ChartLine] = &[
    ("1000", "Current account", "asset", "Cash and bank", None, &[]),
    ("1010", "Savings account", "asset", "Cash and bank", None, &[]),
    ("1100", "Trade receivables", "asset", "Receivables", Some("ar"), &["ar"]),
    ("1150", "Retentions receivable", "asset", "Receivables", None, &["retention_receivable"]),
    ("2215", "Retentions payable", "liability", "Accruals", None, &["retention_payable"]),
    ("2228", "Subcontract costs not yet billed", "liability", "Accruals", None, &["subcontract_accrual"]),
    ("1200", "Inventory", "asset", "Inventory", Some("inventory"), &["inventory"]),
    ("1250", "Stock in transit", "asset", "Inventory", Some("inventory"), &["in_transit"]),
    ("1210", "Work in progress", "asset", "Inventory", None, &["wip"]),
    ("1400", "Intercompany balances", "asset", "Other current assets", None, &["intercompany"]),
    ("1350", "Prepaid expenses", "asset", "Other current assets", None, &["prepaid_expense"]),
    ("1300", "Input tax recoverable", "asset", "Other current assets", None, &["tax_input"]),
    ("1500", "Equipment", "asset", "Fixed assets", None, &[]),
    ("1510", "Accumulated depreciation", "asset", "Fixed assets", None, &[]),
    ("2000", "Trade payables", "liability", "Payables", Some("ap"), &["ap"]),
    ("2010", "Goods received not invoiced", "liability", "Payables", Some("grni"), &["grni"]),
    ("2020", "Landed costs clearing", "liability", "Payables", None, &["landed_clearing"]),
    ("2030", "Vendor returns clearing", "liability", "Payables", None, &["returns_clearing"]),
    ("2100", "Output tax payable", "liability", "Tax", None, &["tax_output"]),
    ("2200", "Accrued wages", "liability", "Accruals", None, &["labor_accrual"]),
    ("2210", "Net pay owed", "liability", "Accruals", None, &["net_pay"]),
    ("2220", "Payroll taxes owed", "liability", "Tax", None, &["payroll_liability"]),
    ("2225", "Pension contributions owed", "liability", "Accruals", None, &["pension_liability"]),
    ("2230", "Employee expenses owed", "liability", "Accruals", None, &["employee_expenses"]),
    ("2240", "Commissions owed", "liability", "Accruals", None, &["commission_accrual"]),
    ("2300", "Deferred revenue", "liability", "Accruals", None, &["deferred_revenue"]),
    ("2500", "Loans", "liability", "Long-term liabilities", None, &[]),
    ("3000", "Owner's capital", "equity", "Equity", None, &[]),
    ("3100", "Retained earnings", "equity", "Equity", None, &["retained"]),
    ("3900", "Opening balances", "equity", "Equity", None, &["opening_balances"]),
    ("4000", "Sales", "income", "Revenue", None, &["revenue"]),
    ("4100", "Service revenue", "income", "Revenue", None, &["service_revenue"]),
    ("4900", "Other income", "income", "Other income", None, &[]),
    ("4910", "Exchange gains and losses", "income", "Other income", None, &["fx"]),
    ("4940", "Discounts received", "income", "Other income", None, &["discount_received"]),
    ("4920", "Rounding differences", "income", "Other income", None, &["rounding"]),
    ("4930", "Gain or loss on asset disposal", "income", "Other income", None, &["asset_disposal"]),
    ("5000", "Cost of sales", "expense", "Cost of sales", None, &["cogs"]),
    ("5100", "Purchase price variance", "expense", "Cost of sales", None, &["ppv"]),
    ("5200", "Stock adjustments", "expense", "Cost of sales", None, &["inventory_adjustment"]),
    ("5300", "Project labour", "expense", "Cost of sales", None, &["labor_expense"]),
    ("5310", "Production labour absorbed", "expense", "Cost of sales", None, &["labor_absorbed"]),
    ("5320", "Production overhead absorbed", "expense", "Cost of sales", None, &["overhead_absorbed"]),
    ("6000", "Wages and salaries", "expense", "Overheads", None, &["wages"]),
    ("6010", "Employer payroll costs", "expense", "Overheads", None, &["employer_costs"]),
    ("6020", "Apprenticeship Levy", "expense", "Overheads", None, &["apprenticeship_levy"]),
    ("6100", "Rent", "expense", "Overheads", None, &[]),
    ("6200", "Utilities", "expense", "Overheads", None, &[]),
    ("6300", "Software and subscriptions", "expense", "Overheads", None, &[]),
    ("6400", "Travel", "expense", "Overheads", None, &[]),
    ("6500", "Professional fees", "expense", "Overheads", None, &[]),
    ("6710", "Discounts allowed", "expense", "Overheads", None, &["discount_allowed"]),
    ("6720", "Bad debts", "expense", "Overheads", None, &["bad_debts"]),
    ("6600", "Sales commissions", "expense", "Overheads", None, &["commission_expense"]),
    ("6900", "General expenses", "expense", "Overheads", None, &["expense"]),
    ("4950", "Interest charged", "income", "Other income", None, &["interest_income"]),
    ("6950", "Cash over and short", "expense", "Overheads", None, &["cash_over_short"]),
    ("7000", "Depreciation", "expense", "Overheads", None, &[]),
];

/// Everyone on staff can see requests waiting for approval and claim their own expenses.
fn staff_perms(role: &str, perms: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = perms.iter().map(|s| s.to_string()).collect();
    if !matches!(role, "Administrator" | "Customer portal") {
        out.push("approvals.read".into());
        out.push("reports.read".into());
        if role == "Accountant" {
            out.push("reports.write".into());
        }
        if !perms.contains(&"expenses.*") && role != "Viewer" {
            out.extend(["expenses.read".to_string(), "expenses.write".to_string()]);
        }
    }
    out
}

/// Creates a company and makes `user` its administrator. Runs inside the caller's transaction.
pub async fn create_tenant(c: &mut PgConnection, user: Uuid, name: &str, currency: &str) -> Result<Uuid> {
    let currency = currency.trim().to_uppercase();
    let known: bool = sqlx::query_scalar("select exists(select 1 from currencies where code = $1)").bind(&currency).fetch_one(&mut *c).await?;
    if !known {
        return rule(format!("{currency} is not a known currency code."));
    }
    let tenant = Uuid::new_v4();
    sqlx::query("select set_config('app.tenant_id', $1, true), set_config('app.user_id', $2, true)").bind(tenant.to_string()).bind(user.to_string()).execute(&mut *c).await?;
    sqlx::query("insert into tenants (id, name, base_currency, trial_ends_at) values ($1,$2,$3, now() + make_interval(days => $4))")
        .bind(tenant)
        .bind(name)
        .bind(&currency)
        .bind(TRIAL_DAYS)
        .execute(&mut *c)
        .await?;
    let mut admin = None;
    for (role, perms) in ROLE_TEMPLATES {
        let id: Uuid = sqlx::query_scalar("insert into roles (name, perms, builtin) values ($1,$2,true) returning id")
            .bind(role)
            .bind(staff_perms(role, perms))
            .fetch_one(&mut *c)
            .await?;
        if *role == "Administrator" {
            admin = Some(id);
        }
    }
    sqlx::query("insert into memberships (user_id, role_id) values ($1,$2)").bind(user).bind(admin.ok_or_else(|| AppError::Internal(anyhow::anyhow!("no admin role")))?).execute(&mut *c).await?;
    for (code, nm, ty, section, control, defaults) in CHART {
        let id: Uuid = sqlx::query_scalar("insert into accounts (code, name, type, section, control) values ($1,$2,$3,$4,$5) returning id")
            .bind(code)
            .bind(nm)
            .bind(ty)
            .bind(section)
            .bind(control)
            .fetch_one(&mut *c)
            .await?;
        for role in *defaults {
            sqlx::query("insert into account_defaults (role, account_id) values ($1,$2)").bind(role).bind(id).execute(&mut *c).await?;
        }
    }
    for (code, nm, rate) in [("STD", "Standard rate", "20"), ("RED", "Reduced rate", "5"), ("ZERO", "Zero rate", "0")] {
        sqlx::query("insert into tax_codes (code, name, rate) values ($1,$2,$3::numeric)").bind(code).bind(nm).bind(rate).execute(&mut *c).await?;
    }
    sqlx::query("update tenants set default_tax_code_id = (select id from tax_codes where code = 'STD') where id = app_tenant()").execute(&mut *c).await?;
    for (code, nm, days) in [("DUE", "Due on receipt", 0), ("NET14", "Net 14 days", 14), ("NET30", "Net 30 days", 30), ("NET60", "Net 60 days", 60)] {
        sqlx::query("insert into payment_terms (code, name, net_days) values ($1,$2,$3)").bind(code).bind(nm).bind(days).execute(&mut *c).await?;
    }
    sqlx::query("update accounts set intercompany = true where code = '1400'").execute(&mut *c).await?;
    for (level, days, subject, body) in [
        (1, 7, "A reminder about your account", "Our records show the invoices below are past their due date. If you have already paid, thank you, and please ignore this letter. If not, please pay them as soon as you can."),
        (2, 30, "Your account is overdue", "The invoices below are now well past their due date, and we have not heard from you. Please pay them within seven days, or contact us if there is a problem."),
        (3, 60, "Final reminder before further action", "Despite earlier reminders, the invoices below remain unpaid. Please pay them within seven days. If we do not hear from you, we may take further steps to recover this debt."),
    ] {
        sqlx::query("insert into dunning_levels (level, days_overdue, subject, body) values ($1,$2,$3,$4)").bind(level).bind(days).bind(subject).bind(body).execute(&mut *c).await?;
    }
    sqlx::query("insert into warehouses (code, name) values ('MAIN','Main warehouse')").execute(&mut *c).await?;
    let year = chrono::Local::now().year();
    for y in [year - 1, year, year + 1] {
        actions::generate_year(c, &json!({"year": y})).await?;
    }
    Ok(tenant)
}
