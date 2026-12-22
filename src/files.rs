//! Files attached to records. Always served as downloads, never as pages, so an upload cannot run in the app's origin.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

const MAX_FILE: usize = 5 * 1024 * 1024;
const MAX_TOTAL: i64 = 1024 * 1024 * 1024;

pub fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base.chars().filter(|c| !c.is_control() && !matches!(c, '"' | ';' | '\\')).take(200).collect();
    if clean.trim().is_empty() { "file".to_string() } else { clean }
}

pub async fn upload(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>, Query(q): Query<HashMap<String, String>>, body: Bytes) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    ctx.need_res(r, "write")?;
    if body.is_empty() {
        return rule("That file is empty.");
    }
    if body.len() > MAX_FILE {
        return rule("Files can be up to 5 MB.");
    }
    let filename = safe_filename(q.get("name").map(String::as_str).unwrap_or("file"));
    let mut tx = ctx.begin(&st).await?;
    crud::read_row(&mut tx, r, id).await?;
    let used: i64 = sqlx::query_scalar("select coalesce(sum(size_bytes::bigint), 0)::bigint from attachments").fetch_one(&mut *tx).await?;
    if used + body.len() as i64 > MAX_TOTAL {
        return rule("This company has used its 1 GB of file storage.");
    }
    let fid: Uuid = sqlx::query_scalar("insert into attachments (entity, entity_id, filename, size_bytes, content, uploaded_by) values ($1,$2,$3,$4,$5,$6) returning id")
        .bind(r.name)
        .bind(id)
        .bind(&filename)
        .bind(body.len() as i32)
        .bind(body.as_ref())
        .bind(&ctx.user_name)
        .fetch_one(&mut *tx)
        .await?;
    gl::audit(&mut tx, &ctx, r.name, Some(id), "attach", None, Some(&json!({"filename": filename}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"id": fid})))
}

pub async fn list(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    // The record itself has to be one this person can see: a branch they don't work in is closed to them.
    crud::read_row(&mut tx, r, id).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', id, 'filename', filename, 'size', size_bytes, 'by', uploaded_by, 'at', created_at) from attachments where entity = $1 and entity_id = $2 order by created_at",
    )
    .bind(r.name)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

/// Checks the caller may do this on the screen the file belongs to and can see its record, and returns both.
async fn owner(ctx: &Ctx, tx: &mut crate::db::Tx, id: Uuid, perm: &str) -> Result<(String, Uuid)> {
    let row = sqlx::query("select entity, entity_id from attachments where id = $1").bind(id).fetch_optional(&mut **tx).await?.ok_or(AppError::NotFound)?;
    let (entity, record): (String, Uuid) = (row.get("entity"), row.get("entity_id"));
    let r = crud::res(&entity)?;
    ctx.need_res(r, perm)?;
    crud::read_row(tx, r, record).await?;
    Ok((entity, record))
}

pub async fn download(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    let mut tx = ctx.begin(&st).await?;
    owner(&ctx, &mut tx, id, "read").await?;
    let row = sqlx::query("select filename, content from attachments where id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let filename: String = row.get("filename");
    let content: Vec<u8> = row.get("content");
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", safe_filename(&filename).replace(|c: char| !c.is_ascii(), "_"))),
        ],
        content,
    )
        .into_response())
}

pub async fn remove(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let (entity, eid) = owner(&ctx, &mut tx, id, "write").await?;
    sqlx::query("delete from attachments where id = $1").bind(id).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, &entity, Some(eid), "remove file", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::safe_filename;

    #[test]
    fn filenames_cannot_break_out() {
        assert_eq!(safe_filename("../../etc/passwd"), "passwd");
        assert_eq!(safe_filename("C:\\temp\\a.pdf"), "a.pdf");
        assert_eq!(safe_filename("a\"; evil=\"b.pdf"), "a evil=b.pdf");
        assert_eq!(safe_filename("x\r\nSet-Cookie: y"), "xSet-Cookie: y");
        assert_eq!(safe_filename(""), "file");
    }
}
