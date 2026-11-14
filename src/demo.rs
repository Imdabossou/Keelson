//! A believable sample company with a year of history, for trying the product and for screenshots.
//! Every record goes through the same code paths as real use, so the demo also proves the books balance.
use crate::actions;
use sqlx::AssertSqlSafe;
use crate::auth::{self, Signup};
use crate::crud;
use crate::ctx::Ctx;
use crate::db;
use crate::error::Result;
use crate::meta;
use crate::AppState;
use chrono::{Datelike, Duration, NaiveDate};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) async fn mk(c: &mut PgConnection, ctx: &Ctx, res: &str, v: Value) -> Result<Uuid> {
    let Value::Object(m) = v else { unreachable!("demo data is always an object") };
    let m: Map<String, Value> = m;
    crud::create_record(c, ctx, meta::find(res).expect("defined"), m).await
}

pub(crate) async fn act(c: &mut PgConnection, ctx: &Ctx, res: &str, id: Uuid, action: &str, p: Value) -> Result<Option<Value>> {
    actions::dispatch(c, ctx, meta::find(res).expect("defined"), id, action, &p).await
}

pub(crate) fn redirect_id(v: Option<Value>) -> Uuid {
    v.and_then(|x| x["id"].as_str().and_then(|s| Uuid::parse_str(s).ok())).expect("action creates a document")
}

async fn id_of(c: &mut PgConnection, table: &str, col: &str, v: &str) -> Result<Uuid> {
    Ok(sqlx::query_scalar(AssertSqlSafe(format!("select id from {table} where {col} = $1"))).bind(v).fetch_one(&mut *c).await?)
}

async fn set_date(c: &mut PgConnection, table: &str, id: Uuid, d: NaiveDate) -> Result<()> {
    sqlx::query(AssertSqlSafe(format!("update {table} set date = $2 where id = $1"))).bind(id).bind(d).execute(&mut *c).await?;
    Ok(())
}

pub async fn seed(state: &AppState, email: &str, password: &str) -> Result<()> {
    let (user, tenant) = auth::create_account(
        state,
        Signup { name: "Demo Owner".into(), email: email.into(), password: password.into(), company: "Harbour & Vale Joinery Ltd".into(), base_currency: Some("GBP".into()) },
    )
    .await?;
    let ctx = Ctx { user_id: user, user_name: "Demo Owner".into(), tenant_id: tenant, base_currency: "GBP".into(), base_dp: 2, perms: vec!["*".into()], read_only: false, party_id: None, sso_locked: false, idle_minutes: None, allowed_ips: vec![], branches: vec![] };
    let mut tx = db::tenant_tx(&state.pool, tenant, user).await?;
    let c: &mut PgConnection = &mut tx;
    let today = chrono::Local::now().date_naive();
    let accounts: std::collections::HashMap<String, Uuid> = sqlx::query_as::<_, (String, Uuid)>("select code, id from accounts").fetch_all(&mut *c).await?.into_iter().collect();
    let a = |code: &str| accounts[code];
    let a = |code: &str| a(code);
    let bank_gl = a("1000");
    let main = id_of(c, "warehouses", "code", "MAIN").await?;
    let std = id_of(c, "tax_codes", "code", "STD").await?;
    let net30 = id_of(c, "payment_terms", "code", "NET30").await?;
    let opening = today - Duration::days(370);

    let bank = mk(c, &ctx, "bank_accounts", json!({"code":"CUR","name":"Business current account","account_id":bank_gl,"currency":"GBP"})).await?;
    mk(c, &ctx, "exchange_rates", json!({"currency":"EUR","rate_date":opening,"rate":"0.86"})).await?;
    mk(c, &ctx, "exchange_rates", json!({"currency":"USD","rate_date":opening,"rate":"0.79"})).await?;
    let j = mk(c, &ctx, "journals", json!({"date":opening,"description":"Opening capital","lines":[
        {"account_id":bank_gl,"debit":"120000","credit":"0","description":"Capital introduced"},
        {"account_id":a("3000"),"debit":"0","credit":"120000","description":"Capital introduced"}]})).await?;
    act(c, &ctx, "journals", j, "post", Value::Null).await?;

    let customers = [
        ("C-ALD","Alder Street Interiors","hello@alderstreet.example",Some("GBP")),
        ("C-BRK","Brook & Tide Hotels","accounts@brooktide.example",Some("GBP")),
        ("C-CRN","Cornfield Schools Trust","finance@cornfield.example",Some("GBP")),
        ("C-DUN","Dunmore Kitchens","orders@dunmore.example",Some("GBP")),
        ("C-ELM","Elm Row Architects","studio@elmrow.example",Some("GBP")),
        ("C-FJD","Fjordhus Møbler","ordre@fjordhus.example",Some("EUR")),
    ];
    let mut cust = vec![];
    for (code,name,email,cur) in customers {
        cust.push((mk(c,&ctx,"customers",json!({"code":code,"name":name,"email":email,"currency":cur,"terms_id":net30,"tax_code_id":std,"credit_limit":"60000"})).await?, cur == Some("EUR")));
    }
    let mut vend = vec![];
    for (code,name,email) in [("V-OAK","Oakhanger Timber Merchants","sales@oakhanger.example"),("V-FIX","Fixings Direct","trade@fixingsdirect.example"),("V-FIN","Finish Works Coatings","orders@finishworks.example")] {
        vend.push(mk(c,&ctx,"vendors",json!({"code":code,"name":name,"email":email,"currency":"GBP","terms_id":net30,"tax_code_id":std})).await?);
    }
    let rent_vendor = mk(c,&ctx,"vendors",json!({"code":"V-RNT","name":"Quayside Estates","currency":"GBP","terms_id":net30})).await?;

    let oak = mk(c,&ctx,"items",json!({"sku":"RM-OAK","name":"Oak board, 2m","type":"stock","uom":"board","last_cost":"18","reorder_point":"80","tax_code_id":std})).await?;
    let hinge = mk(c,&ctx,"items",json!({"sku":"RM-HNG","name":"Soft-close hinge","type":"stock","uom":"each","last_cost":"3.2","reorder_point":"100","tax_code_id":std})).await?;
    let oil = mk(c,&ctx,"items",json!({"sku":"RM-OIL","name":"Hardwax oil, 1L","type":"stock","uom":"tin","last_cost":"24","reorder_point":"10","tax_code_id":std})).await?;
    let cabinet = mk(c,&ctx,"items",json!({"sku":"FG-CAB","name":"Oak wall cabinet","type":"stock","sale_price":"385","reorder_point":"5","tax_code_id":std})).await?;
    let table = mk(c,&ctx,"items",json!({"sku":"FG-TBL","name":"Refectory table","type":"stock","sale_price":"1250","reorder_point":"2","tax_code_id":std})).await?;
    let fitting = mk(c,&ctx,"items",json!({"sku":"SV-FIT","name":"Fitting service, per day","type":"service","uom":"day","sale_price":"420","tax_code_id":std})).await?;

    let bom_cab = mk(c,&ctx,"boms",json!({"code":"BOM-CAB","item_id":cabinet,"output_qty":"1","lines":[{"item_id":oak,"qty":"4"},{"item_id":hinge,"qty":"4"},{"item_id":oil,"qty":"0.25"}]})).await?;
    let bom_tbl = mk(c,&ctx,"boms",json!({"code":"BOM-TBL","item_id":table,"output_qty":"1","lines":[{"item_id":oak,"qty":"14"},{"item_id":oil,"qty":"0.5"}]})).await?;

    // A year of trading, oldest first, so stock is always there before it is used.
    for m in (0..12).rev() {
        let first = month_start(today, m);
        let d = |day: i64| (first + Duration::days(day)).min(today);
        // Buy materials, receive them and pay the bill.
        let po = mk(c,&ctx,"purchase_orders",json!({"party_id":vend[0],"date":d(1),"warehouse_id":main,"lines":[
            {"item_id":oak,"qty":"220","unit_price":"18"},{"item_id":hinge,"qty":"160","unit_price":"3.20"},{"item_id":oil,"qty":"12","unit_price":"24"}]})).await?;
        act(c,&ctx,"purchase_orders",po,"approve",Value::Null).await?;
        let rc = redirect_id(act(c,&ctx,"purchase_orders",po,"create_receipt",Value::Null).await?);
        set_date(c,"receipts",rc,d(3)).await?;
        act(c,&ctx,"receipts",rc,"release",Value::Null).await?;
        let bill = redirect_id(act(c,&ctx,"purchase_orders",po,"create_bill",Value::Null).await?);
        set_date(c,"invoices",bill,d(4)).await?;
        act(c,&ctx,"ap_bills",bill,"release",Value::Null).await?;
        if m > 0 {
            let total: rust_decimal::Decimal = sqlx::query_scalar("select total from invoices where id = $1").bind(bill).fetch_one(&mut *c).await?;
            let due = (d(4) + Duration::days(25)).min(today);
            let pay = mk(c,&ctx,"ap_payments",json!({"party_id":vend[0],"bank_account_id":bank,"date":due,"amount":total,"lines":[{"invoice_id":bill,"amount":total}]})).await?;
            act(c,&ctx,"ap_payments",pay,"release",Value::Null).await?;
        }
        // Make finished goods.
        for (bom,q) in [(bom_cab,"36"),(bom_tbl,"4")] {
            let mo = mk(c,&ctx,"production_orders",json!({"bom_id":bom,"qty":q,"warehouse_id":main,"date":d(5)})).await?;
            act(c,&ctx,"production_orders",mo,"complete",Value::Null).await?;
        }
        // Overheads.
        let rent = mk(c,&ctx,"ap_bills",json!({"party_id":rent_vendor,"date":d(0),"reference":format!("Rent {}", first.format("%b %Y")),"lines":[
            {"description":"Workshop rent","qty":"1","unit_price":"3200","account_id":a("6100")}]})).await?;
        act(c,&ctx,"ap_bills",rent,"release",Value::Null).await?;
        let rp = mk(c,&ctx,"ap_payments",json!({"party_id":rent_vendor,"bank_account_id":bank,"date":d(0),"amount":"3200","lines":[{"invoice_id":rent,"amount":"3200"}]})).await?;
        act(c,&ctx,"ap_payments",rp,"release",Value::Null).await?;
        let wage = mk(c,&ctx,"cash_txns",json!({"bank_account_id":bank,"date":d(26).min(today),"direction":"out","amount":"7800","account_id":a("6000"),"description":"Monthly payroll"})).await?;
        act(c,&ctx,"cash_txns",wage,"release",Value::Null).await?;
        // Sell, with a seasonal swing, to customers in turn.
        let season = [9,8,10,12,11,13,10,9,12,14,16,12][first.month0() as usize];
        for k in 0..3usize {
            let (party,eur) = cust[(m as usize + k) % cust.len()];
            if eur { continue; }
            let cabs = (season - k as i32 * 2).max(2);
            let so = mk(c,&ctx,"sales_orders",json!({"party_id":party,"date":d(7 + k as i64),"warehouse_id":main,"lines":[
                {"item_id":cabinet,"qty":cabs.to_string()},{"item_id":table,"qty":"1"},{"item_id":fitting,"qty":"2"}]})).await?;
            act(c,&ctx,"sales_orders",so,"confirm",Value::Null).await?;
            let sh = redirect_id(act(c,&ctx,"sales_orders",so,"create_shipment",Value::Null).await?);
            set_date(c,"shipments",sh,d(9 + k as i64).min(today)).await?;
            act(c,&ctx,"shipments",sh,"release",Value::Null).await?;
            let inv = redirect_id(act(c,&ctx,"sales_orders",so,"create_invoice",Value::Null).await?);
            set_date(c,"invoices",inv,d(9 + k as i64).min(today)).await?;
            act(c,&ctx,"ar_invoices",inv,"release",Value::Null).await?;
            // One old invoice stays unpaid, so the overdue views have something to show.
            if (m >= 2 && !(m == 3 && k == 1)) || (m == 1 && k == 0) {
                let total: rust_decimal::Decimal = sqlx::query_scalar("select total from invoices where id = $1").bind(inv).fetch_one(&mut *c).await?;
                let p = mk(c,&ctx,"ar_payments",json!({"party_id":party,"bank_account_id":bank,"date":(d(9 + k as i64) + Duration::days(28)).min(today),"amount":total,"lines":[{"invoice_id":inv,"amount":total}]})).await?;
                act(c,&ctx,"ar_payments",p,"release",Value::Null).await?;
            }
        }
    }

    // A foreign currency customer, still owing.
    let (fj,_) = cust[5];
    let so = mk(c,&ctx,"sales_orders",json!({"party_id":fj,"date":today - Duration::days(20),"warehouse_id":main,"reference":"FJ-2231","lines":[{"item_id":cabinet,"qty":"4","unit_price":"460"}]})).await?;
    act(c,&ctx,"sales_orders",so,"confirm",Value::Null).await?;
    let sh = redirect_id(act(c,&ctx,"sales_orders",so,"create_shipment",Value::Null).await?);
    set_date(c,"shipments",sh,today - Duration::days(18)).await?;
    act(c,&ctx,"shipments",sh,"release",Value::Null).await?;
    let inv = redirect_id(act(c,&ctx,"sales_orders",so,"create_invoice",Value::Null).await?);
    set_date(c,"invoices",inv,today - Duration::days(18)).await?;
    act(c,&ctx,"ar_invoices",inv,"release",Value::Null).await?;
    // Open orders waiting on the warehouse and vendor.
    let so = mk(c,&ctx,"sales_orders",json!({"party_id":cust[1].0,"date":today - Duration::days(3),"warehouse_id":main,"reference":"Lobby refit","lines":[{"item_id":cabinet,"qty":"6"},{"item_id":fitting,"qty":"3"}]})).await?;
    act(c,&ctx,"sales_orders",so,"confirm",Value::Null).await?;
    mk(c,&ctx,"sales_quotes",json!({"party_id":cust[3].0,"date":today - Duration::days(1),"valid_until":today + Duration::days(29),"warehouse_id":main,"lines":[{"item_id":table,"qty":"2"}]})).await?;
    let po = mk(c,&ctx,"purchase_orders",json!({"party_id":vend[1],"date":today - Duration::days(2),"warehouse_id":main,"lines":[{"item_id":hinge,"qty":"400","unit_price":"3.05"}]})).await?;
    act(c,&ctx,"purchase_orders",po,"approve",Value::Null).await?;

    // Fixed assets.
    let class = mk(c,&ctx,"asset_classes",json!({"code":"EQP","name":"Workshop equipment","method":"straight_line","useful_life_months":60,
        "asset_account_id":a("1500"),"accumulated_account_id":a("1510"),"expense_account_id":a("7000")})).await?;
    let buy = today - Duration::days(300);
    let spend = mk(c,&ctx,"cash_txns",json!({"bank_account_id":bank,"date":buy,"direction":"out","amount":"38000","account_id":a("1500"),"description":"CNC router and panel saw"})).await?;
    act(c,&ctx,"cash_txns",spend,"release",Value::Null).await?;
    mk(c,&ctx,"assets",json!({"code":"FA-001","name":"CNC router","class_id":class,"acquired_on":buy,"cost":"29000","salvage":"2000"})).await?;
    mk(c,&ctx,"assets",json!({"code":"FA-002","name":"Panel saw","class_id":class,"acquired_on":buy,"cost":"9000","salvage":"0"})).await?;
    let last_month_end = month_start(today, 0) - Duration::days(1);
    actions::depreciate(c, &ctx, last_month_end).await?;

    // Projects and time.
    let ann = mk(c,&ctx,"employees",json!({"code":"E-01","name":"Ana Teixeira","email":"ana@harbourvale.example","cost_rate":"24","bill_rate":"60"})).await?;
    let ben = mk(c,&ctx,"employees",json!({"code":"E-02","name":"Ben Okafor","email":"ben@harbourvale.example","cost_rate":"21","bill_rate":"52"})).await?;
    let proj = mk(c,&ctx,"projects",json!({"code":"P-CHAPEL","name":"Chapel library fit-out","customer_id":cust[2].0,"status":"active","start_date":today - Duration::days(60),"budget_hours":"320","budget_cost":"7600","budget_revenue":"18500"})).await?;
    let task = mk(c,&ctx,"project_tasks",json!({"project_id":proj,"code":"SURVEY","name":"Survey and drawings","budget_hours":"40"})).await?;
    let task2 = mk(c,&ctx,"project_tasks",json!({"project_id":proj,"code":"INSTALL","name":"Install shelving","budget_hours":"280"})).await?;
    for i in 0..14 {
        let (emp,t) = if i % 3 == 0 { (ann,task) } else { (ben,task2) };
        let te = mk(c,&ctx,"time_entries",json!({"employee_id":emp,"project_id":proj,"task_id":t,"date":today - Duration::days(50 - i * 3),"hours":"7.5","notes":"On site"})).await?;
        if i < 12 {
            act(c,&ctx,"time_entries",te,"release",Value::Null).await?;
        }
    }
    let inv = redirect_id(act(c,&ctx,"projects",proj,"bill_time",Value::Null).await?);
    act(c,&ctx,"ar_invoices",inv,"release",Value::Null).await?;

    // Payroll: the two employees on the UK rates, for the last three months of pay runs.
    actions::dispatch_collection(c, &ctx, "payroll_rates", "load_uk", &Value::Null).await?;
    sqlx::query("update employees set payroll_active = true, pay_basis = 'salary', annual_salary = 38500, tax_code = '1257L' where code = 'E-01'").execute(&mut *c).await?;
    sqlx::query("update employees set payroll_active = true, pay_basis = 'hourly', hourly_wage = 17.5, tax_code = '1257L' where code = 'E-02'").execute(&mut *c).await?;
    let april = if today.month() >= 4 { today.year() } else { today.year() - 1 };
    let tax_year = NaiveDate::from_ymd_opt(april, 4, 6).expect("valid");
    let this_period = ((today.year() - april) * 12 + today.month() as i32 - 4).max(0) + 1;
    for back in (1..=3).rev() {
        let period = this_period - back;
        if period < 1 {
            continue;
        }
        let run = mk(c, &ctx, "pay_runs", json!({"tax_year_start":tax_year,"period_no":period,"pay_date":month_start(today, back - 1) - Duration::days(4),"bank_account_id":bank})).await?;
        act(c, &ctx, "pay_runs", run, "calculate", Value::Null).await?;
        sqlx::query("update pay_run_lines set hours = 150 where run_id = $1").bind(run).execute(&mut *c).await?;
        act(c, &ctx, "pay_runs", run, "release", Value::Null).await?;
        act(c, &ctx, "pay_runs", run, "pay", Value::Null).await?;
    }

    // Manufacturing routings, so new orders carry labour and can be scheduled.
    let bench = mk(c, &ctx, "work_centers", json!({"code":"BENCH","name":"Joinery bench","labor_rate":"22","overhead_rate":"9"})).await?;
    let finish = mk(c, &ctx, "work_centers", json!({"code":"FINISH","name":"Finishing room","labor_rate":"18","overhead_rate":"6","hours_per_day":"6"})).await?;
    mk(c, &ctx, "routing_steps", json!({"bom_id":bom_cab,"seq":10,"work_center_id":bench,"description":"Cut and assemble","setup_hours":"0.5","run_hours_per_unit":"1.5"})).await?;
    mk(c, &ctx, "routing_steps", json!({"bom_id":bom_cab,"seq":20,"work_center_id":finish,"description":"Oil and finish","run_hours_per_unit":"0.5"})).await?;
    let planned = mk(c, &ctx, "production_orders", json!({"bom_id":bom_cab,"qty":"8","warehouse_id":main,"date":today})).await?;
    act(c, &ctx, "production_orders", planned, "schedule", json!({"start":today})).await?;

    // Field service.
    let boiler = mk(c, &ctx, "equipment", json!({"code":"EQ-101","name":"Library shelving, north wall","customer_id":cust[2].0,"serial_number":"HV-2291","warranty_until":today + Duration::days(200)})).await?;
    let job = mk(c, &ctx, "service_orders", json!({"party_id":cust[2].0,"equipment_id":boiler,"warehouse_id":main,"priority":"high","description":"Two shelves have dropped on their brackets","lines":[{"item_id":fitting,"qty":"1"}]})).await?;
    act(c, &ctx, "service_orders", job, "open", Value::Null).await?;
    let start = chrono::Utc::now() + Duration::days(2);
    // Other books to look at: a management ledger with an adjustment, and a tax view of the assets.
    mk(c, &ctx, "ledgers", json!({"code":"MGMT","name":"Management accounts"})).await?;
    mk(c, &ctx, "asset_books", json!({"code":"TAX","name":"Tax view"})).await?;
    mk(c, &ctx, "service_appointments", json!({"order_id":job,"employee_id":ben,"starts_at":start,"ends_at":start + Duration::hours(3),"notes":"Bring brackets"})).await?;

    sqlx::query("update tenants set doc_address = 'Unit 4, Quayside Works\nHarbour Road\nFalmouth TR11 2AB', doc_phone = '01326 555 014', doc_email = 'accounts@harbourvale.example', doc_tax_number = 'GB 123 4567 89', doc_bank_details = 'Bank transfer to Harbour & Vale Joinery Ltd, sort code 00-00-00, account 12345678. Please quote the invoice number.', doc_footer = 'Harbour & Vale Joinery Ltd. Registered in England and Wales, company number 01234567.' where id = $1").bind(tenant).execute(&mut *c).await?;
    // Everyday finance: a commission rate, an expense claim, a recurring bill and a report someone built.
    sqlx::query("update employees set commission_rate = 5 where code = 'E-01'").execute(&mut *c).await?;
    let claim = mk(c, &ctx, "expense_claims", json!({"employee_id":ann,"date":today,"notes":"Site visit","lines":[
        {"account_id":a("6400"),"description":"Train to Chapel library","amount":"64.50","tax_code_id":std,"project_id":proj},
        {"account_id":a("6400"),"description":"Parking","amount":"12"}]})).await?;
    act(c, &ctx, "expense_claims", claim, "release", Value::Null).await?;
    // A statement from the landlord to check: this month's rent as billed, and a charge that never arrived as a bill.
    mk(c, &ctx, "vendor_statements", json!({"party_id":rent_vendor,"date":today,"closing_balance":"3350","lines":[
        {"reference":format!("Rent {}", month_start(today, 0).format("%b %Y")),"date":month_start(today, 0),"amount":"3200"},
        {"reference":"Service charge Q4","date":today,"amount":"150"}]})).await?;
    let sub = mk(c, &ctx, "ap_bills", json!({"party_id":vend[2],"date":today,"reference":"Workshop software","lines":[{"description":"Workshop software","qty":"1","unit_price":"79","account_id":a("6300"),"tax_code_id":std}]})).await?;
    act(c, &ctx, "ap_bills", sub, "make_recurring", json!({"name":"Workshop software","frequency":"monthly","next_date":month_start(today, 0) + Duration::days(31),"auto_release":false})).await?;
    mk(c, &ctx, "bank_rules", json!({"match_text":"bank charge","account_id":a("6900"),"description":"Bank charges"})).await?;
    mk(c, &ctx, "custom_fields", json!({"resource":"customers","name":"sector","label":"Sector","kind":"enum","options":"Hospitality, Education, Residential, Commercial","show_in_list":true})).await?;
    mk(c, &ctx, "custom_reports", json!({"name":"Sales by month","dataset":"sales_invoices","definition":{"dataset":"sales_invoices","columns":[{"key":"month"},{"key":"net_base","agg":"sum"},{"key":"number","agg":"count"}],"filters":[]}})).await?;

    // Pipeline.
    for (name,company,email,status,source) in [("Priya Raman","Lantern Row Cafés","priya@lanternrow.example","new","Website"),("Tom Haig","Haig & Sons Builders","tom@haigbuild.example","contacted","Trade show"),("Marta Nowak","Nowak Dental","marta@nowakdental.example","qualified","Referral")] {
        mk(c,&ctx,"leads",json!({"name":name,"company":company,"email":email,"status":status,"source":source})).await?;
    }
    for (name,cu,stage,amount,prob,days) in [("Hotel lobby phase 2",1,"negotiation","42000",70,20),("School library shelving",2,"proposal","26500",50,45),("Showroom kitchens",3,"qualified","88000",30,90),("Boardroom table",4,"prospect","9500",10,120)] {
        mk(c,&ctx,"opportunities",json!({"name":name,"account_id":cust[cu].0,"stage":stage,"amount":amount,"probability":prob,"close_date":today + Duration::days(days)})).await?;
    }
    for (ty,subject,days,cu) in [("call","Chase overdue statement",1,0),("meeting","Site visit, hotel lobby",4,1),("task","Send revised drawings",6,4)] {
        mk(c,&ctx,"activities",json!({"type":ty,"subject":subject,"due_date":today + Duration::days(days),"account_id":cust[cu].0})).await?;
    }
    // A service contract, a quote comparison, an offer and some help for customers.
    let support = mk(c,&ctx,"items",json!({"sku":"SV-CARE","name":"Annual care plan","type":"service","sale_price":"60"})).await?;
    let plan = mk(c,&ctx,"contracts",json!({"party_id":cust[2].0,"description":"Furniture care","start_date":month_start(today, 2),"frequency":"monthly","auto_release":true,"lines":[{"item_id":support,"qty":"1","unit_price":"60"}]})).await?;
    act(c,&ctx,"contracts",plan,"activate",Value::Null).await?;
    let ask = mk(c,&ctx,"rfqs",json!({"description":"Oak for next quarter","lines":[{"item_id":oak,"qty":"200"}]})).await?;
    for (v, price) in [(vend[0], "37.50"), (vend[1], "39.25")] {
        let q = redirect_id(act(c,&ctx,"rfqs",ask,"invite",json!({"vendor_id":v})).await?);
        sqlx::query("update vendor_quote_lines set unit_price = $2::numeric, lead_days = 10 where quote_id = $1").bind(q).bind(price).execute(&mut *c).await?;
        act(c,&ctx,"vendor_quotes",q,"mark_received",Value::Null).await?;
    }
    mk(c,&ctx,"promotions",json!({"code":"OIL10","name":"Oil offer","start_date":today,"end_date":today + Duration::days(30),"item_id":oil,"min_qty":"3","discount_percent":"10"})).await?;
    mk(c,&ctx,"kb_articles",json!({"title":"Caring for an oiled finish","category":"Aftercare","body":"Wipe spills straight away. Re-oil once a year with a soft cloth.","published":true,"for_customers":true})).await?;
    mk(c,&ctx,"item_substitutes",json!({"item_id":hinge,"substitute_id":oil,"notes":"Example only"})).await?;
    // A till and a configured product.
    let walk_in = mk(c,&ctx,"customers",json!({"code":"C-WLK","name":"Walk-in customer","currency":"GBP","tax_code_id":std})).await?;
    let drawer_gl = a("1010");
    let drawer = mk(c,&ctx,"bank_accounts",json!({"code":"TILL","name":"Shop till","account_id":drawer_gl,"currency":"GBP"})).await?;
    mk(c,&ctx,"pos_registers",json!({"code":"SHOP","name":"Showroom till","cash_account_id":drawer,"card_account_id":bank,"warehouse_id":main,"customer_id":walk_in})).await?;
    mk(c,&ctx,"configurators",json!({"code":"CAB-CFG","name":"Made to order cabinet","item_id":cabinet,"base_price":"385","base_bom_id":bom_cab,"lines":[
        {"feature":"Finish","choice":"Natural oil","price_add":"0"},{"feature":"Finish","choice":"Dark oil","price_add":"25","component_id":oil,"component_qty":"0.5"},
        {"feature":"Doors","choice":"Single","price_add":"0"},{"feature":"Doors","choice":"Double","price_add":"60","component_id":hinge,"component_qty":"2"}]})).await?;
    // A machine's morning.
    let saw = mk(c,&ctx,"machines",json!({"code":"SAW1","name":"Panel saw","work_center_id":bench})).await?;
    for (hour, state, good) in [(8, "running", 0), (10, "fault", 40), (11, "running", 0), (13, "idle", 55)] {
        let at = (today - Duration::days(1)).and_hms_opt(hour, 0, 0).expect("valid").and_utc();
        sqlx::query("insert into machine_events (machine_id, at, state, good_qty) values ($1,$2,$3,$4)").bind(saw).bind(at).bind(state).bind(rust_decimal::Decimal::from(good)).execute(&mut *c).await?;
    }
    let shop_job = mk(c,&ctx,"mfg_estimates",json!({"item_id":table,"party_id":cust[1].0,"qty":"4","overhead_percent":"15","markup_percent":"30","notes":"Hotel lobby tables","lines":[
        {"kind":"material","item_id":oak,"qty":"14"},{"kind":"material","item_id":oil,"qty":"0.5"},{"kind":"labour","work_center_id":bench,"description":"Build","qty":"9"}]})).await?;
    let _ = shop_job;
    // Budgets for the year.
    let fy = crate::reports::financial_year_start(c, today).await?.year();
    for (code,amount) in [("4000","620000"),("5000","260000"),("6000","93600"),("6100","38400")] {
        mk(c,&ctx,"budgets",json!({"account_id":a(code),"year":fy,"amount":amount})).await?;
    }
    tx.commit().await?;
    // Then something on every other screen. A brand new demo has everything each part leans on, so any part
    // that cannot run is a fault, not a gap.
    let problems = crate::demo_more::fill(state, tenant, user, "Demo Owner").await?;
    if !problems.is_empty() {
        return Err(crate::error::AppError::Rule(format!("The demo could not fill every feature:\n{}", problems.join("\n"))));
    }
    Ok(())
}

pub(crate) fn month_start(today: NaiveDate, back: i32) -> NaiveDate {
    let total = today.year() * 12 + today.month0() as i32 - back;
    NaiveDate::from_ymd_opt(total.div_euclid(12), total.rem_euclid(12) as u32 + 1, 1).expect("valid")
}
