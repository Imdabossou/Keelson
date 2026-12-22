//! Workflow actions on records: the buttons on each screen.
use crate::AppState;
use sqlx::AssertSqlSafe;
use crate::calc::{DepMethod, monthly_depreciation};
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use crate::meta::{self, Action, Res};
use crate::operations;
use crate::orders;
use crate::stock;
use crate::subledger::{self, Source};
use axum::Json;
use axum::extract::{Path, State};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::str::FromStr;
use uuid::Uuid;

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

fn p_date(p: &Value, key: &str) -> Result<NaiveDate> {
    match p.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| AppError::BadRequest(format!("{key} must be a date, YYYY-MM-DD."))),
        None => Ok(today()),
    }
}

fn p_dec(p: &Value, key: &str) -> Result<Option<Decimal>> {
    let v = p.get(key);
    let s = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(Value::String(s)) => s.clone(),
        Some(o) => o.to_string(),
    };
    Decimal::from_str(&s).map(Some).map_err(|_| AppError::BadRequest(format!("{key} must be a number.")))
}

fn p_uuid(p: &Value, key: &str) -> Result<Uuid> {
    p.get(key).and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).ok_or_else(|| AppError::Rule(format!("Choose a value for {key}.")))
}

fn find_action<'a>(list: &'a [Action], name: &str) -> Result<&'a Action> {
    list.iter().find(|a| a.name == name).ok_or(AppError::NotFound)
}

/// Copies a document's editable fields and lines to a new draft, dated today.
pub async fn duplicate(c: &mut PgConnection, ctx: &Ctx, r: &Res, id: Uuid) -> Result<Uuid> {
    let row = crud::read_row(c, r, id).await?;
    let mut body = serde_json::Map::new();
    for f in r.fields.iter().filter(|f| !f.readonly && !matches!(f.name, "date" | "due_date")) {
        if let Some(v) = row.get(f.name) {
            body.insert(f.name.to_string(), v.clone());
        }
    }
    // The copy has its own date, so it takes the exchange rate for that day rather than the original's.
    if row.get("currency").is_some() && r.name != "exchange_rates" {
        body.remove("rate");
    }
    if let (Some(l), Some(Value::Array(lines))) = (&r.lines, row.get("lines")) {
        let copied = lines
            .iter()
            .map(|line| Value::Object(l.fields.iter().filter(|f| !f.readonly).filter_map(|f| line.get(f.name).map(|v| (f.name.to_string(), v.clone()))).collect()))
            .collect();
        body.insert("lines".into(), Value::Array(copied));
    }
    crud::create_record(c, ctx, r, body).await
}

pub async fn run(ctx: Ctx, State(st): State<AppState>, Path((name, id, action)): Path<(String, Uuid, String)>, headers: axum::http::HeaderMap, body: Option<Json<Value>>) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    let a = find_action(&r.actions, &action)?;
    ctx.need_action(r, a.perm)?;
    let params = body.map(|b| b.0).unwrap_or(Value::Null);
    if action == "email_remittances" {
        return crate::documents::email_run_remittances(&ctx, &st, id).await;
    }
    if action == "email" && matches!(r.name, "ar_payments" | "ap_payments") {
        return crate::documents::email_payment(&ctx, &st, r, id, &params).await;
    }
    if action == "email" {
        return email_invoice(&ctx, &st, r, id, &params).await;
    }
    if action == "email_quote" {
        return crate::rfq::email_quote(&ctx, &st, id).await;
    }
    if action == "email_statement" {
        return crate::documents::email_statement(&ctx, &st, id, &params).await;
    }
    if action == "email_letter" {
        return crate::documents::email_letter(&ctx, &st, id).await;
    }
    if action == "file" {
        return crate::hmrc::file_return(&ctx, &st, id, &params, &crate::auth::client_ip(&st, &headers)).await;
    }
    if r.name == "income_tax_updates" && action == "send_update" {
        return crate::income_tax::send(&ctx, &st, id, &params, &crate::auth::client_ip(&st, &headers)).await;
    }
    if r.name == "income_tax_updates" && action == "tax_estimate" {
        return crate::income_tax::estimate(&ctx, &st, id, &params, &crate::auth::client_ip(&st, &headers)).await;
    }
    // These talk to an outside service, so they run outside a database transaction.
    if action == "pay_link" {
        let url = crate::pay::create_link(&ctx, &st, id).await?;
        return Ok(Json(json!({"url": url, "message": format!("Send this link to the customer: {url}")})));
    }
    if action == "connect_feed" {
        let url = crate::bankfiles::connect_feed(&ctx, &st, id, params.get("institution_id").and_then(Value::as_str).unwrap_or("")).await?;
        return Ok(Json(json!({"url": url, "go": true})));
    }
    if action == "sync_feed" {
        let message = crate::bankfiles::sync_feed(&ctx, &st, id).await?;
        return Ok(Json(json!({"message": message})));
    }
    if action == "email_members" {
        return crate::depth::email_campaign(&ctx, &st, id).await;
    }
    if action == "set_shop_token" {
        let token = params.get("token").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| AppError::Rule("Enter the access token.".into()))?;
        let enc = st.vault.encrypt(token)?;
        let mut tx = ctx.begin(&st).await?;
        let done = sqlx::query("update shop_connections set api_token_enc = $2, version = version + 1 where id = $1").bind(id).bind(enc).execute(&mut *tx).await?;
        if done.rows_affected() == 0 {
            return Err(AppError::NotFound);
        }
        gl::audit(&mut tx, &ctx, r.name, Some(id), "set access token", None, None).await?;
        tx.commit().await?;
        return Ok(Json(json!({"message": "Access token saved."})));
    }
    if r.name == "edi_partners" {
        match action.as_str() {
            "set_transport_secret" => return Ok(Json(crate::edi_transport::set_secret(&ctx, &st, id, params.get("secret").and_then(Value::as_str).unwrap_or("")).await?)),
            "read_host_key" => return Ok(Json(crate::edi_transport::host_key_action(&ctx, &st, id).await?)),
            "collect_now" => {
                let n = crate::edi_transport::collect(&st, ctx.tenant_id, id).await.map_err(AppError::Rule)?;
                return Ok(Json(json!({"message": format!("Collected {n} file{}.", if n == 1 { "" } else { "s" })})));
            }
            _ => {}
        }
    }
    if r.name == "data_exports" {
        match action.as_str() {
            "run" => return Ok(Json(json!({"message": crate::data_io::run_export(&ctx, &st, id).await?}))),
            "set_export_secret" => return crate::data_io::set_export_secret(&ctx, &st, id, params.get("secret").and_then(Value::as_str).unwrap_or("")).await,
            _ => {}
        }
    }
    if r.name == "data_imports" && action == "run" {
        return Ok(Json(json!({"message": crate::data_io::run_import(&ctx, &st, id, params.get("csv").and_then(Value::as_str).unwrap_or("")).await?})));
    }
    if action == "submit_fps" {
        return Ok(Json(crate::rti::submit(&ctx, &st, "fps", Some(id), None).await?));
    }
    if r.name == "rti_submissions" && action == "poll" {
        ctx.need("payroll.post")?;
        crate::rti::poll_one(&st, ctx.tenant_id, id).await.map_err(|e| AppError::Rule(e.to_string()))?;
        let mut tx = ctx.begin(&st).await?;
        let mut row = crud::read_row(&mut tx, r, id).await?;
        tx.commit().await?;
        crud::redact(&ctx, r, &mut row);
        return Ok(Json(json!({"record": row})));
    }
    if action == "send_email" {
        return crate::emailing::send_record(&ctx, &st, r, id, &params).await;
    }
    if action == "new_secret" {
        return Ok(Json(crate::webhooks::new_secret(&ctx, &st, id, r).await?));
    }
    if action == "set_secret" {
        let secret = params.get("secret").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| AppError::Rule("Enter the secret.".into()))?;
        let enc = st.vault.encrypt(secret)?;
        let mut tx = ctx.begin(&st).await?;
        let done = sqlx::query("update shop_connections set secret_enc = $2, version = version + 1 where id = $1").bind(id).bind(enc).execute(&mut *tx).await?;
        if done.rows_affected() == 0 {
            return Err(AppError::NotFound);
        }
        gl::audit(&mut tx, &ctx, r.name, Some(id), "set secret", None, None).await?;
        tx.commit().await?;
        return Ok(Json(json!({"message": "Secret saved."})));
    }
    let mut tx = ctx.begin(&st).await?;
    let mut before = crud::read_row(&mut tx, r, id).await?;
    // A rule may need someone else's approval first. The request is kept, and the action does not run.
    if let Some(message) = crate::processes::gate(&mut tx, &ctx, r, id, &action, &before).await? {
        gl::audit(&mut tx, &ctx, r.name, Some(id), "request approval", None, None).await?;
        tx.commit().await?;
        crud::redact(&ctx, r, &mut before);
        return Ok(Json(json!({"record": before, "redirect": null, "message": message})));
    }
    let staged = crate::workflow::with_stage(&mut tx, r.name, id, &before).await?;
    if let Some(why) = crate::automation::check(&mut tx, r.name, &action, &staged).await? {
        return rule(why);
    }
    // The row read above honours the resource's fixed filter, so a bill's id can't act through the invoice screen.
    let redirect = dispatch(&mut tx, &ctx, r, id, &action, &params).await?;
    let mut after = crud::read_row(&mut tx, r, id).await?;
    gl::audit(&mut tx, &ctx, r.name, Some(id), &action, Some(&before), Some(&after)).await?;
    crate::webhooks::emit(&mut tx, r.name, &action, id, &after).await?;
    let mail = crate::automation::after(&mut tx, &ctx, r.name, &action, id, &after).await?;
    tx.commit().await?;
    // The action has happened. A mail server's trouble is logged, and does not undo it.
    crate::automation::send_all(&st, ctx.tenant_id, mail).await;
    crud::redact(&ctx, r, &mut after);
    if (r.name, action.as_str()) == ("pay_runs", "calculate")
        && let Some(n) = after["to_check"].as_str().map(|t| t.lines().count())
    {
        return Ok(Json(json!({"record": after, "redirect": redirect, "message": format!("Calculated. There {} under To check.", if n == 1 { "is 1 thing to look at".to_string() } else { format!("are {n} things to look at") })})));
    }
    Ok(Json(json!({"record": after, "redirect": redirect})))
}

/// Emails a plain text copy of an invoice. Sent after the transaction, so a slow mail server holds no locks.
async fn email_invoice(ctx: &Ctx, st: &AppState, r: &Res, id: Uuid, p: &Value) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    let mut row = crud::read_row(&mut tx, r, id).await?;
    let party: Uuid = row["party_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()).ok_or(AppError::NotFound)?;
    let (name, email): (String, Option<String>) = sqlx::query_as("select name, email from business_accounts where id = $1").bind(party).fetch_one(&mut *tx).await?;
    let company: String = sqlx::query_scalar("select name from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let to = p.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).or(email);
    let Some(to) = to else { return rule("This customer has no email address. Enter one to send to.") };
    let number = row["number"].as_str().unwrap_or("").to_string();
    let mut body = format!("{company}\n\nInvoice {number} for {name}\nDate: {}\nDue: {}\n\n", row["date"].as_str().unwrap_or(""), row["due_date"].as_str().unwrap_or(""));
    for l in row["lines"].as_array().into_iter().flatten() {
        body.push_str(&format!("{}  x {}  {}\n", l["description"].as_str().unwrap_or(""), l["qty"], l["amount"]));
    }
    let currency = row["currency"].as_str().unwrap_or("");
    body.push_str(&format!("\nSubtotal: {}\nTax: {}\nTotal: {} {currency}\nStill to pay: {} {currency}\n", row["subtotal"], row["tax_total"], row["total"], row["open_balance"]));
    let details = json!({"number": number, "customer": name, "company": company, "date": row["date"], "due_date": row["due_date"], "total": row["total"], "open_balance": row["open_balance"], "currency": currency});
    let (subject, body, task) = crate::emailing::wording(&mut tx, "ar_invoices", id, format!("Invoice {number} from {company}"), body, &details).await?;
    let (file, pdf) = crate::documents::invoice_pdf(&mut tx, ctx.tenant_id, id).await?;
    gl::audit(&mut tx, ctx, r.name, Some(id), "email", None, Some(&json!({"to": to}))).await?;
    tx.commit().await?;
    if let Err(e) = crate::mailbox::send(st, ctx.tenant_id, &task, &to, &subject, body, Some((file, pdf))).await {
        tracing::error!("invoice email failed: {e:#}");
        return rule(crate::mailbox::refusal(&e));
    }
    crud::redact(ctx, r, &mut row);
    Ok(Json(json!({"record": row, "redirect": null})))
}

fn go(res: &str, id: Uuid) -> Option<Value> {
    Some(json!({"res": res, "id": id}))
}

pub async fn dispatch(c: &mut PgConnection, ctx: &Ctx, r: &Res, id: Uuid, action: &str, p: &Value) -> Result<Option<Value>> {
    match (r.name, action) {
        (_, "duplicate") => return Ok(go(r.name, duplicate(c, ctx, r, id).await?)),
        (_, "make_recurring") => return Ok(go("recurring_templates", crate::processes::make_recurring(c, ctx, r, id, p).await?)),
        ("approval_requests", "approve") => crate::processes::decide(c, ctx, id, true, p.get("comment").and_then(Value::as_str)).await?,
        ("approval_requests", "reject") => crate::processes::decide(c, ctx, id, false, p.get("comment").and_then(Value::as_str)).await?,
        ("rfqs", "invite") => return Ok(go("vendor_quotes", crate::rfq::invite(c, ctx, id, p_uuid(p, "vendor_id")?).await?)),
        ("rfqs", "cancel") => {
            sqlx::query("update rfqs set status = 'cancelled', version = version + 1 where id = $1 and status = 'open'").bind(id).execute(&mut *c).await?;
            sqlx::query("update vendor_quotes set status = 'declined', version = version + 1 where rfq_id = $1 and status <> 'accepted'").bind(id).execute(&mut *c).await?;
        }
        ("vendor_quotes", "mark_received") => crate::rfq::mark_received(c, id).await?,
        ("vendor_quotes", "accept") => return Ok(go("purchase_orders", crate::rfq::accept(c, ctx, id).await?)),
        ("mfg_estimates", "to_quote") => return Ok(go("sales_quotes", crate::factory::estimate_to_quote(c, ctx, id).await?)),
        ("mfg_estimates", "to_bom") => return Ok(go("boms", crate::factory::estimate_to_bom(c, ctx, id).await?)),
        ("mfg_estimates", "lost") => {
            sqlx::query("update mfg_estimates set status = 'lost', version = version + 1 where id = $1 and status <> 'lost'").bind(id).execute(&mut *c).await?;
        }
        ("pos_sessions", "close") => {
            let counted = p_dec(p, "counted")?.ok_or_else(|| AppError::Rule("Enter what is in the drawer.".into()))?;
            Box::pin(crate::pos::close(c, ctx, id, counted)).await?;
        }
        ("bank_transfers", "release") => crate::treasury::release_transfer(c, ctx, id).await?,
        ("bank_transfers", "void") => crate::treasury::void_transfer(c, ctx, id, p_date(p, "date")?).await?,
        ("journals", "reclassify") => {
            let amount = p_dec(p, "amount")?.ok_or_else(|| AppError::Rule("Enter an amount.".into()))?;
            let made = crate::treasury::reclassify(c, ctx, id, p_uuid(p, "from_account")?, p_uuid(p, "to_account")?, amount, p_date(p, "date")?).await?;
            return Ok(go("journals", made));
        }
        ("contracts", "activate") => crate::contracts::activate(c, id).await?,
        ("contracts", "renew") => {
            crate::contracts::renew(c, id).await?;
        }
        ("contracts", "cancel") => Box::pin(crate::contracts::cancel(c, ctx, id, p_date(p, "last_day")?, p.get("credit_unused").is_some_and(|v| v == true || v == "true"))).await?,
        ("contracts", "bill_now") => {
            Box::pin(crate::contracts::run_due(c, ctx, today(), Some(id))).await?;
        }
        ("recurring_templates", "run_now") => {
            Box::pin(crate::processes::run_due(c, ctx, today(), Some(id))).await?;
        }
        ("expense_claims", "release") => crate::processes::release_claim(c, ctx, id).await?,
        ("expense_claims", "pay") => crate::processes::pay_claim(c, ctx, id, p_uuid(p, "bank_account_id")?, p_date(p, "date")?).await?,
        ("journals", "post") => gl::post_manual(c, ctx, id).await?,
        ("journals", "reverse") => {
            let src: String = sqlx::query_scalar("select source from journals where id = $1").bind(id).fetch_one(&mut *c).await?;
            if src != "manual" {
                return rule("This journal came from another document. Void that document instead, so its records stay in step.");
            }
            let nid = gl::reverse(c, ctx, id, p_date(p, "date")?).await?;
            return Ok(go("journals", nid));
        }
        ("fiscal_periods", "close") => close_period(c, id).await?,
        ("fiscal_periods", "reopen") => {
            sqlx::query("update fiscal_periods set status = 'open', version = version + 1 where id = $1 and status = 'closed'").bind(id).execute(&mut *c).await?;
        }
        ("ar_invoices" | "ap_bills", "release") => subledger::release_invoice(c, ctx, id).await?,
        ("ar_invoices" | "ap_bills", "write_off") => {
            let open: Decimal = sqlx::query_scalar("select open_balance from invoices where id = $1").bind(id).fetch_one(&mut *c).await?;
            let amount = p_dec(p, "amount")?.unwrap_or(open);
            let account = p.get("account_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            let reason = p.get("reason_code_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            let reason_goes = match reason {
                Some(x) => reason_account(c, x, "write_off").await?,
                None => None,
            };
            subledger::adjust(c, ctx, id, "write_off", amount, p_date(p, "date")?, account.or(reason_goes), None).await?;
            if let Some(x) = reason {
                sqlx::query("update invoice_adjustments set reason_code_id = $2 where id = (select id from invoice_adjustments where invoice_id = $1 and kind = 'write_off' order by created_at desc, id desc limit 1)").bind(id).bind(x).execute(&mut *c).await?;
            }
        }
        ("payment_runs", "release") => crate::payruns::release(c, ctx, id).await?,
        ("engineering_changes", "approve") => operations::approve_engineering_change(c, id).await?,
        ("engineering_changes", "reject") => {
            sqlx::query("update engineering_changes set status = 'rejected', version = version + 1 where id = $1 and status = 'draft'").bind(id).execute(&mut *c).await?;
        }
        ("statutory_absences", "check") => {
            crate::payroll::check_absence(c, ctx, id).await?;
        }
        ("payroll_employees", "postpone_pension") => crate::payroll::postpone(c, id, today(), p_date(p, "until")?).await?,
        ("payroll_employees", "opt_out_pension") => {
            crate::payroll::opt_out(c, id, p_date(p, "date")?).await?;
        }
        ("edi_messages", "resend") => {
            sqlx::query("update edi_messages set send_status = 'pending', next_at = now(), attempts = 0, send_error = null where id = $1 and direction = 'out' and send_status in ('failed','sent')").bind(id).execute(&mut *c).await?;
        }
        ("ar_invoices" | "ap_bills", "release_retention") => {
            let due = p.get("due_date").and_then(Value::as_str).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            subledger::release_retention(c, ctx, id, p_date(p, "date")?, due).await?;
        }
        ("vendors", "confirm_bank") => operations::confirm_bank(c, ctx, id).await?,
        ("transfer_orders", "ship") => operations::ship_transfer(c, ctx, id).await?,
        ("transfer_orders", "receive") => operations::receive_transfer(c, ctx, id, p_date(p, "date")?).await?,
        ("pick_waves", "picked") => operations::wave_picked(c, id).await?,
        ("pick_waves", "release") => operations::wave_release(c, ctx, id).await?,
        ("allocation_rules", "run") => {
            crate::depth::run_allocation(c, ctx, id, p_date(p, "from")?, p_date(p, "to")?).await?;
        }
        ("items", "make_variants") => {
            crate::depth::make_variants(c, ctx, id, p.get("options").and_then(Value::as_str).unwrap_or("")).await?;
        }
        ("webhook_endpoints", "ping") => {
            sqlx::query("insert into webhook_deliveries (endpoint_id, event, payload) values ($1,'ping',$2)").bind(id).bind(json!({"event": "ping", "id": id, "at": chrono::Utc::now().to_rfc3339()})).execute(&mut *c).await?;
        }
        ("stock_counts", "start") => operations::start_count(c, id, p.get("limit").and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))).await?,
        ("stock_counts", "release") => operations::release_count(c, ctx, id).await?,
        ("requisitions", "approve") => operations::approve_requisition(c, id).await?,
        ("requisitions", "reject") => {
            sqlx::query("update requisitions set status = 'rejected', version = version + 1 where id = $1 and status = 'draft'").bind(id).execute(&mut *c).await?;
        }
        ("requisitions", "create_orders") => {
            operations::order_requisition(c, ctx, id).await?;
        }
        ("blanket_sales" | "blanket_purchases", "activate") => {
            let n: i64 = sqlx::query_scalar("select count(*) from blanket_lines where blanket_id = $1").bind(id).fetch_one(&mut *c).await?;
            if n == 0 {
                return rule("Add at least one line first.");
            }
            sqlx::query("update blanket_orders set status = 'open', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        ("blanket_sales" | "blanket_purchases", "close") => {
            sqlx::query("update blanket_orders set status = 'closed', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        ("blanket_sales" | "blanket_purchases", "call_off") => {
            let (name, order) = operations::call_off(c, ctx, id).await?;
            return Ok(go(name, order));
        }
        ("project_milestones", "bill") => return Ok(go("ar_invoices", operations::bill_milestone(c, ctx, id).await?)),
        ("project_changes", "approve") => operations::approve_change(c, id).await?,
        ("cases", "resolve") => operations::resolve_case(c, id, p.get("resolution").and_then(Value::as_str)).await?,
        ("cases", "reopen") => {
            sqlx::query("update cases set status = 'open', resolved_at = null, version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        ("cases", "close") => {
            sqlx::query("update cases set status = 'closed', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        ("ar_invoices" | "ap_bills", "void") => subledger::void_invoice(c, ctx, id, p_date(p, "date")?).await?,
        ("ar_invoices", "cis_suffered") => subledger::cis_suffered(c, ctx, id, p_dec(p, "amount")?.unwrap_or_default(), p_date(p, "date")?).await?,
        ("ar_invoices" | "ap_bills", "undo_refund") => subledger::undo_refund(c, ctx, id, p_date(p, "date")?).await?,
        ("ar_invoices" | "ap_bills", "refund") => subledger::refund_credit(c, ctx, id, p_uuid(p, "bank_account_id")?, p_dec(p, "amount")?, p_date(p, "date")?, p_dec(p, "rate")?).await?,
        ("ap_bills", "deduct_cis") => {
            crate::subledger::deduct_cis(c, ctx, id, p_dec(p, "paying")?, p_date(p, "date")?).await?;
        }
        ("ar_invoices" | "ap_bills", "apply_credit") => {
            let amount = p_dec(p, "amount")?.ok_or_else(|| AppError::Rule("Enter an amount.".into()))?;
            subledger::apply(c, ctx, Source::Credit(id), p_uuid(p, "invoice_id")?, amount, p_date(p, "date")?).await?;
        }
        ("ar_payments" | "ap_payments", "release") => subledger::release_payment(c, ctx, id).await?,
        ("ar_payments" | "ap_payments", "undo") => {
            let only = p.get("invoice_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            subledger::undo_settlements(c, ctx, true, id, p_date(p, "date")?, only).await?;
        }
        ("ar_invoices" | "ap_bills", "undo") => {
            let only = p.get("payment_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            subledger::undo_settlements(c, ctx, false, id, p_date(p, "date")?, only).await?;
        }
        ("ar_payments" | "ap_payments", "void") => subledger::void_payment(c, ctx, id, p_date(p, "date")?).await?,
        ("ar_payments" | "ap_payments", "apply") => {
            let amount = p_dec(p, "amount")?.ok_or_else(|| AppError::Rule("Enter an amount.".into()))?;
            subledger::apply(c, ctx, Source::Payment(id), p_uuid(p, "invoice_id")?, amount, p_date(p, "date")?).await?;
        }
        ("cash_txns", "release") => release_cash(c, ctx, id).await?,
        ("bank_statement_lines", "unmatch") => {
            sqlx::query("update bank_statement_lines set status = 'unmatched', matched_line_id = null, version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        ("stock_docs", "release") => release_stock_doc(c, ctx, id).await?,
        ("sales_orders", "confirm") => orders::confirm_sales(c, ctx, id).await?,
        ("sales_quotes", "mark_sent") => orders::quote_status(c, id, &["draft"], "sent").await?,
        ("sales_quotes", "decline") => orders::quote_status(c, id, &["draft", "sent"], "declined").await?,
        ("sales_quotes", "cancel") => orders::quote_status(c, id, &["draft", "sent"], "cancelled").await?,
        ("sales_quotes", "reopen") => orders::quote_status(c, id, &["declined", "cancelled"], "draft").await?,
        ("sales_quotes", "accept") => return Ok(go("sales_orders", orders::accept_quote(c, ctx, id).await?)),
        ("sales_orders", "create_shipment") => return Ok(go("shipments", orders::create_shipment(c, id).await?)),
        ("sales_orders", "create_invoice") => return Ok(go("ar_invoices", orders::create_sales_invoice(c, id).await?)),
        ("sales_orders", "close") => orders::close_order(c, "sales_orders", id).await?,
        ("sales_orders", "create_drop_ship") => {
            if let Some(po) = orders::create_drop_ship(c, ctx, id).await? {
                return Ok(go("purchase_orders", po));
            }
        }
        ("sales_orders", "cancel") => orders::cancel_order(c, "sales_orders", id).await?,
        ("shipments", "release") => orders::release_shipment(c, ctx, id).await?,
        ("purchase_orders", "approve") => orders::approve_purchase(c, ctx, id).await?,
        ("purchase_orders", "create_receipt") => return Ok(go("receipts", orders::create_receipt(c, id).await?)),
        ("purchase_orders", "create_bill") => return Ok(go("ap_bills", orders::create_bill(c, id).await?)),
        ("purchase_orders", "close") => orders::close_order(c, "purchase_orders", id).await?,
        ("purchase_orders", "cancel") => orders::cancel_order(c, "purchase_orders", id).await?,
        ("receipts", "release") => orders::release_receipt(c, ctx, id).await?,
        ("time_entries", "release") => release_time(c, ctx, id, false).await?,
        ("time_entries", "submit") => crate::people::submit_time(c, id).await?,
        ("time_entries", "approve") => {
            crate::people::check_time_approver(c, ctx, id).await?;
            release_time(c, ctx, id, true).await?
        }
        ("time_entries", "reject") => crate::people::reject_time(c, ctx, id, p.get("reason").and_then(Value::as_str).unwrap_or("")).await?,
        ("sales_orders" | "shipments" | "pick_waves" | "ar_invoices", "send_to_printer") => {
            let copies = p.get("copies").and_then(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string()))).and_then(|s| s.parse().ok()).unwrap_or(1);
            crate::printing::send_to_printer(c, r.name, id, p_uuid(p, "printer_id")?, copies).await?;
        }
        ("print_jobs", "retry") => crate::printing::retry(c, id).await?,
        ("print_jobs", "cancel") => crate::printing::cancel(c, id).await?,
        ("project_rfis", "answer") => crate::jobs::answer_rfi(c, id, p.get("answer").and_then(Value::as_str).unwrap_or("")).await?,
        ("project_rfis", "close") => crate::jobs::set_status(c, "project_rfis", id, &["answered", "open"], "closed").await?,
        ("project_submittals", "submit") => crate::jobs::set_status(c, "project_submittals", id, &["draft"], "submitted").await?,
        ("project_submittals", "approve") => crate::jobs::decide_submittal(c, id, "approved", p).await?,
        ("project_submittals", "reject") => crate::jobs::decide_submittal(c, id, "rejected", p).await?,
        ("project_submittals", "resubmit") => crate::jobs::resubmit(c, id).await?,
        ("projects", "new_from_template") => return Ok(go("projects", crate::jobs::from_template(c, ctx, id, p).await?)),
        ("service_templates", "create_order") => return Ok(go("service_orders", crate::fieldwork::create_from_template(c, ctx, id, p).await?)),
        ("ledger_adjustments", "post") => crate::books::post_adjustment(c, id).await?,
        ("ledger_adjustments", "reverse") => {
            crate::books::reverse_adjustment(c, id, p_date(p, "date")?).await?;
        }
        ("assets", "transfer") => crate::books::transfer_asset(c, ctx, id, p_uuid(p, "class_id")?, p_date(p, "date")?).await?,
        ("assets", "split") => {
            let percent = p_dec(p, "percent")?.unwrap_or_default();
            let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            return Ok(go("assets", crate::books::split_asset(c, ctx, id, &text("code"), &text("name"), percent).await?));
        }
        ("disassemblies", "release") => crate::planning::release_disassembly(c, ctx, id).await?,
        ("holiday_requests", "approve") => crate::people::approve_holiday(c, ctx, id).await?,
        ("holiday_requests", "decline") => crate::people::decline_holiday(c, ctx, id).await?,
        ("holiday_requests", "cancel") => crate::people::cancel_holiday(c, id).await?,
        ("projects", "bill_time") => return Ok(go("ar_invoices", bill_time(c, ctx, id).await?)),
        ("leads", "convert") => return Ok(go("customers", convert_lead(c, id, p_dec(p, "amount")?).await?)),
        ("opportunities", "create_quote") => return Ok(go("sales_quotes", create_quote(c, ctx, id).await?)),
        ("production_orders", "complete") => complete_production(c, ctx, id, p_dec(p, "good_qty")?).await?,
        ("production_orders", "report_output") => produce(c, ctx, id, p_dec(p, "good_qty")?, p_dec(p, "scrap_qty")?, Some(p_date(p, "date")?), false, None).await?,
        ("production_orders", "finish_short") => finish_short(c, ctx, id, p_date(p, "date")?).await?,
        ("production_orders", "bill_subcontract") => return Ok(go("ap_bills", bill_subcontract(c, ctx, id).await?)),
        ("shop_floor_logs", "clock_out") => clock_out(c, id, p_dec(p, "hours")?, p_dec(p, "scrap_qty")?).await?,
        ("production_orders", "cancel") => {
            let made: bool = sqlx::query_scalar("select exists(select 1 from production_outputs where order_id = $1)").bind(id).fetch_one(&mut *c).await?;
            if made {
                return rule("Some of this order has been made, so it cannot be cancelled. Use Finish with what has been made.");
            }
            sqlx::query("update production_orders set status = 'cancelled', version = version + 1 where id = $1 and status = 'draft'").bind(id).execute(&mut *c).await?;
        }
        ("assets", "dispose") => dispose_asset(c, ctx, id, p).await?,
        ("production_orders", "schedule") => schedule_production(c, id, p).await?,
        ("production_orders", "send_materials") => return Ok(go("transfer_orders", send_materials(c, ctx, id).await?)),
        ("production_orders", "plan_components") => {
            explode_production(c, id).await?;
        }
        ("pay_runs", "calculate") => crate::payroll::calculate(c, ctx, id).await?,
        ("pay_runs", "release") => crate::payroll::release(c, ctx, id).await?,
        ("pay_runs", "pay") => crate::payroll::pay(c, ctx, id).await?,
        ("service_orders", "open") => {
            let done = sqlx::query("update service_orders set status = 'open', version = version + 1 where id = $1 and status = 'draft'").bind(id).execute(&mut *c).await?;
            if done.rows_affected() == 0 {
                return rule("Only a draft service order can be opened.");
            }
        }
        ("service_orders", "complete") => complete_service(c, ctx, id).await?,
        ("service_orders", "create_invoice") => return Ok(go("ar_invoices", invoice_service(c, id).await?)),
        ("service_orders", "cancel") => {
            let done = sqlx::query("update service_orders set status = 'cancelled', version = version + 1 where id = $1 and status in ('draft','open')").bind(id).execute(&mut *c).await?;
            if done.rows_affected() == 0 {
                return rule("Only a draft or open service order can be cancelled.");
            }
            sqlx::query("update service_appointments set status = 'cancelled' where order_id = $1 and status = 'scheduled'").bind(id).execute(&mut *c).await?;
        }
        ("items", "set_standard_cost") => set_standard_cost(c, ctx, id, p).await?,
        ("landed_costs", "release") => release_landed_cost(c, ctx, id).await?,
        ("customer_returns", "release") => release_customer_return(c, ctx, id).await?,
        ("customer_returns", "void") => void_customer_return(c, ctx, id, p_date(p, "date")?).await?,
        ("customer_returns", "create_credit") => return Ok(go("ar_invoices", customer_return_credit(c, id).await?)),
        ("vendor_returns", "release") => release_vendor_return(c, ctx, id).await?,
        ("vendor_returns", "create_credit") => return Ok(go("ap_bills", vendor_return_credit(c, ctx, id).await?)),
        ("tax_returns", "calculate") => calculate_return(c, ctx, id).await?,
        ("income_tax_updates", "calculate") => crate::income_tax::calculate(c, id).await?,
        ("income_tax_updates", "finalise") => {
            crate::income_tax::calculate(c, id).await?;
            sqlx::query("update income_tax_updates set status = 'final', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        ("tax_returns", "finalise") => {
            calculate_return(c, ctx, id).await?;
            sqlx::query("update tax_returns set status = 'final', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        }
        _ => return Err(AppError::NotFound),
    }
    Ok(None)
}

pub async fn run_collection(ctx: Ctx, State(st): State<AppState>, Path((name, action)): Path<(String, String)>, body: Option<Json<Value>>) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    let a = find_action(&r.collection_actions, &action)?;
    ctx.need_action(r, a.perm)?;
    let p = body.map(|b| b.0).unwrap_or(Value::Null);
    // This talks to an outside service, so it runs outside a database transaction.
    if r.name == "rti_submissions" && action == "submit_eps" {
        return Ok(Json(crate::rti::submit(&ctx, &st, "eps", None, Some(p_date(&p, "date")?)).await?));
    }
    if r.name == "ar_payments" && action == "email_receipts" {
        return crate::documents::email_receipts(&ctx, &st, p_date(&p, "date")?).await;
    }
    if r.name == "customers" && action == "email_statements" {
        return statement_run(&ctx, &st, &p).await;
    }
    let mut tx = ctx.begin(&st).await?;
    let msg = dispatch_collection(&mut tx, &ctx, r.name, &action, &p).await?;
    gl::audit(&mut tx, &ctx, r.name, None, &action, None, Some(&json!({"result": msg}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"message": msg})))
}

/// Statements for everyone who has a balance. Each goes on its own, so one bad address does not stop the rest.
async fn statement_run(ctx: &Ctx, st: &AppState, p: &Value) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    let rows = sqlx::query(
        "select b.id, b.name, b.email from business_accounts b where b.is_customer and b.active
           and (select coalesce(sum(case i.doc_type when 'credit' then -i.open_base else i.open_base end), 0) from invoices i where i.party_id = b.id and i.side = 'ar' and i.status = 'released') <> 0
         order by b.code",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let (mut sent, mut skipped) = (0, vec![]);
    for r in &rows {
        let name: String = r.get("name");
        if r.get::<Option<String>, _>("email").is_none() {
            skipped.push(name);
            continue;
        }
        match crate::documents::email_statement(ctx, st, r.get("id"), &json!({"from": p.get("from")})).await {
            Ok(_) => sent += 1,
            Err(e) => {
                tracing::error!("statement failed: {e:#}");
                skipped.push(name);
            }
        }
    }
    let message = if skipped.is_empty() { format!("Sent {sent} statements.") } else { format!("Sent {sent} statements. Not sent: {}.", skipped.join(", ")) };
    Ok(Json(json!({"message": message})))
}

pub async fn dispatch_collection(c: &mut PgConnection, ctx: &Ctx, res: &str, action: &str, p: &Value) -> Result<String> {
    match (res, action) {
        ("fiscal_periods", "generate_year") => generate_year(c, p).await,
        ("fiscal_periods", "close_year") => close_year(c, p_date(p, "year_end")?).await,
        ("bank_statement_lines", "import_statement") => import_statement(c, p).await,
        ("bank_statement_lines", "auto_match") => auto_match(c, ctx, p).await,
        ("edi_messages", "receive") => crate::edi::receive(c, ctx, p.get("content").and_then(Value::as_str).unwrap_or("")).await,
        ("assets", "depreciate") => depreciate(c, ctx, p_date(p, "through")?).await,
        ("fx_revaluations", "run") => revalue(c, ctx, p_date(p, "date")?).await,
        ("payroll_rates", "load_uk") => crate::payroll::load_uk_rates(c).await,
        ("print_agents", "add") => crate::printing::add_agent(c, p.get("name").and_then(Value::as_str).unwrap_or("")).await,
        ("print_agents", "new_key") => crate::printing::new_key(c, p_uuid(p, "agent_id")?).await,
        ("production_orders", "plan_from_schedule") => {
            let months = p.get("months").and_then(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string()))).and_then(|s| s.parse().ok()).filter(|m| (1..=36).contains(m)).unwrap_or(6);
            crate::planning::plan_production(c, ctx, p_date(p, "from")?, months, p_uuid(p, "warehouse_id")?).await
        }
        ("asset_books", "run") => crate::books::run_book(c, ctx, p_uuid(p, "book_id")?, p_date(p, "through")?).await,
        ("maintenance_plans", "run_due") => crate::fieldwork::run_due(c, ctx, p_date(p, "through")?).await,
        ("non_working_days", "load_bank_holidays") => crate::people::load_bank_holidays(c, p.get("region").and_then(Value::as_str).unwrap_or("")).await,
        ("pick_waves", "create") => operations::create_wave(c, p_uuid(p, "warehouse_id")?, p_date(p, "date")?).await,
        ("pension_letters", "enrol_due") => crate::payroll::enrol_due(c, p_date(p, "date")?).await,
        ("production_orders", "schedule_plant") => schedule_plant(c, p_date(p, "start")?).await,
        ("requisitions", "replenish") => crate::depth::replenish(c, ctx).await,
        ("payment_runs", "propose") => crate::payruns::propose(c, ctx, p_uuid(p, "bank_account_id")?, p_date(p, "date")?, p_date(p, "through")?).await,
        ("dunning_letters", "run") => crate::documents::dunning_run(c, p_date(p, "date")?).await,
        ("recurring_templates", "run_due") => crate::processes::run_due(c, ctx, p_date(p, "through")?, None).await,
        ("service_appointments", "plan_routes") => crate::routes::plan(c, p_date(p, "date")?).await,
        ("ar_invoices", "charge_interest") => {
            let rate = p_dec(p, "annual_percent")?.ok_or_else(|| AppError::Rule("Enter a yearly rate.".into()))?;
            Box::pin(crate::treasury::charge_interest(c, ctx, p_date(p, "date")?, rate)).await
        }
        ("ar_payments", "auto_apply") => crate::treasury::auto_apply(c, ctx, "ar", p_date(p, "date")?).await,
        ("ap_payments", "auto_apply") => crate::treasury::auto_apply(c, ctx, "ap", p_date(p, "date")?).await,
        ("tax_returns", "leave_cash_accounting") => subledger::leave_cash_accounting(c, ctx, p_date(p, "date")?).await,
        ("contracts", "run_due") => Box::pin(crate::contracts::run_due(c, ctx, p_date(p, "through")?, None)).await,
        ("deferrals", "recognize") => crate::processes::recognize(c, ctx, p_date(p, "through")?).await,
        ("commission_entries", "settle") => crate::processes::settle_commissions(c, ctx, p_date(p, "through")?, p_uuid(p, "bank_account_id")?, p_date(p, "date")?).await,
        _ => Err(AppError::NotFound),
    }
}

pub async fn generate_year(c: &mut PgConnection, p: &Value) -> Result<String> {
    let year = p.get("year").and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).ok_or_else(|| AppError::Rule("Enter a year.".into()))? as i32;
    if !(1990..=2200).contains(&year) {
        return rule("Enter a year between 1990 and 2200.");
    }
    let mut made = 0;
    for m in 1..=12 {
        let start = NaiveDate::from_ymd_opt(year, m, 1).expect("valid");
        let next = if m == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1) } else { NaiveDate::from_ymd_opt(year, m + 1, 1) }.expect("valid");
        let end = next.pred_opt().expect("valid");
        let exists: bool = sqlx::query_scalar("select exists(select 1 from fiscal_periods where start_date <= $2 and end_date >= $1)").bind(start).bind(end).fetch_one(&mut *c).await?;
        if !exists {
            sqlx::query("insert into fiscal_periods (name, start_date, end_date) values ($1,$2,$3)").bind(start.format("%b %Y").to_string()).bind(start).bind(end).execute(&mut *c).await?;
            made += 1;
        }
    }
    Ok(format!("Created {made} periods for {year}."))
}

async fn close_period(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let (start, end): (NaiveDate, NaiveDate) = sqlx::query_as("select start_date, end_date from fiscal_periods where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    for (table, label) in [
        ("journals", "journals"),
        ("invoices", "invoices or bills"),
        ("payments", "payments"),
        ("cash_txns", "cash transactions"),
        ("stock_docs", "stock adjustments"),
        ("bank_transfers", "bank transfers"),
        ("shipments", "shipments"),
        ("receipts", "receipts"),
    ] {
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(format!("select count(*) from {table} where status = 'draft' and date between $1 and $2"))).bind(start).bind(end).fetch_one(&mut *c).await?;
        if n > 0 {
            return rule(format!("{n} draft {label} are dated in this period. Release or delete them first."));
        }
    }
    sqlx::query("update fiscal_periods set status = 'closed', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// Closes every period of a finished financial year, after checking that nothing belonging to it has been left undone.
/// Earnings need no closing journal: the balance sheet works out what came from earlier years.
async fn close_year(c: &mut PgConnection, year_end: NaiveDate) -> Result<String> {
    if year_end >= chrono::Local::now().date_naive() {
        return rule("That year has not finished yet.");
    }
    let began = crate::reports::financial_year_start(c, year_end).await?;
    let periods: Vec<(Uuid, String)> = sqlx::query_as("select id, name from fiscal_periods where start_date >= $1 and end_date <= $2 and status = 'open' order by start_date").bind(began).bind(year_end).fetch_all(&mut *c).await?;
    let left: i64 = sqlx::query_scalar("select count(*) from deferrals where status = 'active' and (date_trunc('month', start_date) + (months_done + 1) * interval '1 month' - interval '1 day')::date <= $1").bind(year_end).fetch_one(&mut *c).await?;
    if left > 0 {
        return rule(format!("{left} deferred amounts still have months to recognise up to {year_end}. Recognise them first."));
    }
    for (id, name) in &periods {
        close_period(c, *id).await.map_err(|e| match e {
            AppError::Rule(why) => AppError::Rule(format!("{name}: {why}")),
            o => o,
        })?;
    }
    Ok(format!("Closed {} periods from {began} to {year_end}.", periods.len()))
}

/// One part of the VAT on a bank transaction, in the bank's currency.
struct CashPart {
    name: String,
    sales: Option<Uuid>,
    purchase: Option<Uuid>,
    tax: Decimal,
}

/// Splits what moved through the bank into the net and the VAT a code takes out of it. A reverse charge is not
/// paid to the seller, so the whole amount is net and the tax is worked on top. Otherwise the last part takes any
/// penny left over, so net and VAT always add back to exactly what moved. Returns the net, the parts, and whether
/// they are a reverse charge.
async fn cash_split(c: &mut PgConnection, code: Option<Uuid>, gross: Decimal, dp: u32) -> Result<(Decimal, Vec<CashPart>, bool)> {
    let Some(code) = code else { return Ok((gross, vec![], false)) };
    let reverse: bool = sqlx::query_scalar("select reverse_charge from tax_codes where id = $1").bind(code).fetch_one(&mut *c).await?;
    let net = if reverse {
        gross
    } else {
        // The tax on 100, unrounded, is the code's whole rate, compound parts included.
        let on_100: Decimal = sqlx::query_scalar("select coalesce(sum(tax), 0)::numeric from ks_tax_parts($1, 100, 12)").bind(code).fetch_one(&mut *c).await?;
        crate::calc::round_dp(gross * Decimal::ONE_HUNDRED / (Decimal::ONE_HUNDRED + on_100), dp)
    };
    let rows = sqlx::query("select part_name, sales_account, purchase_account, tax from ks_tax_parts($1, $2, $3)").bind(code).bind(net).bind(dp as i32).fetch_all(&mut *c).await?;
    let mut parts: Vec<CashPart> = rows.iter().map(|r| CashPart { name: r.get("part_name"), sales: r.get("sales_account"), purchase: r.get("purchase_account"), tax: r.get("tax") }).collect();
    if !reverse {
        let before_last: Decimal = parts.iter().rev().skip(1).map(|p| p.tax).sum();
        if let Some(last) = parts.last_mut() {
            last.tax = gross - net - before_last;
        }
    }
    Ok((net, parts, reverse))
}

/// Shows the net and VAT of a draft bank transaction as it is saved.
pub async fn recalc_cash(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let t = sqlx::query("select t.status, t.amount, t.tax_code_id, ks_dp(b.currency) as dp from cash_txns t join bank_accounts b on b.id = t.bank_account_id where t.id = $1").bind(id).fetch_one(&mut *c).await?;
    if t.get::<String, _>("status") != "draft" {
        return Ok(());
    }
    let (net, parts, reverse) = cash_split(c, t.get("tax_code_id"), t.get("amount"), t.get::<i32, _>("dp") as u32).await?;
    let tax: Decimal = if reverse { Decimal::ZERO } else { parts.iter().map(|p| p.tax).sum() };
    sqlx::query("update cash_txns set net_amount = $2, tax_amount = $3 where id = $1").bind(id).bind(net).bind(tax).execute(&mut *c).await?;
    Ok(())
}

/// Books money paid or received straight through the bank. With a VAT code, the VAT comes out of what moved and
/// reaches the return on the day the money moved, on either VAT scheme, since cash accounting waits only for the money.
/// Whether it counts as a sale or a purchase follows the account it is booked to: money in on an expense account is a
/// refund of a purchase, and money out on an income account is a refund of a sale. Any other account follows the direction.
pub async fn release_cash(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let t = sqlx::query(
        "select t.number, t.status, t.date, t.direction, t.amount, t.rate, t.account_id, t.description, t.tax_code_id, t.project_id, t.cost_center_id,
                b.account_id as bank_gl, b.currency, ks_dp(b.currency) as dp, a.type as offset_type, a.control
         from cash_txns t join bank_accounts b on b.id = t.bank_account_id join accounts a on a.id = t.account_id where t.id = $1 for update of t",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if t.get::<String, _>("status") != "draft" {
        return rule("Only a draft transaction can be released.");
    }
    let offset: Uuid = t.get("account_id");
    if t.get::<Option<String>, _>("control").is_some() {
        return rule("The offset account is a control account. Use a customer or vendor payment instead.");
    }
    let currency: String = t.get("currency");
    let date: NaiveDate = t.get("date");
    let rate = gl::resolve_rate(c, ctx, &currency, date, t.get("rate")).await?;
    let amount: Decimal = t.get("amount");
    let money_in = t.get::<String, _>("direction") == "in";
    let sign = if money_in { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
    let base = crate::calc::round_dp(amount * rate, ctx.base_dp);
    let number: String = t.get("number");
    let desc = t.get::<Option<String>, _>("description").unwrap_or_else(|| number.clone());
    let (project, cost_center): (Option<Uuid>, Option<Uuid>) = (t.get("project_id"), t.get("cost_center_id"));
    let code: Option<Uuid> = t.get("tax_code_id");
    let (net, parts, reverse) = cash_split(c, code, amount, t.get::<i32, _>("dp") as u32).await?;
    let sale = match t.get::<String, _>("offset_type").as_str() {
        "income" => true,
        "expense" => false,
        _ => money_in,
    };
    // A sale counts up when money comes in; a purchase counts up when money goes out. The other way is a refund.
    let report = if sale == money_in { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
    let side = if sale { "ar" } else { "ap" };
    let mut lines = vec![Line::new(t.get("bank_gl"), sign * base).desc(desc.clone()).txn(&currency, sign * amount)];
    // Each part converts on its own, and the net takes what is left, so the lines add back to what moved.
    let mut net_base = base;
    let mut tax_rows: Vec<(String, Decimal, Option<Uuid>)> = vec![];
    for p in &parts {
        let part_base = crate::calc::round_dp(p.tax * rate, ctx.base_dp);
        if reverse {
            // The buyer accounts for both sides, and it nets to nothing. A seller just does not charge it.
            if !sale {
                let input = match p.purchase {
                    Some(a) => a,
                    None => gl::default_account(c, "tax_input").await?,
                };
                let output = match p.sales {
                    Some(a) => a,
                    None => gl::default_account(c, "tax_output").await?,
                };
                lines.push(Line::new(input, report * part_base).desc(format!("Reverse charge: {desc}")));
                lines.push(Line::new(output, -report * part_base).desc(format!("Reverse charge: {desc}")));
                tax_rows.push((p.name.clone(), report * part_base, None));
            } else {
                tax_rows.push((p.name.clone(), Decimal::ZERO, None));
            }
        } else {
            let acct = match if sale { p.sales } else { p.purchase } {
                Some(a) => a,
                None => gl::default_account(c, if sale { "tax_output" } else { "tax_input" }).await?,
            };
            net_base -= part_base;
            lines.push(Line::new(acct, -sign * part_base).desc(format!("{}: {desc}", p.name)).project(project));
            tax_rows.push((p.name.clone(), report * part_base, Some(acct)));
        }
    }
    lines.push(Line::new(offset, -sign * net_base).desc(desc).project(project).cost_center(cost_center));
    let j = gl::post(c, ctx, Journal { date, description: format!("Cash {number}"), source: "cash_txns", source_id: Some(id), lines }).await?;
    if code.is_some() {
        // The net goes on the first part's line, as on an invoice, so it is counted once however many parts there are.
        let mut net_for_report = report * net_base;
        for (name, tax, account) in &tax_rows {
            sqlx::query("insert into invoice_tax_lines (cash_txn_id, side, date, tax_code_id, component, net_base, tax_base, reverse_charge, account_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                .bind(id)
                .bind(side)
                .bind(date)
                .bind(code)
                .bind(name)
                .bind(net_for_report)
                .bind(tax)
                .bind(reverse && !sale)
                .bind(account)
                .execute(&mut *c)
                .await?;
            net_for_report = Decimal::ZERO;
        }
        if tax_rows.is_empty() {
            sqlx::query("insert into invoice_tax_lines (cash_txn_id, side, date, tax_code_id, net_base) values ($1,$2,$3,$4,$5)").bind(id).bind(side).bind(date).bind(code).bind(net_for_report).execute(&mut *c).await?;
        }
    }
    let tax: Decimal = if reverse { Decimal::ZERO } else { parts.iter().map(|p| p.tax).sum() };
    sqlx::query("update cash_txns set status = 'released', rate = $2, journal_id = $3, net_amount = $4, tax_amount = $5, version = version + 1 where id = $1").bind(id).bind(rate).bind(j).bind(net).bind(tax).execute(&mut *c).await?;
    Ok(())
}

pub async fn import_statement(c: &mut PgConnection, p: &Value) -> Result<String> {
    let bank = p_uuid(p, "bank_account_id")?;
    crate::bankfiles::import(c, bank, p.get("csv").and_then(Value::as_str).unwrap_or("")).await
}

/// Pairs each unmatched statement line with an unmatched ledger line of the same amount, closest date first.
pub async fn auto_match(c: &mut PgConnection, ctx: &Ctx, p: &Value) -> Result<String> {
    let bank = p_uuid(p, "bank_account_id")?;
    let b = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    let gl_acct: Uuid = b.get("account_id");
    // Statement lines are in the bank's currency, so they are matched to what moved in that currency.
    let moved = gl::bank_line_amount(&b.get::<String, _>("currency"), &ctx.base_currency);
    let lines = sqlx::query("select id, date, amount from bank_statement_lines where bank_account_id = $1 and status = 'unmatched' order by date").bind(bank).fetch_all(&mut *c).await?;
    let mut matched = 0;
    for l in &lines {
        let (id, date, amount): (Uuid, NaiveDate, Decimal) = (l.get("id"), l.get("date"), l.get("amount"));
        let m: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
            "select l.id from journal_lines l join journals j on j.id = l.journal_id
             where l.account_id = $1 and j.status in ('posted','reversed')
               and {moved} = $2
               and abs(j.date - $3) <= 7
               and not exists (select 1 from bank_statement_lines s where s.matched_line_id = l.id)
             order by abs(j.date - $3), l.id limit 1"
        )))
        .bind(gl_acct)
        .bind(amount)
        .bind(date)
        .fetch_optional(&mut *c)
        .await?;
        if let Some(m) = m {
            sqlx::query("update bank_statement_lines set status = 'matched', matched_line_id = $2, version = version + 1 where id = $1").bind(id).bind(m).execute(&mut *c).await?;
            matched += 1;
        }
    }
    let booked = crate::bankfiles::apply_rules(c, ctx, bank).await?;
    if booked > 0 {
        return Ok(format!("Matched {matched} of {} statement lines, and booked {booked} more by rule.", lines.len()));
    }
    Ok(format!("Matched {matched} of {} statement lines.", lines.len()))
}

async fn reason_account(c: &mut PgConnection, reason: Uuid, kind: &str) -> Result<Option<Uuid>> {
    let r = sqlx::query("select applies_to, account_id, name from reason_codes where id = $1").bind(reason).fetch_optional(&mut *c).await?;
    let Some(r) = r else { return rule("Choose one of this company's reasons.") };
    if r.get::<String, _>("applies_to") != kind {
        return rule(format!("\"{}\" isn't a reason for this.", r.get::<String, _>("name")));
    }
    Ok(r.get("account_id"))
}

async fn release_stock_doc(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let d = sqlx::query("select number, type, status, date, warehouse_id, to_warehouse_id, offset_account_id, reason_code_id, project_id, cost_code_id from stock_docs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if d.get::<String, _>("status") != "draft" {
        return rule("Only a draft adjustment can be released.");
    }
    let kind: String = d.get("type");
    let (number, date, wh): (String, NaiveDate, Uuid) = (d.get("number"), d.get("date"), d.get("warehouse_id"));
    let to: Option<Uuid> = d.get("to_warehouse_id");
    let lines = sqlx::query("select l.item_id, l.qty, l.unit_cost, l.lots, l.bin, l.to_bin, l.expires_on, l.uom, i.type, i.uom as base_uom from stock_doc_lines l join items i on i.id = l.item_id where l.doc_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("Add at least one line before releasing.");
    }
    let offset: Option<Uuid> = d.get("offset_account_id");
    // A reason can say where its adjustments belong. An account chosen on the document itself comes first.
    let reason_account = match d.get::<Option<Uuid>, _>("reason_code_id") {
        Some(reason) => reason_account(c, reason, "stock").await?,
        None => None,
    };
    let offset = match offset.or(reason_account) {
        Some(o) => {
            gl::refuse_control(c, o).await?;
            o
        }
        None => gl::default_account(c, "inventory_adjustment").await?,
    };
    let mut gl_lines = vec![];
    for l in &lines {
        let (item, doc_qty): (Uuid, Decimal) = (l.get("item_id"), l.get("qty"));
        if l.get::<String, _>("type") != "stock" {
            return rule("Only stock items can be adjusted.");
        }
        // Costs on the line are per the unit it is written in; stock moves in the item's base unit.
        let uom: Option<String> = l.get("uom");
        let factor = match uom.filter(|u| *u != l.get::<String, _>("base_uom")) {
            Some(u) => sqlx::query_scalar::<_, Decimal>("select factor from item_uoms where item_id = $1 and uom = $2").bind(item).bind(&u).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("This item has no conversion for {u}. Add it under Units of measure.")))?,
            None => Decimal::ONE,
        };
        let qty = doc_qty * factor;
        let inv = orders::item_gl(c, item, "inventory_account_id", "inventory").await?;
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: l.get("expires_on"), kit: None };
        match kind.as_str() {
            "receipt" => {
                let cost: Option<Decimal> = l.get("unit_cost");
                let Some(cost) = cost else { return rule("Enter a unit cost on every line of a stock receipt.") };
                let value = crate::calc::round_dp(doc_qty * cost, ctx.base_dp);
                let got = stock::receive(c, ctx, item, wh, date, qty, value, "stock_docs", Some(id), &loc).await?;
                gl_lines.push(Line::new(inv, got.stock_value).desc(number.clone()));
                gl_lines.push(Line::new(gl::default_account(c, "ppv").await?, got.variance).desc(format!("Standard cost variance {number}")));
                gl_lines.push(Line::new(offset, -value).desc(number.clone()).project(d.get("project_id")).cost_code(d.get("cost_code_id")));
            }
            "issue" => {
                let value = stock::issue(c, ctx, item, wh, date, qty, "stock_docs", Some(id), &loc).await?.value;
                gl_lines.push(Line::new(offset, value).desc(number.clone()).project(d.get("project_id")).cost_code(d.get("cost_code_id")));
                gl_lines.push(Line::new(inv, -value).desc(number.clone()));
            }
            _ => {
                let Some(to) = to else { return rule("Choose the warehouse to transfer to.") };
                if to == wh {
                    return rule("A transfer needs two different warehouses.");
                }
                let out = stock::issue(c, ctx, item, wh, date, qty, "stock_docs", Some(id), &loc).await?;
                let to_bin: Option<String> = l.get("to_bin");
                let got = stock::receive_transfer(c, ctx, item, to, date, qty, out.value, "stock_docs", Some(id), &out.allocs, to_bin.as_deref()).await?;
                // Only standard cost rounding can differ here.
                gl_lines.push(Line::new(inv, got.stock_value - out.value).desc(number.clone()));
                gl_lines.push(Line::new(gl::default_account(c, "ppv").await?, got.variance).desc(number.clone()));
            }
        }
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Stock {kind} {number}"), source: "stock_docs", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update stock_docs set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

async fn release_time(c: &mut PgConnection, ctx: &Ctx, id: Uuid, approving: bool) -> Result<()> {
    let t = sqlx::query(
        "select t.status, t.date, t.hours, t.billable, t.overtime, t.project_id, t.cost_code_id, coalesce(r.cost_rate, e.cost_rate) as cost_rate, coalesce(r.bill_rate, e.bill_rate) as bill_rate, e.name, e.overtime_multiplier, (select timesheet_approval from tenants where id = app_tenant()) as must_approve
         from time_entries t join employees e on e.id = t.employee_id left join project_rates r on r.project_id = t.project_id and r.employee_id = t.employee_id where t.id = $1 for update of t",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if approving {
        if t.get::<String, _>("status") != "submitted" {
            return rule("Only a submitted time entry can be approved.");
        }
    } else {
        if t.get::<String, _>("status") != "draft" {
            return rule("Only a draft time entry can be released.");
        }
        if t.get::<bool, _>("must_approve") {
            return rule("Time has to be submitted and approved in this company.");
        }
    }
    let hours: Decimal = t.get("hours");
    // Overtime costs the job more. What the customer is charged doesn't change.
    let rate = t.get::<Decimal, _>("cost_rate") * if t.get::<bool, _>("overtime") { t.get::<Decimal, _>("overtime_multiplier") } else { Decimal::ONE };
    let cost = crate::calc::round_dp(hours * rate, ctx.base_dp);
    let bill = if t.get::<bool, _>("billable") { crate::calc::round_dp(hours * t.get::<Decimal, _>("bill_rate"), ctx.base_dp) } else { Decimal::ZERO };
    let name: String = t.get("name");
    let project: Uuid = t.get("project_id");
    let lines = vec![
        Line::new(gl::default_account(c, "labor_expense").await?, cost).desc(format!("Time: {name}")).project(Some(project)).cost_code(t.get("cost_code_id")),
        Line::new(gl::default_account(c, "labor_accrual").await?, -cost).desc(format!("Time: {name}")),
    ];
    let j = gl::post(c, ctx, Journal { date: t.get("date"), description: format!("Time: {name}"), source: "time_entries", source_id: Some(id), lines }).await?;
    sqlx::query("update time_entries set status = 'released', cost_amount = $2, bill_amount = $3, journal_id = $4, version = version + 1 where id = $1").bind(id).bind(cost).bind(bill).bind(j).execute(&mut *c).await?;
    Ok(())
}

async fn bill_time(c: &mut PgConnection, ctx: &Ctx, project: Uuid) -> Result<Uuid> {
    let p = sqlx::query("select code, name, customer_id from projects where id = $1 for update").bind(project).fetch_one(&mut *c).await?;
    let cust: Option<Uuid> = p.get("customer_id");
    let Some(cust) = cust else { return rule("Set a customer on the project before billing it.") };
    let rows = sqlx::query(
        "select t.id, t.hours, t.date, t.notes, t.cost_code_id, coalesce(r.bill_rate, e.bill_rate) as bill_rate, e.name from time_entries t join employees e on e.id = t.employee_id left join project_rates r on r.project_id = t.project_id and r.employee_id = t.employee_id
         where t.project_id = $1 and t.status = 'released' and t.billable order by t.date for update of t",
    )
    .bind(project)
    .fetch_all(&mut *c)
    .await?;
    if rows.is_empty() {
        return rule("There is no released, billable time left to bill on this project.");
    }
    if let Some(t) = rows.iter().find(|t| t.get::<Decimal, _>("bill_rate").is_zero()) {
        return rule(format!("{} has no hourly bill rate, so this time would bill at nothing. Set one under Employees, or mark the time as not billable.", t.get::<String, _>("name")));
    }
    let currency: Option<String> = sqlx::query_scalar("select currency from business_accounts where id = $1").bind(cust).fetch_one(&mut *c).await?;
    let currency = currency.unwrap_or_else(|| ctx.base_currency.clone());
    // Hourly rates are in the company's own currency.
    let rate = gl::resolve_rate(c, ctx, &currency, chrono::Local::now().date_naive(), None).await?;
    let number = gl::next_number(c, "ar_invoice", "INV-").await?;
    let inv: Uuid = sqlx::query_scalar("insert into invoices (side, number, party_id, date, currency, reference) values ('ar',$1,$2,current_date,$3,$4) returning id")
        .bind(number)
        .bind(cust)
        .bind(currency)
        .bind(p.get::<String, _>("code"))
        .fetch_one(&mut *c)
        .await?;
    let acct = gl::default_account(c, "service_revenue").await?;
    for (i, t) in rows.iter().enumerate() {
        let date: NaiveDate = t.get("date");
        let name: String = t.get("name");
        sqlx::query("insert into invoice_lines (invoice_id, line_no, description, qty, unit_price, account_id, project_id, cost_code_id) values ($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(inv)
            .bind(i as i32 + 1)
            .bind(format!("{date} {name}"))
            .bind(t.get::<Decimal, _>("hours"))
            .bind(gl::from_base(t.get("bill_rate"), rate))
            .bind(acct)
            .bind(project)
            .bind(t.get::<Option<Uuid>, _>("cost_code_id"))
            .execute(&mut *c)
            .await?;
        sqlx::query("update time_entries set status = 'billed', invoice_id = $2, version = version + 1 where id = $1").bind(t.get::<Uuid, _>("id")).bind(inv).execute(&mut *c).await?;
    }
    crud::recalc(c, meta::find("ar_invoices").expect("defined"), inv).await?;
    Ok(inv)
}

async fn convert_lead(c: &mut PgConnection, id: Uuid, amount: Option<Decimal>) -> Result<Uuid> {
    let l = sqlx::query("select name, company, email, phone, status from leads where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    let status: String = l.get("status");
    if status == "converted" || status == "lost" {
        return rule("This lead is already closed.");
    }
    let person: String = l.get("name");
    let company: Option<String> = l.get("company");
    let display = company.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| person.clone());
    let code = gl::next_number(c, "customer", "C").await?;
    let acct: Uuid = sqlx::query_scalar("insert into business_accounts (code, name, is_customer, email, phone) values ($1,$2,true,$3,$4) returning id")
        .bind(code)
        .bind(&display)
        .bind(l.get::<Option<String>, _>("email"))
        .bind(l.get::<Option<String>, _>("phone"))
        .fetch_one(&mut *c)
        .await?;
    sqlx::query("insert into contacts (account_id, name, email, phone) values ($1,$2,$3,$4)")
        .bind(acct)
        .bind(&person)
        .bind(l.get::<Option<String>, _>("email"))
        .bind(l.get::<Option<String>, _>("phone"))
        .execute(&mut *c)
        .await?;
    let number = gl::next_number(c, "opportunity", "OPP-").await?;
    sqlx::query("insert into opportunities (number, name, account_id, lead_id, stage, amount, probability) values ($1,$2,$3,$4,'qualified',$5,30)")
        .bind(number)
        .bind(format!("New business: {display}"))
        .bind(acct)
        .bind(id)
        .bind(amount.unwrap_or_default())
        .execute(&mut *c)
        .await?;
    sqlx::query("update leads set status = 'converted', converted_account_id = $2, version = version + 1 where id = $1").bind(id).bind(acct).execute(&mut *c).await?;
    Ok(acct)
}

async fn create_quote(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let o = sqlx::query("select account_id, name from opportunities where id = $1").bind(id).fetch_one(&mut *c).await?;
    let acct: Option<Uuid> = o.get("account_id");
    let Some(acct) = acct else { return rule("Set a customer on the opportunity first.") };
    let currency: Option<String> = sqlx::query_scalar("select currency from business_accounts where id = $1").bind(acct).fetch_one(&mut *c).await?;
    let number = gl::next_number(c, "sales_quote", "Q-").await?;
    let so: Uuid = sqlx::query_scalar("insert into sales_orders (number, order_type, party_id, date, valid_until, currency, opportunity_id, notes) values ($1,'quote',$2,current_date,current_date + 30,$3,$4,$5) returning id")
        .bind(number)
        .bind(acct)
        .bind(currency.unwrap_or_else(|| ctx.base_currency.clone()))
        .bind(id)
        .bind(o.get::<String, _>("name"))
        .fetch_one(&mut *c)
        .await?;
    sqlx::query("update opportunities set stage = 'proposal', version = version + 1 where id = $1 and stage in ('prospect','qualified')").bind(id).execute(&mut *c).await?;
    Ok(so)
}

async fn complete_production(c: &mut PgConnection, ctx: &Ctx, id: Uuid, good_param: Option<Decimal>) -> Result<()> {
    produce(c, ctx, id, good_param, None, None, true, None).await
}

/// Books output from a production order: the whole of what is left when `finish` is set, or one lot of it.
/// Each lot takes its own share of the components, and of the work so far in step with how much of the order is
/// done, so the last lot brings the conversion cost up to the hours actually worked. Scrap uses components like
/// any other unit, and its cost stays in the good units made with it.
#[allow(clippy::too_many_arguments)]
pub async fn produce(c: &mut PgConnection, ctx: &Ctx, id: Uuid, good_param: Option<Decimal>, scrap_param: Option<Decimal>, on: Option<NaiveDate>, finish: bool, machine_event: Option<Uuid>) -> Result<()> {
    let m = sqlx::query(
        "select m.number, m.status, m.qty, m.warehouse_id, m.component_warehouse_id, m.date, m.output_lot, m.output_bin, b.item_id, b.output_qty, b.id as bom, i.type,
                coalesce(m.good_qty, 0) as made, m.scrap_qty as scrapped, coalesce(m.material_cost, 0) as material, coalesce(m.labor_cost, 0) as labor, coalesce(m.overhead_cost, 0) as overhead,
                coalesce(m.subcontract_cost, 0) as subcontract, coalesce(m.total_cost, 0) as total
         from production_orders m join boms b on b.id = m.bom_id join items i on i.id = b.item_id where m.id = $1 for update of m",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if m.get::<String, _>("status") != "draft" {
        return rule("Only a draft production order can be completed.");
    }
    if m.get::<String, _>("type") != "stock" {
        return rule("A bill of material must make a stock item.");
    }
    let (number, qty, wh, output, out_qty, bom): (String, Decimal, Uuid, Uuid, Decimal, Uuid) = (m.get("number"), m.get("qty"), m.get("warehouse_id"), m.get("item_id"), m.get("output_qty"), m.get("bom"));
    let (made, scrapped): (Decimal, Decimal) = (m.get("made"), m.get("scrapped"));
    let done = made + scrapped;
    // An order finished in one go is dated as the order is. Lots along the way are dated when they were made.
    let date = on.unwrap_or(if done.is_zero() { m.get("date") } else { today() });
    if date < m.get::<NaiveDate, _>("date") {
        return rule("Output cannot be dated before the order.");
    }
    let comps = sqlx::query("select l.item_id, l.qty, l.uom, ks_unit_factor(l.item_id, l.uom) as factor from bom_lines l where l.bom_id = $1 order by l.line_no").bind(bom).fetch_all(&mut *c).await?;
    if comps.is_empty() {
        return rule("This bill of material has no components.");
    }
    ensure_operations(c, id, bom, qty).await?;
    let left = qty - done;
    let (good, scrap) = if finish {
        let open: i64 = sqlx::query_scalar("select count(*) from shop_floor_logs where order_id = $1 and status = 'open'").bind(id).fetch_one(&mut *c).await?;
        if open > 0 {
            return rule("Someone is still clocked on to this order. Clock them off first.");
        }
        // Scrap logged on the shop floor and not yet reported comes off what is left, unless the good count is given.
        let logged_scrap: Decimal = sqlx::query_scalar("select coalesce(sum(scrap_qty), 0)::numeric from shop_floor_logs where order_id = $1").bind(id).fetch_one(&mut *c).await?;
        let good = good_param.unwrap_or(left - (logged_scrap - scrapped).max(Decimal::ZERO));
        if good <= Decimal::ZERO || good > left {
            return rule(if done.is_zero() {
                format!("Good output must be more than zero and no more than the {} ordered.", qty.normalize())
            } else {
                format!("Good output must be more than zero and no more than the {} still to make.", left.normalize())
            });
        }
        (good, left - good)
    } else {
        let good = good_param.unwrap_or_default();
        let scrap = scrap_param.unwrap_or_default();
        if good <= Decimal::ZERO || scrap < Decimal::ZERO {
            return rule("Enter how many good ones were made, above zero. Scrap cannot be below zero.");
        }
        if good + scrap > left {
            return rule(format!("That is more than the {} still to make on {number}.", left.normalize()));
        }
        (good, scrap)
    };
    let units = good + scrap;
    let done_after = done + units;
    let finished = done_after == qty;
    let wip = gl::default_account(c, "wip").await?;
    let mut lines = vec![];
    let mut material = Decimal::ZERO;
    for comp in &comps {
        let item: Uuid = comp.get("item_id");
        let Some(factor) = comp.get::<Option<Decimal>, _>("factor") else {
            return rule(format!("A component has no conversion for {}. Add it under Units of measure.", comp.get::<Option<String>, _>("uom").unwrap_or_default()));
        };
        let need = comp.get::<Decimal, _>("qty") * factor * units / out_qty;
        // A subcontractor's warehouse, when the work is done there: the components are still ours until they are used.
        let from = m.get::<Option<Uuid>, _>("component_warehouse_id").unwrap_or(wh);
        let value = stock::issue(c, ctx, item, from, date, need, "production_orders", Some(id), &stock::Loc::default()).await?.value;
        material += value;
        let inv = orders::item_gl(c, item, "inventory_account_id", "inventory").await?;
        lines.push(Line::new(wip, value).desc(number.clone()));
        lines.push(Line::new(inv, -value).desc(number.clone()));
    }
    // Conversion cost: the hours actually worked, or as planned if none were entered, at each work center's rates.
    // Part way through, the order has earned the share of them that matches how much of it is done.
    let ops = sqlx::query(
        "select coalesce(o.actual_hours, o.planned_hours) as hours, w.labor_rate, w.overhead_rate from production_operations o
         join work_centers w on w.id = o.work_center_id where o.order_id = $1",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let (mut labor, mut overhead) = (Decimal::ZERO, Decimal::ZERO);
    for o in &ops {
        let hours: Decimal = o.get("hours");
        labor += hours * o.get::<Decimal, _>("labor_rate");
        overhead += hours * o.get::<Decimal, _>("overhead_rate");
    }
    let share = if finished { Decimal::ONE } else { done_after / qty };
    // Never taken back from a lot already in stock: if the hours were corrected downwards, later lots take less.
    let labor = (crate::calc::round_dp(labor * share, ctx.base_dp) - m.get::<Decimal, _>("labor")).max(Decimal::ZERO);
    let overhead = (crate::calc::round_dp(overhead * share, ctx.base_dp) - m.get::<Decimal, _>("overhead")).max(Decimal::ZERO);
    if !labor.is_zero() {
        lines.push(Line::new(wip, labor).desc(format!("Labour {number}")));
        lines.push(Line::new(gl::default_account(c, "labor_absorbed").await?, -labor).desc(format!("Labour {number}")));
    }
    if !overhead.is_zero() {
        lines.push(Line::new(wip, overhead).desc(format!("Overhead {number}")));
        lines.push(Line::new(gl::default_account(c, "overhead_absorbed").await?, -overhead).desc(format!("Overhead {number}")));
    }
    // Work sent out is owed to the vendor from now, whether or not their bill has come.
    let outside = sqlx::query("select id, unit_cost, coalesce(subcontract_amount, 0) as so_far from production_operations where order_id = $1 and vendor_id is not null").bind(id).fetch_all(&mut *c).await?;
    let mut subcontract = Decimal::ZERO;
    for o in &outside {
        let amount = crate::calc::round_dp(o.get::<Decimal, _>("unit_cost") * done_after, ctx.base_dp);
        sqlx::query("update production_operations set subcontract_amount = $2 where id = $1").bind(o.get::<Uuid, _>("id")).bind(amount).execute(&mut *c).await?;
        subcontract += amount - o.get::<Decimal, _>("so_far");
    }
    if !subcontract.is_zero() {
        lines.push(Line::new(wip, subcontract).desc(format!("Subcontract {number}")));
        lines.push(Line::new(gl::default_account(c, "subcontract_accrual").await?, -subcontract).desc(format!("Subcontract {number}")));
    }
    let total = material + labor + overhead + subcontract;
    let loc = stock::Loc { bin: m.get("output_bin"), lots: m.get("output_lot"), expires: None, kit: None };
    let got = stock::receive(c, ctx, output, wh, date, good, total, "production_orders", Some(id), &loc).await?;
    let inv = orders::item_gl(c, output, "inventory_account_id", "inventory").await?;
    lines.push(Line::new(inv, got.stock_value).desc(number.clone()));
    lines.push(Line::new(gl::default_account(c, "ppv").await?, got.variance).desc(format!("Standard cost variance {number}")));
    lines.push(Line::new(wip, -total).desc(number.clone()));
    let j = gl::post(c, ctx, Journal { date, description: format!("Production {number}"), source: "production_orders", source_id: Some(id), lines }).await?;
    sqlx::query("insert into production_outputs (order_id, date, good_qty, scrap_qty, material_cost, labor_cost, overhead_cost, subcontract_cost, total_cost, journal_id, machine_event_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(id)
        .bind(date)
        .bind(good)
        .bind(scrap)
        .bind(material)
        .bind(labor)
        .bind(overhead)
        .bind(subcontract)
        .bind(total)
        .bind(j)
        .bind(machine_event)
        .execute(&mut *c)
        .await?;
    sqlx::query("update production_orders set status = $10, total_cost = $2, material_cost = $3, labor_cost = $4, overhead_cost = $5, journal_id = $6, subcontract_cost = $7, good_qty = $8, scrap_qty = $9, version = version + 1 where id = $1")
        .bind(id)
        .bind(m.get::<Decimal, _>("total") + total)
        .bind(m.get::<Decimal, _>("material") + material)
        .bind(m.get::<Decimal, _>("labor") + labor)
        .bind(m.get::<Decimal, _>("overhead") + overhead)
        .bind(j)
        .bind(m.get::<Decimal, _>("subcontract") + subcontract)
        .bind(made + good)
        .bind(scrapped + scrap)
        .bind(if finished { "completed" } else { "draft" })
        .execute(&mut *c)
        .await?;
    if finished {
        sqlx::query("delete from work_center_load where operation_id in (select id from production_operations where order_id = $1)").bind(id).execute(&mut *c).await?;
    }
    Ok(())
}

/// Ends an order at what has been made: the quantity comes down to that, and nothing more is taken from stock.
/// Work done beyond the share already charged goes onto the goods made, or to the variance for a standard cost item.
async fn finish_short(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let m = sqlx::query(
        "select m.number, m.status, m.warehouse_id, coalesce(m.good_qty, 0) as made, m.scrap_qty as scrapped, coalesce(m.labor_cost, 0) as labor, coalesce(m.overhead_cost, 0) as overhead, coalesce(m.total_cost, 0) as total, b.item_id, i.cost_method
         from production_orders m join boms b on b.id = m.bom_id join items i on i.id = b.item_id where m.id = $1 for update of m",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let (number, made, scrapped): (String, Decimal, Decimal) = (m.get("number"), m.get("made"), m.get("scrapped"));
    if m.get::<String, _>("status") != "draft" || made.is_zero() {
        return rule("Nothing has been made on this order yet. Cancel it instead.");
    }
    let open: i64 = sqlx::query_scalar("select count(*) from shop_floor_logs where order_id = $1 and status = 'open'").bind(id).fetch_one(&mut *c).await?;
    if open > 0 {
        return rule("Someone is still clocked on to this order. Clock them off first.");
    }
    let ops = sqlx::query("select coalesce(o.actual_hours, o.planned_hours * $2) as hours, w.labor_rate, w.overhead_rate from production_operations o join work_centers w on w.id = o.work_center_id where o.order_id = $1")
        .bind(id)
        // Where nobody entered hours, the plan was for the whole order: only the share made is counted.
        .bind((made + scrapped) / sqlx::query_scalar::<_, Decimal>("select qty from production_orders where id = $1").bind(id).fetch_one(&mut *c).await?)
        .fetch_all(&mut *c)
        .await?;
    let (mut labor, mut overhead) = (Decimal::ZERO, Decimal::ZERO);
    for o in &ops {
        let hours: Decimal = o.get("hours");
        labor += hours * o.get::<Decimal, _>("labor_rate");
        overhead += hours * o.get::<Decimal, _>("overhead_rate");
    }
    let labor = (crate::calc::round_dp(labor, ctx.base_dp) - m.get::<Decimal, _>("labor")).max(Decimal::ZERO);
    let overhead = (crate::calc::round_dp(overhead, ctx.base_dp) - m.get::<Decimal, _>("overhead")).max(Decimal::ZERO);
    let extra = labor + overhead;
    let mut journal: Option<Uuid> = None;
    if !extra.is_zero() {
        let item: Uuid = m.get("item_id");
        let standard = m.get::<String, _>("cost_method") == "standard";
        let what = format!("Work on {number} beyond what was charged");
        let mut lines = if standard {
            vec![Line::new(gl::default_account(c, "ppv").await?, extra).desc(what)]
        } else {
            // As with a landed cost, only the share still on the shelf goes onto stock. The rest has gone to cost of sales.
            let wh: Uuid = m.get("warehouse_id");
            let on_hand: Decimal = sqlx::query_scalar("select coalesce((select qty from stock_balances where item_id = $1 and warehouse_id = $2), 0)::numeric").bind(item).bind(wh).fetch_one(&mut *c).await?;
            let in_stock = if on_hand >= made { extra } else { crate::calc::round_dp(extra * on_hand / made, ctx.base_dp) };
            let mut lines = vec![];
            if !in_stock.is_zero() {
                stock::adjust_value(c, item, wh, date, in_stock, "production_orders", Some(id)).await?;
                lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, in_stock).desc(what.clone()));
            }
            if in_stock != extra {
                lines.push(Line::new(orders::item_gl(c, item, "cogs_account_id", "cogs").await?, extra - in_stock).desc(format!("{what}, on goods already gone")));
            }
            lines
        };
        if !labor.is_zero() {
            lines.push(Line::new(gl::default_account(c, "labor_absorbed").await?, -labor).desc(format!("Labour {number}")));
        }
        if !overhead.is_zero() {
            lines.push(Line::new(gl::default_account(c, "overhead_absorbed").await?, -overhead).desc(format!("Overhead {number}")));
        }
        journal = gl::post(c, ctx, Journal { date, description: format!("Production {number} finished short"), source: "production_orders", source_id: Some(id), lines }).await?;
        sqlx::query("insert into production_outputs (order_id, date, good_qty, scrap_qty, labor_cost, overhead_cost, total_cost, journal_id) values ($1,$2,0,0,$3,$4,$5,$6)").bind(id).bind(date).bind(labor).bind(overhead).bind(extra).bind(journal).execute(&mut *c).await?;
    }
    sqlx::query("update production_orders set status = 'completed', qty = $2, labor_cost = coalesce(labor_cost, 0) + $3, overhead_cost = coalesce(overhead_cost, 0) + $4, total_cost = coalesce(total_cost, 0) + $5, journal_id = coalesce($6, journal_id), version = version + 1 where id = $1")
        .bind(id)
        .bind(made + scrapped)
        .bind(labor)
        .bind(overhead)
        .bind(extra)
        .bind(journal)
        .execute(&mut *c)
        .await?;
    sqlx::query("delete from work_center_load where operation_id in (select id from production_operations where order_id = $1)").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// Lays out an order's operations from its routing, if that has not been done yet.
async fn ensure_operations(c: &mut PgConnection, id: Uuid, bom: Uuid, qty: Decimal) -> Result<()> {
    let have: bool = sqlx::query_scalar("select exists(select 1 from production_operations where order_id = $1)").bind(id).fetch_one(&mut *c).await?;
    if have {
        return Ok(());
    }
    sqlx::query(
        "insert into production_operations (order_id, line_no, work_center_id, description, planned_hours, vendor_id, unit_cost)
         select $1, row_number() over (order by seq, id), work_center_id, description, setup_hours + run_hours_per_unit * $3, vendor_id, unit_cost from routing_steps where bom_id = $2",
    )
    .bind(id)
    .bind(bom)
    .bind(qty)
    .execute(&mut *c)
    .await?;
    Ok(())
}

/// Places each operation in the first free time on its work center, one after another from a start date.
/// When a job would finish, at which center, and the hours it takes each day.
type Placement = (NaiveDate, Uuid, Vec<(NaiveDate, Decimal)>);

/// One bill per vendor, against the accrual made when the work was done, so paying it adds no second cost.
async fn bill_subcontract(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let m = sqlx::query("select status, number from production_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if m.get::<String, _>("status") != "completed" {
        return rule("Complete the order before billing outside work.");
    }
    let number: String = m.get("number");
    let ops = sqlx::query("select id, vendor_id, description, subcontract_amount from production_operations where order_id = $1 and vendor_id is not null and subcontract_bill_id is null and subcontract_amount > 0 order by line_no").bind(id).fetch_all(&mut *c).await?;
    if ops.is_empty() {
        return rule("There is no outside work left to bill on this order.");
    }
    let accrual = gl::default_account(c, "subcontract_accrual").await?;
    let mut by_vendor: std::collections::BTreeMap<Uuid, Vec<&sqlx::postgres::PgRow>> = Default::default();
    for o in &ops {
        by_vendor.entry(o.get("vendor_id")).or_default().push(o);
    }
    let mut first = None;
    for (vendor, group) in by_vendor {
        let lines: Vec<Value> = group.iter().map(|o| json!({"description": format!("{number}: {}", o.get::<Option<String>, _>("description").unwrap_or_else(|| "Outside work".into())), "qty": "1", "unit_price": o.get::<Decimal, _>("subcontract_amount").to_string(), "account_id": accrual})).collect();
        let Value::Object(body) = json!({"party_id": vendor, "currency": ctx.base_currency, "reference": number, "lines": lines}) else { unreachable!("built above") };
        let bill = crud::create_record(c, ctx, meta::find("ap_bills").expect("defined"), body).await?;
        for o in group {
            sqlx::query("update production_operations set subcontract_bill_id = $2 where id = $1").bind(o.get::<Uuid, _>("id")).bind(bill).execute(&mut *c).await?;
        }
        first.get_or_insert(bill);
    }
    first.ok_or(AppError::NotFound)
}

/// Clocks off. Hours land on the operation, so they cost the order at that center's rates.
pub async fn clock_out(c: &mut PgConnection, id: Uuid, hours: Option<Decimal>, scrap: Option<Decimal>) -> Result<()> {
    let l = sqlx::query("select status, order_id, work_center_id, round(extract(epoch from now() - started_at) / 3600, 2)::numeric as worked from shop_floor_logs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if l.get::<String, _>("status") != "open" {
        return rule("This has already been clocked off.");
    }
    let (order, center): (Uuid, Uuid) = (l.get("order_id"), l.get("work_center_id"));
    let m = sqlx::query("select status, bom_id, qty from production_orders where id = $1 for update").bind(order).fetch_one(&mut *c).await?;
    if m.get::<String, _>("status") != "draft" {
        return rule("That production order is finished.");
    }
    ensure_operations(c, order, m.get("bom_id"), m.get("qty")).await?;
    let hours = hours.unwrap_or(l.get("worked"));
    let scrap = scrap.unwrap_or_default();
    if hours < Decimal::ZERO || scrap < Decimal::ZERO {
        return rule("Hours and scrap cannot be negative.");
    }
    let op: Option<Uuid> = sqlx::query_scalar("select id from production_operations where order_id = $1 and work_center_id = $2 order by line_no limit 1").bind(order).bind(center).fetch_optional(&mut *c).await?;
    let Some(op) = op else { return rule("This order has no step at that work center.") };
    sqlx::query("update production_operations set actual_hours = coalesce(actual_hours, 0) + $2 where id = $1").bind(op).bind(hours).execute(&mut *c).await?;
    sqlx::query("update shop_floor_logs set status = 'closed', ended_at = now(), hours = $2, scrap_qty = $3, version = version + 1 where id = $1").bind(id).bind(hours).bind(scrap).execute(&mut *c).await?;
    Ok(())
}

async fn schedule_production(c: &mut PgConnection, id: Uuid, p: &Value) -> Result<()> {
    place_order(c, id, p_date(p, "start")?).await?;
    Ok(())
}

/// Books one order's steps at the earliest free hours from a date, and says when it will end.
async fn place_order(c: &mut PgConnection, id: Uuid, start: NaiveDate) -> Result<NaiveDate> {
    let m = sqlx::query("select status, bom_id, qty from production_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if m.get::<String, _>("status") != "draft" {
        return rule("Only a draft production order can be scheduled.");
    }
    ensure_operations(c, id, m.get("bom_id"), m.get("qty")).await?;
    sqlx::query("delete from work_center_load where operation_id in (select id from production_operations where order_id = $1)").bind(id).execute(&mut *c).await?;
    let ops = sqlx::query("select o.id, o.work_center_id, o.planned_hours, w.hours_per_day from production_operations o join work_centers w on w.id = o.work_center_id where o.order_id = $1 order by o.line_no").bind(id).fetch_all(&mut *c).await?;
    if ops.is_empty() {
        return rule("This bill of material has no routing to schedule. Add routing steps first.");
    }
    let mut next = start;
    let mut last = start;
    let mut began: Option<NaiveDate> = None;
    for o in &ops {
        let wc: Uuid = o.get("work_center_id");
        // Serialises scheduling per work center, so two orders cannot take the same free hour.
        sqlx::query("select 1 from work_centers where id = $1 for update").bind(wc).execute(&mut *c).await?;
        // Work can go to any center in the same group. Whichever finishes it soonest gets it.
        let group = sqlx::query("select x.id, x.hours_per_day from work_centers x join work_centers me on me.id = $1 where x.id = $1 or (me.group_code is not null and x.group_code = me.group_code) order by x.id = $1 desc, x.code").bind(wc).fetch_all(&mut *c).await?;
        let mut best: Option<Placement> = None;
        for g in &group {
            let center: Uuid = g.get("id");
            sqlx::query("select 1 from work_centers where id = $1 for update").bind(center).execute(&mut *c).await?;
            let rows = sqlx::query("select date, sum(hours) as h from work_center_load where work_center_id = $1 and date >= $2 group by date").bind(center).bind(next).fetch_all(&mut *c).await?;
            let booked: std::collections::HashMap<NaiveDate, Decimal> = rows.iter().map(|r| (r.get("date"), r.get("h"))).collect();
            let capacity = crate::planning::Capacity::load(c, center, g.get("hours_per_day"), next).await?;
            let placed = crate::calc::schedule_hours(next, o.get("planned_hours"), &|d| capacity.on(d), &|d| booked.get(&d).copied().unwrap_or_default());
            if placed.iter().map(|p| p.1).sum::<Decimal>() < o.get::<Decimal, _>("planned_hours") {
                continue;
            }
            let end = placed.last().map_or(next, |p| p.0);
            if best.as_ref().is_none_or(|b| end < b.0) {
                best = Some((end, center, placed));
            }
        }
        let Some((_, wc, placed)) = best else { return rule("This work center has no working hours to schedule into. Check its shifts and the company's working days.") };
        sqlx::query("update production_operations set work_center_id = $2 where id = $1").bind(o.get::<Uuid, _>("id")).bind(wc).execute(&mut *c).await?;
        let (first, end) = match (placed.first(), placed.last()) {
            (Some(a), Some(b)) => (a.0, b.0),
            _ => (next, next),
        };
        for (day, hours) in &placed {
            sqlx::query("insert into work_center_load (work_center_id, operation_id, date, hours) values ($1,$2,$3,$4)").bind(wc).bind(o.get::<Uuid, _>("id")).bind(day).bind(hours).execute(&mut *c).await?;
        }
        sqlx::query("update production_operations set start_date = $2, end_date = $3 where id = $1").bind(o.get::<Uuid, _>("id")).bind(first).bind(end).execute(&mut *c).await?;
        last = last.max(end);
        began = Some(began.map_or(first, |b: NaiveDate| b.min(first)));
        next = end;
    }
    sqlx::query("update production_orders set start_date = $2, end_date = $3, version = version + 1 where id = $1").bind(id).bind(began.unwrap_or(start)).bind(last).execute(&mut *c).await?;
    Ok(last)
}

/// Plans every open order together: most urgent first, and what an order depends on before the order itself.
/// A greedy plan, not an optimal one, and the report shows what will still be late.
pub async fn schedule_plant(c: &mut PgConnection, start: NaiveDate) -> Result<String> {
    let orders = sqlx::query(
        "select m.id, m.parent_id, m.priority, m.due_date, m.date, m.number from production_orders m where m.status = 'draft' for update",
    )
    .fetch_all(&mut *c)
    .await?;
    if orders.is_empty() {
        return Ok("There are no open production orders.".to_string());
    }
    let routed: Vec<Uuid> = sqlx::query_scalar("select distinct m.id from production_orders m join routing_steps r on r.bom_id = m.bom_id where m.status = 'draft'").fetch_all(&mut *c).await?;
    let parent_of: std::collections::HashMap<Uuid, Uuid> = orders.iter().filter_map(|o| Some((o.get::<Uuid, _>("id"), o.get::<Option<Uuid>, _>("parent_id")?))).collect();
    let by_id: std::collections::HashMap<Uuid, &sqlx::postgres::PgRow> = orders.iter().map(|o| (o.get::<Uuid, _>("id"), o)).collect();
    // A part for an urgent order is as urgent as the order it is for.
    let urgency = |mut id: Uuid| -> (i32, NaiveDate, NaiveDate, String) {
        let mine = by_id[&id];
        let (mut priority, mut due): (i32, Option<NaiveDate>) = (mine.get("priority"), mine.get("due_date"));
        let mut hops = 0;
        while let Some(parent) = parent_of.get(&id).filter(|p| by_id.contains_key(*p) && hops < 50) {
            let row = by_id[parent];
            priority = priority.min(row.get("priority"));
            due = match (due, row.get::<Option<NaiveDate>, _>("due_date")) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            id = *parent;
            hops += 1;
        }
        (priority, due.unwrap_or(NaiveDate::MAX), mine.get("date"), mine.get("number"))
    };
    let mut queue: Vec<Uuid> = orders.iter().map(|o| o.get("id")).collect();
    queue.sort_by_key(|id| urgency(*id));
    // Every center's bookings for open orders are cleared first, so the plan is made from a clean slate.
    sqlx::query("delete from work_center_load where operation_id in (select o.id from production_operations o join production_orders m on m.id = o.order_id where m.status = 'draft')").execute(&mut *c).await?;
    let children: std::collections::HashMap<Uuid, Vec<Uuid>> = parent_of.iter().fold(Default::default(), |mut map: std::collections::HashMap<Uuid, Vec<Uuid>>, (child, parent)| {
        map.entry(*parent).or_default().push(*child);
        map
    });
    let mut ends: std::collections::HashMap<Uuid, NaiveDate> = Default::default();
    let mut placed = 0;
    // Depth first: an order's parts are placed before it, and it starts once they are done.
    let mut stack: Vec<(Uuid, bool)> = queue.iter().rev().map(|id| (*id, false)).collect();
    while let Some((id, ready)) = stack.pop() {
        if ends.contains_key(&id) {
            continue;
        }
        if !ready {
            stack.push((id, true));
            let mut kids = children.get(&id).cloned().unwrap_or_default();
            kids.sort_by_key(|k| std::cmp::Reverse(urgency(*k)));
            stack.extend(kids.into_iter().filter(|k| by_id.contains_key(k) && !ends.contains_key(k)).map(|k| (k, false)));
            continue;
        }
        let from = children.get(&id).into_iter().flatten().filter_map(|k| ends.get(k)).copied().max().unwrap_or(start).max(start);
        let end = if routed.contains(&id) {
            placed += 1;
            place_order(c, id, from).await?
        } else {
            from
        };
        ends.insert(id, end);
    }
    let late: i64 = sqlx::query_scalar("select count(*) from production_orders where status = 'draft' and end_date > due_date").fetch_one(&mut *c).await?;
    Ok(format!("Scheduled {placed} orders. {late} will finish after their due date."))
}

/// Raises the transfer that takes what an order needs to the subcontractor doing the work, less what they already hold.
async fn send_materials(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let m = sqlx::query("select status, number, bom_id, qty, warehouse_id, component_warehouse_id from production_orders where id = $1").bind(id).fetch_one(&mut *c).await?;
    if m.get::<String, _>("status") != "draft" {
        return rule("Only a draft production order can send materials.");
    }
    let to: Option<Uuid> = m.get("component_warehouse_id");
    let Some(to) = to else { return rule("Choose the subcontractor's warehouse in Components come from first.") };
    let (from, bom, qty): (Uuid, Uuid, Decimal) = (m.get("warehouse_id"), m.get("bom_id"), m.get("qty"));
    if from == to {
        return rule("The materials are already there.");
    }
    let lines = sqlx::query(
        "select l.item_id, (l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) * $2 / b.output_qty) - coalesce((select s.qty from stock_balances s where s.item_id = l.item_id and s.warehouse_id = $3), 0) as short
         from bom_lines l join boms b on b.id = l.bom_id where l.bom_id = $1 order by l.line_no",
    )
    .bind(bom)
    .bind(qty)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let wanted: Vec<Value> = lines.iter().filter(|l| l.get::<Decimal, _>("short") > Decimal::ZERO).map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "qty": l.get::<Decimal, _>("short").to_string()})).collect();
    if wanted.is_empty() {
        return rule("They already hold everything this order needs.");
    }
    let number: String = m.get("number");
    let Value::Object(body) = json!({"from_warehouse_id": from, "to_warehouse_id": to, "date": chrono::Local::now().date_naive(), "notes": format!("Materials for {number}"), "lines": wanted}) else { unreachable!("built above") };
    crud::create_record(c, ctx, meta::find("transfer_orders").expect("defined"), body).await
}

/// Multi-level planning: raises draft orders for any components with their own bill of material that are short.
async fn explode_production(c: &mut PgConnection, id: Uuid) -> Result<String> {
    let m = sqlx::query("select status, bom_id, qty, warehouse_id, date from production_orders where id = $1").bind(id).fetch_one(&mut *c).await?;
    if m.get::<String, _>("status") != "draft" {
        return rule("Only a draft production order can be planned.");
    }
    let mut made = 0;
    let mut path = vec![];
    explode_level(c, id, m.get("bom_id"), m.get("qty"), m.get("warehouse_id"), m.get("date"), &mut path, &mut made).await?;
    Ok(format!("Raised {made} orders for components."))
}

#[allow(clippy::too_many_arguments)]
fn explode_level<'a>(c: &'a mut PgConnection, parent: Uuid, bom: Uuid, qty: Decimal, wh: Uuid, date: NaiveDate, path: &'a mut Vec<Uuid>, made: &'a mut i32) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if path.contains(&bom) {
            return rule("These bills of material contain each other, so nothing can be made first.");
        }
        path.push(bom);
        let out_qty: Decimal = sqlx::query_scalar("select output_qty from boms where id = $1").bind(bom).fetch_one(&mut *c).await?;
        let comps = sqlx::query(
            "select l.item_id, l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) as qty, b.id as sub_bom, b.output_qty as sub_out,
               coalesce((select s.qty from stock_balances s where s.item_id = l.item_id and s.warehouse_id = $2), 0)::numeric as on_hand,
               coalesce((select sum((p.qty - coalesce(p.good_qty, 0) - p.scrap_qty)) from production_orders p where p.bom_id = b.id and p.status = 'draft' and p.warehouse_id = $2), 0)::numeric as planned
             from bom_lines l left join lateral (select id, output_qty from boms where item_id = l.item_id and active order by code limit 1) b on true
             where l.bom_id = $1 order by l.line_no",
        )
        .bind(bom)
        .bind(wh)
        .fetch_all(&mut *c)
        .await?;
        for comp in &comps {
            let sub: Option<Uuid> = comp.get("sub_bom");
            let Some(sub) = sub else { continue };
            if path.contains(&sub) {
                return rule("These bills of material contain each other, so nothing can be made first.");
            }
            let need = comp.get::<Decimal, _>("qty") * qty / out_qty;
            let short = need - comp.get::<Decimal, _>("on_hand") - comp.get::<Decimal, _>("planned");
            if short <= Decimal::ZERO {
                continue;
            }
            // Whole batches of whatever the sub-assembly's bill makes.
            let sub_out: Decimal = comp.get("sub_out");
            let batches = (short / sub_out).ceil();
            let make = batches * sub_out;
            let number = gl::next_number(c, "production_order", "MO-").await?;
            let child: Uuid = sqlx::query_scalar("insert into production_orders (number, bom_id, qty, warehouse_id, date, parent_id) values ($1,$2,$3,$4,$5,$6) returning id")
                .bind(number)
                .bind(sub)
                .bind(make)
                .bind(wh)
                .bind(date)
                .bind(parent)
                .fetch_one(&mut *c)
                .await?;
            *made += 1;
            explode_level(c, child, sub, make, wh, date, path, made).await?;
        }
        path.pop();
        Ok(())
    })
}

fn month_end(y: i32, m: u32) -> NaiveDate {
    let next = if m == 12 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, m + 1, 1) };
    next.expect("valid").pred_opt().expect("valid")
}

/// Charges every month up to `through` that has not been charged yet. Safe to run repeatedly.
pub async fn depreciate(c: &mut PgConnection, ctx: &Ctx, through: NaiveDate) -> Result<String> {
    let assets = sqlx::query(
        "select a.id, a.code, a.acquired_on, a.cost, a.salvage, a.accumulated, k.method, k.useful_life_months, k.annual_rate, k.accumulated_account_id, k.expense_account_id,
                coalesce((select max(period_end) from depreciation_entries d where d.asset_id = a.id), a.depreciated_through) as last
         from assets a join asset_classes k on k.id = a.class_id where a.status = 'active' order by a.code for update of a",
    )
    .fetch_all(&mut *c)
    .await?;
    let mut by_month: std::collections::BTreeMap<NaiveDate, Vec<(Uuid, Decimal, Line, Line)>> = Default::default();
    for a in &assets {
        let id: Uuid = a.get("id");
        let (cost, salvage): (Decimal, Decimal) = (a.get("cost"), a.get("salvage"));
        let mut acc: Decimal = a.get("accumulated");
        let method = if a.get::<String, _>("method") == "reducing_balance" { DepMethod::ReducingBalance } else { DepMethod::StraightLine };
        let life: i32 = a.get("useful_life_months");
        let rate: Decimal = a.get("annual_rate");
        let acquired: NaiveDate = a.get("acquired_on");
        let last: Option<NaiveDate> = a.get("last");
        let mut me = match last {
            Some(d) => month_end(if d.month() == 12 { d.year() + 1 } else { d.year() }, if d.month() == 12 { 1 } else { d.month() + 1 }),
            None => month_end(acquired.year(), acquired.month()),
        };
        while me <= through {
            let charge = monthly_depreciation(method, cost, salvage, acc, life, rate, ctx.base_dp);
            if charge.is_zero() {
                break;
            }
            acc += charge;
            let code: String = a.get("code");
            by_month.entry(me).or_default().push((
                id,
                charge,
                Line::new(a.get("expense_account_id"), charge).desc(format!("Depreciation {code}")),
                Line::new(a.get("accumulated_account_id"), -charge).desc(format!("Depreciation {code}")),
            ));
            me = month_end(if me.month() == 12 { me.year() + 1 } else { me.year() }, if me.month() == 12 { 1 } else { me.month() + 1 });
        }
    }
    let mut total = Decimal::ZERO;
    let mut months = 0;
    for (me, entries) in by_month {
        let lines: Vec<Line> = entries.iter().flat_map(|(_, _, d, cr)| [d.clone(), cr.clone()]).collect();
        let j = gl::post(c, ctx, Journal { date: me, description: format!("Depreciation {}", me.format("%b %Y")), source: "assets", source_id: None, lines }).await?;
        for (id, charge, _, _) in entries {
            sqlx::query("insert into depreciation_entries (asset_id, period_end, amount, journal_id) values ($1,$2,$3,$4)").bind(id).bind(me).bind(charge).bind(j).execute(&mut *c).await?;
            sqlx::query(
                "update assets set accumulated = accumulated + $2, version = version + 1,
                   status = case when accumulated + $2 >= cost - salvage then 'fully_depreciated' else status end where id = $1",
            )
            .bind(id)
            .bind(charge)
            .execute(&mut *c)
            .await?;
            total += charge;
        }
        months += 1;
    }
    Ok(format!("Charged {total} of depreciation over {months} months."))
}

async fn dispose_asset(c: &mut PgConnection, ctx: &Ctx, id: Uuid, p: &Value) -> Result<()> {
    let a = sqlx::query(
        "select a.code, a.status, a.cost, a.accumulated, k.asset_account_id, k.accumulated_account_id
         from assets a join asset_classes k on k.id = a.class_id where a.id = $1 for update of a",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if a.get::<String, _>("status") == "disposed" {
        return rule("This asset is already disposed of.");
    }
    let date = p_date(p, "date")?;
    let proceeds = p_dec(p, "proceeds")?.unwrap_or_default();
    if proceeds < Decimal::ZERO {
        return rule("Proceeds cannot be below zero.");
    }
    let code: String = a.get("code");
    let (cost, acc): (Decimal, Decimal) = (a.get("cost"), a.get("accumulated"));
    let mut lines = vec![Line::new(a.get("asset_account_id"), -cost).desc(format!("Disposal {code}")), Line::new(a.get("accumulated_account_id"), acc).desc(format!("Disposal {code}"))];
    if proceeds > Decimal::ZERO {
        let bank = p_uuid(p, "bank_account_id").map_err(|_| AppError::Rule("Choose the bank account the proceeds went into.".into()))?;
        // Proceeds are entered in the company's currency. Booked like that to an account in another one, they would
        // count as nothing in its own money, and the next revaluation would write them off as an exchange loss.
        let b = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(bank).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("Choose the bank account the proceeds went into.".into()))?;
        let currency: String = b.get("currency");
        if currency != ctx.base_currency {
            return rule(format!("Choose a bank account in {}. Money that arrived in {currency} can be moved there with a bank transfer.", ctx.base_currency));
        }
        lines.push(Line::new(b.get("account_id"), proceeds).desc(format!("Disposal {code}")).txn(&currency, proceeds));
    }
    // Book value less proceeds: a positive number is a loss.
    let loss = cost - acc - proceeds;
    lines.push(Line::new(gl::default_account(c, "asset_disposal").await?, loss).desc(format!("Disposal {code}")));
    gl::post(c, ctx, Journal { date, description: format!("Disposal {code}"), source: "assets", source_id: Some(id), lines }).await?;
    sqlx::query("update assets set status = 'disposed', disposed_on = $2, version = version + 1 where id = $1").bind(id).bind(date).execute(&mut *c).await?;
    Ok(())
}

/// Brings every open foreign currency balance to the rate on a date. The new value becomes the carrying value,
/// so settling later books only the movement since. Safe to rerun: an unchanged rate adjusts nothing.
pub async fn revalue(c: &mut PgConnection, ctx: &Ctx, date: NaiveDate) -> Result<String> {
    // Each run leaves balances carried at its own rate. One dated before the last would put them back to an older
    // rate while the ledger for the later date already shows the newer one.
    let later: Option<NaiveDate> = sqlx::query_scalar("select max(date) from fx_revaluations where journal_id is not null").fetch_one(&mut *c).await?;
    if let Some(later) = later.filter(|l| *l > date) {
        return rule(format!("Balances have already been revalued at {later}. Choose that date or a later one."));
    }
    let reval: Uuid = sqlx::query_scalar("insert into fx_revaluations (date, posted_by) values ($1,$2) returning id").bind(date).bind(&ctx.user_name).fetch_one(&mut *c).await?;
    let fx = gl::default_account(c, "fx").await?;
    let mut lines: Vec<Line> = vec![];
    let mut count: i32 = 0;
    let dp = ctx.base_dp;
    let docs = sqlx::query(
        "select id, side, doc_type, number, party_id, currency, open_balance, open_base from invoices
         where status = 'released' and open_balance > 0 and currency <> $1 and date <= $2 order by number for update",
    )
    .bind(&ctx.base_currency)
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    for d in &docs {
        let rate = gl::resolve_rate(c, ctx, &d.get::<String, _>("currency"), date, None).await?;
        let adj = crate::calc::round_dp(d.get::<Decimal, _>("open_balance") * rate, dp) - d.get::<Decimal, _>("open_base");
        if adj.is_zero() {
            continue;
        }
        let side: String = d.get("side");
        let id: Uuid = d.get("id");
        let amt = subledger::control_sign(&side, d.get::<String, _>("doc_type") == "credit") * adj;
        lines.push(Line::new(gl::default_account(c, &side).await?, amt).party(d.get("party_id")).desc(format!("Revalue {}", d.get::<String, _>("number"))));
        lines.push(Line::new(fx, -amt).desc(format!("Revalue {}", d.get::<String, _>("number"))));
        sqlx::query("update invoices set open_base = open_base + $2 where id = $1").bind(id).bind(adj).execute(&mut *c).await?;
        sqlx::query("insert into fx_revaluation_lines (revaluation_id, date, invoice_id, rate, adjustment) values ($1,$2,$3,$4,$5)").bind(reval).bind(date).bind(id).bind(rate).bind(adj).execute(&mut *c).await?;
        count += 1;
    }
    let pays = sqlx::query(
        "select id, side, number, party_id, currency, unapplied, unapplied_base from payments
         where status = 'released' and unapplied > 0 and currency <> $1 and date <= $2 order by number for update",
    )
    .bind(&ctx.base_currency)
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    for d in &pays {
        let rate = gl::resolve_rate(c, ctx, &d.get::<String, _>("currency"), date, None).await?;
        let adj = crate::calc::round_dp(d.get::<Decimal, _>("unapplied") * rate, dp) - d.get::<Decimal, _>("unapplied_base");
        if adj.is_zero() {
            continue;
        }
        let side: String = d.get("side");
        let id: Uuid = d.get("id");
        let amt = subledger::control_sign(&side, true) * adj;
        lines.push(Line::new(gl::default_account(c, &side).await?, amt).party(d.get("party_id")).desc(format!("Revalue {}", d.get::<String, _>("number"))));
        lines.push(Line::new(fx, -amt).desc(format!("Revalue {}", d.get::<String, _>("number"))));
        sqlx::query("update payments set unapplied_base = unapplied_base + $2 where id = $1").bind(id).bind(adj).execute(&mut *c).await?;
        sqlx::query("insert into fx_revaluation_lines (revaluation_id, date, payment_id, rate, adjustment) values ($1,$2,$3,$4,$5)").bind(reval).bind(date).bind(id).bind(rate).bind(adj).execute(&mut *c).await?;
        count += 1;
    }
    let banks = sqlx::query("select id, code, account_id, currency from bank_accounts where currency <> $1").bind(&ctx.base_currency).fetch_all(&mut *c).await?;
    for b in &banks {
        let acct: Uuid = b.get("account_id");
        let row = sqlx::query("select coalesce(sum(l.txn_amount), 0)::numeric as foreign_bal, coalesce(sum(l.debit - l.credit), 0)::numeric as base_bal from journal_lines l join journals j on j.id = l.journal_id where l.account_id = $1 and j.status <> 'draft' and j.date <= $2")
            .bind(acct)
            .bind(date)
            .fetch_one(&mut *c)
            .await?;
        let (foreign_bal, base_bal): (Decimal, Decimal) = (row.get("foreign_bal"), row.get("base_bal"));
        if foreign_bal.is_zero() && base_bal.is_zero() {
            continue;
        }
        let rate = gl::resolve_rate(c, ctx, &b.get::<String, _>("currency"), date, None).await?;
        let adj = crate::calc::round_dp(foreign_bal * rate, dp) - base_bal;
        if adj.is_zero() {
            continue;
        }
        // No foreign amount on this line: the bank's balance in its own currency has not changed.
        lines.push(Line::new(acct, adj).desc(format!("Revalue bank {}", b.get::<String, _>("code"))));
        lines.push(Line::new(fx, -adj).desc(format!("Revalue bank {}", b.get::<String, _>("code"))));
        sqlx::query("insert into fx_revaluation_lines (revaluation_id, date, bank_account_id, rate, adjustment) values ($1,$2,$3,$4,$5)").bind(reval).bind(date).bind(b.get::<Uuid, _>("id")).bind(rate).bind(adj).execute(&mut *c).await?;
        count += 1;
    }
    let total: Decimal = lines.iter().filter(|l| l.account == fx).map(|l| -l.amount).sum();
    let j = gl::post(c, ctx, Journal { date, description: format!("Exchange revaluation {date}"), source: "fx_revaluations", source_id: Some(reval), lines }).await?;
    sqlx::query("update fx_revaluations set total_adjustment = $2, documents = $3, journal_id = $4 where id = $1").bind(reval).bind(total).bind(count).bind(j).execute(&mut *c).await?;
    Ok(format!("Revalued {count} balances, a net change of {} in base currency.", total.normalize()))
}

/// Works out a VAT-style return. Takes everything up to the period end not on an earlier return, so late entries get caught.
async fn calculate_return(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let r = sqlx::query("select status, to_date from tax_returns where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "draft" {
        return rule("Only a draft return can be recalculated.");
    }
    let to: NaiveDate = r.get("to_date");
    sqlx::query("update invoice_tax_lines set return_id = null where return_id = $1").bind(id).execute(&mut *c).await?;
    sqlx::query("update invoice_tax_lines set return_id = $1 where return_id is null and date <= $2 and not held").bind(id).bind(to).execute(&mut *c).await?;
    let t = sqlx::query(
        "select coalesce(sum(l.tax_base) filter (where (l.side = 'ar' or l.reverse_charge) and not (l.side = 'ap' and coalesce(t.ni_eu_goods, false))), 0)::numeric as output,
                coalesce(sum(l.tax_base) filter (where l.side = 'ap' and l.reverse_charge and coalesce(t.ni_eu_goods, false)), 0)::numeric as acquisitions,
                coalesce(sum(l.tax_base) filter (where l.side = 'ap'), 0)::numeric as input,
                coalesce(sum(l.net_base) filter (where l.side = 'ar'), 0)::numeric as sales,
                coalesce(sum(l.net_base) filter (where l.side = 'ap'), 0)::numeric as purchases,
                coalesce(sum(l.net_base) filter (where l.side = 'ar' and coalesce(t.ni_eu_goods, false)), 0)::numeric as eu_goods_out,
                coalesce(sum(l.net_base) filter (where l.side = 'ap' and coalesce(t.ni_eu_goods, false)), 0)::numeric as eu_goods_in
         from invoice_tax_lines l left join tax_codes t on t.id = l.tax_code_id where l.return_id = $1",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let (output, input, sales, purchases): (Decimal, Decimal, Decimal, Decimal) = (t.get("output"), t.get("input"), t.get("sales"), t.get("purchases"));
    let dp = ctx.base_dp;
    let (b1, b4) = (crate::calc::round_dp(output, dp), crate::calc::round_dp(input, dp));
    // Northern Ireland's trade in goods with the EU: VAT on acquisitions has its own box, and values are shown again in boxes 8 and 9.
    let b2 = crate::calc::round_dp(t.get("acquisitions"), dp);
    sqlx::query("update tax_returns set box1=$2, box2=$6, box3=$2+$6, box4=$3, box5=abs($2+$6-$3), box6=round($4), box7=round($5), box8=round($7), box9=round($8), version=version+1 where id=$1")
        .bind(id)
        .bind(b1)
        .bind(b4)
        .bind(sales)
        .bind(purchases)
        .bind(b2)
        .bind(t.get::<Decimal, _>("eu_goods_out"))
        .bind(t.get::<Decimal, _>("eu_goods_in"))
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// Changes an item's standard cost and revalues what is in stock to match.
async fn set_standard_cost(c: &mut PgConnection, ctx: &Ctx, id: Uuid, p: &Value) -> Result<()> {
    let cost = p_dec(p, "cost")?.ok_or_else(|| AppError::Rule("Enter the new standard cost.".into()))?;
    if cost < Decimal::ZERO {
        return rule("A standard cost cannot be negative.");
    }
    let item = sqlx::query("select cost_method, sku from items where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if item.get::<String, _>("cost_method") != "standard" {
        return rule("This item is costed at moving average, so it has no standard cost.");
    }
    let date = p_date(p, "date")?;
    sqlx::query("update items set std_cost = $2, version = version + 1 where id = $1").bind(id).bind(cost).execute(&mut *c).await?;
    let bals = sqlx::query("select warehouse_id, qty, value from stock_balances where item_id = $1 and qty <> 0").bind(id).fetch_all(&mut *c).await?;
    let inv = orders::item_gl(c, id, "inventory_account_id", "inventory").await?;
    let ppv = gl::default_account(c, "ppv").await?;
    let sku: String = item.get("sku");
    let mut lines = vec![];
    for b in &bals {
        let target = crate::calc::round_dp(b.get::<Decimal, _>("qty") * cost, ctx.base_dp);
        let delta = target - b.get::<Decimal, _>("value");
        if delta.is_zero() {
            continue;
        }
        stock::adjust_value(c, id, b.get("warehouse_id"), date, delta, "standard_cost", Some(id)).await?;
        lines.push(Line::new(inv, delta).desc(format!("Standard cost change {sku}")));
        lines.push(Line::new(ppv, -delta).desc(format!("Standard cost change {sku}")));
    }
    gl::post(c, ctx, Journal { date, description: format!("Standard cost change {sku}"), source: "items", source_id: Some(id), lines }).await?;
    Ok(())
}

/// Spreads freight and duty over a receipt's lines. What is still in stock goes on its value; what has already been sold goes to cost of sales.
async fn release_landed_cost(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select number, status, receipt_id, date, amount, method from landed_costs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "draft" {
        return rule("Only a draft landed cost can be released.");
    }
    let (number, receipt, date, amount, method): (String, Uuid, NaiveDate, Decimal, String) = (h.get("number"), h.get("receipt_id"), h.get("date"), h.get("amount"), h.get("method"));
    let r = sqlx::query("select status, warehouse_id from receipts where id = $1").bind(receipt).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "released" {
        return rule("Release the receipt before adding landed costs to it.");
    }
    let wh: Option<Uuid> = r.get("warehouse_id");
    let lines = sqlx::query(
        "select l.item_id, l.qty * p.uom_factor as qty, l.value, i.type, i.cost_method, p.so_line_id from receipt_lines l join items i on i.id = l.item_id
         join purchase_order_lines p on p.id = l.order_line_id where l.receipt_id = $1 order by l.line_no",
    )
    .bind(receipt)
    .fetch_all(&mut *c)
    .await?;
    let weights: Vec<Decimal> = lines.iter().map(|l| if method == "quantity" { l.get::<Decimal, _>("qty") } else { l.get::<Option<Decimal>, _>("value").unwrap_or_default() }).collect();
    if weights.iter().all(|w| w.is_zero()) {
        return rule("This receipt has nothing to spread the cost over.");
    }
    let shares = crate::calc::allocate(amount, &weights, ctx.base_dp);
    let clearing = gl::default_account(c, "landed_clearing").await?;
    let mut gl_lines = vec![Line::new(clearing, -amount).desc(number.clone())];
    for (l, share) in lines.iter().zip(shares) {
        if share.is_zero() {
            continue;
        }
        let item: Uuid = l.get("item_id");
        if l.get::<String, _>("type") != "stock" || l.get::<Option<Uuid>, _>("so_line_id").is_some() {
            let acct = if l.get::<Option<Uuid>, _>("so_line_id").is_some() { orders::item_gl(c, item, "cogs_account_id", "cogs").await? } else { orders::item_gl(c, item, "expense_account_id", "expense").await? };
            gl_lines.push(Line::new(acct, share).desc(number.clone()));
            continue;
        }
        if l.get::<String, _>("cost_method") == "standard" {
            gl_lines.push(Line::new(gl::default_account(c, "ppv").await?, share).desc(number.clone()));
            continue;
        }
        let Some(wh) = wh else { return rule("This receipt has no warehouse.") };
        let on_hand: Decimal = sqlx::query_scalar("select coalesce((select qty from stock_balances where item_id = $1 and warehouse_id = $2), 0)::numeric").bind(item).bind(wh).fetch_one(&mut *c).await?;
        let qty: Decimal = l.get("qty");
        let in_stock = if on_hand >= qty { share } else { crate::calc::round_dp(share * on_hand / qty, ctx.base_dp) };
        if !in_stock.is_zero() {
            stock::adjust_value(c, item, wh, date, in_stock, "landed_costs", Some(id)).await?;
            gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, in_stock).desc(number.clone()));
        }
        gl_lines.push(Line::new(orders::item_gl(c, item, "cogs_account_id", "cogs").await?, share - in_stock).desc(format!("{number}, on goods already sold")));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Landed cost {number}"), source: "landed_costs", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update landed_costs set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// Takes goods back from a customer. Restocked goods return to inventory at cost, and cost of sales falls by the same.
/// How many of the item's base unit one of the line's unit holds.
async fn return_factor(c: &mut PgConnection, item: Uuid, uom: Option<String>, base: String) -> Result<Decimal> {
    match uom.filter(|u| !u.trim().is_empty() && *u != base) {
        None => Ok(Decimal::ONE),
        Some(u) => sqlx::query_scalar::<_, Decimal>("select factor from item_uoms where item_id = $1 and uom = $2").bind(item).bind(&u).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("This item has no conversion for {u}. Add it under Units of measure."))),
    }
}

async fn release_customer_return(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select number, status, warehouse_id, date, party_id from customer_returns where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "draft" {
        return rule("Only a draft return can be released.");
    }
    let (number, wh, date): (String, Uuid, NaiveDate) = (h.get("number"), h.get("warehouse_id"), h.get("date"));
    let lines = sqlx::query(
        "select l.id, l.item_id, l.qty, l.restock, l.unit_cost, l.lots, l.bin, l.uom, i.uom as base_uom, i.type, i.tracking, i.last_cost, i.std_cost, i.cost_method,
           (select case when b.qty > 0 then b.value / b.qty end from stock_balances b where b.item_id = l.item_id and b.warehouse_id = $2) as avg_cost
         from customer_return_lines l join items i on i.id = l.item_id where l.return_id = $1 order by l.line_no",
    )
    .bind(id)
    .bind(wh)
    .fetch_all(&mut *c)
    .await?;
    if lines.is_empty() {
        return rule("Add at least one line before releasing.");
    }
    let mut gl_lines = vec![];
    for l in &lines {
        let item: Uuid = l.get("item_id");
        if !l.get::<bool, _>("restock") {
            continue;
        }
        let line_factor = return_factor(c, item, l.get("uom"), l.get("base_uom")).await?;
        let doc_qty: Decimal = l.get("qty");
        // A kit goes back on the shelf as its parts, each at what it costs today, and the cost of the sale comes back with them.
        if l.get::<String, _>("type") == "kit" {
            let parts = sqlx::query("select k.component_id, k.qty, i.last_cost, (select case when b.qty > 0 then b.value / b.qty end from stock_balances b where b.item_id = k.component_id and b.warehouse_id = $2) as avg_cost from kit_components k join items i on i.id = k.component_id where k.kit_id = $1 order by k.line_no").bind(item).bind(wh).fetch_all(&mut *c).await?;
            let cogs = orders::item_gl(c, item, "cogs_account_id", "cogs").await?;
            let mut total = Decimal::ZERO;
            for p in &parts {
                let part: Uuid = p.get("component_id");
                let part_qty = p.get::<Decimal, _>("qty") * doc_qty * line_factor;
                let cost = p.get::<Option<Decimal>, _>("avg_cost").unwrap_or(p.get("last_cost"));
                let value = crate::calc::round_dp(part_qty * cost, ctx.base_dp);
                let got = stock::receive(c, ctx, part, wh, date, part_qty, value, "customer_returns", Some(id), &stock::Loc { kit: Some(item), ..Default::default() }).await?;
                gl_lines.push(Line::new(orders::item_gl(c, part, "inventory_account_id", "inventory").await?, got.stock_value).desc(number.clone()));
                total += got.stock_value;
            }
            sqlx::query("update customer_return_lines set value = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(total).execute(&mut *c).await?;
            gl_lines.push(Line::new(cogs, -total).desc(number.clone()));
            continue;
        }
        if l.get::<String, _>("type") != "stock" {
            continue;
        }
        let qty = doc_qty * line_factor;
        // FIFO and serial items go back at what they left at, when that can be found; the average would blur a cost those methods keep exact.
        let exact = l.get::<String, _>("cost_method") == "fifo" || l.get::<String, _>("tracking") == "serial";
        let sold_at: Option<Decimal> = if exact {
            sqlx::query_scalar(
                "select s.value / nullif(s.qty * o.uom_factor, 0) from shipment_lines s join shipments h on h.id = s.shipment_id join sales_order_lines o on o.id = s.order_line_id
                 where s.item_id = $1 and h.party_id = $2 and h.status = 'released' and s.value is not null and ($3::text is null or s.lots = $3) order by h.date desc, h.number desc limit 1",
            )
            .bind(item)
            .bind(h.get::<Uuid, _>("party_id"))
            .bind(l.get::<Option<String>, _>("lots").filter(|s| !s.trim().is_empty()))
            .fetch_optional(&mut *c)
            .await?
            .flatten()
        } else {
            None
        };
        let cost = l.get::<Option<Decimal>, _>("unit_cost").map(|u| u / line_factor).or(sold_at).or(l.get::<Option<Decimal>, _>("avg_cost")).unwrap_or(l.get("last_cost"));
        let value = crate::calc::round_dp(qty * cost, ctx.base_dp);
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: None, kit: None };
        let got = stock::receive(c, ctx, item, wh, date, qty, value, "customer_returns", Some(id), &loc).await?;
        sqlx::query("update customer_return_lines set value = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(got.stock_value).execute(&mut *c).await?;
        gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, got.stock_value).desc(number.clone()));
        gl_lines.push(Line::new(orders::item_gl(c, item, "cogs_account_id", "cogs").await?, -got.stock_value).desc(number.clone()));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Customer return {number}"), source: "customer_returns", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update customer_returns set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// Takes a released return back: whatever it put on the shelf leaves again at today's cost, against cost of sales.
pub async fn void_customer_return(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let h = sqlx::query("select number, status, warehouse_id, date from customer_returns where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    match h.get::<String, _>("status").as_str() {
        "released" => {}
        "credited" => return rule("This return has a credit note. Void or delete the credit note first."),
        _ => return rule("Only a released return can be voided."),
    }
    let (number, wh, made): (String, Uuid, NaiveDate) = (h.get("number"), h.get("warehouse_id"), h.get("date"));
    if date < made {
        return rule(format!("The return is dated {made}. It cannot be voided before then."));
    }
    let lines = sqlx::query("select l.item_id, l.qty, l.restock, l.lots, l.bin, l.uom, i.uom as base_uom, i.type from customer_return_lines l join items i on i.id = l.item_id where l.return_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    let mut gl_lines = vec![];
    for l in &lines {
        if !l.get::<bool, _>("restock") {
            continue;
        }
        let item: Uuid = l.get("item_id");
        let qty = l.get::<Decimal, _>("qty") * return_factor(c, item, l.get("uom"), l.get("base_uom")).await?;
        let cogs = orders::item_gl(c, item, "cogs_account_id", "cogs").await?;
        match l.get::<String, _>("type").as_str() {
            "kit" => {
                let parts = sqlx::query("select component_id, qty from kit_components where kit_id = $1 order by line_no").bind(item).fetch_all(&mut *c).await?;
                for p in &parts {
                    let part: Uuid = p.get("component_id");
                    let out = stock::issue(c, ctx, part, wh, date, p.get::<Decimal, _>("qty") * qty, "customer_returns", Some(id), &stock::Loc { kit: Some(item), ..Default::default() }).await?;
                    gl_lines.push(Line::new(orders::item_gl(c, part, "inventory_account_id", "inventory").await?, -out.value).desc(number.clone()));
                    gl_lines.push(Line::new(cogs, out.value).desc(number.clone()));
                }
            }
            "stock" => {
                let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: None, kit: None };
                let out = stock::issue(c, ctx, item, wh, date, qty, "customer_returns", Some(id), &loc).await?;
                gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, -out.value).desc(number.clone()));
                gl_lines.push(Line::new(cogs, out.value).desc(number.clone()));
            }
            _ => {}
        }
    }
    let j = if gl_lines.is_empty() { None } else { Some(gl::post(c, ctx, Journal { date, description: format!("Customer return {number} voided"), source: "customer_returns", source_id: Some(id), lines: gl_lines }).await?) };
    sqlx::query("update customer_returns set status = 'void', void_journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

async fn customer_return_credit(c: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    let h = sqlx::query("select number, status, party_id, currency from customer_returns where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "released" {
        return rule("Release the return before crediting it.");
    }
    let number = gl::next_number(c, "ar_invoice", "INV-").await?;
    let inv: Uuid = sqlx::query_scalar("insert into invoices (side, doc_type, number, party_id, date, currency, reference) values ('ar','credit',$1,$2,current_date,$3,$4) returning id")
        .bind(number)
        .bind(h.get::<Uuid, _>("party_id"))
        .bind(h.get::<String, _>("currency"))
        .bind(h.get::<String, _>("number"))
        .fetch_one(&mut *c)
        .await?;
    sqlx::query(
        "insert into invoice_lines (invoice_id, line_no, item_id, description, qty, unit_price, tax_code_id)
         select $1, l.line_no, l.item_id, i.name, l.qty, l.unit_price, l.tax_code_id from customer_return_lines l join items i on i.id = l.item_id where l.return_id = $2",
    )
    .bind(inv)
    .bind(id)
    .execute(&mut *c)
    .await?;
    crud::recalc(c, meta::find("ar_invoices").expect("defined"), inv).await?;
    sqlx::query("update customer_returns set status = 'credited', credit_id = $2, version = version + 1 where id = $1").bind(id).bind(inv).execute(&mut *c).await?;
    Ok(inv)
}

/// Sends goods back to a vendor. The credit we expect goes to a clearing account until their credit note arrives.
async fn release_vendor_return(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select number, status, warehouse_id, date from vendor_returns where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "draft" {
        return rule("Only a draft return can be released.");
    }
    let (number, wh, date): (String, Uuid, NaiveDate) = (h.get("number"), h.get("warehouse_id"), h.get("date"));
    let lines = sqlx::query("select l.id, l.item_id, l.qty, l.unit_price, l.lots, l.bin, l.uom, i.uom as base_uom from vendor_return_lines l join items i on i.id = l.item_id where l.return_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("Add at least one line before releasing.");
    }
    let clearing = gl::default_account(c, "returns_clearing").await?;
    let ppv = gl::default_account(c, "ppv").await?;
    let mut gl_lines = vec![];
    for l in &lines {
        let (item, qty, price): (Uuid, Decimal, Decimal) = (l.get("item_id"), l.get("qty"), l.get("unit_price"));
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: None, kit: None };
        let line_factor = return_factor(c, item, l.get("uom"), l.get("base_uom")).await?;
        let value = stock::issue(c, ctx, item, wh, date, qty * line_factor, "vendor_returns", Some(id), &loc).await?.value;
        sqlx::query("update vendor_return_lines set value = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(value).execute(&mut *c).await?;
        let expected = crate::calc::round_dp(qty * price, ctx.base_dp);
        gl_lines.push(Line::new(clearing, expected).desc(number.clone()));
        gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, -value).desc(number.clone()));
        gl_lines.push(Line::new(ppv, value - expected).desc(format!("Return at a different price {number}")));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Vendor return {number}"), source: "vendor_returns", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update vendor_returns set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

async fn vendor_return_credit(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let h = sqlx::query("select number, status, party_id from vendor_returns where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "released" {
        return rule("Release the return before raising its credit.");
    }
    let clearing = gl::default_account(c, "returns_clearing").await?;
    let number = gl::next_number(c, "ap_bill", "BILL-").await?;
    // Valued in base currency, as the clearing entry was.
    let inv: Uuid = sqlx::query_scalar("insert into invoices (side, doc_type, number, party_id, date, currency, rate, reference) values ('ap','credit',$1,$2,current_date,$3,1,$4) returning id")
        .bind(number)
        .bind(h.get::<Uuid, _>("party_id"))
        .bind(&ctx.base_currency)
        .bind(h.get::<String, _>("number"))
        .fetch_one(&mut *c)
        .await?;
    sqlx::query(
        "insert into invoice_lines (invoice_id, line_no, item_id, description, qty, unit_price, tax_code_id, account_id)
         select $1, l.line_no, l.item_id, i.name, l.qty, l.unit_price, l.tax_code_id, $3 from vendor_return_lines l join items i on i.id = l.item_id where l.return_id = $2",
    )
    .bind(inv)
    .bind(id)
    .bind(clearing)
    .execute(&mut *c)
    .await?;
    crud::recalc(c, meta::find("ap_bills").expect("defined"), inv).await?;
    sqlx::query("update vendor_returns set status = 'credited', credit_id = $2, version = version + 1 where id = $1").bind(id).bind(inv).execute(&mut *c).await?;
    Ok(inv)
}

/// Finishes a job: parts used leave stock and go to cost of sales.
async fn complete_service(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select number, status, warehouse_id, date, party_id from service_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "open" {
        return rule("Open the service order before completing it.");
    }
    let number: String = h.get("number");
    let wh: Option<Uuid> = h.get("warehouse_id");
    let date = today().max(h.get("date"));
    let lines = sqlx::query("select l.item_id, l.qty, l.lots, l.bin, i.type from service_order_lines l join items i on i.id = l.item_id where l.order_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    let mut gl_lines = vec![];
    for l in &lines {
        if l.get::<String, _>("type") == "kit" {
            return rule("Kits are sold through sales orders. Add the parts themselves to a service order.");
        }
        if l.get::<String, _>("type") != "stock" {
            continue;
        }
        let Some(wh) = wh else { return rule("Choose the warehouse the parts come from.") };
        let item: Uuid = l.get("item_id");
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: None, kit: None };
        let value = stock::issue(c, ctx, item, wh, date, l.get("qty"), "service_orders", Some(id), &loc).await?.value;
        gl_lines.push(Line::new(orders::item_gl(c, item, "cogs_account_id", "cogs").await?, value).desc(format!("Parts {number}")));
        gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, -value).desc(format!("Parts {number}")));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Service {number}"), source: "service_orders", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update service_orders set status = 'completed', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    sqlx::query("update service_appointments set status = 'done' where order_id = $1 and status = 'scheduled'").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// Bills a finished job. Work under warranty is free to the customer, so it is invoiced at nothing.
async fn invoice_service(c: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    let h = sqlx::query("select number, status, party_id, currency, under_warranty from service_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "completed" {
        return rule("Complete the service order before invoicing it.");
    }
    if h.get::<bool, _>("under_warranty") {
        return rule("This job is under warranty, so there is nothing to invoice.");
    }
    let number = gl::next_number(c, "ar_invoice", "INV-").await?;
    let inv: Uuid = sqlx::query_scalar("insert into invoices (side, number, party_id, date, currency, reference) values ('ar',$1,$2,current_date,$3,$4) returning id")
        .bind(number)
        .bind(h.get::<Uuid, _>("party_id"))
        .bind(h.get::<String, _>("currency"))
        .bind(h.get::<String, _>("number"))
        .fetch_one(&mut *c)
        .await?;
    // Parts already left stock on completion, so these lines carry an account and skip the sales order check.
    let revenue = gl::default_account(c, "service_revenue").await?;
    sqlx::query(
        "insert into invoice_lines (invoice_id, line_no, item_id, description, qty, unit_price, tax_code_id, account_id)
         select $1, l.line_no, l.item_id, coalesce(l.description, i.name), l.qty, l.unit_price, coalesce(l.tax_code_id, i.tax_code_id), coalesce(i.revenue_account_id, $3)
         from service_order_lines l join items i on i.id = l.item_id where l.order_id = $2",
    )
    .bind(inv)
    .bind(id)
    .bind(revenue)
    .execute(&mut *c)
    .await?;
    crud::recalc(c, meta::find("ar_invoices").expect("defined"), inv).await?;
    sqlx::query("update service_orders set status = 'invoiced', invoice_id = $2, version = version + 1 where id = $1").bind(id).bind(inv).execute(&mut *c).await?;
    Ok(inv)
}
