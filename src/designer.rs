//! The report designer. People choose from approved datasets and columns; they never write SQL. Every identifier
//! in the query comes from the table below, every value is bound, and running a report needs read access to its module.
use crate::AppState;
use crate::crud::{csv_response, csv_safe, trim_number};
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::{Path, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection};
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
        from: "time_entries e join employees p on p.id = e.employee_id join projects j on j.id = e.project_id where e.status <> 'draft'",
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

fn dataset(key: &str) -> Result<&'static Dataset> {
    DATASETS.iter().find(|d| d.key == key).ok_or_else(|| AppError::Rule("That dataset does not exist.".into()))
}

/// The datasets this person may build on.
pub async fn datasets(ctx: Ctx) -> Json<Value> {
    let rows: Vec<Value> = DATASETS
        .iter()
        .filter(|d| ctx.can(&format!("{}.read", d.module)))
        .map(|d| json!({"key": d.key, "title": d.title, "columns": d.cols.iter().map(|c| json!({"key": c.0, "label": c.1, "kind": c.2})).collect::<Vec<_>>()}))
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
    pub value: String,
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
}

fn find_col(d: &'static Dataset, key: &str) -> Result<&'static Col> {
    d.cols.iter().find(|c| c.0 == key).ok_or_else(|| AppError::Rule(format!("{} has no column '{key}'.", d.title)))
}

/// Turns a definition into SQL using only known text. Returns the query, its bound values and its columns.
pub fn compile(def: &Definition) -> Result<(String, Vec<String>, Vec<Value>, &'static str)> {
    let d = dataset(&def.dataset)?;
    if def.columns.is_empty() {
        return rule("Choose at least one column.");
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
    let mut binds = vec![];
    let mut wheres = String::new();
    for f in &def.filters {
        let c = find_col(d, &f.key)?;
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
    let mut sql = format!("select to_jsonb(x) from (select {} from {}{wheres}", select.join(", "), d.from);
    if any_agg && !group.is_empty() {
        sql.push_str(&format!(" group by {}", group.join(", ")));
    }
    let order = match &def.sort {
        Some(k) => {
            let i = def.columns.iter().position(|c| c.key == *k).ok_or_else(|| AppError::Rule("Sort by one of the report's columns.".into()))?;
            format!("{}{}", i + 1, if def.descending { " desc" } else { "" })
        }
        None => "1".to_string(),
    };
    let limit = def.limit.unwrap_or(5000).clamp(1, 20000);
    sql.push_str(&format!(" order by {order} nulls last limit {limit}) x"));
    Ok((sql, binds, cols, d.module))
}

async fn execute(c: &mut PgConnection, ctx: &Ctx, def: &Definition) -> Result<Value> {
    let (sql, binds, cols, module) = compile(def)?;
    ctx.need(&format!("{module}.read"))?;
    let mut q = sqlx::query_scalar::<_, Value>(AssertSqlSafe(sql));
    for b in &binds {
        q = q.bind(b);
    }
    let rows = q.fetch_all(&mut *c).await?;
    Ok(json!({"columns": cols, "rows": rows}))
}

pub async fn run_adhoc(ctx: Ctx, State(st): State<AppState>, Json(def): Json<Definition>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let out = execute(&mut tx, &ctx, &def).await?;
    tx.commit().await?;
    Ok(Json(out))
}

async fn saved(c: &mut PgConnection, id: Uuid) -> Result<Definition> {
    let v: Value = sqlx::query_scalar("select definition from custom_reports where id = $1").bind(id).fetch_one(&mut *c).await?;
    serde_json::from_value(v).map_err(|_| AppError::Rule("This report's definition cannot be read. Open and save it again.".into()))
}

/// A saved report's rows, for schedules and exports.
pub async fn run_definition(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Value> {
    let def = saved(c, id).await?;
    execute(c, ctx, &def).await
}

pub async fn run_saved(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let def = saved(&mut tx, id).await?;
    let out = execute(&mut tx, &ctx, &def).await?;
    tx.commit().await?;
    Ok(Json(out))
}

pub async fn export_saved(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    let mut tx = ctx.begin(&st).await?;
    let def = saved(&mut tx, id).await?;
    let out = execute(&mut tx, &ctx, &def).await?;
    tx.commit().await?;
    let cols = out["columns"].as_array().cloned().unwrap_or_default();
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(cols.iter().map(|c| c["label"].as_str().unwrap_or(""))).map_err(anyhow::Error::from)?;
    for r in out["rows"].as_array().cloned().unwrap_or_default() {
        w.write_record(cols.iter().map(|c| match &r[c["key"].as_str().unwrap_or("")] {
            Value::Null => String::new(),
            Value::String(s) => csv_safe(s),
            Value::Number(n) => trim_number(&n.to_string()),
            o => o.to_string(),
        }))
        .map_err(anyhow::Error::from)?;
    }
    Ok(csv_response("report", w.into_inner().map_err(|e| anyhow::anyhow!("csv: {e}"))?))
}

/// Checked on saving, so a broken report shows at once and only people who can see a dataset can save over it.
pub fn validate_saved(ctx: &Ctx, body: &serde_json::Map<String, Value>) -> Result<()> {
    let Some(def) = body.get("definition") else { return Ok(()) };
    let def: Definition = serde_json::from_value(def.clone()).map_err(|_| AppError::Rule("That report definition cannot be read.".into()))?;
    let (_, _, _, module) = compile(&def)?;
    ctx.need(&format!("{module}.read"))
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
