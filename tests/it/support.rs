use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use keelson::{AppState, auth, config::Config, db, router};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::{Arc, Once};
use tower::ServiceExt;
use uuid::Uuid;

pub fn app_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| "postgres://ks_app:devapp@127.0.0.1:55432/keelson".into())
}
pub fn admin_url() -> String {
    std::env::var("TEST_DATABASE_ADMIN_URL").unwrap_or_else(|_| "postgres://ks_owner:devowner@127.0.0.1:55432/keelson".into())
}

static MIGRATE: Once = Once::new();

pub async fn state() -> AppState {
    MIGRATE.call_once(|| {
        std::thread::spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(db::migrate(&admin_url(), &app_url())).unwrap();
        })
        .join()
        .unwrap();
    });
    let cfg = Config { database_url: app_url(), db_connections: 8, allow_signup: true, ..Default::default() };
    let pool = db::connect(&cfg.database_url, cfg.db_connections).await.unwrap();
    AppState { pool, cfg: Arc::new(cfg), limiter: Arc::new(auth::Limiter::default()), mailer: keelson::mail::Mailer::None, vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap() }
}

#[derive(Clone)]
pub struct Client {
    pub app: Router,
    pub cookie: Option<String>,
    pub bearer: Option<String>,
    pub origin: Option<String>,
    pub forwarded: Option<String>,
    /// The company a browser tab says it is showing.
    pub shown_company: Option<String>,
}

pub type Reply = (StatusCode, Value);

impl Client {
    /// Sends plain text, as a file upload does.
    pub async fn call_text(&mut self, method: &str, path: &str, text: &str) -> Reply {
        let mut b = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "text/csv").header(header::HOST, "erp.test");
        if let Some(c) = &self.cookie {
            b = b.header(header::COOKIE, c);
        }
        let res = self.app.clone().oneshot(b.body(Body::from(text.to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub async fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let mut b = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json").header(header::HOST, "erp.test");
        if let Some(c) = &self.cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(f) = &self.forwarded {
            b = b.header("x-forwarded-for", f);
        }
        if let Some(t) = &self.bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        if let Some(o) = &self.origin {
            b = b.header(header::ORIGIN, o);
        }
        if let Some(c) = &self.shown_company {
            b = b.header("x-company", c);
        }
        let req = b.body(body.map(|v| Body::from(v.to_string())).unwrap_or(Body::empty())).unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        if let Some(sc) = res.headers().get(header::SET_COOKIE) {
            let v = sc.to_str().unwrap();
            self.cookie = Some(v.split(';').next().unwrap().to_string());
        }
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, val)
    }
    pub async fn get(&mut self, p: &str) -> Value {
        let (s, v) = self.call("GET", p, None).await;
        assert_eq!(s, StatusCode::OK, "GET {p}: {v}");
        v
    }
    pub async fn post(&mut self, p: &str, b: Value) -> Value {
        let (s, v) = self.call("POST", p, Some(b)).await;
        assert_eq!(s, StatusCode::OK, "POST {p}: {v}");
        v
    }
    pub async fn make(&mut self, res: &str, b: Value) -> String {
        self.post(&format!("/api/r/{res}"), b).await["id"].as_str().unwrap().to_string()
    }
    pub async fn act(&mut self, res: &str, id: &str, action: &str, b: Value) -> Value {
        self.post(&format!("/api/r/{res}/{id}/actions/{action}"), b).await
    }
    pub async fn act_raw(&mut self, res: &str, id: &str, action: &str, b: Value) -> Reply {
        self.call("POST", &format!("/api/r/{res}/{id}/actions/{action}"), Some(b)).await
    }
    pub async fn read(&mut self, res: &str, id: &str) -> Value {
        self.get(&format!("/api/r/{res}/{id}")).await
    }
    pub async fn lookup_id(&mut self, res: &str, q: &str) -> String {
        let v = self.get(&format!("/api/r/{res}/lookup?q={q}")).await;
        v["rows"][0]["id"].as_str().unwrap_or_else(|| panic!("no {res} matching {q}")).to_string()
    }
    pub async fn put_settings_small(&mut self) {
        let (s, v) = self.call("PUT", "/api/payroll/settings", Some(json!({"small_employer":true,"employment_allowance":true,"paye_reference":"123/AB456","accounts_office_ref":"123PA00045678"}))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    pub async fn report(&mut self, name: &str, qs: &str) -> Vec<Value> {
        self.get(&format!("/api/reports/{name}?{qs}")).await["rows"].as_array().unwrap().clone()
    }
}

pub fn num(v: &Value) -> Decimal {
    match v {
        Value::Number(n) => Decimal::from_str(&n.to_string()).unwrap(),
        Value::String(s) => Decimal::from_str(s).unwrap(),
        Value::Null => Decimal::ZERO,
        o => panic!("not a number: {o}"),
    }
}

pub fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

/// A freshly signed-up user with their own company.
pub async fn company(st: &AppState, currency: &str) -> Client {
    let mut c = anon(st);
    let email = format!("{}@test.example", Uuid::new_v4());
    let (s, v) = c.call("POST", "/api/auth/signup", Some(json!({"name":"Test Owner","email":email,"password":"correct-horse-battery","company":"Test Co","base_currency":currency}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    c
}

pub fn anon(st: &AppState) -> Client {
    Client { app: router(st.clone()), cookie: None, bearer: None, origin: None, forwarded: None, shown_company: None }
}

/// A company set up with everything a typical scenario needs.
pub struct World {
    pub c: Client,
    pub customer: String,
    pub vendor: String,
    pub bank: String,
    pub wh: String,
    pub widget: String,
    pub service: String,
    pub std: String,
}

pub async fn world(st: &AppState) -> World {
    let mut c = company(st, "GBP").await;
    let customer = c.make("customers", json!({"code":"C1","name":"Customer One"})).await;
    let vendor = c.make("vendors", json!({"code":"V1","name":"Vendor One"})).await;
    let gl = c.lookup_id("accounts", "1000").await;
    let bank = c.make("bank_accounts", json!({"code":"B1","name":"Main bank","account_id":gl,"currency":"GBP"})).await;
    let wh = c.lookup_id("warehouses", "MAIN").await;
    let std = c.lookup_id("tax_codes", "STD").await;
    let widget = c.make("items", json!({"sku":"W1","name":"Widget","type":"stock","sale_price":"100","tax_code_id":std})).await;
    let service = c.make("items", json!({"sku":"S1","name":"Consulting","type":"service","sale_price":"500"})).await;
    World { c, customer, vendor, bank, wh, widget, service, std }
}

impl World {
    /// Brings stock in through a released stock receipt at a known cost.
    pub async fn stock_in(&mut self, item: &str, qty: &str, unit_cost: &str) {
        let offset = self.c.lookup_id("accounts", "3000").await;
        let id = self.c.make("stock_docs", json!({"type":"receipt","warehouse_id":self.wh,"offset_account_id":offset,"lines":[{"item_id":item,"qty":qty,"unit_cost":unit_cost}]})).await;
        self.c.act("stock_docs", &id, "release", json!({})).await;
    }
}

/// The real test of an ERP: every subledger must agree with the general ledger, to the penny.
pub async fn assert_books_balance(c: &mut Client) {
    // The whole ledger, including anything dated ahead, such as deferred amounts recognised early.
    let tb = c.report("trial_balance", "as_of=2100-01-01").await;
    let t = tb.last().unwrap();
    assert_eq!(num(&t["debit"]), num(&t["credit"]), "trial balance out of balance: {t}");

    let bs = c.report("balance_sheet", "as_of=2100-01-01").await;
    let find = |name: &str| num(&bs.iter().find(|r| r["name"] == name).unwrap()["amount"]);
    assert_eq!(find("Total assets"), find("Total liabilities and equity"), "balance sheet does not balance");

    let gl_balance = |code: &str| {
        tb.iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
    };
    let ar = c.report("ar_aging", "as_of=2100-01-01").await;
    assert_eq!(num(&ar.last().unwrap()["total"]), gl_balance("1100"), "receivables aging does not match the ledger");
    let ap = c.report("ap_aging", "as_of=2100-01-01").await;
    assert_eq!(num(&ap.last().unwrap()["total"]), -gl_balance("2000"), "payables aging does not match the ledger");
    // The stored open balances, which screens and the dashboard show, must agree too.
    let stored = |rows: Value| rows["rows"].as_array().unwrap().iter().map(|r| num(&r["balance"])).sum::<Decimal>();
    let customers = c.get("/api/r/customers?limit=500").await;
    assert_eq!(stored(customers), gl_balance("1100"), "customer balances do not match the ledger");
    let vendors = c.get("/api/r/vendors?limit=500").await;
    assert_eq!(stored(vendors), -gl_balance("2000"), "vendor balances do not match the ledger");
    let stock = c.report("stock_valuation", "").await;
    let value: Decimal = stock.iter().map(|r| num(&r["value"])).sum();
    assert_eq!(value, gl_balance("1200"), "stock valuation does not match the ledger");
    // Every tracked or binned item: where the stock physically is must add up to how much there is.
    let me = c.get("/api/me").await;
    let tenant: Uuid = me["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let user: Uuid = me["id"].as_str().unwrap().parse().unwrap();
    let pool = db::connect(&app_url(), 1).await.unwrap();
    let mut tx = db::tenant_tx(&pool, tenant, user).await.unwrap();
    let off: Option<String> = sqlx::query_scalar(
        "select i.sku from stock_balances b join items i on i.id = b.item_id
         where exists (select 1 from stock_locations l where l.item_id = b.item_id and l.warehouse_id = b.warehouse_id)
           and b.qty <> (select sum(l.qty) from stock_locations l where l.item_id = b.item_id and l.warehouse_id = b.warehouse_id) limit 1",
    )
    .fetch_optional(&mut *tx)
    .await
    .unwrap();
    assert_eq!(off, None, "stock by location does not add up to the stock balance");
    let layers: Option<String> = sqlx::query_scalar(
        "select i.sku from stock_balances b join items i on i.id = b.item_id where i.cost_method = 'fifo' and
           (b.qty, b.value) is distinct from ((select coalesce(sum(l.qty_left),0) from stock_layers l where l.item_id = b.item_id and l.warehouse_id = b.warehouse_id), (select coalesce(sum(l.value_left),0) from stock_layers l where l.item_id = b.item_id and l.warehouse_id = b.warehouse_id)) limit 1",
    )
    .fetch_optional(&mut *tx)
    .await
    .unwrap();
    assert_eq!(layers, None, "FIFO layers do not add up to the stock balance");
    // Balances that only exist on the ledger's say-so must match the records behind them.
    let sum = async |tx: &mut db::Tx, sql: &str| -> Decimal { sqlx::query_scalar::<_, Decimal>(sqlx::AssertSqlSafe(sql.to_string())).fetch_one(&mut **tx).await.unwrap() };
    let deferred = sum(&mut tx, "select coalesce(sum(total_base - recognized), 0)::numeric from deferrals where side = 'ar' and status <> 'cancelled'").await;
    assert_eq!(deferred, -gl_balance("2300"), "deferred revenue does not match its schedule");
    let prepaid = sum(&mut tx, "select coalesce(sum(total_base - recognized), 0)::numeric from deferrals where side = 'ap' and status <> 'cancelled'").await;
    assert_eq!(prepaid, gl_balance("1350"), "prepaid costs do not match their schedule");
    let accrued = sum(&mut tx, "select coalesce(sum(amount), 0)::numeric from commission_entries where status = 'accrued'").await;
    assert_eq!(accrued, -gl_balance("2240"), "commissions owed do not match the entries");
    let claims = sum(&mut tx, "select coalesce(sum(total), 0)::numeric from expense_claims where status = 'released'").await;
    assert_eq!(claims, -gl_balance("2230"), "expenses owed do not match released claims");
    let held = |side: &str| format!("select coalesce(sum(a.base), 0)::numeric from invoice_adjustments a join invoices i on i.id = a.invoice_id where a.kind = 'retention' and i.side = '{side}'");
    let retained_ar = sum(&mut tx, &held("ar")).await;
    assert_eq!(retained_ar, gl_balance("1150"), "retentions receivable do not match what is held");
    let retained_ap = sum(&mut tx, &held("ap")).await;
    assert_eq!(retained_ap, -gl_balance("2215"), "retentions payable do not match what is held");
    let accrued_out = sum(&mut tx, "select (select coalesce(sum(subcontract_amount), 0) from production_operations) - (select coalesce(sum(l.amount), 0) from invoice_lines l join invoices i on i.id = l.invoice_id where i.status = 'released' and l.account_id = (select id from accounts where code = '2228'))").await;
    assert_eq!(accrued_out, -gl_balance("2228"), "outside work owed does not match what was done and billed");
    let levy = sum(&mut tx, "select coalesce(sum(levy_amount), 0)::numeric from pay_runs where status <> 'draft'").await;
    assert_eq!(levy, gl_balance("6020"), "the levy on the ledger does not match the pay runs");
    let road = sum(&mut tx, "select coalesce(sum(l.value), 0)::numeric from transfer_order_lines l join transfer_orders t on t.id = l.transfer_id where t.status = 'in_transit'").await;
    assert_eq!(road, gl_balance("1250"), "stock in transit does not match the transfers on the road");
    // VAT on cash accounting: what is on one side is what has not yet moved on.
    let waiting = |side: &str| format!("select coalesce(sum(tax_base) filter (where held and source_line is null), 0) - coalesce(sum(tax_base) filter (where source_line is not null), 0) from invoice_tax_lines where side = '{side}'");
    let out_waiting = sum(&mut tx, &waiting("ar")).await;
    assert_eq!(out_waiting, -gl_balance("2105"), "output VAT not yet due does not match its documents");
    let in_waiting = sum(&mut tx, &waiting("ap")).await;
    assert_eq!(in_waiting, gl_balance("1305"), "input VAT not yet reclaimable does not match its documents");
    let neg: Option<String> = sqlx::query_scalar("select i.sku from stock_balances b join items i on i.id = b.item_id where (b.qty = 0) <> (b.value = 0) and abs(b.value) > 0.01 limit 1").fetch_optional(&mut *tx).await.unwrap();
    assert_eq!(neg, None, "an empty location is holding value");
    drop(tx);
    pool.close().await;
}
