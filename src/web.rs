//! Static web app, metadata, health check and security headers.
use crate::ctx::Ctx;
use crate::error::Result;
use crate::{AppState, meta};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;
use sqlx::Row;
use serde_json::{Value, json};

#[derive(Embed)]
#[folder = "web/"]
struct Assets;

pub async fn assets(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(f) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            let cache = if matches!(path, "index.html" | "sw.js" | "manifest.webmanifest") { "no-cache" } else { "public, max-age=300" };
            ([(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, cache.to_string())], f.data).into_response()
        }
        None => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    // A page made to be shown inside the app, such as an email's preview, brings its own stricter policy and can only be framed here.
    if h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    } else {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'; img-src 'self' data:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
        );
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static("max-age=31536000"));
    r
}

/// Keeps one sign-in or token from swamping the server. Unsigned callers have their own limits at sign-in.
pub async fn rate_limit(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let limit = st.cfg.api_rate_per_minute;
    if limit > 0 {
        let h = req.headers();
        let credential = h.get(header::AUTHORIZATION).or_else(|| h.get(header::COOKIE)).and_then(|v| v.to_str().ok());
        if let Some(c) = credential
            && let Err(e) = st.limiter.hit(&format!("api:{}", crate::auth::sha256_hex(c)), limit, std::time::Duration::from_secs(60))
        {
            return e.into_response();
        }
    }
    next.run(req).await
}

pub async fn healthz(State(st): State<AppState>) -> Result<Json<Value>> {
    sqlx::query("select 1").execute(&st.pool).await?;
    Ok(Json(json!({"status": "ok"})))
}

/// The screens, actions and reports the caller's role can reach.
pub async fn meta(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    let resources: Vec<&meta::Res> = meta::RESOURCES.iter().filter(|r| ctx.can_res(r, "read")).collect();
    let reports: Vec<&meta::Report> = meta::REPORTS.iter().filter(|r| ctx.can_report(r.name, r.module)).collect();
    let currencies: Value = sqlx::query_scalar("select jsonb_object_agg(code, decimals) from currencies").fetch_one(&st.pool).await?;
    let mut tx = ctx.begin(&st).await?;
    // Customers in the portal see none of how a company has set itself up.
    let custom: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('resource', resource, 'name', name, 'label', label, 'kind', kind, 'options', options, 'required', required, 'show_in_list', show_in_list) from custom_fields where $1 order by name").bind(ctx.party_id.is_none()).fetch_all(&mut *tx).await?;
    let staged: Vec<String> = if ctx.party_id.is_none() { sqlx::query_scalar("select resource from workflows where active").fetch_all(&mut *tx).await? } else { vec![] };
    let saved: Vec<Value> = if ctx.can("reports.read") { sqlx::query_scalar("select jsonb_build_object('id', c.id, 'name', c.name) from custom_reports c order by c.name").fetch_all(&mut *tx).await? } else { vec![] };
    let dashboards: Vec<Value> = if ctx.can("reports.read") { sqlx::query_scalar("select jsonb_build_object('id', d.id, 'name', d.name) from dashboards d order by d.name").fetch_all(&mut *tx).await? } else { vec![] };
    let settings = sqlx::query("select hidden_modules, menu_style, assistant, default_tax_code_id, year_start_month, vat_scheme, holiday_year_month, working_days, timesheet_approval, retention_years, portal_auto_confirm, balance_branches, theme from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let hidden_modules: Vec<String> = settings.get("hidden_modules");
    let has_edi: bool = sqlx::query_scalar("select exists(select 1 from edi_partners)").fetch_one(&mut *tx).await?;
    let houses: Vec<uuid::Uuid> = sqlx::query_scalar("select id from warehouses limit 2").fetch_all(&mut *tx).await?;
    let default_tax: Option<uuid::Uuid> = settings.get("default_tax_code_id");
    let favourites = crate::users::favourites(&mut tx, ctx.user_id).await?;
    let list_widths = crate::users::list_widths(&mut tx, ctx.user_id).await?;
    let theme = crate::themes::active(&mut tx, &settings.get::<String, _>("theme")).await?;
    let has_printers: bool = sqlx::query_scalar("select exists(select 1 from printers where active)").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({
        "features": {"email": crate::mailbox::enabled(&st, ctx.tenant_id).await, "card_payments": st.cfg.stripe_secret_key.is_some(), "edi": has_edi, "printers": has_printers, "assistant": st.cfg.ai_url.is_some() && ctx.party_id.is_none() && settings.get::<bool, _>("assistant")},
        "year_start_month": settings.get::<i32, _>("year_start_month"),
        "vat_scheme": settings.get::<String, _>("vat_scheme"),
        "holiday_year_month": settings.get::<i32, _>("holiday_year_month"),
        "favourites": favourites,
        "theme": theme,
        "list_widths": list_widths,
        "retention_years": settings.get::<i32, _>("retention_years"),
        "portal_auto_confirm": settings.get::<bool, _>("portal_auto_confirm"),
        "balance_branches": settings.get::<bool, _>("balance_branches"),
        "working_days": settings.get::<Vec<i32>, _>("working_days"),
        "timesheet_approval": settings.get::<bool, _>("timesheet_approval"),
        "hidden_modules": hidden_modules,
        "menu_style": settings.get::<String, _>("menu_style"),
        "only_warehouse": if houses.len() == 1 { Some(houses[0]) } else { None },
        "default_tax_code": default_tax,
        "currencies": currencies,
        "custom_fields": custom,
        "custom_reports": saved,
        "dashboards": dashboards,
        "maker": crate::meta::MAKER.iter().map(|g| json!([g.0, g.1])).collect::<Vec<_>>(),
        "field_rules": ctx.perms.iter().filter_map(|p| p.strip_prefix("field:")?.split_once('=')).map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
        "staged": staged,
        "modules": meta::MODULES.iter().map(|(k, v)| json!({"key": k, "title": v})).collect::<Vec<_>>(),
        "resources": resources,
        "reports": reports,
        "read_only": ctx.read_only,
    })))
}
