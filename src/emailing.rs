//! What a company's emails say. A template belongs to a kind of record and can use that record's fields, and those of the records
//! it points to, like {{number}} or {{customer.name}}. Only fields a screen declares can be used, so hidden ones, such as pay
//! details or bank accounts, can't be pulled into an email.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::meta::{Field, Res};
use axum::Json;
use axum::extract::{Path, State};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashSet;
use uuid::Uuid;

/// What an email is for, which decides the account it goes from.
pub const TASKS: &[(&str, &str)] = &[
    ("invoices", "Invoices and credit notes"),
    ("statements", "Statements"),
    ("reminders", "Payment reminders"),
    ("sales", "Quotes, orders and deliveries"),
    ("purchasing", "Purchase orders and requests"),
    ("service", "Service jobs and appointments"),
    ("support", "Support cases"),
    ("people", "Holiday and staff notices"),
    ("campaigns", "Campaigns"),
    ("reports", "Scheduled reports"),
    ("notices", "Triggers"),
];

/// The kinds of record templates exist for, and what their email is for unless a template says otherwise.
pub const RESOURCES: &[(&str, &str)] = &[
    ("ar_invoices", "invoices"),
    ("customers", "statements"),
    ("sales_orders", "sales"),
    ("sales_quotes", "sales"),
    ("shipments", "sales"),
    ("purchase_orders", "purchasing"),
    ("ap_payments", "purchasing"),
    ("ar_payments", "invoices"),
    ("requisitions", "purchasing"),
    ("vendor_quotes", "purchasing"),
    ("service_orders", "service"),
    ("service_appointments", "service"),
    ("cases", "support"),
    ("holiday_requests", "people"),
];

pub fn task_for(resource: &str) -> &'static str {
    RESOURCES.iter().find(|(r, _)| *r == resource).map_or("notices", |(_, t)| t)
}

/// Never available, even on screens that show them: an email can be forwarded anywhere.
const PRIVATE: &[&str] = &["bank_name", "sort_code", "account_number", "iban", "bic", "bank_changed_by", "bank_confirmed_by", "tax_reference", "tax_code", "date_of_birth", "gender", "annual_salary", "hourly_wage", "cost_rate", "bill_rate", "commission_rate", "cis_utr", "cis_verification", "credit_limit", "last_cost", "std_cost"];

fn usable(r: &Res, f: &Field) -> bool {
    !r.hidden.contains(&f.name) && !PRIVATE.contains(&f.name)
}

fn alias(f: &Field) -> String {
    match f.target {
        Some("customers") => "customer".into(),
        Some("vendors") => "vendor".into(),
        _ => f.name.trim_end_matches("_id").to_string(),
    }
}

fn nice(v: &str) -> String {
    let t = v.replace('_', " ");
    let mut c = t.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// A value as someone would read it: money to two places, dates in words.
fn shown(f: &Field, row: &Value) -> String {
    let v = &row[f.name];
    if f.kind == "ref" {
        return row[format!("{}__label", f.name)].as_str().map(str::to_string).unwrap_or_default();
    }
    let raw = match v {
        Value::Null => return String::new(),
        Value::String(s) => s.clone(),
        o => o.to_string(),
    };
    match f.kind {
        "money" => raw.parse::<Decimal>().map(|d| format!("{:.2}", d.round_dp(2))).unwrap_or(raw),
        "qty" | "decimal" => raw.parse::<Decimal>().map(|d| d.normalize().to_string()).unwrap_or(raw),
        "date" => raw.get(..10).and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).map(|d| d.format("%-d %B %Y").to_string()).unwrap_or(raw),
        "bool" => if raw == "true" { "Yes".into() } else { "No".into() },
        "enum" => nice(&raw),
        _ => raw,
    }
}

/// Everything a template for this kind of record can use.
pub fn variables(r: &Res) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for f in r.fields.iter().filter(|f| usable(r, f)) {
        if f.kind == "ref" {
            out.push((alias(f), f.label.to_string()));
            if let Some(target) = f.target.and_then(|t| crud::res(t).ok()) {
                for g in target.fields.iter().filter(|g| g.kind != "ref" && usable(target, g)) {
                    out.push((format!("{}.{}", alias(f), g.name), format!("{}: {}", f.label, g.label)));
                }
            }
        } else {
            out.push((f.name.to_string(), f.label.to_string()));
        }
    }
    if r.lines.is_some() {
        out.push(("lines".into(), "The lines, one to a row".into()));
    }
    for (k, l) in [("today", "Today's date"), ("company", "Your company's name"), ("company.email", "Your company's email"), ("company.phone", "Your company's phone"), ("company.address", "Your company's address")] {
        out.push((k.into(), l.into()));
    }
    out
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(i) = rest.find("{{") {
        let after = &rest[i + 2..];
        let Some(end) = after.find("}}") else { break };
        out.push(after[..end].trim().to_string());
        rest = &after[end + 2..];
    }
    out
}

/// A misspelt variable would go out as a blank in front of a customer, so it's refused when saving.
pub fn check_template(row: &Value) -> Result<()> {
    let resource = row["resource"].as_str().unwrap_or("");
    if !RESOURCES.iter().any(|(r, _)| *r == resource) {
        return rule("Templates can't be made for that kind of record.");
    }
    if let Some(task) = row["task"].as_str().filter(|t| !t.is_empty())
        && !TASKS.iter().any(|(k, _)| *k == task)
    {
        return rule("Choose what this email is for from the list.");
    }
    let known: HashSet<String> = variables(crud::res(resource)?).into_iter().map(|(k, _)| k).collect();
    for key in ["subject", "body", "to_expr"] {
        for t in tokens(row[key].as_str().unwrap_or("")) {
            if t.contains('<') {
                return rule("Formatting has been put on part of a {{variable}}, which splits it. Take the formatting off it, or add it again from the list.");
            }
            if !known.contains(&t) {
                return rule(format!("There's nothing called {{{{{t}}}}} for this kind of record. The list beside the template shows what can be used."));
            }
        }
    }
    Ok(())
}

/// A formatted template's wording is kept to what an email can safely carry, and a plain one to words alone, whichever
/// way it arrived. Then everything it uses is checked. Returns the template as it was saved.
pub async fn settle_template(c: &mut PgConnection, r: &Res, id: Uuid) -> Result<Value> {
    let (format, body): (String, String) = sqlx::query_as("select format, body from email_templates where id = $1").bind(id).fetch_one(&mut *c).await?;
    let tidy = match format.as_str() {
        "plain" if looks_formatted(&body) => crate::mail::text_of_html(&crate::mail::clean(&body, false)),
        "plain" => body.clone(),
        _ if !looks_formatted(&body) => crate::mail::html_of_text(&body),
        _ => crate::mail::clean(&body, false),
    };
    if tidy.trim().is_empty() {
        return rule("Write the message.");
    }
    if tidy != body {
        sqlx::query("update email_templates set body = $2 where id = $1").bind(id).bind(&tidy).execute(&mut *c).await?;
    }
    let row = crud::read_row(c, r, id).await?;
    check_template(&row)?;
    Ok(row)
}

fn looks_formatted(body: &str) -> bool {
    ["<p", "<br", "<div", "<span", "<h1", "<h2", "<h3", "<h4", "<hr", "<ul", "<ol", "<b>", "<strong", "<em", "<i>", "<u>", "<s>", "<a ", "<blockquote", "<table", "<img"].iter().any(|t| body.contains(t))
}

/// Saying a template is the usual one for its kind of record means the one before it no longer is.
pub async fn take_over_default(c: &mut PgConnection, resource: &str, except: Option<Uuid>) -> Result<()> {
    sqlx::query("update email_templates set is_default = false, version = version + 1 where resource = $1 and is_default and id is distinct from $2").bind(resource).bind(except).execute(&mut *c).await?;
    Ok(())
}

/// The values for one record, reaching into related records only where the wording asks for them.
pub async fn context(c: &mut PgConnection, r: &Res, id: Uuid, wording: &str) -> Result<Value> {
    let row = crud::read_row(c, r, id).await?;
    let mut out = Map::new();
    let wanted = tokens(wording);
    for f in r.fields.iter().filter(|f| usable(r, f)) {
        if f.kind != "ref" {
            out.insert(f.name.to_string(), json!(shown(f, &row)));
            continue;
        }
        let a = alias(f);
        out.insert(a.clone(), json!(shown(f, &row)));
        let prefix = format!("{a}.");
        if !wanted.iter().any(|t| *t == a || t.starts_with(&prefix)) {
            continue;
        }
        let (Some(target), Some(linked)) = (f.target.and_then(|t| crud::res(t).ok()), row[f.name].as_str().and_then(|s| s.parse::<Uuid>().ok())) else { continue };
        let other = crud::read_row(c, target, linked).await?;
        // On its own it reads as the name, not the code and name a picker shows.
        if let Some(name) = other["name"].as_str() {
            out.insert(a.clone(), json!(name));
        }
        for g in target.fields.iter().filter(|g| g.kind != "ref" && usable(target, g)) {
            out.insert(format!("{a}.{}", g.name), json!(shown(g, &other)));
        }
    }
    if let Some(lines) = &r.lines {
        let mut text = String::new();
        for l in row["lines"].as_array().into_iter().flatten() {
            let desc = l["description"].as_str().filter(|s| !s.is_empty()).map(str::to_string).or_else(|| l["item_id__label"].as_str().map(str::to_string)).unwrap_or_default();
            let parts: Vec<String> = lines.fields.iter().filter(|f| matches!(f.name, "qty" | "amount")).map(|f| shown(f, l)).filter(|s| !s.is_empty()).collect();
            text.push_str(&format!("{desc}  {}\n", parts.join("  ")));
        }
        out.insert("lines".into(), json!(text.trim_end()));
    }
    let t = sqlx::query("select name, doc_email, doc_phone, doc_address from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    out.insert("company".into(), json!(t.get::<String, _>("name")));
    out.insert("company.email".into(), json!(t.get::<Option<String>, _>("doc_email").unwrap_or_default()));
    out.insert("company.phone".into(), json!(t.get::<Option<String>, _>("doc_phone").unwrap_or_default()));
    out.insert("company.address".into(), json!(t.get::<Option<String>, _>("doc_address").unwrap_or_default()));
    out.insert("today".into(), json!(chrono::Local::now().date_naive().format("%-d %B %Y").to_string()));
    Ok(Value::Object(out))
}

pub struct Rendered {
    pub subject: String,
    pub body: crate::mail::Body,
    pub to: Option<String>,
    pub task: String,
    pub attach_pdf: bool,
}

/// Fills a template in for a record.
pub async fn render(c: &mut PgConnection, template: Uuid, id: Uuid, extra: &Value) -> Result<Rendered> {
    let t = sqlx::query("select resource, subject, body, task, to_expr, attach_pdf, format from email_templates where id = $1").bind(template).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("Choose one of this company's templates.".into()))?;
    let resource: String = t.get("resource");
    let r = crud::res(&resource)?;
    let (subject, body, to_expr): (String, String, Option<String>) = (t.get("subject"), t.get("body"), t.get("to_expr"));
    let mut ctx = context(c, r, id, &format!("{subject} {body} {}", to_expr.as_deref().unwrap_or(""))).await?;
    if let (Value::Object(m), Value::Object(e)) = (&mut ctx, extra) {
        for (k, v) in e {
            // A send that lays out its own lines knows better how they should read.
            if k == "lines" {
                m.insert(k.clone(), v.clone());
            } else {
                m.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    let fill = crate::automation::fill;
    // Formatted wording is filled in with values that can only ever be words, then made safe again as a whole,
    // so a value can't turn into a link somewhere it shouldn't.
    let body = if t.get::<String, _>("format") == "plain" {
        crate::mail::Body { text: fill(&body, &ctx), html: None, plain: true }
    } else {
        let html = crate::mail::clean(&crate::automation::fill_html(&body, &ctx), true);
        crate::mail::Body { text: crate::mail::text_of_html(&html), html: Some(html), plain: false }
    };
    Ok(Rendered {
        subject: fill(&subject, &ctx).lines().next().unwrap_or("").to_string(),
        body,
        to: to_expr.map(|e| fill(&e, &ctx).trim().to_string()).filter(|e| e.contains('@')),
        task: t.get::<Option<String>, _>("task").filter(|x| !x.is_empty()).unwrap_or_else(|| task_for(&resource).to_string()),
        attach_pdf: t.get("attach_pdf"),
    })
}

pub async fn default_template(c: &mut PgConnection, resource: &str) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar("select id from email_templates where resource = $1 and is_default and active").bind(resource).fetch_optional(&mut *c).await?)
}

/// The company's wording for a built-in email if it has any, or the built-in wording, and which account it should come from.
pub async fn wording(c: &mut PgConnection, resource: &str, id: Uuid, subject: String, body: String, extra: &Value) -> Result<(String, crate::mail::Body, String)> {
    Ok(match default_template(c, resource).await? {
        Some(t) => {
            let r = render(c, t, id, extra).await?;
            (r.subject, r.body, r.task)
        }
        None => (subject, body.into(), task_for(resource).to_string()),
    })
}

/// Who a record's email goes to if nobody says otherwise: the customer or vendor on it, or the contact.
pub async fn default_recipient(c: &mut PgConnection, r: &Res, row: &Value) -> Result<Option<String>> {
    for key in ["contact_id"] {
        if let Some(id) = row[key].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
            let e: Option<String> = sqlx::query_scalar("select email from contacts where id = $1").bind(id).fetch_optional(&mut *c).await?.flatten();
            if e.is_some() {
                return Ok(e);
            }
        }
    }
    let party = row["party_id"].as_str().or(row["account_id"].as_str()).and_then(|s| s.parse::<Uuid>().ok());
    if let Some(p) = party {
        return Ok(sqlx::query_scalar("select email from business_accounts where id = $1").bind(p).fetch_optional(&mut *c).await?.flatten());
    }
    if r.name == "holiday_requests"
        && let Some(e) = row["employee_id"].as_str().and_then(|s| s.parse::<Uuid>().ok())
    {
        return Ok(sqlx::query_scalar("select email from employees where id = $1").bind(e).fetch_optional(&mut *c).await?.flatten());
    }
    Ok(None)
}

/// The email button on a record: the template chosen or the usual one, to the address given or the usual one, with the PDF if it has one.
pub async fn send_record(ctx: &Ctx, st: &AppState, r: &Res, id: Uuid, p: &Value) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email isn't set up. Add an account under Email accounts.");
    }
    let mut tx = ctx.begin(st).await?;
    let mut row = crud::read_row(&mut tx, r, id).await?;
    let chosen = p.get("template_id").and_then(Value::as_str).and_then(|s| s.parse::<Uuid>().ok());
    let template = match chosen {
        Some(t) => t,
        None => default_template(&mut tx, r.name).await?.ok_or_else(|| AppError::Rule("There's no template for this yet. Add one under Email templates.".into()))?,
    };
    let of: Option<String> = sqlx::query_scalar("select resource from email_templates where id = $1").bind(template).fetch_optional(&mut *tx).await?;
    if of.as_deref() != Some(r.name) {
        return rule("That template is for a different kind of record.");
    }
    let m = render(&mut tx, template, id, &Value::Null).await?;
    let given = p.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let to = match given.or(m.to.clone()) {
        Some(t) => t,
        None => default_recipient(&mut tx, r, &row).await?.ok_or_else(|| AppError::Rule("There's no email address for this. Enter one to send to.".into()))?,
    };
    let attachment = if m.attach_pdf { crate::documents::pdf_for(&mut tx, ctx, r.name, id).await? } else { None };
    crate::gl::audit(&mut tx, ctx, r.name, Some(id), "email", None, Some(&json!({"to": to}))).await?;
    tx.commit().await?;
    crate::mailbox::send(st, ctx.tenant_id, &m.task, &to, &m.subject, m.body, attachment).await.map_err(|e| AppError::Rule(format!("{e:#}")))?;
    crud::redact(ctx, r, &mut row);
    Ok(Json(json!({"record": row, "redirect": null, "message": format!("Sent to {to}.")})))
}

pub async fn list_variables(ctx: Ctx, Path(resource): Path<String>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    if !RESOURCES.iter().any(|(r, _)| *r == resource) {
        return rule("Templates can't be made for that kind of record.");
    }
    let r = crud::res(&resource)?;
    // Grouped by where it comes from. The odd technical field still works if typed, but needn't crowd the list.
    let quiet = ["latitude", "longitude", "charge_interest", "on_hold", "active", "discount_percent", "use_bins", "require_packing", "default_bin", "is_default", "decimals", "from_portal", "order_type", "budget_hours", "budget_cost", "budget_revenue"];
    let rows: Vec<Value> = variables(r)
        .into_iter()
        .filter(|(key, _)| !quiet.contains(&key.rsplit('.').next().unwrap_or(key)))
        .map(|(key, label)| {
            let group = match key.split_once('.') {
                _ if key == "company" => "Your company".to_string(),
                Some(("company", _)) => "Your company".to_string(),
                Some((_, _)) => label.split(": ").next().unwrap_or("Related").to_string(),
                None => format!("This {}", r.singular.to_lowercase()),
            };
            let label = label.split(": ").last().unwrap_or(&label).to_string();
            json!({"key": key, "label": label, "group": group})
        })
        .collect();
    Ok(Json(json!({"variables": rows})))
}

/// The template filled in with a real record, so what's being sent can be seen first. Nothing goes out.
pub async fn preview(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let resource: String = sqlx::query_scalar("select resource from email_templates where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let r = crud::res(&resource)?;
    let latest: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select t.id from {} t where true{} limit 1", r.table, crud::fixed_where(r, "t")))).fetch_optional(&mut *tx).await?;
    let Some(latest) = latest else { return Ok(Json(json!({"empty": true}))) };
    let m = render(&mut tx, id, latest, &Value::Null).await?;
    let row = crud::read_row(&mut tx, r, latest).await?;
    let to = match m.to.clone() {
        Some(t) => Some(t),
        None => default_recipient(&mut tx, r, &row).await?,
    };
    let company: String = sqlx::query_scalar("select name from tenants where id = app_tenant()").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    // The page as it will arrive, less the logo, which travels inside the message.
    let inner = m.body.inner();
    let page = inner.as_deref().map(|inner| crate::mail::page_of(inner, &company, false));
    Ok(Json(json!({"subject": m.subject, "body": m.body.text, "page": page, "html": inner, "company": company, "to": to, "task": m.task, "from_record": latest})))
}

/// The policy for the email preview page: it shows the email's own styles and pictures from the web, and nothing in it can run,
/// send anything or be framed outside the app.
const PREVIEW_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src https: data:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'; sandbox";

/// The template filled in with the latest record, as the page the reader gets: the email's own styles, and the company's
/// logo where it will be. Shown framed inside the template, light or dark like the app.
pub async fn preview_page(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>) -> Result<axum::response::Response> {
    use axum::http::header;
    use axum::response::IntoResponse;
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let resource: String = sqlx::query_scalar("select resource from email_templates where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let r = crud::res(&resource)?;
    let latest: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select t.id from {} t where true{} limit 1", r.table, crud::fixed_where(r, "t")))).fetch_optional(&mut *tx).await?;
    let (company, logo): (String, Option<Vec<u8>>) = sqlx::query_as("select name, logo_jpeg from tenants where id = app_tenant()").fetch_one(&mut *tx).await?;
    let page = match latest {
        None => crate::mail::page_of("<p>There\u{2019}s no record of this kind yet to try it on.</p>", &company, false),
        Some(latest) => {
            let m = render(&mut tx, id, latest, &Value::Null).await?;
            match m.body.inner() {
                Some(inner) => crate::mail::page_of(&inner, &company, logo.is_some()),
                // Plain text is shown as the words alone, as a mail program would.
                None => format!("<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light dark\"></head><body style=\"margin:0;padding:16px;font-family:ui-monospace,Menlo,Consolas,monospace;font-size:14px;white-space:pre-wrap\">{}</body></html>", m.body.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")),
            }
        }
    };
    tx.commit().await?;
    let picture = logo.map(|j| format!("data:image/jpeg;base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, j))).unwrap_or_default();
    let page = page.replace(&format!("cid:{}", crate::mail::LOGO_ID), &picture);
    let scheme = if q.get("theme").map(String::as_str) == Some("dark") { "dark" } else { "light" };
    let page = page.replacen("<head>", &format!("<head><style>:root{{color-scheme:{scheme}}}</style>"), 1);
    Ok(([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CONTENT_SECURITY_POLICY, PREVIEW_POLICY), (header::CACHE_CONTROL, "no-store")], page).into_response())
}
