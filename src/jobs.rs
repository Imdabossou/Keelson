//! Running a job: templates and the paperwork on site.
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// A new project with the template's tasks, budgets and rates. Nothing that has happened on the template comes across.
pub async fn from_template(c: &mut PgConnection, ctx: &Ctx, id: Uuid, p: &Value) -> Result<Uuid> {
    let t = sqlx::query("select customer_id, budget_hours, budget_cost, budget_revenue, branch_id from projects where id = $1").bind(id).fetch_one(&mut *c).await?;
    let text = |k: &str| p.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (Some(code), Some(name)) = (text("code"), text("name")) else { return rule("Give the new project a code and a name.") };
    let customer = text("customer_id").or_else(|| t.get::<Option<Uuid>, _>("customer_id").map(|u| u.to_string()));
    let Value::Object(body) = json!({"code": code, "name": name, "customer_id": customer, "start_date": text("start_date"), "status": "planned",
        "budget_hours": t.get::<rust_decimal::Decimal, _>("budget_hours").to_string(), "budget_cost": t.get::<rust_decimal::Decimal, _>("budget_cost").to_string(), "budget_revenue": t.get::<rust_decimal::Decimal, _>("budget_revenue").to_string(), "branch_id": t.get::<Option<Uuid>, _>("branch_id")}) else {
        return rule("That project could not be read.");
    };
    let new = crud::create_record(c, ctx, crud::res("projects")?, body).await?;
    sqlx::query("insert into project_tasks (project_id, code, name, budget_hours) select $2, code, name, budget_hours from project_tasks where project_id = $1").bind(id).bind(new).execute(&mut *c).await?;
    sqlx::query("insert into project_budgets (project_id, cost_code_id, budget_cost, budget_revenue) select $2, cost_code_id, budget_cost, budget_revenue from project_budgets where project_id = $1").bind(id).bind(new).execute(&mut *c).await?;
    sqlx::query("insert into project_rates (project_id, employee_id, bill_rate, cost_rate) select $2, employee_id, bill_rate, cost_rate from project_rates where project_id = $1").bind(id).bind(new).execute(&mut *c).await?;
    Ok(new)
}

pub async fn set_status(c: &mut PgConnection, table: &str, id: Uuid, from: &[&str], to: &str) -> Result<()> {
    let from: Vec<String> = from.iter().map(|s| s.to_string()).collect();
    let n = sqlx::query(sqlx::AssertSqlSafe(format!("update {table} set status = $2, version = version + 1 where id = $1 and status = any($3)"))).bind(id).bind(to).bind(&from).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("This can't be done at this stage.");
    }
    Ok(())
}

pub async fn answer_rfi(c: &mut PgConnection, id: Uuid, answer: &str) -> Result<()> {
    if answer.trim().is_empty() {
        return rule("Enter the answer.");
    }
    let n = sqlx::query("update project_rfis set answer = $2, status = 'answered', version = version + 1 where id = $1 and status = 'open'").bind(id).bind(answer).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Only an open request can be answered.");
    }
    Ok(())
}

pub async fn decide_submittal(c: &mut PgConnection, id: Uuid, to: &str, p: &Value) -> Result<()> {
    let comments = p.get("comments").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    if to == "rejected" && comments.is_none() {
        return rule("Say why, so the next revision can put it right.");
    }
    let n = sqlx::query("update project_submittals set status = $2, comments = $3, version = version + 1 where id = $1 and status = 'submitted'").bind(id).bind(to).bind(comments).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Only something that has been submitted can be decided.");
    }
    Ok(())
}

pub async fn resubmit(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let n = sqlx::query("update project_submittals set status = 'draft', revision = revision + 1, version = version + 1 where id = $1 and status = 'rejected'").bind(id).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Only a rejected submittal gets a new revision.");
    }
    Ok(())
}
