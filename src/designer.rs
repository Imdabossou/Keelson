//! The report designer. People choose from approved datasets and columns; they never write SQL. Every identifier
//! in the query comes from the table below, every value is bound, and running a report needs read access to its module.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use uuid::Uuid;

struct Col(&'static str, &'static str, &'static str, &'static str);

struct Dataset {
    key: &'static str,
    title: &'static str,
    module: &'static str,
    from: &'static str,
    cols: &'static [Col],
}

const DATASETS: &[Dataset] = &[
    Dataset {
        key: "ledger",
        title: "Ledger lines",
        module: "gl",
        from: "journal_lines l join journals j on j.id = l.journal_id join accounts a on a.id = l.account_id left join branches b on b.id = l.branch_id left join projects p on p.id = l.project_id where j.status <> 'draft'",
        cols: &[
            Col("date", "Date", "date", "j.date"), Col("month", "Month", "text", "to_char(j.date, 'YYYY-MM')"), Col("journal", "Journal", "text", "j.number"), Col("source", "Source", "text", "j.source"),
            Col("account_code", "Account code", "text", "a.code"), Col("account", "Account", "text", "a.name"), Col("account_type", "Account type", "text", "a.type"), Col("section", "Report section", "text", "a.section"),
            Col("branch", "Branch", "text", "b.code"), Col("project", "Project", "text", "p.code"), Col("description", "Description", "text", "l.description"),
            Col("debit", "Debit", "money", "l.debit"), Col("credit", "Credit", "money", "l.credit"), Col("net", "Net", "money", "(l.debit - l.credit)"),
        ],
    },
    Dataset {
        key: "sales_invoices",
        title: "Sales invoice lines",
        module: "ar",
        from: "invoice_lines l join invoices i on i.id = l.invoice_id join business_accounts c on c.id = i.party_id left join items t on t.id = l.item_id left join employees e on e.id = i.salesperson_id where i.side = 'ar' and i.status = 'released'",
        cols: &[
            Col("date", "Date", "date", "i.date"), Col("month", "Month", "text", "to_char(i.date, 'YYYY-MM')"), Col("number", "Invoice", "text", "i.number"), Col("type", "Type", "text", "i.doc_type"),
            Col("customer_code", "Customer code", "text", "c.code"), Col("customer", "Customer", "text", "c.name"), Col("salesperson", "Salesperson", "text", "e.name"), Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "coalesce(t.name, l.description)"),
            Col("currency", "Currency", "text", "i.currency"), Col("qty", "Quantity", "qty", "(case when i.doc_type = 'credit' then -l.qty else l.qty end)"),
            Col("net_base", "Net, base currency", "money", "(case when i.doc_type = 'credit' then -1 else 1 end * round(l.amount * i.rate, app_base_dp()))"),
            Col("tax_base", "Tax, base currency", "money", "(case when i.doc_type = 'credit' then -1 else 1 end * round(l.tax_amount * i.rate, app_base_dp()))"),
        ],
    },
    Dataset {
        key: "purchase_bills",
        title: "Vendor bill lines",
        module: "ap",
        from: "invoice_lines l join invoices i on i.id = l.invoice_id join business_accounts c on c.id = i.party_id left join items t on t.id = l.item_id where i.side = 'ap' and i.status = 'released'",
        cols: &[
            Col("date", "Date", "date", "i.date"), Col("month", "Month", "text", "to_char(i.date, 'YYYY-MM')"), Col("number", "Bill", "text", "i.number"), Col("vendor_code", "Vendor code", "text", "c.code"), Col("vendor", "Vendor", "text", "c.name"),
            Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "coalesce(t.name, l.description)"), Col("qty", "Quantity", "qty", "l.qty"),
            Col("net_base", "Net, base currency", "money", "(case when i.doc_type = 'credit' then -1 else 1 end * round(l.amount * i.rate, app_base_dp()))"),
        ],
    },
    Dataset {
        key: "open_invoices",
        title: "Open invoices",
        module: "ar",
        from: "invoices i join business_accounts c on c.id = i.party_id where i.side = 'ar' and i.status = 'released' and i.open_balance > 0",
        cols: &[
            Col("number", "Invoice", "text", "i.number"), Col("customer", "Customer", "text", "c.name"), Col("date", "Date", "date", "i.date"), Col("due_date", "Due", "date", "i.due_date"),
            Col("days_late", "Days late", "qty", "greatest(current_date - i.due_date, 0)"), Col("currency", "Currency", "text", "i.currency"), Col("open_balance", "Open", "money", "i.open_balance"), Col("open_base", "Open, base currency", "money", "i.open_base"),
        ],
    },
    Dataset {
        key: "sales_orders",
        title: "Sales order lines",
        module: "sales",
        from: "sales_order_lines l join sales_orders o on o.id = l.order_id join business_accounts c on c.id = o.party_id join items t on t.id = l.item_id where o.status <> 'cancelled'",
        cols: &[
            Col("date", "Date", "date", "o.date"), Col("number", "Order", "text", "o.number"), Col("status", "Status", "text", "o.status"), Col("customer", "Customer", "text", "c.name"), Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "t.name"),
            Col("qty", "Ordered", "qty", "l.qty"), Col("shipped", "Shipped", "qty", "l.shipped_qty"), Col("open_qty", "Still to ship", "qty", "(l.qty - l.shipped_qty)"), Col("amount", "Amount", "money", "l.amount"),
        ],
    },
    Dataset {
        key: "stock",
        title: "Stock on hand",
        module: "inventory",
        from: "stock_balances s join items t on t.id = s.item_id join warehouses w on w.id = s.warehouse_id where true",
        cols: &[
            Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "t.name"), Col("costing", "Costing", "text", "t.cost_method"), Col("warehouse", "Warehouse", "text", "w.code"),
            Col("qty", "Quantity", "qty", "s.qty"), Col("value", "Value", "money", "s.value"),
        ],
    },
    Dataset {
        key: "stock_moves",
        title: "Stock movements",
        module: "inventory",
        from: "stock_moves m join items t on t.id = m.item_id join warehouses w on w.id = m.warehouse_id where true",
        cols: &[
            Col("date", "Date", "date", "m.date"), Col("month", "Month", "text", "to_char(m.date, 'YYYY-MM')"), Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "t.name"), Col("warehouse", "Warehouse", "text", "w.code"),
            Col("source", "Source", "text", "m.source"), Col("qty", "Quantity", "qty", "m.qty"), Col("value", "Value", "money", "m.value"),
        ],
    },
    Dataset {
        key: "time",
        title: "Time entries",
        module: "projects",
        from: "time_entries e join employees p on p.id = e.employee_id join projects j on j.id = e.project_id where e.status in ('released','billed')",
        cols: &[
            Col("date", "Date", "date", "e.date"), Col("month", "Month", "text", "to_char(e.date, 'YYYY-MM')"), Col("employee", "Employee", "text", "p.name"), Col("project", "Project", "text", "j.code"), Col("project_name", "Project name", "text", "j.name"),
            Col("hours", "Hours", "qty", "e.hours"), Col("cost", "Cost", "money", "e.cost_amount"), Col("billable", "Billable value", "money", "e.bill_amount"),
        ],
    },
    Dataset {
        key: "opportunities",
        title: "Opportunities",
        module: "crm",
        from: "opportunities o left join business_accounts c on c.id = o.account_id where true",
        cols: &[
            Col("number", "Number", "text", "o.number"), Col("name", "Name", "text", "o.name"), Col("customer", "Customer", "text", "c.name"), Col("stage", "Stage", "text", "o.stage"), Col("close_date", "Expected close", "date", "o.close_date"),
            Col("amount", "Value", "money", "o.amount"), Col("weighted", "Weighted value", "money", "(o.amount * o.probability / 100)"),
        ],
    },
    Dataset {
        key: "payroll",
        title: "Pay run lines",
        module: "payroll",
        from: "pay_run_lines l join pay_runs r on r.id = l.run_id join employees e on e.id = l.employee_id where r.status <> 'draft'",
        cols: &[
            Col("pay_date", "Pay date", "date", "r.pay_date"), Col("month", "Month", "text", "to_char(r.pay_date, 'YYYY-MM')"), Col("employee", "Employee", "text", "e.name"), Col("gross", "Gross", "money", "l.gross"), Col("deductions", "Deductions", "money", "l.deductions"), Col("net", "Net", "money", "l.net"), Col("employer_cost", "Employer cost", "money", "l.employer_cost"),
        ],
    },
];

/// Every screen can be reported on as it stands: its declared fields only, so nothing hidden or secret can be chosen.
/// Built once from the same definitions as the screens, so a new screen is reportable without more work.
fn screen_datasets() -> &'static [Dataset] {
    static BUILT: OnceLock<Vec<Dataset>> = OnceLock::new();
    BUILT.get_or_init(|| {
        crate::meta::RESOURCES
            .iter()
            .filter(|r| !matches!(r.module, "admin" | "reports") && r.nav)
            .map(|r| {
                let leak = |x: String| -> &'static str { Box::leak(x.into_boxed_str()) };
                let cols: Vec<Col> = r
                    .fields
                    .iter()
                    .filter(|f| !matches!(f.kind, "json" | "tags") && !f.name.ends_with("_enc"))
                    .map(|f| {
                        let kind = match f.kind {
                            "money" => "money",
                            "qty" | "decimal" | "int" => "qty",
                            "date" => "date",
                            _ => "text",
                        };
                        let expr = if let Some(c) = r.computed.iter().find(|c| c.0 == f.name) {
                            c.1.to_string()
                        } else if let Some((label, table, key)) = f.target.and_then(crate::crud::target_sql) {
                            format!("(select {label} from {table} r where r.{key} = t.{})", f.name)
                        } else {
                            format!("t.{}", f.name)
                        };
                        Col(f.name, f.label, kind, leak(expr))
                    })
                    .collect();
                Dataset {
                    key: leak(format!("screen:{}", r.name)),
                    title: r.title,
                    module: r.module,
                    from: leak(format!("{} t where true{}", r.table, crate::crud::fixed_where(r, "t"))),
                    cols: Box::leak(cols.into_boxed_slice()),
                }
            })
            .collect()
    })
}

fn all_datasets() -> impl Iterator<Item = &'static Dataset> {
    DATASETS.iter().chain(screen_datasets().iter())
}

fn dataset(key: &str) -> Result<&'static Dataset> {
    all_datasets().find(|d| d.key == key).ok_or_else(|| AppError::Rule("That dataset does not exist.".into()))
}

/// The screen a dataset was built from, whose own rights also apply.
fn screen_of(d: &Dataset) -> Option<&'static crate::meta::Res> {
    d.key.strip_prefix("screen:").and_then(crate::meta::find)
}

fn may_use(ctx: &Ctx, d: &Dataset) -> bool {
    match screen_of(d) {
        Some(r) => ctx.can_res(r, "read"),
        None => ctx.can(&format!("{}.read", d.module)),
    }
}

/// A column of a screen's dataset is that screen's field, and follows the role's rule for it.
fn field_closed(ctx: &Ctx, d: &Dataset, key: &str) -> bool {
    screen_of(d).is_some_and(|r| ctx.field_hidden(r.name, key))
}

/// The datasets this person may build on.
pub async fn datasets(ctx: Ctx) -> Json<Value> {
    let rows: Vec<Value> = all_datasets()
        .filter(|d| may_use(&ctx, d))
        .map(|d| json!({"key": d.key, "title": d.title, "screen": screen_of(d).is_some(), "columns": d.cols.iter().filter(|c| !field_closed(&ctx, d, c.0)).map(|c| json!({"key": c.0, "label": c.1, "kind": c.2})).collect::<Vec<_>>()}))
        .collect();
    Json(json!({"rows": rows}))
}

#[derive(Deserialize, Clone)]
pub struct ColumnChoice {
    pub key: String,
    #[serde(default)]
    pub agg: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct Filter {
    pub key: String,
    pub op: String,
    #[serde(default)]
    pub value: String,
    /// Asked of whoever runs the report. Left blank, the filter is not applied.
    #[serde(default)]
    pub ask: bool,
}

#[derive(Deserialize, Clone)]
pub struct Chart {
    pub kind: String,
    pub x: String,
    pub y: String,
}

/// Rows by one column, columns by another, with one figure where they meet.
#[derive(Deserialize, Clone)]
pub struct Pivot {
    pub row: String,
    pub column: String,
    pub value: String,
    #[serde(default)]
    pub agg: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct Definition {
    pub dataset: String,
    pub columns: Vec<ColumnChoice>,
    #[serde(default)]
    pub filters: Vec<Filter>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub descending: bool,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub group_by: Vec<String>,
    #[serde(default)]
    pub chart: Option<Chart>,
    #[serde(default)]
    pub pivot: Option<Pivot>,
}

fn find_col(d: &'static Dataset, key: &str) -> Result<&'static Col> {
    d.cols.iter().find(|c| c.0 == key).ok_or_else(|| AppError::Rule(format!("{} has no column '{key}'.", d.title)))
}

fn filters_sql(def: &Definition, d: &'static Dataset) -> Result<(Vec<String>, String)> {
    let mut binds = vec![];
    let mut wheres = String::new();
    for f in &def.filters {
        let c = find_col(d, &f.key)?;
        if f.ask && f.value.trim().is_empty() {
            continue;
        }
        binds.push(f.value.clone());
        let n = binds.len();
        let cast = match c.2 {
            "date" => "::date",
            "money" | "qty" => "::numeric",
            _ => "::text",
        };
        let cond = match f.op.as_str() {
            "eq" => format!("{}{cast} = ${n}{cast}", c.3),
            "ne" => format!("{}{cast} is distinct from ${n}{cast}", c.3),
            "gt" => format!("{}{cast} > ${n}{cast}", c.3),
            "ge" => format!("{}{cast} >= ${n}{cast}", c.3),
            "lt" => format!("{}{cast} < ${n}{cast}", c.3),
            "le" => format!("{}{cast} <= ${n}{cast}", c.3),
            "contains" => {
                *binds.last_mut().expect("just pushed") = format!("%{}%", f.value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
                format!("{}::text ilike ${n}", c.3)
            }
            _ => return rule("That filter does not exist."),
        };
        wheres.push_str(&format!(" and {cond}"));
    }
    Ok((binds, wheres))
}

fn compile_pivot(def: &Definition, d: &'static Dataset) -> Result<(String, Vec<String>, Vec<Value>, &'static str)> {
    let p = def.pivot.as_ref().expect("checked by the caller");
    let (row, col, val) = (find_col(d, &p.row)?, find_col(d, &p.column)?, find_col(d, &p.value)?);
    let fun = match p.agg.as_deref().unwrap_or("sum") {
        "sum" if val.2 != "text" => "sum",
        "avg" if val.2 != "text" => "avg",
        "count" | "sum" | "avg" => "count",
        _ => return rule("A pivot can total, average or count."),
    };
    let (binds, wheres) = filters_sql(def, d)?;
    let sql = format!("select to_jsonb(x) from (select {} as r, {} as k, {fun}({}) as v from {}{wheres} group by 1, 2 order by 1 nulls last, 2 nulls last limit 5000) x", row.3, col.3, val.3, d.from);
    let cols = vec![json!({"key": "r", "label": row.1, "kind": row.2})];
    Ok((sql, binds, cols, d.module))
}

/// Turns a definition into SQL using only known text. Returns the query, its bound values and its columns.
pub fn compile(def: &Definition) -> Result<(String, Vec<String>, Vec<Value>, &'static str)> {
    let d = dataset(&def.dataset)?;
    if def.columns.is_empty() && def.pivot.is_none() {
        return rule("Choose at least one column.");
    }
    if def.pivot.is_some() {
        return compile_pivot(def, d);
    }
    let mut select = vec![];
    let mut group = vec![];
    let mut cols = vec![];
    let any_agg = def.columns.iter().any(|c| c.agg.is_some());
    for (i, choice) in def.columns.iter().enumerate() {
        let c = find_col(d, &choice.key)?;
        match choice.agg.as_deref() {
            None => {
                select.push(format!("{} as c{i}", c.3));
                group.push(format!("{}", i + 1));
                cols.push(json!({"key": format!("c{i}"), "label": c.1, "kind": c.2}));
            }
            Some(a) => {
                let (fun, label, kind) = match a {
                    "sum" | "avg" | "min" | "max" if c.2 == "text" => return rule(format!("{} is text, so it can only be counted.", c.1)),
                    "sum" => ("sum", "Total", c.2),
                    "avg" => ("avg", "Average", c.2),
                    "min" => ("min", "Lowest", c.2),
                    "max" => ("max", "Highest", c.2),
                    "count" => ("count", "Count of", "qty"),
                    _ => return rule("Totals can be sum, average, lowest, highest or count."),
                };
                select.push(format!("{fun}({}) as c{i}", c.3));
                cols.push(json!({"key": format!("c{i}"), "label": format!("{label} {}", c.1.to_lowercase()), "kind": kind}));
            }
        }
    }
    let (binds, wheres) = filters_sql(def, d)?;
    // A plain list of a screen's records knows which record each row is, so a click can open it.
    if !any_agg && screen_of(d).is_some() {
        select.push("t.id as _id".to_string());
    }
    let mut sql = format!("select to_jsonb(x) from (select {} from {}{wheres}", select.join(", "), d.from);
    if any_agg && !group.is_empty() {
        sql.push_str(&format!(" group by {}", group.join(", ")));
    }
    let mut leading: Vec<String> = vec![];
    for g in &def.group_by {
        let i = def.columns.iter().position(|c| c.key == *g && c.agg.is_none()).ok_or_else(|| AppError::Rule("Group by one of the report's columns that is shown as itself.".into()))?;
        leading.push(format!("{}", i + 1));
    }
    let order = match &def.sort {
        Some(k) => {
            let i = def.columns.iter().position(|c| c.key == *k).ok_or_else(|| AppError::Rule("Sort by one of the report's columns.".into()))?;
            format!("{}{}", i + 1, if def.descending { " desc" } else { "" })
        }
        None => "1".to_string(),
    };
    let limit = def.limit.unwrap_or(5000).clamp(1, 20000);
    let order = if leading.is_empty() { order } else { format!("{}, {order}", leading.join(", ")) };
    sql.push_str(&format!(" order by {order} nulls last limit {limit}) x"));
    Ok((sql, binds, cols, d.module))
}

fn dec(v: &Value) -> Decimal {
    match v {
        Value::Number(n) => n.to_string().parse().unwrap_or_default(),
        Value::String(s) => s.parse().unwrap_or_default(),
        _ => Decimal::ZERO,
    }
}

/// Adds a subtotal under each group and a total at the end, for the columns where adding up means something.
fn with_subtotals(def: &Definition, rows: Vec<Value>, cols: &[Value]) -> Vec<Value> {
    let summable: Vec<&str> = cols
        .iter()
        .enumerate()
        .filter(|(i, c)| matches!(c["kind"].as_str(), Some("money" | "qty")) && matches!(def.columns.get(*i).and_then(|x| x.agg.as_deref()), None | Some("sum" | "count")))
        .filter_map(|(_, c)| c["key"].as_str())
        .collect();
    // A total under a single row says the same thing twice.
    if summable.is_empty() || (rows.len() < 2 && def.group_by.is_empty()) {
        return rows;
    }
    let group_keys: Vec<String> = def.group_by.iter().filter_map(|g| def.columns.iter().position(|c| c.key == *g)).map(|i| format!("c{i}")).collect();
    let first = cols.first().and_then(|c| c["key"].as_str()).unwrap_or("c0").to_string();
    let total_row = |label: String, sums: &BTreeMap<&str, Decimal>| {
        let mut r = serde_json::Map::new();
        r.insert(first.clone(), json!(label));
        for (k, v) in sums {
            r.insert((*k).to_string(), json!(v.to_string()));
        }
        r.insert("_style".to_string(), json!("total"));
        Value::Object(r)
    };
    let mut out = Vec::with_capacity(rows.len() + 8);
    let mut grand: BTreeMap<&str, Decimal> = BTreeMap::new();
    let mut part: BTreeMap<&str, Decimal> = BTreeMap::new();
    let mut current: Option<String> = None;
    for row in rows {
        let key = group_keys.iter().map(|k| crate::automation::fill(&format!("{{{{{k}}}}}"), &row)).collect::<Vec<_>>().join(" / ");
        if !group_keys.is_empty() && current.as_ref().is_some_and(|c| *c != key) {
            out.push(total_row(format!("Total {}", current.clone().unwrap_or_default()), &part));
            part.clear();
        }
        current = Some(key);
        for k in &summable {
            let v = dec(&row[*k]);
            *grand.entry(k).or_default() += v;
            *part.entry(k).or_default() += v;
        }
        out.push(row);
    }
    if !group_keys.is_empty() && current.is_some() {
        out.push(total_row(format!("Total {}", current.unwrap_or_default()), &part));
    }
    if !out.is_empty() {
        out.push(total_row("Total".to_string(), &grand));
    }
    out
}

/// Turns the flat answers into a grid, with a total for each row and column.
fn to_pivot(row_col: &Value, rows: Vec<Value>) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut heads: Vec<String> = vec![];
    for r in &rows {
        let k = crate::automation::fill("{{k}}", r);
        if !heads.contains(&k) {
            heads.push(k);
        }
    }
    heads.sort();
    if heads.len() > 40 {
        return rule("That makes more than 40 columns. Choose something with fewer values, or add a filter.");
    }
    let mut cols = vec![row_col.clone()];
    cols.extend(heads.iter().enumerate().map(|(i, h)| json!({"key": format!("p{i}"), "label": if h.is_empty() { "(blank)" } else { h.as_str() }, "kind": "qty"})));
    cols.push(json!({"key": "total", "label": "Total", "kind": "qty"}));
    let mut order: Vec<String> = vec![];
    let mut grid: HashMap<String, HashMap<usize, Decimal>> = HashMap::new();
    for r in &rows {
        let name = crate::automation::fill("{{r}}", r);
        let k = crate::automation::fill("{{k}}", r);
        let at = heads.iter().position(|h| *h == k).unwrap_or(0);
        if !grid.contains_key(&name) {
            order.push(name.clone());
        }
        *grid.entry(name).or_default().entry(at).or_default() += dec(&r["v"]);
    }
    let mut totals: HashMap<usize, Decimal> = HashMap::new();
    let mut out = vec![];
    for name in order {
        let cells = &grid[&name];
        let mut row = serde_json::Map::new();
        row.insert("r".to_string(), json!(name));
        let mut sum = Decimal::ZERO;
        for (at, v) in cells {
            row.insert(format!("p{at}"), json!(v.to_string()));
            sum += *v;
            *totals.entry(*at).or_default() += *v;
        }
        row.insert("total".to_string(), json!(sum.to_string()));
        out.push(Value::Object(row));
    }
    let mut last = serde_json::Map::new();
    last.insert("r".to_string(), json!("Total"));
    for (at, v) in &totals {
        last.insert(format!("p{at}"), json!(v.to_string()));
    }
    last.insert("total".to_string(), json!(totals.values().copied().sum::<Decimal>().to_string()));
    last.insert("_style".to_string(), json!("total"));
    if !out.is_empty() {
        out.push(Value::Object(last));
    }
    Ok((cols, out))
}

async fn execute(c: &mut PgConnection, ctx: &Ctx, def: &Definition) -> Result<Value> {
    let (sql, binds, cols, module) = compile(def)?;
    let d = dataset(&def.dataset)?;
    if !may_use(ctx, d) {
        ctx.need(&format!("{module}.read"))?;
        return Err(AppError::Forbidden("Your role does not allow that data.".into()));
    }
    let used = def.columns.iter().map(|c| c.key.as_str()).chain(def.filters.iter().map(|f| f.key.as_str())).chain(def.group_by.iter().map(String::as_str)).chain(def.sort.iter().map(String::as_str)).chain(def.pivot.iter().flat_map(|p| [p.row.as_str(), p.column.as_str(), p.value.as_str()]));
    if let Some(k) = used.into_iter().find(|k| field_closed(ctx, d, k)) {
        return Err(AppError::Forbidden(format!("This report uses {k}, which your role cannot see.")));
    }
    let mut q = sqlx::query_scalar::<_, Value>(AssertSqlSafe(sql));
    for b in &binds {
        q = q.bind(b);
    }
    let rows = q.fetch_all(&mut *c).await?;
    let (cols, rows) = if def.pivot.is_some() {
        to_pivot(&cols[0], rows)?
    } else {
        let totals = with_subtotals(def, rows, &cols);
        (cols, totals)
    };
    let chart = def.chart.as_ref().filter(|_| def.pivot.is_none()).and_then(|ch| {
        let at = |k: &str| def.columns.iter().position(|x| x.key == k).map(|i| format!("c{i}"));
        Some(json!({"kind": ch.kind, "x": at(&ch.x)?, "y": at(&ch.y)?}))
    });
    Ok(json!({"columns": cols, "rows": rows, "title": def.title, "chart": chart, "link": screen_of(d).filter(|_| !def.columns.iter().any(|x| x.agg.is_some()) && def.pivot.is_none()).map(|r| r.name)}))
}

/// Fills the questions a report asks with the answers given. Answers are always bound, never written into the query.
fn with_answers(mut def: Definition, q: &HashMap<String, String>) -> Definition {
    for (i, f) in def.filters.iter_mut().enumerate() {
        if f.ask
            && let Some(a) = q.get(&format!("f{i}"))
        {
            f.value = a.clone();
        }
    }
    def
}

pub async fn run_adhoc(ctx: Ctx, State(st): State<AppState>, Json(def): Json<Definition>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let out = execute(&mut tx, &ctx, &def).await?;
    tx.commit().await?;
    Ok(Json(out))
}

/// A saved report, if this person may have it.
async fn visible(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<(Value, String)> {
    ctx.need("reports.read")?;
    // Reports shared with another role are out of reach here: the database leaves them out.
    let r = sqlx::query("select definition, name from custom_reports where id = $1").bind(id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
    Ok((r.get("definition"), r.get("name")))
}

async fn saved(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<(Definition, String)> {
    let (v, name) = visible(c, ctx, id).await?;
    let def = serde_json::from_value(v).map_err(|_| AppError::Rule("This report's definition cannot be read. Open and save it again.".into()))?;
    Ok((def, name))
}


/// A saved report's rows, for schedules and exports.
pub async fn run_definition(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Value> {
    let (def, _) = saved(c, ctx, id).await?;
    execute(c, ctx, &def).await
}

pub async fn run_saved(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let (def, _) = saved(&mut tx, &ctx, id).await?;
    let out = execute(&mut tx, &ctx, &with_answers(def, &q)).await?;
    tx.commit().await?;
    Ok(Json(out))
}

async fn saved_table(ctx: &Ctx, st: &AppState, id: Uuid, q: &HashMap<String, String>) -> Result<(crate::scenarios::Table, String, Value)> {
    let mut tx = ctx.begin(st).await?;
    let (def, name) = saved(&mut tx, ctx, id).await?;
    let out = execute(&mut tx, ctx, &with_answers(def, q)).await?;
    tx.commit().await?;
    let table = crate::scenarios::Table {
        columns: out["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["label"].as_str().unwrap_or("").to_string(), c["kind"].as_str().unwrap_or("text").to_string())).collect(),
        rows: out["rows"].as_array().cloned().unwrap_or_default(),
    };
    Ok((table, name, out))
}

fn attachment(name: &str, ext: &str, media: &str, bytes: Vec<u8>) -> Response {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    axum::response::IntoResponse::into_response(([(axum::http::header::CONTENT_TYPE, media.to_string()), (axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}.{ext}\"", clean.trim_matches('-')))], bytes))
}

pub async fn export_saved(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    let (table, name, _) = saved_table(&ctx, &st, id, &q).await?;
    Ok(attachment(&name, "csv", "text/csv; charset=utf-8", crate::scenarios::to_csv(&table)?))
}

pub async fn export_saved_xlsx(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    let (table, name, _) = saved_table(&ctx, &st, id, &q).await?;
    Ok(attachment(&name, "xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", crate::scenarios::to_xlsx(&table)?))
}

pub async fn export_saved_pdf(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    let (table, name, out) = saved_table(&ctx, &st, id, &q).await?;
    let title = out["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(&name).to_string();
    let mut tx = ctx.begin(&st).await?;
    let bytes = crate::documents::report_pdf(&mut tx, ctx.tenant_id, &title, None, &table).await?;
    tx.commit().await?;
    Ok(attachment(&name, "pdf", "application/pdf", bytes))
}

/// Checked on saving, so a broken report shows at once and only people who can see a dataset can save over it.
pub fn validate_saved(ctx: &Ctx, body: &serde_json::Map<String, Value>) -> Result<()> {
    let Some(def) = body.get("definition") else { return Ok(()) };
    let def: Definition = serde_json::from_value(def.clone()).map_err(|_| AppError::Rule("That report definition cannot be read.".into()))?;
    compile(&def)?;
    let d = dataset(&def.dataset)?;
    if may_use(ctx, d) { Ok(()) } else { Err(AppError::Forbidden("Your role does not allow that data.".into())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(v: Value) -> Definition {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn nothing_from_the_request_reaches_the_sql_text() {
        let evil = "'; drop table invoices; --";
        let (sql, binds, _, _) = compile(&def(json!({"dataset":"ledger","columns":[{"key":"account"},{"key":"net","agg":"sum"}],"filters":[{"key":"account","op":"eq","value":evil}]}))).unwrap();
        assert!(!sql.contains("drop table"), "{sql}");
        assert_eq!(binds, vec![evil.to_string()]);
        assert!(sql.contains("group by 1"));
    }

    #[test]
    fn only_known_names_are_accepted() {
        for bad in [
            json!({"dataset":"users","columns":[{"key":"email"}]}),
            json!({"dataset":"ledger","columns":[{"key":"a.code; drop"}]}),
            json!({"dataset":"ledger","columns":[{"key":"net","agg":"pg_sleep"}]}),
            json!({"dataset":"ledger","columns":[{"key":"net"}],"filters":[{"key":"nope","op":"eq","value":"1"}]}),
            json!({"dataset":"ledger","columns":[{"key":"net"}],"filters":[{"key":"net","op":"; delete","value":"1"}]}),
            json!({"dataset":"ledger","columns":[{"key":"net"}],"sort":"password"}),
            json!({"dataset":"ledger","columns":[]}),
            json!({"dataset":"ledger","columns":[{"key":"account","agg":"sum"}]}),
        ] {
            assert!(compile(&def(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn limits_are_capped() {
        let (sql, ..) = compile(&def(json!({"dataset":"stock","columns":[{"key":"sku"}],"limit":99999999}))).unwrap();
        assert!(sql.contains("limit 20000"), "{sql}");
    }
}
