//! How the app looks for a company. Themes change appearance and nothing else: every theme shows the same
//! information and works the same way. A company's own themes are checked for legibility before they are saved,
//! so nobody can make the app unreadable for the people using it.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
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

fn to_json(r: &sqlx::postgres::PgRow) -> Value {
    json!({"id": r.get::<Uuid, _>("id"), "name": r.get::<String, _>("name"), "font": r.get::<String, _>("font"), "light": r.get::<Value, _>("light"), "dark": r.get::<Value, _>("dark")})
}

/// What this company's people see: an included theme, or the colours of one of its own.
/// A theme that can't be found falls back to Harbour rather than leaving anyone without a look.
pub async fn active(c: &mut PgConnection, key: &str) -> Result<Value> {
    if INCLUDED.contains(&key) {
        return Ok(json!({"key": key}));
    }
    let Ok(id) = key.parse::<Uuid>() else { return Ok(json!({"key": "harbour"})) };
    let row = sqlx::query("select id, name, font, light, dark from custom_themes where id = $1").bind(id).fetch_optional(&mut *c).await?;
    Ok(row.map_or_else(|| json!({"key": "harbour"}), |r| json!({"key": key, "custom": to_json(&r)})))
}

pub async fn list(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let current: String = sqlx::query_scalar("select theme from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let rows = sqlx::query("select id, name, font, light, dark from custom_themes order by lower(name)").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"current": current, "checks": CHECKS, "custom": rows.iter().map(to_json).collect::<Vec<_>>()})))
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
    let mut tx = ctx.begin(&st).await?;
    let count: i64 = sqlx::query_scalar("select count(*) from custom_themes").fetch_one(&mut *tx).await?;
    if count >= MAX_THEMES {
        return rule(format!("A company can keep up to {MAX_THEMES} themes. Delete one you no longer use first."));
    }
    name_free(&mut tx, &name, None).await?;
    let id: Uuid = sqlx::query_scalar("insert into custom_themes (name, font, light, dark) values ($1,$2,$3,$4) returning id").bind(&name).bind(&font).bind(&light).bind(&dark).fetch_one(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "custom_themes", Some(id), "created", None, Some(&json!({"name": name}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"id": id})))
}

pub async fn update(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<ThemeBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let (name, font, light, dark) = checked(&b)?;
    let mut tx = ctx.begin(&st).await?;
    name_free(&mut tx, &name, Some(id)).await?;
    let done = sqlx::query("update custom_themes set name = $2, font = $3, light = $4, dark = $5, updated_at = now() where id = $1").bind(id).bind(&name).bind(&font).bind(&light).bind(&dark).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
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
