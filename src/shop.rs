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
use hmac::{Hmac, KeyInit, Mac};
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
    /// The shop's own id for each line, for telling it later which have gone.
    pub line_ids: Vec<Option<String>>,
    pub shipping: Decimal,
}

fn money(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => Decimal::from_str(s).ok(),
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

/// Discounts Shopify has shared out to one line, or to one delivery charge.
fn taken_off(line: &Value) -> Decimal {
    line["discount_allocations"].as_array().map(|a| a.iter().filter_map(|d| money(&d["amount"])).sum()).unwrap_or_default()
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
    let mut line_ids = vec![];
    for (i, l) in o["line_items"].as_array().ok_or("The order has no lines.")?.iter().enumerate() {
        let sku = l["sku"].as_str().filter(|s| !s.is_empty()).ok_or(format!("Line {} has no SKU.", i + 1))?;
        let qty = money(&l["quantity"]).ok_or(format!("Line {} has no quantity.", i + 1))?;
        let price = money(&l["price"]).unwrap_or_default();
        // Shopify's price is before discounts, and lists what came off the line. WooCommerce's already allows for them.
        let off = if woo { Decimal::ZERO } else { taken_off(l) };
        let price = if off > Decimal::ZERO && qty > Decimal::ZERO { ((price * qty - off) / qty).max(Decimal::ZERO).round_dp(4) } else { price };
        lines.push((sku.to_string(), qty, price));
        line_ids.push(if l["id"].is_null() { None } else { Some(l["id"].to_string().trim_matches('"').to_string()) });
    }
    if lines.is_empty() {
        return Err("The order has no lines.".into());
    }
    let shipping = if woo { money(&o["shipping_total"]).unwrap_or_default() } else { o["shipping_lines"].as_array().map(|a| a.iter().filter_map(|s| money(&s["price"]).map(|p| (p - taken_off(s)).max(Decimal::ZERO))).sum()).unwrap_or_default() };
    Ok(ShopOrder { line_ids, external_id: id, number, email, name, currency: o["currency"].as_str().map(str::to_uppercase), lines, shipping })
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
    let mut paid = vec![];
    for (sku, qty, price) in &o.lines {
        let item = sqlx::query("select i.id, coalesce(t.rate, 0) as rate from items i left join tax_codes t on t.id = i.tax_code_id where i.sku = $1 and i.active").bind(sku).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("No item with SKU {sku}.")))?;
        let rate: Decimal = item.get("rate");
        let unit = if net_prices { (*price * Decimal::ONE_HUNDRED / (Decimal::ONE_HUNDRED + rate)).round_dp(4) } else { *price };
        paid.push(unit);
        lines.push(json!({"item_id": item.get::<Uuid, _>("id"), "qty": qty.to_string(), "unit_price": unit.to_string()}));
    }
    if o.shipping > Decimal::ZERO {
        let shipping: Option<Uuid> = conn.get("shipping_item_id");
        let Some(item) = shipping else { return rule("This order has shipping, but the connection has no shipping item set.") };
        // Shopify's delivery charge includes tax when its prices do. WooCommerce always gives it without.
        let rate: Decimal = if net_prices && conn.get::<String, _>("platform") != "woocommerce" {
            sqlx::query_scalar("select coalesce(t.rate, 0) from items i left join tax_codes t on t.id = i.tax_code_id where i.id = $1").bind(item).fetch_one(&mut *c).await?
        } else {
            Decimal::ZERO
        };
        let price = (o.shipping * Decimal::ONE_HUNDRED / (Decimal::ONE_HUNDRED + rate)).round_dp(4);
        paid.push(price);
        lines.push(json!({"item_id": item, "qty": "1", "unit_price": price.to_string()}));
    }
    let Value::Object(body) = json!({"party_id": customer, "reference": o.number, "warehouse_id": conn.get::<Option<Uuid>, _>("warehouse_id"), "currency": o.currency, "lines": lines}) else { unreachable!("built above") };
    let res = crud::res("sales_orders")?;
    let so = crud::create_record(c, ctx, res, body).await?;
    // The customer has paid the shop's price, so our own lists, promotions and discounts come off again and stay off.
    for (i, price) in paid.iter().enumerate() {
        sqlx::query("update sales_order_lines set external_line_id = $3, unit_price = $4, discount_percent = null, promotion_id = null, price_agreed = true where order_id = $1 and line_no = $2")
            .bind(so)
            .bind(i as i32 + 1)
            .bind(o.line_ids.get(i).cloned().flatten())
            .bind(price)
            .execute(&mut *c)
            .await?;
    }
    crud::recalc(c, res, so).await?;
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
    // Shops send the same order again if an answer is slow. The second waits here, then finds the first one's order.
    sqlx::query("select 1 from shop_connections where id = $1 for update").bind(conn_id).execute(&mut *tx).await?;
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
         cross join lateral (select coalesce(sum(b.qty),0) as qty from stock_balances b join warehouses w on w.id = b.warehouse_id where b.item_id = i.id and w.subcontractor_id is null and ($1::text is null or w.code = $1)) h
         left join lateral (select sum((l.qty - l.shipped_qty) * l.uom_factor) as qty from sales_order_lines l join sales_orders o on o.id = l.order_id where l.item_id = i.id and o.status = 'open' and not l.drop_ship) d on true
         where i.type = 'stock' and i.active order by i.sku",
    )
    .bind(wh)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

// ---------- telling the shop it has gone
// Sent for each shipment. Shopify's and WooCommerce's calls follow their documentation, and have only met a stand-in.

const MAX_TRIES: i32 = 8;

/// Queued in the shipment's own transaction, so a rolled back shipment tells nobody. Every shipment is reported, with what was on it.
pub async fn queue_fulfilment(c: &mut PgConnection, order: Uuid, shipment: Uuid) -> Result<()> {
    let short: bool = sqlx::query_scalar(
        "select exists(select 1 from sales_order_lines l join items i on i.id = l.item_id where l.order_id = $1 and i.type in ('stock','kit') and not l.drop_ship and l.shipped_qty < l.qty)",
    )
    .bind(order)
    .fetch_one(&mut *c)
    .await?;
    sqlx::query(
        "insert into shop_fulfilments (connection_id, external_id, shipment_id, carrier, tracking_number, whole, lines)
         select o.connection_id, o.external_id, s.id, s.carrier, s.tracking_number, $3,
                (select jsonb_agg(jsonb_build_object('line', x.external_line_id, 'qty', l.qty)) from shipment_lines l join sales_order_lines x on x.id = l.order_line_id where l.shipment_id = s.id and x.external_line_id is not null)
         from shop_orders o join shop_connections k on k.id = o.connection_id, shipments s
         where o.sales_order_id = $1 and s.id = $2 and k.shop_url is not null and k.api_token_enc is not null",
    )
    .bind(order)
    .bind(shipment)
    .bind(!short)
    .execute(&mut *c)
    .await?;
    Ok(())
}

pub async fn send_due(st: &AppState, owner: &sqlx::PgPool) -> anyhow::Result<usize> {
    let tenants: Vec<Uuid> = sqlx::query_scalar("select distinct tenant_id from shop_fulfilments where status = 'pending' and next_at <= now()").fetch_all(owner).await?;
    let mut sent = 0;
    for tenant in tenants {
        let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let due = sqlx::query(
            "update shop_fulfilments f set next_at = now() + interval '5 minutes', attempts = f.attempts + 1 from shop_connections k
             where k.id = f.connection_id and f.id in (select id from shop_fulfilments where status = 'pending' and next_at <= now() order by created_at limit 50 for update skip locked)
             returning f.id, f.attempts, f.external_id, f.carrier, f.tracking_number, f.whole, f.lines, k.platform, k.shop_url, k.api_token_enc",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for d in due {
            let id: Uuid = d.get("id");
            let attempts: i32 = d.get("attempts");
            let outcome = if crate::tenants::is_test(st, tenant).await { Err(crate::tenants::NOT_SENT.to_string()) } else { tell_shop(st, &d).await };
            let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            match outcome {
                Ok(()) => {
                    sqlx::query("update shop_fulfilments set status = 'sent', last_error = null where id = $1").bind(id).execute(&mut *tx).await?;
                    sent += 1;
                }
                Err(why) => {
                    let status = if attempts >= MAX_TRIES { "failed" } else { "pending" };
                    sqlx::query("update shop_fulfilments set status = $2, last_error = $3, next_at = now() + make_interval(mins => $4) where id = $1").bind(id).bind(status).bind(why).bind(attempts * attempts).execute(&mut *tx).await?;
                }
            }
            tx.commit().await?;
        }
    }
    Ok(sent)
}

async fn tell_shop(st: &AppState, d: &sqlx::postgres::PgRow) -> std::result::Result<(), String> {
    let external: String = d.get("external_id");
    if external.is_empty() || !external.chars().all(|c| c.is_ascii_digit()) {
        return Err("The shop's order number is not one this can send back.".to_string());
    }
    let base: String = d.get::<Option<String>, _>("shop_url").unwrap_or_default().trim_end_matches('/').to_string();
    let token = st.vault.decrypt(&d.get::<Option<String>, _>("api_token_enc").unwrap_or_default()).map_err(|_| "The access token cannot be read.".to_string())?;
    let (client, _) = crate::net::safe_client(&base, st.cfg.allow_private_urls).await.map_err(|e| e.to_string())?;
    let (carrier, tracking): (Option<String>, Option<String>) = (d.get("carrier"), d.get("tracking_number"));
    let whole: bool = d.get("whole");
    let sent: Vec<Value> = d.get::<Option<Value>, _>("lines").and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let bad = |what: &str| format!("The shop did not answer the {what}.");
    let check = |res: reqwest::Response, what: &str| if res.status().is_success() { Ok(res) } else { Err(format!("The shop answered {} to the {what}.", res.status().as_u16())) };
    if d.get::<String, _>("platform") == "woocommerce" {
        let (key, secret) = token.split_once(':').ok_or("A WooCommerce token is the consumer key and secret, with a colon between them.")?;
        // WooCommerce has no part shipments: it hears about each by note, and is completed by the last.
        if whole {
            let res = client.put(format!("{base}/wp-json/wc/v3/orders/{external}")).basic_auth(key, Some(secret)).json(&json!({"status": "completed"})).send().await.map_err(|_| bad("status update"))?;
            check(res, "status update")?;
        }
        if let Some(t) = &tracking {
            let note = format!("Shipped{}. Tracking: {t}", carrier.as_deref().map(|c| format!(" with {c}")).unwrap_or_default());
            let res = client.post(format!("{base}/wp-json/wc/v3/orders/{external}/notes")).basic_auth(key, Some(secret)).json(&json!({"note": note, "customer_note": true})).send().await.map_err(|_| bad("tracking note"))?;
            check(res, "tracking note")?;
        }
        return Ok(());
    }
    let res = client.get(format!("{base}/admin/api/2024-10/orders/{external}/fulfillment_orders.json")).header("X-Shopify-Access-Token", &token).send().await.map_err(|_| bad("fulfilment lookup"))?;
    let found = crate::net::read_json(check(res, "fulfilment lookup")?).await.ok_or("The shop's answer could not be read.")?;
    // Each fulfilment order is told about only the lines of this shipment that it still holds.
    let mut wanted: std::collections::HashMap<String, Decimal> = Default::default();
    for l in &sent {
        if let (Some(id), Some(q)) = (l["line"].as_str(), l["qty"].as_str().and_then(|q| q.parse::<Decimal>().ok()).or_else(|| l["qty"].to_string().parse().ok())) {
            *wanted.entry(id.to_string()).or_default() += q;
        }
    }
    let mut chunks = vec![];
    for f in found["fulfillment_orders"].as_array().into_iter().flatten().filter(|f| f["status"] == "open") {
        let mut items = vec![];
        for item in f["line_items"].as_array().into_iter().flatten() {
            let id = item["line_item_id"].to_string();
            let left: Decimal = item["fulfillable_quantity"].to_string().parse().unwrap_or_default();
            let Some(q) = wanted.get_mut(&id) else { continue };
            let take = left.min(*q);
            if take > Decimal::ZERO {
                items.push(json!({"id": item["id"], "quantity": take.normalize().to_string().parse::<i64>().unwrap_or(0)}));
                *q -= take;
            }
        }
        if !items.is_empty() {
            chunks.push(json!({"fulfillment_order_id": f["id"], "fulfillment_order_line_items": items}));
        } else if sent.is_empty() && whole {
            // An order from before line ids were kept: all of it has gone, so all of it is fulfilled.
            chunks.push(json!({"fulfillment_order_id": f["id"]}));
        }
    }
    // Already fulfilled in the shop, perhaps by hand. That is the outcome wanted.
    if chunks.is_empty() {
        return Ok(());
    }
    let mut fulfilment = json!({"line_items_by_fulfillment_order": chunks, "notify_customer": true});
    if let Some(t) = &tracking {
        fulfilment["tracking_info"] = json!({"number": t, "company": carrier});
    }
    let res = client.post(format!("{base}/admin/api/2024-10/fulfillments.json")).header("X-Shopify-Access-Token", &token).json(&json!({"fulfillment": fulfilment})).send().await.map_err(|_| bad("fulfilment"))?;
    check(res, "fulfilment")?;
    Ok(())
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
        let off = json!({"id":124,"line_items":[{"sku":"W1","quantity":2,"price":"10.00","discount_allocations":[{"amount":"3.00"},{"amount":"1.00"}]}],"shipping_lines":[{"price":"5.00","discount_allocations":[{"amount":"5.00"}]}]});
        let o = read_order("shopify", &off).unwrap();
        assert_eq!((o.lines[0].2, o.shipping), (d("8"), d("0")), "4 off two at 10, and free delivery");
        let w = json!({"id":77,"number":"77","currency":"GBP","billing":{"first_name":"Bo","last_name":"Ng","email":"bo@x.example"},"line_items":[{"sku":"W2","quantity":1,"price":5.5}],"shipping_total":"2.00"});
        let o = read_order("woocommerce", &w).unwrap();
        assert_eq!(o.email.as_deref(), Some("bo@x.example"));
        assert_eq!(o.shipping, d("2.00"));
        assert_eq!(o.lines[0].2, d("5.5"));
        assert!(read_order("shopify", &json!({"id":1,"line_items":[{"quantity":1}]})).unwrap_err().contains("SKU"));
        assert!(read_order("shopify", &json!({"line_items":[]})).is_err());
    }
}
