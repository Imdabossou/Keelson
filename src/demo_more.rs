//! Sample records for every feature the demo year does not reach, so no screen opens empty.
//! Each part only runs when its feature has nothing in it yet, so it can also top up a company that already has
//! the demo year, or someone's own trying-out, without touching what is there. Everything goes through the same
//! code paths as real use. What needs an outside account (mailboxes, single sign-on, shops, HMRC filing, webhooks)
//! is left for a person to connect.
use crate::actions;
use crate::ctx::Ctx;
use crate::db;
use crate::demo::{act, mk, month_start, redirect_id};
use crate::error::{AppError, Result};
use crate::AppState;
use chrono::{Datelike, Duration, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

/// What the demo year made, found by code, so a part can say plainly what it was missing.
struct Known {
    by: HashMap<&'static str, HashMap<String, Uuid>>,
    today: NaiveDate,
}

impl Known {
    async fn load(c: &mut PgConnection) -> Result<Known> {
        let mut by = HashMap::new();
        for (table, col) in [
            ("accounts", "code"), ("items", "sku"), ("warehouses", "code"), ("bank_accounts", "code"),
            ("tax_codes", "code"), ("payment_terms", "code"), ("employees", "code"), ("projects", "code"), ("boms", "code"), ("work_centers", "code"),
            ("equipment", "code"), ("ledgers", "code"), ("asset_books", "code"), ("asset_classes", "code"), ("configurators", "code"), ("pos_registers", "code"),
            ("roles", "name"), ("custom_reports", "name"), ("cost_centers", "code"), ("reason_codes", "code"), ("skills", "code"), ("cost_codes", "code"),
            ("service_templates", "code"), ("price_lists", "code"), ("customer_classes", "code"), ("vendor_classes", "code"), ("item_classes", "code"), ("tax_zones", "code"),
        ] {
            let rows: Vec<(String, Uuid)> = sqlx::query_as(AssertSqlSafe(format!("select {col}::text, id from {table}"))).fetch_all(&mut *c).await?;
            by.insert(table, rows.into_iter().collect());
        }
        // Customers and vendors are one table underneath, told apart by a flag.
        for (name, flag) in [("customers", "is_customer"), ("vendors", "is_vendor")] {
            let rows: Vec<(String, Uuid)> = sqlx::query_as(AssertSqlSafe(format!("select code, id from business_accounts where {flag}"))).fetch_all(&mut *c).await?;
            by.insert(name, rows.into_iter().collect());
        }
        Ok(Known { by, today: chrono::Local::now().date_naive() })
    }

    fn id(&self, table: &str, code: &str) -> Result<Uuid> {
        self.by.get(table).and_then(|m| m.get(code)).copied().ok_or_else(|| AppError::Rule(format!("needs {table} {code}, which this company does not have")))
    }
    fn a(&self, code: &str) -> Result<Uuid> {
        self.id("accounts", code)
    }
}

/// The whole cause, for the operator running this: a person in the app only ever sees the short message.
pub fn detail(e: &AppError) -> String {
    match e {
        AppError::Internal(inner) => format!("{inner:#}"),
        other => other.to_string(),
    }
}

async fn empty(c: &mut PgConnection, table: &str) -> Result<bool> {
    Ok(!sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("select exists(select 1 from {table})"))).fetch_one(&mut *c).await?)
}

async fn coll(c: &mut PgConnection, ctx: &Ctx, res: &str, action: &str, p: Value) -> Result<String> {
    actions::dispatch_collection(c, ctx, res, action, &p).await
}

async fn total_of(c: &mut PgConnection, invoice: Uuid) -> Result<Decimal> {
    Ok(sqlx::query_scalar("select total from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?)
}

/// The parts in the order they run: later ones lean on what earlier ones made.
const PARTS: &[&str] = &[
    "branches", "cost_centers", "reason_codes", "classes", "vendor_prices", "price_lists", "delivery_sites", "units", "bins", "contacts", "cases", "campaigns",
    "field_service", "construction", "people", "bank_holidays", "shifts", "forecasts", "engineering_change", "shop_floor", "taking_apart", "stock_adjustment",
    "stock_count", "transfer", "pick_wave", "landed_cost", "customer_return", "vendor_return", "requisitions", "blanket_orders", "bank_transfer",
    "bank_statement", "allocations", "ledger_adjustment", "revaluation", "deferrals", "tax_zones", "commission", "reminders", "payment_run", "write_off",
    "refund", "contract_usage", "configurator_rules", "till", "email_templates", "triggers", "schedules", "workflows", "data_export", "dashboard",
    "asset_books", "assignment", "printing", "edi", "pension_letters", "vendor_statement", "contract_bill", "kit", "interest", "notes",
    "workflow_move", "approvals", "tax_return", "income_tax_update",
];

/// Fills every feature still empty. Each part has its own transaction, so one that cannot run (a company missing
/// something it leans on) is reported and the rest carry on. Returns what could not be done.
pub async fn fill(state: &AppState, tenant: Uuid, user: Uuid, user_name: &str) -> Result<Vec<String>> {
    let base: (String, i32) = {
        let mut tx = db::tenant_tx(&state.pool, tenant, user).await?;
        let row = sqlx::query("select base_currency, ks_dp(base_currency) as dp from tenants where id = $1").bind(tenant).fetch_one(&mut *tx).await?;
        (row.get("base_currency"), row.get("dp"))
    };
    let ctx = Ctx { user_id: user, user_name: user_name.into(), tenant_id: tenant, base_currency: base.0, base_dp: base.1 as u32, perms: vec!["*".into()], read_only: false, party_id: None, sso_locked: false, allowed_ips: vec![], branches: vec![] };
    let mut problems = vec![];
    for part in PARTS {
        let mut tx = db::tenant_tx(&state.pool, tenant, user).await?;
        let done = match Known::load(&mut tx).await {
            Ok(k) => Box::pin(run(&mut tx, &ctx, &k, part)).await,
            Err(e) => Err(e),
        };
        match done {
            Ok(()) => tx.commit().await?,
            Err(e) => {
                tx.rollback().await?;
                problems.push(format!("{part}: {}", detail(&e)));
            }
        }
    }
    Ok(problems)
}

async fn run(c: &mut PgConnection, ctx: &Ctx, k: &Known, part: &str) -> Result<()> {
    // Each part is its own boxed future: one match over all of them would build one future too big for a thread's stack.
    match part {
        "branches" => Box::pin(part_branches(c, ctx, k)).await,
        "cost_centers" => Box::pin(part_cost_centers(c, ctx, k)).await,
        "reason_codes" => Box::pin(part_reason_codes(c, ctx, k)).await,
        "classes" => Box::pin(part_classes(c, ctx, k)).await,
        "vendor_prices" => Box::pin(part_vendor_prices(c, ctx, k)).await,
        "price_lists" => Box::pin(part_price_lists(c, ctx, k)).await,
        "delivery_sites" => Box::pin(part_delivery_sites(c, ctx, k)).await,
        "units" => Box::pin(part_units(c, ctx, k)).await,
        "bins" => Box::pin(part_bins(c, ctx, k)).await,
        "contacts" => Box::pin(part_contacts(c, ctx, k)).await,
        "cases" => Box::pin(part_cases(c, ctx, k)).await,
        "campaigns" => Box::pin(part_campaigns(c, ctx, k)).await,
        "field_service" => Box::pin(part_field_service(c, ctx, k)).await,
        "construction" => Box::pin(part_construction(c, ctx, k)).await,
        "people" => Box::pin(part_people(c, ctx, k)).await,
        "bank_holidays" => Box::pin(part_bank_holidays(c, ctx, k)).await,
        "shifts" => Box::pin(part_shifts(c, ctx, k)).await,
        "forecasts" => Box::pin(part_forecasts(c, ctx, k)).await,
        "engineering_change" => Box::pin(part_engineering_change(c, ctx, k)).await,
        "shop_floor" => Box::pin(part_shop_floor(c, ctx, k)).await,
        "taking_apart" => Box::pin(part_taking_apart(c, ctx, k)).await,
        "stock_adjustment" => Box::pin(part_stock_adjustment(c, ctx, k)).await,
        "stock_count" => Box::pin(part_stock_count(c, ctx, k)).await,
        "transfer" => Box::pin(part_transfer(c, ctx, k)).await,
        "pick_wave" => Box::pin(part_pick_wave(c, ctx, k)).await,
        "landed_cost" => Box::pin(part_landed_cost(c, ctx, k)).await,
        "customer_return" => Box::pin(part_customer_return(c, ctx, k)).await,
        "vendor_return" => Box::pin(part_vendor_return(c, ctx, k)).await,
        "requisitions" => Box::pin(part_requisitions(c, ctx, k)).await,
        "blanket_orders" => Box::pin(part_blanket_orders(c, ctx, k)).await,
        "bank_transfer" => Box::pin(part_bank_transfer(c, ctx, k)).await,
        "bank_statement" => Box::pin(part_bank_statement(c, ctx, k)).await,
        "allocations" => Box::pin(part_allocations(c, ctx, k)).await,
        "ledger_adjustment" => Box::pin(part_ledger_adjustment(c, ctx, k)).await,
        "revaluation" => Box::pin(part_revaluation(c, ctx, k)).await,
        "deferrals" => Box::pin(part_deferrals(c, ctx, k)).await,
        "tax_zones" => Box::pin(part_tax_zones(c, ctx, k)).await,
        "commission" => Box::pin(part_commission(c, ctx, k)).await,
        "reminders" => Box::pin(part_reminders(c, ctx, k)).await,
        "payment_run" => Box::pin(part_payment_run(c, ctx, k)).await,
        "write_off" => Box::pin(part_write_off(c, ctx, k)).await,
        "refund" => Box::pin(part_refund(c, ctx, k)).await,
        "contract_usage" => Box::pin(part_contract_usage(c, ctx, k)).await,
        "configurator_rules" => Box::pin(part_configurator_rules(c, ctx, k)).await,
        "till" => Box::pin(part_till(c, ctx, k)).await,
        "email_templates" => Box::pin(part_email_templates(c, ctx, k)).await,
        "triggers" => Box::pin(part_triggers(c, ctx, k)).await,
        "schedules" => Box::pin(part_schedules(c, ctx, k)).await,
        "workflows" => Box::pin(part_workflows(c, ctx, k)).await,
        "data_export" => Box::pin(part_data_export(c, ctx, k)).await,
        "dashboard" => Box::pin(part_dashboard(c, ctx, k)).await,
        "asset_books" => Box::pin(part_asset_books(c, ctx, k)).await,
        "assignment" => Box::pin(part_assignment(c, ctx, k)).await,
        "printing" => Box::pin(part_printing(c, ctx, k)).await,
        "edi" => Box::pin(part_edi(c, ctx, k)).await,
        "pension_letters" => Box::pin(part_pension_letters(c, ctx, k)).await,
        "approvals" => Box::pin(part_approvals(c, ctx, k)).await,
        "tax_return" => Box::pin(part_tax_return(c, ctx, k)).await,
        "income_tax_update" => Box::pin(part_income_tax_update(c, ctx, k)).await,
        "vendor_statement" => Box::pin(part_vendor_statement(c, ctx, k)).await,
        "contract_bill" => Box::pin(part_contract_bill(c, ctx, k)).await,
        "kit" => Box::pin(part_kit(c, ctx, k)).await,
        "interest" => Box::pin(part_interest(c, ctx, k)).await,
        "notes" => Box::pin(part_notes(c, ctx, k)).await,
        "workflow_move" => Box::pin(part_workflow_move(c, ctx, k)).await,
        _ => Ok(()),
    }
}

async fn part_branches(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "branches").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "branches", json!({"code":"FAL","name":"Falmouth workshop"})).await?;
        mk(c, ctx, "branches", json!({"code":"BRS","name":"Bristol showroom"})).await?;
    Ok(())
}

async fn part_cost_centers(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "cost_centers").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        for (code, name) in [("WKS", "Workshop"), ("SHW", "Showroom"), ("OFF", "Office")] {
            mk(c, ctx, "cost_centers", json!({"code":code,"name":name})).await?;
        }
    Ok(())
}

async fn part_reason_codes(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "reason_codes").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "reason_codes", json!({"code":"DMG","name":"Damaged in the workshop","applies_to":"stock","account_id":k.a("5200")?})).await?;
        mk(c, ctx, "reason_codes", json!({"code":"BAD","name":"Customer gone, debt written off","applies_to":"write_off","account_id":k.a("6720")?})).await?;
        mk(c, ctx, "reason_codes", json!({"code":"GWL","name":"Goodwill","applies_to":"credit"})).await?;
    Ok(())
}

async fn part_classes(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "customer_classes").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let net30 = k.id("payment_terms", "NET30")?;
        let trade = mk(c, ctx, "customer_classes", json!({"code":"TRADE","name":"Trade customers","terms_id":net30,"discount_percent":"5","credit_limit":"50000"})).await?;
        mk(c, ctx, "customer_classes", json!({"code":"RETAIL","name":"Retail customers"})).await?;
        let timber = mk(c, ctx, "vendor_classes", json!({"code":"TIMBER","name":"Timber merchants","terms_id":net30})).await?;
        mk(c, ctx, "vendor_classes", json!({"code":"SUNDRY","name":"Sundries"})).await?;
        let raw = mk(c, ctx, "item_classes", json!({"code":"RAW","name":"Raw materials","cost_method":"average"})).await?;
        let fin = mk(c, ctx, "item_classes", json!({"code":"FIN","name":"Finished furniture","cost_method":"average"})).await?;
        sqlx::query("update business_accounts set customer_class_id = $1 where code in ('C-DUN','C-ALD','C-ELM')").bind(trade).execute(&mut *c).await?;
        sqlx::query("update business_accounts set vendor_class_id = $1 where code = 'V-OAK'").bind(timber).execute(&mut *c).await?;
        sqlx::query("update items set class_id = $1 where sku like 'RM-%'").bind(raw).execute(&mut *c).await?;
        sqlx::query("update items set class_id = $1 where sku like 'FG-%'").bind(fin).execute(&mut *c).await?;
    Ok(())
}

async fn part_vendor_prices(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "vendor_items").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let (oak_v, fix_v, oak, hinge) = (k.id("vendors", "V-OAK")?, k.id("vendors", "V-FIX")?, k.id("items", "RM-OAK")?, k.id("items", "RM-HNG")?);
        mk(c, ctx, "vendor_items", json!({"party_id":oak_v,"item_id":oak,"vendor_sku":"OAK-2M-27","price":"17.50","lead_days":7})).await?;
        mk(c, ctx, "vendor_items", json!({"party_id":oak_v,"item_id":oak,"vendor_sku":"OAK-2M-27","min_qty":"500","price":"16.90","lead_days":10})).await?;
        mk(c, ctx, "vendor_items", json!({"party_id":fix_v,"item_id":hinge,"vendor_sku":"SCH-35","price":"3.05","lead_days":3})).await?;
    Ok(())
}

async fn part_price_lists(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "price_lists").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let (cab, tbl) = (k.id("items", "FG-CAB")?, k.id("items", "FG-TBL")?);
        let list = mk(c, ctx, "price_lists", json!({"code":"TRADE","name":"Trade prices","valid_from":month_start(today, 1),"lines":[
            {"item_id":cab,"min_qty":"0","price":"365"},{"item_id":cab,"min_qty":"10","price":"349"},{"item_id":tbl,"min_qty":"0","price":"1190"}]})).await?;
        sqlx::query("update business_accounts set price_list_id = $1 where code = 'C-DUN'").bind(list).execute(&mut *c).await?;
    Ok(())
}

async fn part_delivery_sites(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "customer_sites").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let brook = k.id("customers", "C-BRK")?;
        mk(c, ctx, "customer_sites", json!({"party_id":brook,"code":"HARB","name":"Harbour Hotel","address":"1 Harbour Parade\nFalmouth TR11 3AA","contact":"Sam Ellery","phone":"01326 555 220"})).await?;
        mk(c, ctx, "customer_sites", json!({"party_id":brook,"code":"QUAY","name":"Quay Hotel","address":"12 Quay Street\nTruro TR1 2HE","contact":"Lena Hart","is_default":true})).await?;
    Ok(())
}

async fn part_units(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "item_uoms").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "item_uoms", json!({"item_id":k.id("items", "RM-OAK")?,"uom":"pack","factor":"10"})).await?;
        mk(c, ctx, "item_uoms", json!({"item_id":k.id("items", "RM-HNG")?,"uom":"box","factor":"50"})).await?;
    Ok(())
}

async fn part_bins(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "bins").await? {
        return Ok(());
    }
    // A store run by bin, beside the main warehouse, which keeps working without them.
    let store = mk(c, ctx, "warehouses", json!({"code":"STORE","name":"Timber store","use_bins":true,"default_bin":"RCV"})).await?;
    mk(c, ctx, "bins", json!({"warehouse_id":store,"code":"RCV","description":"Goods in","receiving":true,"pick_seq":0})).await?;
    for (code, aisle, seq) in [("A-01", "A", 10), ("A-02", "A", 20), ("B-01", "B", 30)] {
        mk(c, ctx, "bins", json!({"warehouse_id":store,"code":code,"aisle":aisle,"pick_seq":seq})).await?;
    }
    // A delivery of hinges lands in goods-in, then most of it is put away on a shelf: what the scanner screens do.
    let hinge = k.id("items", "RM-HNG")?;
    let found = mk(c, ctx, "stock_docs", json!({"type":"receipt","warehouse_id":store,"offset_account_id":k.a("5200")?,"notes":"Box of hinges found in the old store",
        "lines":[{"item_id":hinge,"qty":"50","unit_cost":"3.20"}]})).await?;
    act(c, ctx, "stock_docs", found, "release", Value::Null).await?;
    let location: Uuid = sqlx::query_scalar("select id from stock_locations where item_id = $1 and warehouse_id = $2 and bin = 'RCV'").bind(hinge).bind(store).fetch_one(&mut *c).await?;
    crate::guided::move_between(c, ctx, &crate::guided::Move { location_id: location, to_bin: "A-02".into(), qty: Some(Decimal::from(40)), scan_id: None }).await?;
    Ok(())
}

async fn part_contacts(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "contacts").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        for (cust, name, title, email) in [("C-ALD", "Jo Pryce", "Buyer", "jo@alderstreet.example"), ("C-BRK", "Sam Ellery", "Facilities manager", "sam@brooktide.example"),
            ("C-CRN", "Ruth Kemp", "Bursar", "bursar@cornfield.example"), ("C-ELM", "Owen Marsh", "Partner", "owen@elmrow.example")] {
            mk(c, ctx, "contacts", json!({"name":name,"account_id":k.id("customers", cust)?,"title":title,"email":email})).await?;
        }
    Ok(())
}

async fn part_cases(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "cases").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "cases", json!({"subject":"Shelf bracket loose in the reading room","account_id":k.id("customers", "C-CRN")?,"priority":"high","description":"One bracket has pulled away from the wall. Shelf emptied for safety."})).await?;
        mk(c, ctx, "cases", json!({"subject":"Lobby cabinet door out of line","account_id":k.id("customers", "C-BRK")?,"priority":"normal","status":"waiting","description":"Waiting for the hotel to say when the lobby is quiet."})).await?;
        let done = mk(c, ctx, "cases", json!({"subject":"Care instructions for oiled oak","account_id":k.id("customers", "C-ALD")?,"priority":"low"})).await?;
        act(c, ctx, "cases", done, "resolve", json!({"resolution":"Sent the aftercare guide from the knowledge base."})).await?;
    Ok(())
}

async fn part_campaigns(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "campaigns").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let leads: Vec<Uuid> = sqlx::query_scalar("select id from leads order by name").fetch_all(&mut *c).await?;
        let lines: Vec<Value> = leads.iter().enumerate().map(|(i, l)| json!({"lead_id":l,"responded":i == 0})).collect();
        mk(c, ctx, "campaigns", json!({"code":"SPRING","name":"Spring trade catalogue","status":"active","start_date":month_start(today, 1),"end_date":today + Duration::days(30),
            "budget":"1200","actual_cost":"450","email_subject":"New oak range for spring","email_body":"Our spring catalogue is out, with trade prices on every cabinet.","lines":lines})).await?;
    Ok(())
}

async fn part_field_service(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "skills").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let (ana, ben) = (k.id("employees", "E-01")?, k.id("employees", "E-02")?);
        let join = mk(c, ctx, "skills", json!({"code":"JOIN","name":"Site joinery"})).await?;
        let cscs = mk(c, ctx, "skills", json!({"code":"CSCS","name":"CSCS card"})).await?;
        let aid = mk(c, ctx, "skills", json!({"code":"AID","name":"First aid"})).await?;
        mk(c, ctx, "employee_skills", json!({"employee_id":ben,"skill_id":join})).await?;
        mk(c, ctx, "employee_skills", json!({"employee_id":ben,"skill_id":cscs,"licence_no":"CSCS 4471 2290","expires_on":today + Duration::days(200)})).await?;
        mk(c, ctx, "employee_skills", json!({"employee_id":ana,"skill_id":aid,"licence_no":"FAW 22-118","expires_on":today + Duration::days(20)})).await?;
        mk(c, ctx, "vehicles", json!({"registration":"WV71 HVJ","name":"Transit van","mot_due":today + Duration::days(40),"service_due":today + Duration::days(10),"insurance_due":today + Duration::days(120)})).await?;
        let check = mk(c, ctx, "service_templates", json!({"code":"ANNUAL","name":"Annual shelving check","required_skill_id":join,"description":"Check every bracket and shelf, tighten fixings, re-oil worn edges.",
            "lines":[{"item_id":k.id("items", "SV-FIT")?,"qty":"0.5"}]})).await?;
        mk(c, ctx, "maintenance_plans", json!({"equipment_id":k.id("equipment", "EQ-101")?,"template_id":check,"warehouse_id":main,"every_months":12,"next_due":today + Duration::days(30)})).await?;
    Ok(())
}

async fn part_construction(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "cost_codes").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let proj = k.id("projects", "P-CHAPEL")?;
        let mut codes = HashMap::new();
        for (code, name) in [("01", "Design"), ("02", "Materials"), ("03", "Labour"), ("04", "Subcontract")] {
            codes.insert(code, mk(c, ctx, "cost_codes", json!({"code":code,"name":name})).await?);
        }
        for (code, cost, revenue) in [("01", "900", "2500"), ("02", "3400", "6000"), ("03", "3000", "9000"), ("04", "300", "1000")] {
            mk(c, ctx, "project_budgets", json!({"project_id":proj,"cost_code_id":codes[code],"budget_cost":cost,"budget_revenue":revenue})).await?;
        }
        mk(c, ctx, "project_rates", json!({"project_id":proj,"employee_id":k.id("employees", "E-01")?,"bill_rate":"65"})).await?;
        mk(c, ctx, "project_rfis", json!({"project_id":proj,"subject":"Shelf height in alcove 3","due_date":today + Duration::days(5),"question":"The drawing shows 2.4m but the window sill is at 2.2m. Which wins?"})).await?;
        let rfi = mk(c, ctx, "project_rfis", json!({"project_id":proj,"subject":"Finish on the reading desks","question":"Matt or satin oil?"})).await?;
        act(c, ctx, "project_rfis", rfi, "answer", json!({"answer":"Matt, to match the existing panelling."})).await?;
        let sample = mk(c, ctx, "project_submittals", json!({"project_id":proj,"title":"Oak sample and finish","due_date":today - Duration::days(30)})).await?;
        act(c, ctx, "project_submittals", sample, "submit", Value::Null).await?;
        act(c, ctx, "project_submittals", sample, "approve", json!({"comments":"Approved by the bursar."})).await?;
        let detail = mk(c, ctx, "project_submittals", json!({"project_id":proj,"title":"Shelf bracket detail","due_date":today + Duration::days(7)})).await?;
        act(c, ctx, "project_submittals", detail, "submit", Value::Null).await?;
        mk(c, ctx, "project_drawings", json!({"project_id":proj,"drawing_no":"A-101","title":"Library elevations","revision":"B","received_on":today - Duration::days(40)})).await?;
        mk(c, ctx, "project_drawings", json!({"project_id":proj,"drawing_no":"A-102","title":"Alcove details","revision":"A","received_on":today - Duration::days(35)})).await?;
        for (back, weather, crew, done) in [(3, "Dry, mild", 2, "First fix of uprights along the north wall."), (2, "Rain all day", 2, "Shelves cut and oiled in the workshop."), (1, "Bright", 3, "North wall shelving fitted and levelled.")] {
            mk(c, ctx, "daily_reports", json!({"project_id":proj,"date":today - Duration::days(back),"weather":weather,"workforce":crew,"work_done":done})).await?;
        }
        let survey = mk(c, ctx, "project_milestones", json!({"project_id":proj,"name":"Survey and drawings complete","due_date":today - Duration::days(40),"amount":"2500"})).await?;
        let bill = redirect_id(act(c, ctx, "project_milestones", survey, "bill", Value::Null).await?);
        act(c, ctx, "ar_invoices", bill, "release", Value::Null).await?;
        mk(c, ctx, "project_milestones", json!({"project_id":proj,"name":"Shelving installed","due_date":today + Duration::days(30),"amount":"9000"})).await?;
        let change = mk(c, ctx, "project_changes", json!({"project_id":proj,"description":"Extra shelving in the side alcove","cost_code_id":codes["03"],"hours":"16","cost":"380","revenue":"1100"})).await?;
        act(c, ctx, "project_changes", change, "approve", Value::Null).await?;
    Ok(())
}

async fn part_people(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "holiday_requests").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let (ana, ben) = (k.id("employees", "E-01")?, k.id("employees", "E-02")?);
        let off = mk(c, ctx, "holiday_requests", json!({"employee_id":ana,"start_date":today + Duration::days(20),"end_date":today + Duration::days(24),"notes":"Family visit"})).await?;
        act(c, ctx, "holiday_requests", off, "approve", Value::Null).await?;
        mk(c, ctx, "holiday_requests", json!({"employee_id":ben,"start_date":today + Duration::days(40),"end_date":today + Duration::days(41)})).await?;
        mk(c, ctx, "holiday_adjustments", json!({"employee_id":ben,"amount":"1","reason":"Carried over from last year"})).await?;
        mk(c, ctx, "pay_groups", json!({"code":"WEEKLY","name":"Weekly paid","periods_per_year":"52","bank_account_id":k.id("bank_accounts", "CUR")?})).await?;
        let sick = mk(c, ctx, "statutory_absences", json!({"employee_id":ben,"kind":"ssp","start_date":today - Duration::days(30),"end_date":today - Duration::days(24),"average_weekly_earnings":"650","notes":"Back strain"})).await?;
        act(c, ctx, "statutory_absences", sick, "check", Value::Null).await?;
    Ok(())
}

async fn part_bank_holidays(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "non_working_days").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        coll(c, ctx, "non_working_days", "load_bank_holidays", json!({"region":"england-and-wales"})).await?;
    Ok(())
}

async fn part_shifts(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "work_center_shifts").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let bench = k.id("work_centers", "BENCH")?;
        for day in 1..=5 {
            mk(c, ctx, "work_center_shifts", json!({"work_center_id":bench,"name":"Day","weekday":day,"hours":"8"})).await?;
        }
    Ok(())
}

async fn part_forecasts(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "demand_forecasts").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let cab = k.id("items", "FG-CAB")?;
        for (ahead, qty) in [(1, "40"), (2, "45"), (3, "52")] {
            mk(c, ctx, "demand_forecasts", json!({"item_id":cab,"month":month_start(today, -ahead),"qty":qty})).await?;
        }
    Ok(())
}

async fn part_engineering_change(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "engineering_changes").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let ec = mk(c, ctx, "engineering_changes", json!({"bom_id":k.id("boms", "BOM-TBL")?,"reason":"A thicker top takes more oil","lines":[
            {"item_id":k.id("items", "RM-OAK")?,"qty":"14"},{"item_id":k.id("items", "RM-OIL")?,"qty":"0.6"}]})).await?;
        act(c, ctx, "engineering_changes", ec, "approve", Value::Null).await?;
    Ok(())
}

async fn part_shop_floor(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "shop_floor_logs").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let order: Uuid = sqlx::query_scalar("select id from production_orders where status = 'draft' order by date limit 1").fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("needs an open production order".into()))?;
        mk(c, ctx, "shop_floor_logs", json!({"order_id":order,"work_center_id":k.id("work_centers", "BENCH")?,"employee_id":k.id("employees", "E-02")?,"notes":"Cutting the carcasses"})).await?;
    Ok(())
}

async fn part_taking_apart(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "disassemblies").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let d = mk(c, ctx, "disassemblies", json!({"bom_id":k.id("boms", "BOM-CAB")?,"warehouse_id":main,"qty":"1","notes":"Showroom sample with a split side, parts back to stock"})).await?;
        act(c, ctx, "disassemblies", d, "release", Value::Null).await?;
    Ok(())
}

async fn part_stock_adjustment(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "stock_docs").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let reason = k.id("reason_codes", "DMG")?;
        let d = mk(c, ctx, "stock_docs", json!({"type":"issue","warehouse_id":main,"reason_code_id":reason,"notes":"Two boards split in the drying rack","lines":[{"item_id":k.id("items", "RM-OAK")?,"qty":"2"}]})).await?;
        act(c, ctx, "stock_docs", d, "release", Value::Null).await?;
    Ok(())
}

async fn part_stock_count(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "stock_counts").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let count = mk(c, ctx, "stock_counts", json!({"warehouse_id":main,"notes":"Monthly count of timber and finishes","lines":[{"item_id":k.id("items", "RM-OAK")?},{"item_id":k.id("items", "RM-OIL")?}]})).await?;
        act(c, ctx, "stock_counts", count, "start", Value::Null).await?;
        // One tin of oil fewer on the shelf than the books say; the oak is right.
        sqlx::query("update stock_count_lines l set counted = greatest(coalesce(l.expected, 0) - case when i.sku = 'RM-OIL' then 1 else 0 end, 0) from items i where i.id = l.item_id and l.count_id = $1").bind(count).execute(&mut *c).await?;
        act(c, ctx, "stock_counts", count, "release", Value::Null).await?;
    Ok(())
}

async fn part_transfer(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "transfer_orders").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let show = match k.id("warehouses", "SHOW") {
            Ok(w) => w,
            Err(_) => mk(c, ctx, "warehouses", json!({"code":"SHOW","name":"Bristol showroom"})).await?,
        };
        let t = mk(c, ctx, "transfer_orders", json!({"from_warehouse_id":main,"to_warehouse_id":show,"date":today - Duration::days(6),"notes":"Display pieces","lines":[{"item_id":k.id("items", "FG-CAB")?,"qty":"2"}]})).await?;
        act(c, ctx, "transfer_orders", t, "ship", Value::Null).await?;
        act(c, ctx, "transfer_orders", t, "receive", json!({"date":today - Duration::days(4)})).await?;
        let t2 = mk(c, ctx, "transfer_orders", json!({"from_warehouse_id":main,"to_warehouse_id":show,"notes":"Table for the window","lines":[{"item_id":k.id("items", "FG-TBL")?,"qty":"1"}]})).await?;
        act(c, ctx, "transfer_orders", t2, "ship", Value::Null).await?;
    Ok(())
}

async fn part_pick_wave(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "pick_waves").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        // A wave gathers shipments waiting to be picked, so the open lobby order gets one.
        let waiting: bool = sqlx::query_scalar("select exists(select 1 from shipments where warehouse_id = $1 and status = 'draft' and wave_id is null)").bind(main).fetch_one(&mut *c).await?;
        if !waiting {
            let order: Uuid = sqlx::query_scalar("select id from sales_orders where status = 'open' and warehouse_id = $1 order by date desc limit 1").bind(main).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("needs an open sales order".into()))?;
            act(c, ctx, "sales_orders", order, "create_shipment", Value::Null).await?;
        }
        coll(c, ctx, "pick_waves", "create", json!({"warehouse_id":main,"date":today})).await?;
    Ok(())
}

async fn part_landed_cost(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "landed_costs").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let receipt: Uuid = sqlx::query_scalar("select id from receipts where status = 'released' order by date desc limit 1").fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("needs a receipt".into()))?;
        let lc = mk(c, ctx, "landed_costs", json!({"receipt_id":receipt,"description":"Haulage from the timber yard","amount":"120","method":"value"})).await?;
        act(c, ctx, "landed_costs", lc, "release", Value::Null).await?;
    Ok(())
}

async fn part_customer_return(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "customer_returns").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let r = mk(c, ctx, "customer_returns", json!({"party_id":k.id("customers", "C-ALD")?,"warehouse_id":main,"reason":"Wrong size ordered","lines":[{"item_id":k.id("items", "FG-CAB")?,"qty":"1","unit_price":"385","tax_code_id":std}]})).await?;
        act(c, ctx, "customer_returns", r, "release", Value::Null).await?;
        let credit = redirect_id(act(c, ctx, "customer_returns", r, "create_credit", Value::Null).await?);
        act(c, ctx, "ar_invoices", credit, "release", Value::Null).await?;
    Ok(())
}

async fn part_vendor_return(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "vendor_returns").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let r = mk(c, ctx, "vendor_returns", json!({"party_id":k.id("vendors", "V-OAK")?,"warehouse_id":main,"reason":"Hinges with a stiff action","lines":[{"item_id":k.id("items", "RM-HNG")?,"qty":"10","unit_price":"3.20","tax_code_id":std}]})).await?;
        act(c, ctx, "vendor_returns", r, "release", Value::Null).await?;
        let credit = redirect_id(act(c, ctx, "vendor_returns", r, "create_credit", Value::Null).await?);
        act(c, ctx, "ap_bills", credit, "release", Value::Null).await?;
    Ok(())
}

async fn part_requisitions(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "requisitions").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let ana = k.id("employees", "E-01")?;
        let r = mk(c, ctx, "requisitions", json!({"requested_by":ana,"needed_by":today + Duration::days(10),"notes":"For the chapel job","lines":[{"item_id":k.id("items", "RM-OIL")?,"qty":"6","unit_price":"24","vendor_id":k.id("vendors", "V-FIN")?}]})).await?;
        act(c, ctx, "requisitions", r, "approve", Value::Null).await?;
        act(c, ctx, "requisitions", r, "create_orders", Value::Null).await?;
        mk(c, ctx, "requisitions", json!({"requested_by":k.id("employees", "E-02")?,"needed_by":today + Duration::days(21),"lines":[{"item_id":k.id("items", "RM-HNG")?,"qty":"200","vendor_id":k.id("vendors", "V-FIX")?}]})).await?;
    Ok(())
}

async fn part_blanket_orders(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "blanket_orders").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let s = mk(c, ctx, "blanket_sales", json!({"party_id":k.id("customers", "C-DUN")?,"valid_to":today + Duration::days(180),"notes":"Cabinets for the year's kitchen fits","lines":[{"item_id":k.id("items", "FG-CAB")?,"qty":"60","unit_price":"360"}]})).await?;
        act(c, ctx, "blanket_sales", s, "activate", Value::Null).await?;
        let p = mk(c, ctx, "blanket_purchases", json!({"party_id":k.id("vendors", "V-OAK")?,"valid_to":today + Duration::days(365),"lines":[{"item_id":k.id("items", "RM-OAK")?,"qty":"2400","unit_price":"17.60"}]})).await?;
        act(c, ctx, "blanket_purchases", p, "activate", Value::Null).await?;
    Ok(())
}

async fn part_bank_transfer(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "bank_transfers").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let t = mk(c, ctx, "bank_transfers", json!({"from_bank_account_id":k.id("bank_accounts", "CUR")?,"to_bank_account_id":k.id("bank_accounts", "TILL")?,"date":today - Duration::days(7),"amount":"150","reference":"Till float"})).await?;
        act(c, ctx, "bank_transfers", t, "release", Value::Null).await?;
    Ok(())
}

async fn part_bank_statement(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "bank_statement_lines").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let bank = k.id("bank_accounts", "CUR")?;
        let gl = sqlx::query_scalar::<_, Uuid>("select account_id from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
        // The last fortnight on the bank's ledger, as the bank would send it, and one charge nobody has booked.
        let rows = sqlx::query("select j.date, j.description, l.debit - l.credit as amount from journal_lines l join journals j on j.id = l.journal_id where l.account_id = $1 and j.date >= $2 and j.status = 'posted' order by j.date, j.number")
            .bind(gl)
            .bind(today - Duration::days(14))
            .fetch_all(&mut *c)
            .await?;
        let mut csv = String::from("date,description,amount\n");
        for r in rows {
            let desc: Option<String> = r.get("description");
            csv.push_str(&format!("{},{},{}\n", r.get::<NaiveDate, _>("date"), desc.unwrap_or_default().replace(',', " "), r.get::<Decimal, _>("amount")));
        }
        csv.push_str(&format!("{},Monthly BANK CHARGE,-12.50\n", today - Duration::days(1)));
        coll(c, ctx, "bank_statement_lines", "import_statement", json!({"bank_account_id":bank,"csv":csv})).await?;
        coll(c, ctx, "bank_statement_lines", "auto_match", json!({"bank_account_id":bank})).await?;
    Ok(())
}

async fn part_allocations(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "allocation_rules").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        // The workshop's share of the rent is a cost of making; the showroom keeps the rest as its own rent.
        let showroom = match k.a("6110") {
            Ok(a) => a,
            Err(_) => mk(c, ctx, "accounts", json!({"code":"6110","name":"Rent, showroom","type":"expense"})).await?,
        };
        let rule = mk(c, ctx, "allocation_rules", json!({"code":"RENT","name":"Rent shared by floor area","source_account_id":k.a("6100")?,"lines":[
            {"target_account_id":k.a("5000")?,"cost_center_id":k.id("cost_centers", "WKS")?,"percent":"70"},
            {"target_account_id":showroom,"cost_center_id":k.id("cost_centers", "SHW")?,"percent":"30"}]})).await?;
        act(c, ctx, "allocation_rules", rule, "run", json!({"from":month_start(today, 1),"to":month_start(today, 0) - Duration::days(1)})).await?;
    Ok(())
}

async fn part_ledger_adjustment(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "ledger_adjustments").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let adj = mk(c, ctx, "ledger_adjustments", json!({"ledger_id":k.id("ledgers", "MGMT")?,"date":month_start(today, 0) - Duration::days(1),"description":"Bonus accrued for the management view","lines":[
            {"account_id":k.a("6000")?,"debit":"1500","description":"Year-end bonus, a twelfth"},{"account_id":k.a("2200")?,"credit":"1500"}]})).await?;
        act(c, ctx, "ledger_adjustments", adj, "post", Value::Null).await?;
    Ok(())
}

async fn part_revaluation(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "fx_revaluations").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "exchange_rates", json!({"currency":"EUR","rate_date":today,"rate":"0.88"})).await?;
        coll(c, ctx, "fx_revaluations", "run", json!({"date":today})).await?;
    Ok(())
}

async fn part_deferrals(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "deferrals").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let inv = mk(c, ctx, "ar_invoices", json!({"party_id":k.id("customers", "C-CRN")?,"date":month_start(today, 2),"reference":"Care plan, paid for the year","lines":[
            {"item_id":k.id("items", "SV-CARE")?,"description":"Furniture care for twelve months","qty":"1","unit_price":"720","defer_months":12,"defer_start":month_start(today, 2)}]})).await?;
        act(c, ctx, "ar_invoices", inv, "release", Value::Null).await?;
        coll(c, ctx, "deferrals", "recognize", json!({"through":today})).await?;
    Ok(())
}

async fn part_tax_zones(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "tax_zones").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let zone = mk(c, ctx, "tax_zones", json!({"code":"ABROAD","name":"Customers abroad","lines":[{"category":"","tax_code_id":k.id("tax_codes", "ZERO")?}]})).await?;
        sqlx::query("update business_accounts set tax_zone_id = $1 where code = 'C-FJD'").bind(zone).execute(&mut *c).await?;
    Ok(())
}

async fn part_commission(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "commission_entries").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let ana = k.id("employees", "E-01")?;
        sqlx::query("update business_accounts set salesperson_id = $1 where code = 'C-BRK'").bind(ana).execute(&mut *c).await?;
        let inv = mk(c, ctx, "ar_invoices", json!({"party_id":k.id("customers", "C-BRK")?,"salesperson_id":ana,"date":today - Duration::days(5),"reference":"Lobby survey","lines":[{"item_id":k.id("items", "SV-FIT")?,"qty":"2"}]})).await?;
        act(c, ctx, "ar_invoices", inv, "release", Value::Null).await?;
    Ok(())
}

async fn part_reminders(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "dunning_letters").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        coll(c, ctx, "dunning_letters", "run", json!({"date":today})).await?;
    Ok(())
}

async fn part_payment_run(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "payment_runs").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        coll(c, ctx, "payment_runs", "propose", json!({"bank_account_id":k.id("bank_accounts", "CUR")?,"date":today,"through":today + Duration::days(30)})).await?;
    Ok(())
}

async fn part_write_off(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "invoice_adjustments").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let walk_in = k.id("customers", "C-WLK")?;
        let inv = mk(c, ctx, "ar_invoices", json!({"party_id":walk_in,"date":today - Duration::days(120),"reference":"Offcuts, never paid","lines":[{"description":"Oak offcuts","qty":"1","unit_price":"20","account_id":k.a("4000")?,"tax_code_id":std}]})).await?;
        act(c, ctx, "ar_invoices", inv, "release", Value::Null).await?;
        let total = total_of(c, inv).await?;
        act(c, ctx, "ar_invoices", inv, "write_off", json!({"amount":total,"date":today,"reason_code_id":k.id("reason_codes", "BAD")?})).await?;
    Ok(())
}

async fn part_refund(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "credit_refunds").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let credit = mk(c, ctx, "ar_invoices", json!({"doc_type":"credit","party_id":k.id("customers", "C-ELM")?,"date":today - Duration::days(3),"reason_code_id":k.id("reason_codes", "GWL")?,"reference":"Late delivery",
            "lines":[{"description":"Goodwill for a late delivery","qty":"1","unit_price":"50","account_id":k.a("4000")?,"tax_code_id":std}]})).await?;
        act(c, ctx, "ar_invoices", credit, "release", Value::Null).await?;
        let total = total_of(c, credit).await?;
        act(c, ctx, "ar_invoices", credit, "refund", json!({"bank_account_id":k.id("bank_accounts", "CUR")?,"amount":total,"date":today - Duration::days(2)})).await?;
    Ok(())
}

async fn part_contract_usage(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "contract_usage").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let contract: Uuid = sqlx::query_scalar("select id from contracts where status = 'active' order by start_date limit 1").fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("needs an active contract".into()))?;
        // The care plan includes one call-out a month; more are charged.
        sqlx::query("update contract_lines set usage_price = 45, included_usage = 1 where contract_id = $1").bind(contract).execute(&mut *c).await?;
        mk(c, ctx, "contract_usage", json!({"contract_id":contract,"item_id":k.id("items", "SV-CARE")?,"date":today - Duration::days(4),"qty":"2","notes":"Two call-outs to re-oil desks"})).await?;
    Ok(())
}

async fn part_configurator_rules(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "configurator_rules").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "configurator_rules", json!({"configurator_id":k.id("configurators", "CAB-CFG")?,"if_feature":"Doors","if_choice":"Double","rule":"requires","then_feature":"Finish","then_choice":"Dark oil"})).await?;
    Ok(())
}

async fn part_till(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "pos_sessions").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let session = mk(c, ctx, "pos_sessions", json!({"register_id":k.id("pos_registers", "SHOP")?,"opening_float":"100"})).await?;
        let cab = k.id("items", "FG-CAB")?;
        let sale = |cash: Decimal, card: Decimal, preview: bool| -> Result<crate::pos::Sale> {
            serde_json::from_value(json!({"session_id":session,"lines":[{"item_id":cab,"qty":"1"}],"cash":cash,"card":card,"preview":preview})).map_err(|e| AppError::Rule(e.to_string()))
        };
        // The till's preview works the total out for real, so it runs inside a savepoint that is then undone.
        sqlx::query("savepoint till_preview").execute(&mut *c).await?;
        let total: Decimal = serde_json::from_value(crate::pos::sell(c, ctx, &sale(Decimal::ZERO, Decimal::ZERO, true)?).await?["total"].clone()).map_err(|e| AppError::Rule(e.to_string()))?;
        sqlx::query("rollback to savepoint till_preview").execute(&mut *c).await?;
        crate::pos::sell(c, ctx, &sale(Decimal::ZERO, total, false)?).await?;
    // End of the day: the drawer is counted and holds its float, as the sale was paid by card.
    act(c, ctx, "pos_sessions", session, "close", json!({"counted":"100"})).await?;
    Ok(())
}

async fn part_email_templates(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "email_templates").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "email_templates", json!({"name":"Invoice","resource":"ar_invoices","task":"invoices","subject":"Invoice {{number}} from {{company}}",
            "body":"<p>Dear {{customer.name}},</p><p>Here is invoice <strong>{{number}}</strong> for <strong>{{currency}} {{total}}</strong>, due by {{due_date}}.</p><ul><li>Pay by bank transfer, quoting {{number}}</li><li>Questions? Just reply to this email.</li></ul><p>Thank you,<br>{{company}}</p>"})).await?;
        mk(c, ctx, "email_templates", json!({"name":"Gentle reminder","resource":"ar_invoices","task":"reminders","format":"plain","is_default":false,"subject":"Reminder: invoice {{number}}",
            "body":"Dear {{customer.name}},\n\nInvoice {{number}} for {{currency}} {{total}} was due on {{due_date}} and {{open_balance}} is still open. If it is already on its way, thank you.\n\n{{company}}"})).await?;
        mk(c, ctx, "email_templates", json!({"name":"Quotation","resource":"sales_quotes","task":"sales","subject":"Your quotation {{number}}",
            "body":"<p>Dear {{customer.name}},</p><p>Thank you for asking. Your quotation <strong>{{number}}</strong> is attached and holds until {{valid_until}}.</p><p>{{company}}</p>"})).await?;
    Ok(())
}

async fn part_triggers(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "automation_rules").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "automation_rules", json!({"name":"Large invoice check","resource":"ar_invoices","action":"release","field":"total","op":"gt","value":"10000","effect":"task","message":"Call to confirm a large invoice"})).await?;
        mk(c, ctx, "automation_rules", json!({"name":"No big credit limits","resource":"customers","action":"changed:credit_limit","field":"credit_limit","op":"gt","value":"100000","effect":"block","message":"Limits over 100,000 need the finance director."})).await?;
    Ok(())
}

async fn part_schedules(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "automation_schedules").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let monday = today + Duration::days(7 - i64::from(today.weekday().num_days_from_monday()));
        let morning = monday.and_hms_opt(7, 0, 0).expect("valid").and_utc();
        mk(c, ctx, "automation_schedules", json!({"name":"Monday reminders","what":"action","action_key":"dunning_letters.run","frequency":"weekly","next_run_at":morning})).await?;
        mk(c, ctx, "automation_schedules", json!({"name":"Depreciation at month end","what":"action","action_key":"assets.depreciate","frequency":"monthly","next_run_at":(month_start(today, -1) - Duration::days(1)).and_hms_opt(22, 0, 0).expect("valid").and_utc()})).await?;
    Ok(())
}

async fn part_workflows(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "workflows").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let wf = mk(c, ctx, "workflows", json!({"name":"Joinery progress","resource":"sales_orders","lines":[{"name":"Received"},{"name":"In the workshop"},{"name":"Ready to fit"},{"name":"Fitted"}]})).await?;
        let states: Vec<Uuid> = sqlx::query_scalar("select id from workflow_states where workflow_id = $1 order by line_no").bind(wf).fetch_all(&mut *c).await?;
        for (pair, label) in states.windows(2).zip(["Start making", "Finished in the workshop", "Fitted on site"]) {
            mk(c, ctx, "workflow_transitions", json!({"workflow_id":wf,"from_state":pair[0],"to_state":pair[1],"label":label})).await?;
        }
    Ok(())
}

async fn part_data_export(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "data_exports").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "data_exports", json!({"name":"Sales by month for the accountant","source_kind":"saved","saved_report_id":k.id("custom_reports", "Sales by month")?,"format":"xlsx","destination":"download"})).await?;
    Ok(())
}

async fn part_dashboard(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "dashboards").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let report = k.id("custom_reports", "Sales by month")?;
        mk(c, ctx, "dashboards", json!({"name":"Sales at a glance","widgets":[{"kind":"chart","report_id":report,"title":"Sales by month","width":"half"},{"kind":"table","report_id":report,"title":"Each month","rows":12,"width":"half"}]})).await?;
    Ok(())
}

async fn part_asset_books(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "asset_book_classes").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "asset_book_classes", json!({"book_id":k.id("asset_books", "TAX")?,"class_id":k.id("asset_classes", "EQP")?,"method":"reducing_balance","annual_rate":"18"})).await?;
    Ok(())
}

async fn part_assignment(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "assignment_rules").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "assignment_rules", json!({"resource":"cases","priority":10,"lines":[{"employee_id":k.id("employees", "E-01")?},{"employee_id":k.id("employees", "E-02")?}]})).await?;
    Ok(())
}

async fn part_printing(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "print_agents").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        coll(c, ctx, "print_agents", "add", json!({"name":"Despatch PC"})).await?;
        let agent: Uuid = sqlx::query_scalar("select id from print_agents order by name limit 1").fetch_one(&mut *c).await?;
        let printer = mk(c, ctx, "printers", json!({"name":"Despatch printer","agent_id":agent,"device_name":"despatch"})).await?;
        // Off until the agent is installed, so orders don't queue up for a printer nobody has connected.
        mk(c, ctx, "print_rules", json!({"print_when":"order_pick_list","warehouse_id":main,"printer_id":printer,"active":false})).await?;
        let inv: Uuid = sqlx::query_scalar("select id from invoices where side = 'ar' and status = 'released' and doc_type = 'invoice' order by date desc limit 1").fetch_one(&mut *c).await?;
        act(c, ctx, "ar_invoices", inv, "send_to_printer", json!({"printer_id":printer,"copies":1})).await?;
    Ok(())
}

async fn part_edi(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "edi_partners").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        mk(c, ctx, "edi_partners", json!({"customer_id":k.id("customers", "C-ALD")?,"standard":"x12","partner_code":"ALDERST","our_code":"HARBVALE","warehouse_id":main,"transport":"manual"})).await?;
        // Their purchase order arrives as an X12 850: it becomes a sales order, and a 997 goes back.
        let (short, long) = (today.format("%y%m%d"), today.format("%Y%m%d"));
        let order = format!("ISA*00*          *00*          *ZZ*ALDERST        *ZZ*HARBVALE       *{short}*0900*U*00401*000000101*0*P*>~GS*PO*ALDERST*HARBVALE*{long}*0900*101*X*004010~ST*850*0001~BEG*00*SA*AS-5521**{long}~PO1*1*3*EA*385**VP*FG-CAB~CTT*1~SE*5*0001~GE*1*101~IEA*1*000000101~");
        let said = crate::edi::receive(c, ctx, &order).await?;
        if !said.starts_with("Created 1") {
            return Err(AppError::Rule(format!("the partner's order was not taken: {said}")));
        }
    Ok(())
}

async fn part_pension_letters(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "pension_letters").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        // Auto-enrolment goes by age, so the demo's staff get the dates of birth any payroll record has.
        for (code, born, ni) in [("E-01", "1988-03-14", "QQ123456C"), ("E-02", "1995-07-02", "QQ654321A")] {
            sqlx::query("update employees set date_of_birth = coalesce(date_of_birth, $2::date), tax_reference = coalesce(tax_reference, $3) where code = $1").bind(code).bind(born).bind(ni).execute(&mut *c).await?;
        }
        coll(c, ctx, "pension_letters", "enrol_due", json!({"date":today})).await?;
    Ok(())
}

async fn part_approvals(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "approval_rules").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        let admin = k.id("roles", "Administrator")?;
        // High enough that everyday orders go straight through, and one large order waiting for a second person.
        mk(c, ctx, "approval_rules", json!({"resource":"purchase_orders","min_amount":"25000","role_id":admin})).await?;
        let po = mk(c, ctx, "purchase_orders", json!({"party_id":k.id("vendors", "V-OAK")?,"warehouse_id":main,"reference":"Year's oak in one load","lines":[{"item_id":k.id("items", "RM-OAK")?,"qty":"1500","unit_price":"17.60"}]})).await?;
        // Pressing Approve under a rule raises the request and leaves the order waiting, as the button does.
        let res = crate::meta::find("purchase_orders").expect("defined");
        let row = crate::crud::read_row(c, res, po).await?;
        crate::processes::gate(c, ctx, res, po, "approve", &row).await?.ok_or_else(|| AppError::Rule("the approval rule did not apply".into()))?;
        let members: Vec<Uuid> = sqlx::query_scalar("select id from memberships where active order by created_at limit 2").fetch_all(&mut *c).await?;
        if members.len() == 2 && empty(c, "approval_delegates").await? {
            mk(c, ctx, "approval_delegates", json!({"from_membership_id":members[0],"to_membership_id":members[1],"from_date":today + Duration::days(20),"to_date":today + Duration::days(24)})).await?;
        }
    Ok(())
}

async fn part_tax_return(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "tax_returns").await? {
        return Ok(());
    }
    #[allow(unused_variables)]
    let (today, main, std) = (k.today, k.id("warehouses", "MAIN")?, k.id("tax_codes", "STD")?);
        // The last full quarter.
        let q0 = month_start(today, (today.month0() % 3) as i32 + 3);
        let to = month_start(today, (today.month0() % 3) as i32) - Duration::days(1);
        let r = mk(c, ctx, "tax_returns", json!({"from_date":q0,"to_date":to})).await?;
        act(c, ctx, "tax_returns", r, "calculate", Value::Null).await?;
    Ok(())
}

/// A sole trader's quarterly update to HMRC, worked out to date but not sent: a demo has no HMRC connection.
async fn part_income_tax_update(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "income_tax_updates").await? {
        return Ok(());
    }
    // The latest quarter to have ended.
    let mut end = k.today;
    while !crate::income_tax::is_quarter_end(end) {
        end -= Duration::days(1);
    }
    let r = mk(c, ctx, "income_tax_updates", json!({"period_end": end})).await?;
    act(c, ctx, "income_tax_updates", r, "calculate", Value::Null).await?;
    Ok(())
}

async fn part_vendor_statement(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "vendor_statements").await? {
        return Ok(());
    }
    let today = k.today;
    // The landlord's statement: this month's rent as billed, and a charge that never arrived as a bill.
    mk(c, ctx, "vendor_statements", json!({"party_id":k.id("vendors", "V-RNT")?,"date":today,"closing_balance":"3350","lines":[
        {"reference":format!("Rent {}", month_start(today, 0).format("%b %Y")),"date":month_start(today, 0),"amount":"3200"},
        {"reference":"Service charge Q4","date":today,"amount":"150"}]})).await?;
    Ok(())
}

async fn part_contract_bill(c: &mut PgConnection, ctx: &Ctx, _k: &Known) -> Result<()> {
    if !empty(c, "contract_bills").await? {
        return Ok(());
    }
    let contract: Uuid = sqlx::query_scalar("select id from contracts where status = 'active' order by start_date limit 1").fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("needs an active contract".into()))?;
    act(c, ctx, "contracts", contract, "bill_now", Value::Null).await?;
    Ok(())
}

async fn part_kit(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "kit_components").await? {
        return Ok(());
    }
    mk(c, ctx, "items", json!({"sku":"KIT-FIX","name":"Cabinet fixing kit","type":"kit","sale_price":"18","tax_code_id":k.id("tax_codes", "STD")?,"lines":[
        {"component_id":k.id("items", "RM-HNG")?,"qty":"4"},{"component_id":k.id("items", "RM-OIL")?,"qty":"0.1"}]})).await?;
    Ok(())
}

async fn part_interest(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "invoice_interest").await? {
        return Ok(());
    }
    // Customers with something overdue agreed to interest on late payment, at 8% a year.
    sqlx::query("update business_accounts b set charge_interest = true where b.is_customer and exists (select 1 from invoices i where i.party_id = b.id and i.side = 'ar' and i.status = 'released' and i.open_balance > 0 and i.due_date < $1)").bind(k.today).execute(&mut *c).await?;
    coll(c, ctx, "ar_invoices", "charge_interest", json!({"date":k.today,"annual_percent":"8"})).await?;
    Ok(())
}

async fn part_notes(c: &mut PgConnection, ctx: &Ctx, k: &Known) -> Result<()> {
    if !empty(c, "notes").await? {
        return Ok(());
    }
    for (entity, id, body) in [
        ("customers", k.id("customers", "C-BRK")?, "Deliveries to the hotels go in by the service yard before 10am."),
        ("vendors", k.id("vendors", "V-OAK")?, "Ask for kiln-dried stock: the last air-dried batch moved."),
        ("items", k.id("items", "FG-CAB")?, "Showroom sample has a split side panel; sell as seen."),
    ] {
        sqlx::query("insert into notes (entity, entity_id, body, author) values ($1,$2,$3,$4)").bind(entity).bind(id).bind(body).bind(&ctx.user_name).execute(&mut *c).await?;
    }
    Ok(())
}

async fn part_workflow_move(c: &mut PgConnection, ctx: &Ctx, _k: &Known) -> Result<()> {
    if !empty(c, "workflow_positions").await? {
        return Ok(());
    }
    // The newest open order has moved on to the workshop, as the Start making button records it.
    let Some(order) = sqlx::query_scalar::<_, Uuid>("select id from sales_orders where status = 'open' order by date desc limit 1").fetch_optional(&mut *c).await? else { return Ok(()) };
    let stages: Vec<(Uuid, String)> = sqlx::query_as("select s.id, s.name from workflow_states s join workflows w on w.id = s.workflow_id where w.resource = 'sales_orders' and w.active order by s.line_no").fetch_all(&mut *c).await?;
    if stages.len() < 2 {
        return Ok(());
    }
    sqlx::query("insert into workflow_positions (resource, record_id, state_id) values ('sales_orders', $1, $2)").bind(order).bind(stages[1].0).execute(&mut *c).await?;
    sqlx::query("insert into workflow_history (resource, record_id, from_name, to_name, who, note) values ('sales_orders',$1,$2,$3,$4,$5)")
        .bind(order)
        .bind(&stages[0].1)
        .bind(&stages[1].1)
        .bind(&ctx.user_name)
        .bind("Carcasses cut, doors next")
        .execute(&mut *c)
        .await?;
    Ok(())
}
