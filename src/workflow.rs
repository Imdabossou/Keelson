//! Stages a company draws for a screen: which stages a record passes through, and who may move it.
//! Stages sit beside a document's own status, which still governs the books. To make a stage matter, a company rule can look at `_stage`.
use crate::AppState;
use crate::automation;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// The stage a record is at: where it was moved to, or the first stage if it has never moved.
async fn current(c: &mut PgConnection, resource: &str, id: Uuid) -> Result<Option<(Uuid, String)>> {
    let row = sqlx::query(
        "select s.id, s.name from workflows w join workflow_states s on s.workflow_id = w.id
         left join workflow_positions p on p.resource = w.resource and p.record_id = $2 and p.state_id = s.id
         where w.active and w.resource = $1 order by (p.state_id is not null) desc, s.line_no limit 1",
    )
    .bind(resource)
    .bind(id)
    .fetch_optional(&mut *c)
    .await?;
    Ok(row.map(|r| (r.get("id"), r.get("name"))))
}

/// For company rules: the row they look at gains its stage.
pub async fn with_stage(c: &mut PgConnection, resource: &str, id: Uuid, row: &Value) -> Result<Value> {
    let mut out = row.clone();
    if let Some((_, name)) = current(c, resource, id).await? {
        out["_stage"] = json!(name);
    }
    Ok(out)
}

async fn role_of(c: &mut PgConnection, ctx: &Ctx) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar("select role_id from memberships where user_id = $1").bind(ctx.user_id).fetch_optional(&mut *c).await?)
}

pub async fn position(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    crud::read_row(&mut tx, r, id).await?;
    let Some((state, stage)) = current(&mut tx, r.name, id).await? else {
        tx.commit().await?;
        return Ok(Json(json!({"stage": null})));
    };
    let role = role_of(&mut tx, &ctx).await?;
    let admin = ctx.perms.iter().any(|p| p == "*");
    let can_write = ctx.can_res(r, "write");
    let moves: Vec<Value> = sqlx::query("select t.id, t.label, s.name as to_name, t.role_id from workflow_transitions t join workflow_states s on s.id = t.to_state where t.from_state = $1 order by s.line_no, t.label")
        .bind(state)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .filter(|t| can_write && (admin || t.get::<Option<Uuid>, _>("role_id").is_none() || t.get::<Option<Uuid>, _>("role_id") == role))
        .map(|t| json!({"id": t.get::<Uuid, _>("id"), "label": t.get::<String, _>("label"), "to": t.get::<String, _>("to_name")}))
        .collect();
    let stages: Vec<String> = sqlx::query_scalar("select s.name from workflow_states s join workflows w on w.id = s.workflow_id where w.active and w.resource = $1 order by s.line_no").bind(r.name).fetch_all(&mut *tx).await?;
    let history: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('from', from_name, 'to', to_name, 'who', who, 'note', note, 'at', at) from workflow_history where resource = $1 and record_id = $2 order by at desc limit 20").bind(r.name).bind(id).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"stage": stage, "stages": stages, "moves": moves, "history": history})))
}

#[derive(Deserialize)]
pub struct Move {
    pub transition_id: Uuid,
    pub note: Option<String>,
}

pub async fn advance(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>, Json(b): Json<Move>) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    ctx.need_res(r, "write")?;
    let mut tx = ctx.begin(&st).await?;
    let row = crud::read_row(&mut tx, r, id).await?;
    // Two people moving one record take turns, and the second sees where the first left it.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))").bind(id.to_string()).execute(&mut *tx).await?;
    let Some((state, stage)) = current(&mut tx, r.name, id).await? else { return rule("This screen has no workflow.") };
    let t = sqlx::query("select t.to_state, t.role_id, s.name as to_name from workflow_transitions t join workflow_states s on s.id = t.to_state where t.id = $1 and t.from_state = $2")
        .bind(b.transition_id)
        .bind(state)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(t) = t else { return rule(format!("That move is not available from {stage}. Someone may have moved this already.")) };
    if let Some(needed) = t.get::<Option<Uuid>, _>("role_id")
        && !ctx.perms.iter().any(|p| p == "*")
        && role_of(&mut tx, &ctx).await? != Some(needed)
    {
        return Err(AppError::Forbidden("Your role cannot make this move.".into()));
    }
    let to: String = t.get("to_name");
    let event = format!("enter:{to}");
    let view = with_stage(&mut tx, r.name, id, &row).await?;
    if let Some(why) = automation::check(&mut tx, r.name, &event, &view).await? {
        return rule(why);
    }
    sqlx::query("insert into workflow_positions (resource, record_id, state_id) values ($1,$2,$3) on conflict (tenant_id, resource, record_id) do update set state_id = $3, updated_at = now()")
        .bind(r.name)
        .bind(id)
        .bind(t.get::<Uuid, _>("to_state"))
        .execute(&mut *tx)
        .await?;
    let note = b.note.filter(|n| !n.trim().is_empty());
    sqlx::query("insert into workflow_history (resource, record_id, from_name, to_name, who, note) values ($1,$2,$3,$4,$5,$6)").bind(r.name).bind(id).bind(&stage).bind(&to).bind(&ctx.user_name).bind(&note).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, r.name, Some(id), &event, None, None).await?;
    crate::webhooks::emit(&mut tx, r.name, "stage", id, &row).await?;
    let mail = automation::after(&mut tx, &ctx, r.name, &event, id, &row).await?;
    tx.commit().await?;
    for (to_addr, subject, text) in mail {
        if let Err(e) = crate::mailbox::send(&st, ctx.tenant_id, &to_addr, &subject, text, None).await {
            tracing::error!("rule email failed: {e:#}");
        }
    }
    Ok(Json(json!({"stage": to})))
}

#[derive(Deserialize)]
pub struct Place {
    pub id: Uuid,
    pub x: i32,
    pub y: i32,
}

/// Where the stages sit on the canvas. Only this workflow's own stages can move, and only within the canvas.
pub async fn save_layout(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(places): Json<Vec<Place>>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if places.len() > 200 {
        return rule("That is more stages than one workflow can hold.");
    }
    let mut tx = ctx.begin(&st).await?;
    for p in &places {
        sqlx::query("update workflow_states set x = $3, y = $4 where id = $1 and workflow_id = $2").bind(p.id).bind(id).bind(p.x.clamp(0, 5000)).bind(p.y.clamp(0, 5000)).execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, &ctx, "workflows", Some(id), "layout", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}
