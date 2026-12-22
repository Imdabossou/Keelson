//! Saved exports and imports, and schedules that run things by themselves. A schedule runs with the rights of the person
//! who set it up, checked every time: lose the right, and it stops.
use crate::AppState;
use crate::ctx::{self, Ctx};
use crate::edi_transport;
use crate::error::{AppError, Result, rule};
use crate::{actions, crud, designer, meta, reports};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Datelike, Months, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::HashMap;
use uuid::Uuid;

/// Jobs that need nothing but a date, and are safe to leave running.
pub const SCHEDULABLE: &[(&str, &str, &str)] = &[
    ("recurring_templates.run_due", "recurring_templates", "run_due"),
    ("contracts.run_due", "contracts", "run_due"),
    ("maintenance_plans.run_due", "maintenance_plans", "run_due"),
    ("deferrals.recognize", "deferrals", "recognize"),
    ("assets.depreciate", "assets", "depreciate"),
    ("fx_revaluations.run", "fx_revaluations", "run"),
    ("dunning_letters.run", "dunning_letters", "run"),
    ("production_orders.schedule_plant", "production_orders", "schedule_plant"),
    ("pension_letters.enrol_due", "pension_letters", "enrol_due"),
    ("requisitions.replenish", "requisitions", "replenish"),
];

pub struct Table {
    pub columns: Vec<(String, String, String)>,
    pub rows: Vec<Value>,
}

fn table_from(out: &Value) -> Table {
    let columns = out["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["label"].as_str().unwrap_or("").to_string(), c["kind"].as_str().unwrap_or("text").to_string())).collect();
    Table { columns, rows: out["rows"].as_array().cloned().unwrap_or_default() }
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        o => o.to_string(),
    }
}

pub fn to_csv(t: &Table) -> Result<Vec<u8>> {
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(t.columns.iter().map(|c| c.1.as_str())).map_err(anyhow::Error::from)?;
    for r in &t.rows {
        w.write_record(t.columns.iter().map(|c| crud::csv_safe(&cell(&r[&c.0])))).map_err(anyhow::Error::from)?;
    }
    Ok(w.into_inner().map_err(|e| anyhow::anyhow!("csv: {e}"))?)
}

/// Numbers as numbers, so they add up in Excel. Everything else as text, so nothing in a record can run as a formula.
pub fn to_xlsx(t: &Table) -> Result<Vec<u8>> {
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheet = book.add_worksheet();
    let bold = rust_xlsxwriter::Format::new().set_bold();
    for (x, c) in t.columns.iter().enumerate() {
        sheet.write_string_with_format(0, x as u16, &c.1, &bold).map_err(|e| anyhow::anyhow!("xlsx: {e}"))?;
    }
    for (y, r) in t.rows.iter().enumerate() {
        for (x, c) in t.columns.iter().enumerate() {
            let text = cell(&r[&c.0]);
            let number = if matches!(c.2.as_str(), "money" | "qty" | "decimal" | "int") { text.parse::<f64>().ok() } else { None };
            match number {
                Some(n) => sheet.write_number((y + 1) as u32, x as u16, n),
                None => sheet.write_string((y + 1) as u32, x as u16, &text),
            }
            .map_err(|e| anyhow::anyhow!("xlsx: {e}"))?;
        }
    }
    Ok(book.save_to_buffer().map_err(|e| anyhow::anyhow!("xlsx: {e}"))?)
}

fn to_json(t: &Table) -> Result<Vec<u8>> {
    let rows: Vec<Value> = t.rows.iter().map(|r| Value::Object(t.columns.iter().map(|c| (c.0.clone(), r[&c.0].clone())).collect())).collect();
    Ok(serde_json::to_vec_pretty(&rows).map_err(anyhow::Error::from)?)
}

pub fn encode(t: &Table, format: &str) -> Result<(Vec<u8>, &'static str, &'static str)> {
    Ok(match format {
        "xlsx" => (to_xlsx(t)?, "xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "json" => (to_json(t)?, "json", "application/json"),
        _ => (to_csv(t)?, "csv", "text/csv; charset=utf-8"),
    })
}

/// The data, by the same rights the person would need to see it on screen.
pub async fn gather(c: &mut PgConnection, ctx: &Ctx, kind: &str, source: Option<&str>, saved: Option<Uuid>) -> Result<Table> {
    match kind {
        "saved" => {
            let Some(id) = saved else { return rule("Choose a saved report.") };
            Ok(table_from(&designer::run_definition(c, ctx, id).await?))
        }
        "report" => {
            let name = source.unwrap_or("");
            let m = meta::REPORTS.iter().find(|r| r.name == name).ok_or_else(|| AppError::Rule(format!("There is no report called {name}.")))?;
            if !ctx.can_report(m.name, m.module) {
                return Err(AppError::Forbidden("This person's role does not allow that report.".into()));
            }
            Ok(table_from(&reports::build(c, name, &HashMap::new()).await?))
        }
        _ => {
            let r = crud::res(source.unwrap_or("")).map_err(|_| AppError::Rule("There is no screen by that name.".into()))?;
            ctx.need_res(r, "read")?;
            let (mut rows, _) = crud::list_rows(c, r, &HashMap::new(), 100_000, 0).await?;
            rows.iter_mut().for_each(|row| crud::redact(ctx, r, row));
            let columns = r.fields.iter().filter(|f| !ctx.field_hidden(r.name, f.name)).map(|f| (f.name.to_string(), f.label.to_string(), f.kind.to_string())).collect();
            Ok(Table { columns, rows })
        }
    }
}

fn file_name(name: &str, ext: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    format!("{}-{}.{ext}", clean.trim_matches('-'), Utc::now().format("%Y%m%d-%H%M%S"))
}

/// Runs one export through to where it goes.
pub async fn run_export(ctx: &Ctx, st: &AppState, id: Uuid) -> Result<String> {
    let mut tx = ctx.begin(st).await?;
    let e = sqlx::query("select * from data_exports where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let table = gather(&mut tx, ctx, e.get("source_kind"), e.get::<Option<String>, _>("source").as_deref(), e.get("saved_report_id")).await?;
    tx.commit().await?;
    let (bytes, ext, media) = encode(&table, e.get("format"))?;
    let name: String = e.get("name");
    let file = file_name(&name, ext);
    let rows = table.rows.len();
    let outcome: std::result::Result<String, String> = match e.get::<String, _>("destination").as_str() {
        "email" => match e.get::<Option<String>, _>("email_to").filter(|t| t.contains('@')) {
            Some(to) => crate::mailbox::send(st, ctx.tenant_id, "reports", &to, &format!("{name}: {rows} rows"), format!("{name} is attached.\n"), Some((file.clone(), bytes))).await.map(|_| format!("Emailed {rows} rows to {to}.")).map_err(|_| "The mail server did not accept this.".to_string()),
            None => Err("This export has no email address.".to_string()),
        },
        "sftp" => {
            let secret = e.get::<Option<String>, _>("secret_enc").ok_or("This export has no saved password or key.".to_string());
            match secret.and_then(|enc| st.vault.decrypt(&enc).map_err(|_| "The saved password cannot be read.".to_string())) {
                Ok(secret) => {
                    let target = edi_transport::SftpTarget { host: e.get::<Option<String>, _>("sftp_host").unwrap_or_default(), port: e.get::<i32, _>("sftp_port") as u16, user: e.get::<Option<String>, _>("sftp_user").unwrap_or_default(), pin: e.get("sftp_host_key"), secret };
                    edi_transport::put_file(st, &target, e.get::<Option<String>, _>("directory").as_deref(), &file, &bytes).await.map(|_| format!("Sent {rows} rows as {file}."))
                }
                Err(why) => Err(why),
            }
        }
        "https" => {
            let secret = e.get::<Option<String>, _>("secret_enc").and_then(|enc| st.vault.decrypt(&enc).ok());
            edi_transport::post_file(st, e.get::<Option<String>, _>("url").as_deref().unwrap_or(""), media, secret.as_deref(), &file, bytes).await.map(|_| format!("Sent {rows} rows as {file}."))
        }
        _ => Ok(format!("{rows} rows ready to download.")),
    };
    let mut tx = ctx.begin(st).await?;
    let (status, message) = match &outcome {
        Ok(m) => ("ok", m.clone()),
        Err(m) => ("failed", m.clone()),
    };
    sqlx::query("update data_exports set last_run_at = now(), last_status = $2, last_message = $3 where id = $1").bind(id).bind(status).bind(&message).execute(&mut *tx).await?;
    crate::system::record_job(&mut tx, "export", &name, outcome.clone()).await?;
    tx.commit().await?;
    outcome.map_err(AppError::Rule)
}

pub async fn download(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let e = sqlx::query("select name, source_kind, source, saved_report_id, format from data_exports where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let table = gather(&mut tx, &ctx, e.get("source_kind"), e.get::<Option<String>, _>("source").as_deref(), e.get("saved_report_id")).await?;
    tx.commit().await?;
    let (bytes, ext, media) = encode(&table, e.get("format"))?;
    let file = file_name(&e.get::<String, _>("name"), ext);
    Ok(([(header::CONTENT_TYPE, media.to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\""))], bytes).into_response())
}

/// Turns someone else's file into the columns a screen's import expects: their column under our field, or a fixed value.
pub async fn run_import(ctx: &Ctx, st: &AppState, id: Uuid, text: &str) -> Result<String> {
    let mut tx = ctx.begin(st).await?;
    let s = sqlx::query("select name, resource from data_imports where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let lines = sqlx::query("select field, source_column, constant from import_mappings where import_id = $1 order by line_no").bind(id).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    if lines.is_empty() {
        return rule("Add the column mapping first.");
    }
    let (name, resource): (String, String) = (s.get("name"), s.get("resource"));
    let mut rd = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(text.as_bytes());
    let headers = rd.headers().map_err(|e| AppError::BadRequest(format!("Could not read the first line: {e}")))?.clone();
    let mut mapped = vec![];
    let mut missing = vec![];
    for l in &lines {
        let source: Option<String> = l.get("source_column");
        let position = source.as_ref().and_then(|c| headers.iter().position(|h| h.eq_ignore_ascii_case(c)));
        if let (Some(c), None, None) = (&source, position, l.get::<Option<String>, _>("constant")) {
            missing.push(c.clone());
        }
        mapped.push((l.get::<String, _>("field"), position, l.get::<Option<String>, _>("constant")));
    }
    if !missing.is_empty() {
        return rule(format!("This file has no column called: {}.", missing.join(", ")));
    }
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(mapped.iter().map(|m| m.0.as_str())).map_err(anyhow::Error::from)?;
    for rec in rd.records() {
        let rec = rec.map_err(|e| AppError::BadRequest(format!("The file could not be read: {e}")))?;
        w.write_record(mapped.iter().map(|m| m.1.and_then(|p| rec.get(p)).filter(|v| !v.is_empty()).map(str::to_string).or(m.2.clone()).unwrap_or_default())).map_err(anyhow::Error::from)?;
    }
    let body = String::from_utf8(w.into_inner().map_err(|e| anyhow::anyhow!("csv: {e}"))?).map_err(|e| anyhow::anyhow!("csv: {e}"))?;
    let result = crud::import_text(ctx, st, crud::res(&resource).map_err(|_| AppError::Rule("There is no screen by that name.".into()))?, body).await;
    let mut tx = ctx.begin(st).await?;
    let outcome = match &result {
        Ok(n) => Ok(format!("Imported {n} records.")),
        Err(e) => Err(e.to_string()),
    };
    crate::system::record_job(&mut tx, "import", &name, outcome).await?;
    tx.commit().await?;
    Ok(format!("Imported {} records.", result?))
}

/// The day of the month a series belongs on: the one kept, unless someone has since moved the date to another day.
pub fn anchor_day(on: NaiveDate, kept: Option<i32>) -> u32 {
    let last = on.with_day(1).and_then(|f| f.checked_add_months(Months::new(1))).and_then(|f| f.pred_opt()).map_or(31, |d| d.day());
    kept.and_then(|k| u32::try_from(k).ok()).filter(|k| (*k).min(last) == on.day()).unwrap_or(on.day())
}

/// So many months on, on the anchor day or the last day of a shorter month.
pub fn months_on(from: NaiveDate, months: u32, anchor: u32) -> Option<NaiveDate> {
    let first = from.with_day(1)?.checked_add_months(Months::new(months))?;
    let last = first.checked_add_months(Months::new(1))?.pred_opt()?.day();
    first.with_day(anchor.min(last))
}

/// The next time after this one. Calendar months keep their day where they can.
pub fn next_time(from: DateTime<Utc>, frequency: &str, anchor: u32) -> DateTime<Utc> {
    match frequency {
        "hourly" => from + chrono::Duration::hours(1),
        "weekly" => from + chrono::Duration::weeks(1),
        "monthly" => months_on(from.date_naive(), 1, anchor).map_or(from + chrono::Duration::days(30), |d| d.and_time(from.time()).and_utc()),
        _ => from + chrono::Duration::days(1),
    }
}

async fn run_schedule(ctx: &Ctx, st: &AppState, row: &sqlx::postgres::PgRow) -> std::result::Result<String, String> {
    let saved: Option<Uuid> = row.get("saved_report_id");
    let name: String = row.get("name");
    match row.get::<String, _>("what").as_str() {
        "export" => {
            let id: Option<Uuid> = row.get("data_export_id");
            let id = id.ok_or("Choose the export to run.")?;
            run_export(ctx, st, id).await.map_err(|e| e.to_string())
        }
        what @ ("report_email" | "report_alert") => {
            let mut tx = ctx.begin(st).await.map_err(|e| e.to_string())?;
            let table = gather(&mut tx, ctx, "saved", None, saved).await.map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            // An alert stays quiet until the report finds something.
            if what == "report_alert" && table.rows.is_empty() {
                return Ok("Nothing to report.".to_string());
            }
            let to = row.get::<Option<String>, _>("email_to").filter(|t| t.contains('@')).ok_or("This schedule has no email address.")?;
            let bytes = to_csv(&table).map_err(|e| e.to_string())?;
            let rows = table.rows.len();
            crate::mailbox::send(st, ctx.tenant_id, "reports", &to, &format!("{name}: {rows} rows"), format!("{name} is attached, with {rows} rows.\n"), Some((file_name(&name, "csv"), bytes))).await.map_err(|_| "The mail server did not accept this.".to_string())?;
            Ok(format!("Emailed {rows} rows to {to}."))
        }
        _ => {
            let key: Option<String> = row.get("action_key");
            let (res, action) = SCHEDULABLE.iter().find(|s| Some(s.0) == key.as_deref()).map(|s| (s.1, s.2)).ok_or("That job cannot be scheduled.")?;
            let r = crud::res(res).map_err(|e| e.to_string())?;
            let a = r.collection_actions.iter().find(|x| x.name == action).ok_or("That job no longer exists.")?;
            ctx.need_action(r, a.perm).map_err(|e| e.to_string())?;
            let mut tx = ctx.begin(st).await.map_err(|e| e.to_string())?;
            let message = actions::dispatch_collection(&mut tx, ctx, res, action, &Value::Null).await.map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            Ok(message)
        }
    }
}

/// One pass across all companies. The next time is written first, so a slow job or a second server cannot run it twice.
pub async fn schedules_due(st: &AppState, owner: &PgPool) -> anyhow::Result<usize> {
    let due: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as("select tenant_id, id, created_by from automation_schedules where active and next_run_at <= now() limit 100").fetch_all(owner).await?;
    let mut ran = 0;
    for (tenant, id, user) in due {
        let mut tx = crate::db::tenant_tx(&st.pool, tenant, user).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let row = sqlx::query("select * from automation_schedules where id = $1 and active and next_run_at <= now() for update skip locked").bind(id).fetch_optional(&mut *tx).await?;
        let Some(row) = row else { continue };
        let from: DateTime<Utc> = row.get("next_run_at");
        let anchor = anchor_day(from.date_naive(), row.get("anchor_day"));
        let mut next = next_time(from, row.get("frequency"), anchor);
        // Back from a long stop, it runs once and carries on from now, not once for every time it missed.
        while next <= Utc::now() {
            next = next_time(next, row.get("frequency"), anchor);
        }
        sqlx::query("update automation_schedules set next_run_at = $2, last_run_at = now(), anchor_day = $3 where id = $1").bind(id).bind(next).bind(anchor as i32).execute(&mut *tx).await?;
        tx.commit().await?;
        let name: Option<String> = sqlx::query_scalar("select name from users where id = $1 and not disabled").bind(user).fetch_optional(&st.pool).await?;
        let schedule: String = row.get("name");
        let loaded = match name {
            Some(n) => ctx::load(st, user, n, tenant).await.map_err(|e| e.to_string()),
            None => Err("The person who set this up has gone.".to_string()),
        };
        let outcome = match loaded {
            Ok(c) if c.read_only => Err("This company is read-only.".to_string()),
            Ok(c) => run_schedule(&c, st, &row).await,
            Err(why) => Err(format!("It could not run as the person who set it up: {why}")),
        };
        let mut tx = crate::db::tenant_tx(&st.pool, tenant, user).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let (status, message) = match &outcome {
            Ok(m) => ("ok", m.clone()),
            Err(m) => ("failed", m.clone()),
        };
        sqlx::query("update automation_schedules set last_status = $2, last_message = $3 where id = $1").bind(id).bind(status).bind(&message).execute(&mut *tx).await?;
        crate::system::record_job(&mut tx, "schedule", &schedule, outcome).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        tx.commit().await?;
        ran += 1;
    }
    Ok(ran)
}

pub async fn set_export_secret(ctx: &Ctx, st: &AppState, id: Uuid, secret: &str) -> Result<Json<Value>> {
    if secret.is_empty() {
        return rule("Enter the password, key or secret.");
    }
    let enc = st.vault.encrypt(secret)?;
    let mut tx = ctx.begin(st).await?;
    let done = sqlx::query("update data_exports set secret_enc = $2, version = version + 1 where id = $1").bind(id).bind(enc).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    crate::gl::audit(&mut tx, ctx, "data_exports", Some(id), "set secret", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"message": "Saved."})))
}
