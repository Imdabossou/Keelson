//! How the app looks for a company. Themes change appearance and nothing else: every theme shows the same
//! information and works the same way. A company's own themes are checked for legibility before they are saved,
//! so nobody can make the app unreadable for the people using it.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;

pub const INCLUDED: [&str; 2] = ["harbour", "basic"];
const MAX_THEMES: i64 = 50;

/// The colours a company chooses, in light and in dark. The rest of the look is worked out from these.
pub const COLOURS: [&str; 15] = ["bg", "surface", "ink", "muted", "line", "side", "side_ink", "side_on", "link", "primary", "on_primary", "good", "info", "warn", "bad"];

/// Foreground, background, the contrast needed, and how to describe it. Words need 4.5:1, the standard for body
/// text. Status colours mostly mark icons, which need 3:1; the late warning is also used as text.
const CHECKS: [(&str, &str, f64, &str); 15] = [
    ("ink", "surface", 4.5, "Text on tiles"),
    ("ink", "bg", 4.5, "Text on the page"),
    ("muted", "surface", 4.5, "Quiet text on tiles"),
    ("muted", "bg", 4.5, "Quiet text on the page"),
    ("side_ink", "side", 4.5, "Menu text"),
    ("side_ink", "side_on", 4.5, "Menu text on the selected page"),
    ("link", "surface", 4.5, "Links on tiles"),
    ("on_primary", "primary", 4.5, "Text on the main button"),
    ("primary", "surface", 3.0, "The main button against tiles"),
    ("primary", "bg", 3.0, "The main button against the page"),
    ("good", "surface", 3.0, "Good news colour on tiles"),
    ("info", "surface", 3.0, "In progress colour on tiles"),
    ("warn", "surface", 3.0, "Attention colour on tiles"),
    ("bad", "surface", 4.5, "Late colour on tiles"),
    ("bad", "bg", 3.0, "Late colour on the page"),
];

fn hex_ok(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn luminance(hex: &str) -> f64 {
    let part = |i: usize| {
        let v = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0)) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * part(1) + 0.7152 * part(3) + 0.0722 * part(5)
}

/// The WCAG contrast ratio between two colours.
fn contrast(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Checks one mode's colours, returning them in a tidy form or saying exactly what is wrong.
fn check_colours(mode: &str, colours: &Map<String, Value>) -> Result<Value> {
    let mut out = Map::new();
    for key in COLOURS {
        let Some(v) = colours.get(key).and_then(Value::as_str).filter(|v| hex_ok(v)) else {
            return rule(format!("The {mode} colours are missing {key}, or it isn't a colour like #0E3A52."));
        };
        out.insert(key.to_string(), json!(v.to_ascii_lowercase()));
    }
    if let Some(extra) = colours.keys().find(|k| !COLOURS.contains(&k.as_str())) {
        return rule(format!("There is no colour called {extra}."));
    }
    let of = |k: &str| out[k].as_str().unwrap_or_default().to_string();
    for (fg, bg, need, what) in CHECKS {
        let ratio = contrast(&of(fg), &of(bg));
        if ratio < need {
            return rule(format!("{what} would be hard to see in {mode} mode: the contrast is {ratio:.1} to 1 and it needs at least {need:.1} to 1."));
        }
    }
    Ok(Value::Object(out))
}

#[derive(Deserialize)]
pub struct ThemeBody {
    pub name: String,
    pub font: Option<String>,
    pub light: Map<String, Value>,
    pub dark: Map<String, Value>,
    pub login_style: Option<String>,
    pub login_heading: Option<String>,
    pub login_message: Option<String>,
    /// A picture as a data URL. Left out keeps the one there; empty removes it.
    pub login_image: Option<String>,
    /// Whether the theme moves: the waves and the slides between screens. On unless turned off.
    pub motion: Option<bool>,
}

/// The sign-in screen's choices, checked.
struct Login {
    style: String,
    heading: String,
    message: String,
    /// None keeps what is there, Some(None) removes it.
    image: Option<Option<(Vec<u8>, String)>>,
    motion: bool,
}

const MAX_PICTURE: usize = 1536 * 1024;

/// Only pictures browsers treat purely as pictures, proved by their first bytes. No SVG: it can carry script.
fn check_picture(data_url: &str) -> Result<(Vec<u8>, String)> {
    let Some((kind, encoded)) = data_url.strip_prefix("data:").and_then(|d| d.split_once(";base64,")) else {
        return rule("That picture could not be read. Use a PNG, JPEG or WebP.");
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        return rule("That picture could not be read. Use a PNG, JPEG or WebP.");
    };
    if bytes.len() > MAX_PICTURE {
        return rule("That picture is too big. Use one under 1.5 MB.");
    }
    let is = match kind {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        _ => false,
    };
    if !is {
        return rule("That picture could not be read. Use a PNG, JPEG or WebP.");
    }
    Ok((bytes, kind.to_string()))
}

fn check_login(b: &ThemeBody) -> Result<Login> {
    let style = b.login_style.clone().unwrap_or_else(|| "waves".into());
    if !["waves", "plain", "picture"].contains(&style.as_str()) {
        return rule("Choose one of the sign-in styles offered.");
    }
    let heading = b.login_heading.as_deref().unwrap_or("").trim().to_string();
    let message = b.login_message.as_deref().unwrap_or("").trim().to_string();
    if heading.chars().count() > 60 || message.chars().count() > 200 {
        return rule("Keep the sign-in heading to 60 characters and the message to 200.");
    }
    let image = match b.login_image.as_deref() {
        None => None,
        Some("") => Some(None),
        Some(url) => Some(Some(check_picture(url)?)),
    };
    Ok(Login { style, heading, message, image, motion: b.motion.unwrap_or(true) })
}

/// Saves the sign-in screen after the theme itself, and makes sure a picture screen has a picture.
async fn save_login(c: &mut PgConnection, id: Uuid, l: &Login) -> Result<()> {
    sqlx::query("update custom_themes set login_style = $2, login_heading = $3, login_message = $4, motion = $5 where id = $1").bind(id).bind(&l.style).bind(&l.heading).bind(&l.message).bind(l.motion).execute(&mut *c).await?;
    match &l.image {
        Some(Some((bytes, kind))) => {
            sqlx::query("update custom_themes set login_image = $2, login_image_type = $3 where id = $1").bind(id).bind(bytes).bind(kind).execute(&mut *c).await?;
        }
        Some(None) => {
            sqlx::query("update custom_themes set login_image = null, login_image_type = null where id = $1").bind(id).execute(&mut *c).await?;
        }
        None => {}
    }
    let has: bool = sqlx::query_scalar("select login_image is not null from custom_themes where id = $1").bind(id).fetch_one(&mut *c).await?;
    if l.style == "picture" && !has {
        return rule("Choose a picture for the sign-in screen, or pick another style.");
    }
    Ok(())
}

fn checked(b: &ThemeBody) -> Result<(String, String, Value, Value)> {
    let name = b.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 60 {
        return rule("Give the theme a name of up to 60 characters.");
    }
    if INCLUDED.iter().any(|i| i.eq_ignore_ascii_case(&name)) {
        return rule(format!("{name} is one of the included themes. Choose another name."));
    }
    let font = b.font.clone().unwrap_or_else(|| "plex".into());
    if font != "plex" && font != "system" {
        return rule("Choose one of the fonts offered.");
    }
    Ok((name, font, check_colours("light", &b.light)?, check_colours("dark", &b.dark)?))
}

/// Everything but the picture itself, which is fetched on its own and only by the sign-in screen.
const COLUMNS: &str = "id, tenant_id, name, font, light, dark, login_style, login_heading, login_message, login_image is not null as has_image, motion, extract(epoch from updated_at)::bigint as version";

fn to_json(r: &sqlx::postgres::PgRow) -> Value {
    let (id, tenant): (Uuid, Uuid) = (r.get("id"), r.get("tenant_id"));
    let image = r.get::<bool, _>("has_image").then(|| format!("/api/login-image/{tenant}/{id}?v={}", r.get::<i64, _>("version")));
    json!({"id": id, "name": r.get::<String, _>("name"), "font": r.get::<String, _>("font"), "light": r.get::<Value, _>("light"), "dark": r.get::<Value, _>("dark"),
        "login_style": r.get::<String, _>("login_style"), "login_heading": r.get::<String, _>("login_heading"), "login_message": r.get::<String, _>("login_message"), "login_image_url": image, "motion": r.get::<bool, _>("motion")})
}

/// What this company's people see: an included theme, or the colours of one of its own.
/// A theme that can't be found falls back to Harbour rather than leaving anyone without a look.
pub async fn active(c: &mut PgConnection, key: &str) -> Result<Value> {
    if INCLUDED.contains(&key) {
        // Basic is meant to be plain, so it never moves.
        return Ok(json!({"key": key, "motion": key != "basic"}));
    }
    let Ok(id) = key.parse::<Uuid>() else { return Ok(json!({"key": "harbour"})) };
    let row = sqlx::query(AssertSqlSafe(format!("select {COLUMNS} from custom_themes where id = $1"))).bind(id).fetch_optional(&mut *c).await?;
    Ok(row.map_or_else(|| json!({"key": "harbour"}), |r| json!({"key": key, "custom": to_json(&r)})))
}

pub async fn list(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let current: String = sqlx::query_scalar("select theme from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let rows = sqlx::query(AssertSqlSafe(format!("select {COLUMNS} from custom_themes order by lower(name)"))).fetch_all(&mut *tx).await?;
    let link: Option<String> = sqlx::query_scalar("select slug from login_links where company = $1").bind(ctx.tenant_id).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"current": current, "checks": CHECKS, "login_link": link, "custom": rows.iter().map(to_json).collect::<Vec<_>>()})))
}

/// The name is unique per company, so a clash is explained rather than reported as a database error.
async fn name_free(c: &mut PgConnection, name: &str, except: Option<Uuid>) -> Result<()> {
    let taken: bool = sqlx::query_scalar("select exists(select 1 from custom_themes where lower(name) = lower($1) and id is distinct from $2)").bind(name).bind(except).fetch_one(&mut *c).await?;
    if taken {
        return rule(format!("There is already a theme called {name}."));
    }
    Ok(())
}

pub async fn create(ctx: Ctx, State(st): State<AppState>, Json(b): Json<ThemeBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let (name, font, light, dark) = checked(&b)?;
    let login = check_login(&b)?;
    let mut tx = ctx.begin(&st).await?;
    let count: i64 = sqlx::query_scalar("select count(*) from custom_themes").fetch_one(&mut *tx).await?;
    if count >= MAX_THEMES {
        return rule(format!("A company can keep up to {MAX_THEMES} themes. Delete one you no longer use first."));
    }
    name_free(&mut tx, &name, None).await?;
    let id: Uuid = sqlx::query_scalar("insert into custom_themes (name, font, light, dark) values ($1,$2,$3,$4) returning id").bind(&name).bind(&font).bind(&light).bind(&dark).fetch_one(&mut *tx).await?;
    save_login(&mut tx, id, &login).await?;
    gl::audit(&mut tx, &ctx, "custom_themes", Some(id), "created", None, Some(&json!({"name": name}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"id": id})))
}

pub async fn update(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<ThemeBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let (name, font, light, dark) = checked(&b)?;
    let login = check_login(&b)?;
    let mut tx = ctx.begin(&st).await?;
    name_free(&mut tx, &name, Some(id)).await?;
    let done = sqlx::query("update custom_themes set name = $2, font = $3, light = $4, dark = $5, updated_at = now() where id = $1").bind(id).bind(&name).bind(&font).bind(&light).bind(&dark).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    save_login(&mut tx, id, &login).await?;
    gl::audit(&mut tx, &ctx, "custom_themes", Some(id), "changed", None, Some(&json!({"name": name}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

pub async fn remove(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let current: String = sqlx::query_scalar("select theme from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    if current == id.to_string() {
        return rule("This theme is in use. Choose another one first, then delete it.");
    }
    let done = sqlx::query("delete from custom_themes where id = $1").bind(id).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    gl::audit(&mut tx, &ctx, "custom_themes", Some(id), "deleted", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct LinkBody {
    pub slug: String,
}

/// A sign-in link shows the company's look to someone on a browser that hasn't been here before.
pub async fn set_login_link(ctx: Ctx, State(st): State<AppState>, Json(b): Json<LinkBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let slug = b.slug.trim().to_ascii_lowercase();
    if !slug.is_empty() && !(slug.len() >= 2 && slug.len() <= 41 && slug.starts_with(|c: char| c.is_ascii_alphanumeric()) && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        return rule("Use 2 to 41 letters, numbers and hyphens, starting with a letter or number.");
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("delete from login_links where company = $1").bind(ctx.tenant_id).execute(&mut *tx).await?;
    if !slug.is_empty() {
        let taken = sqlx::query("insert into login_links (slug, company) values ($1,$2) on conflict (slug) do nothing").bind(&slug).bind(ctx.tenant_id).execute(&mut *tx).await?;
        if taken.rows_affected() == 0 {
            return rule("Another company is using that link. Try another.");
        }
    }
    gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "sign-in link", None, Some(&json!({"slug": slug}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Read before anyone has signed in: only how the sign-in screen should look.
pub async fn login_look(State(st): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Result<Json<Value>> {
    st.limiter.hit(&format!("login-look:{}", crate::auth::client_ip(&st, &headers)), 60, std::time::Duration::from_secs(60))?;
    let company: Option<Uuid> = sqlx::query_scalar("select company from login_links where slug = $1").bind(slug.to_ascii_lowercase()).fetch_optional(&st.pool).await?;
    let Some(company) = company else { return Err(AppError::NotFound) };
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
    let key: String = sqlx::query_scalar("select theme from tenants where id = $1").bind(company).fetch_one(&mut *tx).await?;
    let theme = active(&mut tx, &key).await?;
    tx.commit().await?;
    Ok(Json(json!({"theme": theme})))
}

/// The sign-in picture. Public, as it has to show before anyone has signed in.
pub async fn login_image(State(st): State<AppState>, headers: HeaderMap, Path((company, id)): Path<(Uuid, Uuid)>) -> Result<Response> {
    st.limiter.hit(&format!("login-image:{}", crate::auth::client_ip(&st, &headers)), 120, std::time::Duration::from_secs(60))?;
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
    let row = sqlx::query("select login_image, login_image_type from custom_themes where id = $1").bind(id).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let picture = row.and_then(|r| Some((r.get::<Option<Vec<u8>>, _>("login_image")?, r.get::<Option<String>, _>("login_image_type")?)));
    let Some((bytes, kind)) = picture else { return Err(AppError::NotFound) };
    let kind = HeaderValue::from_str(&kind).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"))], bytes).into_response())
}

/// Used by the company settings: makes sure the choice is one this company actually has.
pub async fn choose(c: &mut PgConnection, tenant: Uuid, key: &str) -> Result<()> {
    let known = if INCLUDED.contains(&key) {
        true
    } else if let Ok(id) = key.parse::<Uuid>() {
        sqlx::query_scalar("select exists(select 1 from custom_themes where id = $1)").bind(id).fetch_one(&mut *c).await?
    } else {
        false
    };
    if !known {
        return rule("That theme doesn't exist.");
    }
    sqlx::query("update tenants set theme = $2 where id = $1").bind(tenant).bind(key).execute(&mut *c).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_matches_the_published_formula() {
        assert!((contrast("#000000", "#ffffff") - 21.0).abs() < 0.01);
        assert!((contrast("#ffffff", "#ffffff") - 1.0).abs() < 0.01);
        // A known pair: mid grey on white is the textbook near miss.
        assert!((contrast("#777777", "#ffffff") - 4.48).abs() < 0.01);
    }

    #[test]
    fn only_six_digit_colours_pass() {
        assert!(hex_ok("#0E3A52"));
        for bad in ["0E3A52", "#0E3A5", "#0E3A522", "#GGGGGG", "red", "#fff;}", "url(x)", ""] {
            assert!(!hex_ok(bad), "{bad}");
        }
    }
}
