//! Web shops send orders here. Shopify and WooCommerce both sign each one with a secret set up for the connection.
use crate::AppState;
use crate::crud;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use crate::{actions, gl};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{Connection, PgConnection, Row};
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

pub fn signature_ok(secret: &str, body: &[u8], given: &str) -> bool {
    let Ok(raw) = STANDARD.decode(given.trim()) else { return false };
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length works");
    mac.update(body);
    mac.verify_slice(&raw).is_ok()
}

#[derive(Debug, PartialEq)]
pub struct ShopOrder {
    pub external_id: String,
    pub number: String,
    pub email: Option<String>,
    pub name: String,
    pub currency: Option<String>,
    pub lines: Vec<(String, Decimal, Decimal)>,
    pub shipping: Decimal,
}

fn money(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => Decimal::from_str(s).ok(),
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

/// Reads either platform's order into one shape.
pub fn read_order(platform: &str, o: &Value) -> std::result::Result<ShopOrder, String> {
    let id = match &o["id"] {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return Err("The order has no id.".into()),
    };
    let woo = platform == "woocommerce";
    let number = if woo { o["number"].as_str().map(str::to_string) } else { o["name"].as_str().map(str::to_string) }.unwrap_or_else(|| id.clone());
    let who = if woo { &o["billing"] } else { &o["customer"] };
    let email = if woo { who["email"].as_str() } else { o["email"].as_str().or(who["email"].as_str()) }.filter(|e| !e.is_empty()).map(|e| e.trim().to_lowercase());
    let name = format!("{} {}", who["first_name"].as_str().unwrap_or(""), who["last_name"].as_str().unwrap_or("")).trim().to_string();
    let name = if name.is_empty() { email.clone().unwrap_or_else(|| "Web customer".into()) } else { name };
    let mut lines = vec![];
    for (i, l) in o["line_items"].as_array().ok_or("The order has no lines.")?.iter().enumerate() {
        let sku = l["sku"].as_str().filter(|s| !s.is_empty()).ok_or(format!("Line {} has no SKU.", i + 1))?;
        let qty = money(&l["quantity"]).ok_or(format!("Line {} has no quantity.", i + 1))?;
        lines.push((sku.to_string(), qty, money(&l["price"]).unwrap_or_default()));
    }
    if lines.is_empty() {
        return Err("The order has no lines.".into());
    }
    let shipping = if woo { money(&o["shipping_total"]).unwrap_or_default() } else { o["shipping_lines"].as_array().map(|a| a.iter().filter_map(|s| money(&s["price"])).sum()).unwrap_or_default() };
    Ok(ShopOrder { external_id: id, number, email, name, currency: o["currency"].as_str().map(str::to_uppercase), lines, shipping })
}

async fn customer_for(c: &mut PgConnection, o: &ShopOrder) -> Result<Uuid> {
    if let Some(e) = &o.email {
        let found: Option<Uuid> = sqlx::query_scalar("select id from business_accounts where is_customer and lower(email) = $1 order by code limit 1").bind(e).fetch_optional(&mut *c).await?;
        if let Some(id) = found {
            return Ok(id);
        }
    }
    let code = gl::next_number(c, "customer", "C").await?;
    Ok(sqlx::query_scalar("insert into business_accounts (code, name, is_customer, email, currency) values ($1,$2,true,$3,$4) returning id").bind(code).bind(&o.name).bind(&o.email).bind(&o.currency).fetch_one(&mut *c).await?)
}

async fn import(c: &mut PgConnection, ctx: &Ctx, conn: &sqlx::postgres::PgRow, o: &ShopOrder) -> Result<Uuid> {
    let customer = customer_for(c, o).await?;
    let net_prices: bool = conn.get("prices_include_tax");
    let mut lines = vec![];
    for (sku, qty, price) in &o.lines {
        let item = sqlx::query("select i.id, coalesce(t.rate, 0) as rate from items i left join tax_codes t on t.id = i.tax_code_id where i.sku = $1 and i.active").bind(sku).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("No item with SKU {sku}.")))?;
        let rate: Decimal = item.get("rate");
        let unit = if net_prices { (*price * Decimal::ONE_HUNDRED / (Decimal::ONE_HUNDRED + rate)).round_dp(4) } else { *price };
        lines.push(json!({"item_id": item.get::<Uuid, _>("id"), "qty": qty.to_string(), "unit_price": unit.to_string()}));
    }
    if o.shipping > Decimal::ZERO {
        let shipping: Option<Uuid> = conn.get("shipping_item_id");
        let Some(item) = shipping else { return rule("This order has shipping, but the connection has no shipping item set.") };
        lines.push(json!({"item_id": item, "qty": "1", "unit_price": o.shipping.to_string()}));
    }
    let Value::Object(body) = json!({"party_id": customer, "reference": o.number, "warehouse_id": conn.get::<Option<Uuid>, _>("warehouse_id"), "currency": o.currency, "lines": lines}) else { unreachable!("built above") };
    let res = crud::res("sales_orders")?;
    let so = crud::create_record(c, ctx, res, body).await?;
    if conn.get::<bool, _>("auto_confirm") {
        // A credit limit or similar leaves it as a draft to look at. The sale is still recorded.
        let mut sp = Connection::begin(&mut *c).await?;
        match actions::dispatch(&mut sp, ctx, res, so, "confirm", &Value::Null).await {
            Ok(_) => sp.commit().await?,
            Err(_) => sp.rollback().await?,
        }
    }
    Ok(so)
}

/// One order from a shop. A problem is recorded against the order and answered with success,
/// because the shop would otherwise keep retrying something only a person here can fix.
pub async fn webhook(State(st): State<AppState>, Path((company, conn_id)): Path<(Uuid, Uuid)>, headers: HeaderMap, body: Bytes) -> Result<Response> {
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
    let conn = sqlx::query("select platform, secret_enc, warehouse_id, shipping_item_id, prices_include_tax, auto_confirm from shop_connections where id = $1 and active").bind(conn_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    tx.commit().await?;
    let enc: String = conn.get("secret_enc");
    if enc.is_empty() {
        return Err(AppError::NotFound);
    }
    let secret = st.vault.decrypt(&enc)?;
    let platform: String = conn.get("platform");
    let header_name = if platform == "woocommerce" { "x-wc-webhook-signature" } else { "x-shopify-hmac-sha256" };
    let given = headers.get(header_name).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !signature_ok(&secret, &body, given) {
        return Ok((StatusCode::UNAUTHORIZED, "bad signature").into_response());
    }
    // WooCommerce pings a new webhook with something that is not an order.
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else { return Ok((StatusCode::OK, "ignored").into_response()) };
    let ctx = ctx::system(&st, company, "Web shop").await?;
    let mut tx = ctx.begin(&st).await?;
    let order = match read_order(&platform, &payload) {
        Ok(o) => o,
        Err(e) => {
            let ext = payload["id"].to_string();
            sqlx::query("insert into shop_orders (connection_id, external_id, status, error) values ($1,$2,'refused',$3) on conflict (tenant_id, connection_id, external_id) do update set error = $3").bind(conn_id).bind(ext).bind(e).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok((StatusCode::OK, "recorded a problem").into_response());
        }
    };
    let known: Option<String> = sqlx::query_scalar("select status from shop_orders where connection_id = $1 and external_id = $2").bind(conn_id).bind(&order.external_id).fetch_optional(&mut *tx).await?;
    if known.as_deref() == Some("imported") {
        return Ok((StatusCode::OK, "already here").into_response());
    }
    let mut sp = Connection::begin(&mut *tx).await?;
    let result = import(&mut sp, &ctx, &conn, &order).await;
    let (status, error, so) = match result {
        Ok(id) => {
            sp.commit().await?;
            ("imported", None, Some(id))
        }
        Err(e) => {
            sp.rollback().await?;
            ("refused", Some(e.to_string()), None)
        }
    };
    sqlx::query(
        "insert into shop_orders (connection_id, external_id, external_number, status, error, sales_order_id) values ($1,$2,$3,$4,$5,$6)
         on conflict (tenant_id, connection_id, external_id) do update set status = $4, error = $5, sales_order_id = $6",
    )
    .bind(conn_id)
    .bind(&order.external_id)
    .bind(&order.number)
    .bind(status)
    .bind(error)
    .bind(so)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((StatusCode::OK, status).into_response())
}

/// What a shop can sell: stock on hand less what open orders have spoken for. Use with an API token.
pub async fn stock(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("inventory.read")?;
    let mut tx = ctx.begin(&st).await?;
    let wh = q.get("warehouse").cloned();
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('sku', i.sku, 'on_hand', h.qty, 'available', greatest(h.qty - coalesce(d.qty, 0), 0)) from items i
         cross join lateral (select coalesce(sum(b.qty),0) as qty from stock_balances b join warehouses w on w.id = b.warehouse_id where b.item_id = i.id and ($1::text is null or w.code = $1)) h
         left join lateral (select sum((l.qty - l.shipped_qty) * l.uom_factor) as qty from sales_order_lines l join sales_orders o on o.id = l.order_id where l.item_id = i.id and o.status = 'open' and not l.drop_ship) d on true
         where i.type = 'stock' and i.active order by i.sku",
    )
    .bind(wh)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn signatures_are_checked() {
        let mut mac = Hmac::<Sha256>::new_from_slice(b"s3cret").unwrap();
        mac.update(b"body");
        let good = STANDARD.encode(mac.finalize().into_bytes());
        assert!(signature_ok("s3cret", b"body", &good));
        assert!(!signature_ok("s3cret", b"tampered", &good));
        assert!(!signature_ok("other", b"body", &good));
        assert!(!signature_ok("s3cret", b"body", ""));
        assert!(!signature_ok("s3cret", b"body", "not base64!"));
    }

    #[test]
    fn reads_both_platforms() {
        let s = json!({"id":123,"name":"#1001","email":"A@B.example","currency":"gbp","customer":{"first_name":"Ann","last_name":"Lee"},"line_items":[{"sku":"W1","quantity":2,"price":"9.99"}],"shipping_lines":[{"price":"4.50"}]});
        let o = read_order("shopify", &s).unwrap();
        assert_eq!(o.external_id, "123");
        assert_eq!(o.number, "#1001");
        assert_eq!(o.email.as_deref(), Some("a@b.example"));
        assert_eq!(o.name, "Ann Lee");
        assert_eq!(o.lines, vec![("W1".to_string(), d("2"), d("9.99"))]);
        assert_eq!(o.shipping, d("4.50"));
        let w = json!({"id":77,"number":"77","currency":"GBP","billing":{"first_name":"Bo","last_name":"Ng","email":"bo@x.example"},"line_items":[{"sku":"W2","quantity":1,"price":5.5}],"shipping_total":"2.00"});
        let o = read_order("woocommerce", &w).unwrap();
        assert_eq!(o.email.as_deref(), Some("bo@x.example"));
        assert_eq!(o.shipping, d("2.00"));
        assert_eq!(o.lines[0].2, d("5.5"));
        assert!(read_order("shopify", &json!({"id":1,"line_items":[{"quantity":1}]})).unwrap_err().contains("SKU"));
        assert!(read_order("shopify", &json!({"line_items":[]})).is_err());
    }
}
