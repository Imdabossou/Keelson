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

/// Runs after an action, in its transaction. Tasks are written now; emails come back to be sent once it has committed.
pub async fn after(c: &mut PgConnection, ctx: &Ctx, resource: &str, action: &str, id: Uuid, row: &Value) -> Result<Vec<(String, String, String)>> {
    let rules = sqlx::query("select name, field, op, value, effect, message, email_to from automation_rules where active and effect <> 'block' and resource = $1 and action = $2 order by name").bind(resource).bind(action).fetch_all(&mut *c).await?;
    let mut mail = vec![];
    let label = row.get("number").map(text_of).filter(|s| !s.is_empty()).unwrap_or_else(|| id.to_string());
    for r in &rules {
        if !matches(row, r.get("field"), r.get("op"), r.get("value")) {
            continue;
        }
        let name: String = r.get("name");
        let message = r.get::<Option<String>, _>("message").filter(|m| !m.trim().is_empty()).unwrap_or_else(|| name.clone());
        if r.get::<String, _>("effect") == "task" {
            sqlx::query("insert into activities (type, subject, due_date) values ('task', $1, current_date)").bind(format!("{message}: {label}")).execute(&mut *c).await?;
        } else if let Some(to) = r.get::<Option<String>, _>("email_to").filter(|t| t.contains('@')) {
            mail.push((to, format!("{message}: {label}"), format!("{name}\n\n{resource} {label} was changed by {} ({action}). Its status is now {}.\n", ctx.user_name, text_of(row.get("status").unwrap_or(&Value::Null)))));
        }
    }
    Ok(mail)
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
        assert!(!matches(&row, Some("status"), "sideways", None));
    }
}
