//! Rules a company writes for itself: when this happens to a document, and this is true of it, stop it, raise a task, or send an email.
//! Rules can only compare a field with a value. They run no code, and they cannot reach past the document in front of them.
use crate::ctx::Ctx;
use crate::error::Result;
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::{PgConnection, Row};
use std::str::FromStr;
use uuid::Uuid;

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Numbers compare as numbers, so 1000 is more than 900, and everything else as text.
pub fn matches(row: &Value, field: Option<&str>, op: &str, value: Option<&str>) -> bool {
    if op == "always" {
        return true;
    }
    let got = text_of(field.and_then(|f| row.get(f)).unwrap_or(&Value::Null));
    let want = value.unwrap_or("");
    let numbers = (Decimal::from_str(got.trim()), Decimal::from_str(want.trim()));
    match op {
        "empty" => got.trim().is_empty(),
        "not_empty" => !got.trim().is_empty(),
        "eq" => match numbers {
            (Ok(a), Ok(b)) => a == b,
            _ => got == want,
        },
        "ne" => match numbers {
            (Ok(a), Ok(b)) => a != b,
            _ => got != want,
        },
        "gt" => matches!(numbers, (Ok(a), Ok(b)) if a > b),
        "lt" => matches!(numbers, (Ok(a), Ok(b)) if a < b),
        _ => false,
    }
}

/// Runs before an action. The first rule that blocks gives the reason.
pub async fn check(c: &mut PgConnection, resource: &str, action: &str, row: &Value) -> Result<Option<String>> {
    let rules = sqlx::query("select name, field, op, value, message from automation_rules where active and effect = 'block' and resource = $1 and action = $2 order by name").bind(resource).bind(action).fetch_all(&mut *c).await?;
    for r in &rules {
        if matches(row, r.get("field"), r.get("op"), r.get("value")) {
            let name: String = r.get("name");
            return Ok(Some(r.get::<Option<String>, _>("message").filter(|m| !m.trim().is_empty()).unwrap_or(format!("The rule {name} stops this."))));
        }
    }
    Ok(None)
}

/// Fills `{{field}}` from the record. Only plain values, and only into plain text.
pub fn fill(template: &str, row: &Value) -> String {
    fill_with(template, row, text_of)
}

/// Fills `{{field}}` into formatted wording: each value goes in as words, never as markup, and keeps its lines.
pub fn fill_html(template: &str, row: &Value) -> String {
    fill_with(template, row, |v| text_of(v).replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\n', "<br>"))
}

fn fill_with(template: &str, row: &Value, value: impl Fn(&Value) -> String) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[i..]);
            return out;
        };
        out.push_str(&value(row.get(after[..end].trim()).unwrap_or(&Value::Null)));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// An email ready to go, once the change it belongs to is safely committed.
pub struct Outgoing {
    pub to: String,
    pub subject: String,
    pub body: crate::mail::Body,
    pub task: String,
    pub attachment: Option<(String, Vec<u8>)>,
}

/// Runs after an event, in its transaction. Tasks and webhooks are queued now; emails come back to be sent once it has committed.
pub async fn after(c: &mut PgConnection, ctx: &Ctx, resource: &str, action: &str, id: Uuid, row: &Value) -> Result<Vec<Outgoing>> {
    let rules = sqlx::query("select name, field, op, value, effect, message, email_to, email_body, template_id from automation_rules where active and effect <> 'block' and resource = $1 and action = $2 order by name").bind(resource).bind(action).fetch_all(&mut *c).await?;
    let mut mail = vec![];
    let label = row.get("number").map(text_of).filter(|s| !s.is_empty()).unwrap_or_else(|| id.to_string());
    for r in &rules {
        if !matches(row, r.get("field"), r.get("op"), r.get("value")) {
            continue;
        }
        let name: String = r.get("name");
        let message = fill(&r.get::<Option<String>, _>("message").filter(|m| !m.trim().is_empty()).unwrap_or_else(|| name.clone()), row);
        match r.get::<String, _>("effect").as_str() {
            "task" => {
                sqlx::query("insert into activities (type, subject, due_date) values ('task', $1, current_date)").bind(format!("{message}: {label}")).execute(&mut *c).await?;
            }
            "webhook" => crate::webhooks::emit(c, resource, action, id, row).await?,
            _ => {
                let given = r.get::<Option<String>, _>("email_to").filter(|t| !t.trim().is_empty());
                if let Some(template) = r.get::<Option<Uuid>, _>("template_id") {
                    // A template only fits its own kind of record. Anything else is a rule set up wrongly, and is skipped with a trace.
                    let fits: bool = sqlx::query_scalar("select exists(select 1 from email_templates where id = $1 and resource = $2 and active)").bind(template).bind(resource).fetch_one(&mut *c).await?;
                    if !fits {
                        tracing::error!("rule {name}: its template doesn't belong to {resource}");
                        continue;
                    }
                    let m = crate::emailing::render(c, template, id, &Value::Null).await?;
                    let r2 = crate::crud::res(resource)?;
                    let full = crate::crud::read_row(c, r2, id).await?;
                    let to = match given.as_deref() {
                        Some(g) => {
                            let ctx2 = crate::emailing::context(c, r2, id, g).await?;
                            Some(fill(g, &ctx2)).filter(|t| t.contains('@'))
                        }
                        None => match m.to.clone() {
                            Some(t) => Some(t),
                            None => crate::emailing::default_recipient(c, r2, &full).await?,
                        },
                    };
                    match to {
                        Some(to) => {
                            let attachment = if m.attach_pdf { crate::documents::pdf_for(c, ctx, resource, id).await? } else { None };
                            mail.push(Outgoing { to, subject: m.subject, body: m.body, task: m.task, attachment });
                        }
                        None => tracing::error!("rule {name}: no address to send {label} to"),
                    }
                } else if let Some(to) = given.filter(|t| t.contains('@')) {
                    let body = match r.get::<Option<String>, _>("email_body").filter(|b| !b.trim().is_empty()) {
                        Some(b) => fill(&b, row),
                        None => format!("{name}\n\n{resource} {label} was changed by {} ({action}). Its status is now {}.\n", ctx.user_name, text_of(row.get("status").unwrap_or(&Value::Null))),
                    };
                    mail.push(Outgoing { to, subject: format!("{message}: {label}"), body: body.into(), task: "notices".into(), attachment: None });
                }
            }
        }
    }
    Ok(mail)
}

/// A record was created or edited. Rules named `created`, `updated` or `changed:field` apply, and a blocking one stops the save.
pub async fn on_change(c: &mut PgConnection, ctx: &Ctx, resource: &str, id: Uuid, before: Option<&Value>, row: &Value) -> Result<Vec<Outgoing>> {
    let events: Vec<String> = sqlx::query_scalar("select distinct action from automation_rules where active and resource = $1 and (action in ('created','updated') or action like 'changed:%')").bind(resource).fetch_all(&mut *c).await?;
    let mut mail = vec![];
    for event in events {
        let applies = match (event.as_str(), before) {
            ("created", None) | ("updated", Some(_)) => true,
            (e, Some(old)) => e.strip_prefix("changed:").is_some_and(|f| old.get(f.trim()) != row.get(f.trim())),
            _ => false,
        };
        if !applies {
            continue;
        }
        if let Some(why) = check(c, resource, &event, row).await? {
            return crate::error::rule(why);
        }
        mail.extend(after(c, ctx, resource, &event, id, row).await?);
    }
    Ok(mail)
}

pub async fn send_all(st: &crate::AppState, tenant: uuid::Uuid, mail: Vec<Outgoing>) {
    for m in mail {
        if let Err(e) = crate::mailbox::send(st, tenant, &m.task, &m.to, &m.subject, m.body, m.attachment).await {
            tracing::error!("rule email failed: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_compare_as_numbers_and_missing_fields_are_empty() {
        let row = json!({"total": "1000.00", "reference": "", "status": "draft", "n": 7});
        assert!(matches(&row, Some("total"), "gt", Some("900")));
        assert!(!matches(&row, Some("total"), "lt", Some("900")));
        assert!(matches(&row, Some("total"), "eq", Some("1000")));
        assert!(matches(&row, Some("n"), "gt", Some("6.5")));
        assert!(matches(&row, Some("reference"), "empty", None));
        assert!(matches(&row, Some("nothing"), "empty", None));
        assert!(!matches(&row, Some("status"), "gt", Some("a")), "text has no order here");
        assert!(matches(&row, Some("status"), "ne", Some("released")));
        assert!(matches(&row, None, "always", None));
        assert_eq!(fill("Order {{ status }} for {{n}}, {{nothing}}!", &row), "Order draft for 7, !");
        assert_eq!(fill("no end {{status", &row), "no end {{status");
        assert!(!matches(&row, Some("status"), "sideways", None));
    }
}
