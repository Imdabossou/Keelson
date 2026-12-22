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
    /// What tells one row from another, when a row is a record: other data can be matched to it.
    id: Option<&'static str>,
    /// Columns that point at a record somewhere else: (column, what is stored, the data it points into).
    refs: &'static [(&'static str, &'static str, &'static str)],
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
        id: None,
        refs: &[],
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
            Col("net_base", "Net, base currency", "money", "(case when i.doc_type = 'credit' then -1 else 1 end * round(l.amount * i.rate, (select app_base_dp())))"),
            Col("tax_base", "Tax, base currency", "money", "(case when i.doc_type = 'credit' then -1 else 1 end * round(l.tax_amount * i.rate, (select app_base_dp())))"),
        ],
        id: None,
        refs: &[],
    },
    Dataset {
        key: "purchase_bills",
        title: "Vendor bill lines",
        module: "ap",
        from: "invoice_lines l join invoices i on i.id = l.invoice_id join business_accounts c on c.id = i.party_id left join items t on t.id = l.item_id where i.side = 'ap' and i.status = 'released'",
        cols: &[
            Col("date", "Date", "date", "i.date"), Col("month", "Month", "text", "to_char(i.date, 'YYYY-MM')"), Col("number", "Bill", "text", "i.number"), Col("vendor_code", "Vendor code", "text", "c.code"), Col("vendor", "Vendor", "text", "c.name"),
            Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "coalesce(t.name, l.description)"), Col("qty", "Quantity", "qty", "(case when i.doc_type = 'credit' then -l.qty else l.qty end)"),
            Col("net_base", "Net, base currency", "money", "(case when i.doc_type = 'credit' then -1 else 1 end * round(l.amount * i.rate, (select app_base_dp())))"),
        ],
        id: None,
        refs: &[],
    },
    Dataset {
        key: "open_invoices",
        title: "Open invoices",
        module: "ar",
        // A credit note not yet used is money the customer is owed, so it counts against what they owe.
        from: "invoices i join business_accounts c on c.id = i.party_id where i.side = 'ar' and i.status = 'released' and i.open_balance > 0",
        cols: &[
            Col("number", "Invoice", "text", "i.number"), Col("customer", "Customer", "text", "c.name"), Col("date", "Date", "date", "i.date"), Col("due_date", "Due", "date", "i.due_date"),
            Col("days_late", "Days late", "qty", "(case when i.doc_type = 'credit' then 0 else greatest(current_date - i.due_date, 0) end)"), Col("currency", "Currency", "text", "i.currency"), Col("open_balance", "Open", "money", "(case when i.doc_type = 'credit' then -i.open_balance else i.open_balance end)"), Col("open_base", "Open, base currency", "money", "(case when i.doc_type = 'credit' then -i.open_base else i.open_base end)"),
        ],
        id: None,
        refs: &[],
    },
    Dataset {
        key: "sales_orders",
        title: "Sales order lines",
        module: "sales",
        from: "sales_order_lines l join sales_orders o on o.id = l.order_id join business_accounts c on c.id = o.party_id join items t on t.id = l.item_id where o.status <> 'cancelled'",
        cols: &[
            Col("date", "Date", "date", "o.date"), Col("number", "Order", "text", "o.number"), Col("status", "Status", "text", "o.status"), Col("customer", "Customer", "text", "c.name"), Col("sku", "SKU", "text", "t.sku"), Col("item", "Item", "text", "t.name"),
            Col("qty", "Ordered", "qty", "l.qty"), Col("shipped", "Shipped", "qty", "l.shipped_qty"), Col("open_qty", "Still to ship", "qty", "(l.qty - l.shipped_qty)"), Col("currency", "Currency", "text", "o.currency"), Col("amount", "Amount, order's currency", "money", "l.amount"),
            // An order has no rate of its own, so one in another currency is taken at the latest, and is blank with none.
            Col("amount_base", "Amount, base currency", "money", "round(l.amount * case when o.currency = (select t2.base_currency from tenants t2 where t2.id = app_tenant()) then 1 else (select x.rate from exchange_rates x where x.currency = o.currency and x.rate_date <= current_date order by x.rate_date desc limit 1) end, (select app_base_dp()))"),
        ],
        id: None,
        refs: &[],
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
        id: None,
        refs: &[],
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
        id: None,
        refs: &[],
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
        id: None,
        refs: &[],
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
        id: None,
        refs: &[],
    },
    Dataset {
        key: "payroll",
        title: "Pay run lines",
        module: "payroll",
        from: "pay_run_lines l join pay_runs r on r.id = l.run_id join employees e on e.id = l.employee_id where r.status <> 'draft'",
        cols: &[
            Col("pay_date", "Pay date", "date", "r.pay_date"), Col("month", "Month", "text", "to_char(r.pay_date, 'YYYY-MM')"), Col("employee", "Employee", "text", "e.name"), Col("gross", "Gross", "money", "l.gross"), Col("deductions", "Deductions", "money", "l.deductions"), Col("net", "Net", "money", "l.net"), Col("employer_cost", "Employer cost", "money", "l.employer_cost"),
        ],
        id: None,
        refs: &[],
    },
];

fn leak(x: String) -> &'static str {
    Box::leak(x.into_boxed_str())
}

fn field_cols(r: &crate::meta::Res, fields: &[crate::meta::Field], with_computed: bool) -> (Vec<Col>, Vec<(&'static str, &'static str, &'static str)>) {
    let mut refs = vec![];
    let cols = fields
        .iter()
        .filter(|f| !matches!(f.kind, "json" | "tags") && !f.name.ends_with("_enc"))
        .map(|f| {
            let kind = match f.kind {
                "money" => "money",
                "qty" | "decimal" | "int" => "qty",
                "date" => "date",
                _ => "text",
            };
            let expr = if let Some(c) = r.computed.iter().find(|c| with_computed && c.0 == f.name) {
                c.1.to_string()
            } else if let Some((label, table, key)) = f.target.and_then(crate::crud::target_sql) {
                refs.push((f.name, leak(format!("t.{}", f.name)), leak(format!("screen:{}", f.target.unwrap_or_default()))));
                format!("(select {label} from {table} r where r.{key} = t.{})", f.name)
            } else {
                format!("t.{}", f.name)
            };
            Col(f.name, f.label, kind, leak(expr))
        })
        .collect();
    (cols, refs)
}

/// Every screen can be reported on as it stands: its declared fields only, so nothing hidden or secret can be chosen.
/// Built once from the same definitions as the screens, so a new screen is reportable without more work.
/// A screen with lines gives a second dataset of those lines, each knowing the record it belongs to.
fn screen_datasets() -> &'static [Dataset] {
    static BUILT: OnceLock<Vec<Dataset>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let mut out = vec![];
        for r in crate::meta::RESOURCES.iter().filter(|r| !matches!(r.module, "admin" | "reports") && r.nav) {
            let (cols, refs) = field_cols(r, &r.fields, true);
            let key = if r.table == "currencies" { "code" } else { "id" };
            out.push(Dataset {
                key: leak(format!("screen:{}", r.name)),
                title: r.title,
                module: r.module,
                from: leak(format!("{} t where true{}", r.table, crate::crud::fixed_where(r, "t"))),
                cols: Box::leak(cols.into_boxed_slice()),
                id: Some(leak(format!("t.{key}"))),
                refs: Box::leak(refs.into_boxed_slice()),
            });
            if let Some(l) = &r.lines {
                let (mut cols, mut refs) = field_cols(r, &l.fields, false);
                if cols.iter().any(|c| c.0 == "_parent") {
                    continue;
                }
                let label = r.label_sql.split(" || ").map(|part| if part.starts_with('\'') { part.to_string() } else { format!("p.{part}") }).collect::<Vec<_>>().join(" || ");
                cols.insert(0, Col("_parent", r.singular, "text", leak(format!("(select {label} from {} p where p.id = t.{})", r.table, l.fk))));
                refs.push(("_parent", leak(format!("t.{}", l.fk)), leak(format!("screen:{}", r.name))));
                out.push(Dataset {
                    key: leak(format!("lines:{}", r.name)),
                    title: leak(format!("{}: {}", r.title, l.title.to_lowercase())),
                    module: r.module,
                    // A line is only there for someone who can see the record it belongs to.
                    from: leak(format!("{} t where exists (select 1 from {} p where p.id = t.{}{})", l.table, r.table, l.fk, crate::crud::fixed_where(r, "p"))),
                    cols: Box::leak(cols.into_boxed_slice()),
                    id: Some("t.id"),
                    refs: Box::leak(refs.into_boxed_slice()),
                });
            }
        }
        out
    })
}

fn all_datasets() -> impl Iterator<Item = &'static Dataset> {
    DATASETS.iter().chain(screen_datasets().iter())
}

fn dataset(key: &str) -> Result<&'static Dataset> {
    all_datasets().find(|d| d.key == key).ok_or_else(|| AppError::Rule("That dataset does not exist.".into()))
}

/// The screen a dataset shows the records of.
fn screen_of(d: &Dataset) -> Option<&'static crate::meta::Res> {
    d.key.strip_prefix("screen:").and_then(crate::meta::find)
}

/// The screen a dataset was built from, records or lines, whose own rights also apply.
fn rights_of(d: &Dataset) -> Option<&'static crate::meta::Res> {
    d.key.strip_prefix("screen:").or_else(|| d.key.strip_prefix("lines:")).and_then(crate::meta::find)
}

fn may_use(ctx: &Ctx, d: &Dataset) -> bool {
    match rights_of(d) {
        Some(r) => ctx.can_res(r, "read"),
        None => ctx.can(&format!("{}.read", d.module)),
    }
}

/// A column of a screen's dataset is that screen's field, and follows the role's rule for it.
fn field_closed(ctx: &Ctx, d: &Dataset, key: &str) -> bool {
    rights_of(d).is_some_and(|r| ctx.field_hidden(r.name, key))
}

/// The datasets this person may build on.
pub async fn datasets(ctx: Ctx) -> Json<Value> {
    let rows: Vec<Value> = all_datasets()
        .filter(|d| may_use(&ctx, d))
        .map(|d| {
            json!({"key": d.key, "title": d.title, "screen": rights_of(d).is_some(), "record": d.id.is_some(),
                "columns": d.cols.iter().filter(|c| !field_closed(&ctx, d, c.0)).map(|c| json!({"key": c.0, "label": c.1, "kind": c.2, "points_to": d.refs.iter().find(|r| r.0 == c.0).map(|r| r.2).filter(|k| all_datasets().any(|t| t.key == *k && may_use(&ctx, t)))})).collect::<Vec<_>>()})
        })
        .collect();
    Json(json!({"rows": rows}))
}

/// A set of data as one person may use it: its key and title, whether it was prepared by hand for reporting, and the
/// columns their role can see, as (key, label, kind). Used to tell the assistant what it may draft a report from.
pub struct Offered {
    pub key: &'static str,
    pub title: &'static str,
    pub prepared: bool,
    pub columns: Vec<(String, String, &'static str)>,
    /// Columns that point at a record in another set, as (column, that set's key).
    pub points: Vec<(String, &'static str)>,
    /// Sets brought in beside this one, in order, as (the column each is matched by, its key). Their columns are
    /// among `columns` as `j1.name`, `j2.name`. Empty for a set as it stands.
    pub joined: Vec<(String, &'static str)>,
}

pub fn offered(ctx: &Ctx) -> Vec<Offered> {
    all_datasets()
        .filter(|d| may_use(ctx, d))
        .map(|d| Offered {
            key: d.key,
            title: d.title,
            prepared: rights_of(d).is_none(),
            columns: d.cols.iter().filter(|c| !field_closed(ctx, d, c.0)).map(|c| (c.0.to_string(), c.1.to_string(), c.2)).collect(),
            points: d.refs.iter().filter(|r| !field_closed(ctx, d, r.0)).map(|r| (r.0.to_string(), r.2)).collect(),
            joined: vec![],
        })
        .collect()
}

/// Every set of data with all its columns, as someone with every right would be offered them. For scoring the assistant.
pub fn offered_everything() -> Vec<Offered> {
    all_datasets()
        .map(|d| Offered { key: d.key, title: d.title, prepared: rights_of(d).is_none(), columns: d.cols.iter().map(|c| (c.0.to_string(), c.1.to_string(), c.2)).collect(), points: d.refs.iter().map(|r| (r.0.to_string(), r.2)).collect(), joined: vec![] })
        .collect()
}

/// Runs a report someone else drafted, as this person, and says how many rows it gives. Refused exactly as it would
/// be if they had built it by hand.
pub async fn rows_of(c: &mut PgConnection, ctx: &Ctx, def: &Definition) -> Result<usize> {
    let out = execute(c, ctx, def).await?;
    Ok(out["rows"].as_array().map_or(0, |r| r.iter().filter(|x| x.get("_style").is_none()).count()))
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

/// More data set beside the first: each row matched to the rows already there by one column on either side.
#[derive(Deserialize, Clone)]
pub struct Join {
    pub dataset: String,
    /// A column of the data already there, such as `party_id` or `j1.item_id`; `_id` is the record itself.
    pub left: String,
    /// A column of this data; `_id` is the record itself.
    pub right: String,
    /// Keep rows that have no match here, with these columns left empty.
    #[serde(default)]
    pub keep_unmatched: bool,
}

/// A column worked out from two others, or from one and a number: a margin, a price times a quantity, a share.
#[derive(Deserialize, Clone)]
pub struct Calc {
    /// Its own short name. Used as `=name` wherever a column is named.
    pub key: String,
    pub label: String,
    /// A column, or an earlier worked-out column as `=name`.
    pub left: String,
    /// `add`, `sub`, `mul`, `div`, or `pct` for the left as a percentage of the right.
    pub op: String,
    #[serde(default)]
    pub right: Option<String>,
    /// A plain number to use in place of a second column.
    #[serde(default)]
    pub value: Option<String>,
    /// `money` or `qty`, when the usual guess isn't wanted.
    #[serde(default)]
    pub kind: Option<String>,
    /// Worked out from the totals of its two columns rather than row by row: a margin percentage for each customer
    /// is the total margin over the total sales, not the sum of each line's percentage.
    #[serde(default)]
    pub of_totals: bool,
}

#[derive(Deserialize, Clone)]
pub struct SortKey {
    pub key: String,
    #[serde(default)]
    pub descending: bool,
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
    #[serde(default)]
    pub joins: Vec<Join>,
    #[serde(default)]
    pub calcs: Vec<Calc>,
    pub columns: Vec<ColumnChoice>,
    #[serde(default)]
    pub filters: Vec<Filter>,
    /// Rows are kept when any one of the filters holds, rather than all of them.
    #[serde(default)]
    pub match_any: bool,
    /// What to order by, in turn. Used in place of `sort` when given.
    #[serde(default)]
    pub sorts: Vec<SortKey>,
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
    /// The printed page, laid out by hand. Without one, the report prints as a plain table.
    #[serde(default)]
    pub layout: Option<crate::layout::Layout>,
}

/// Where a report's data comes from: the first dataset as `a`, and any set beside it as `j1`, `j2` and so on.
/// A column is named by its key alone in the first, or as `j1.key` in another.
struct Plan {
    sources: Vec<(String, &'static Dataset)>,
    calcs: Vec<Calc>,
}

/// A column as the query uses it, whether it comes from the data or is worked out.
struct Found {
    label: String,
    kind: &'static str,
    sql: String,
    /// Worked out from totals, so it is already one figure for each group of rows.
    total: bool,
    /// A figure that can't be added to others of its kind and still mean anything, such as a percentage.
    lone: bool,
}

impl Plan {
    fn of(def: &Definition) -> Result<Plan> {
        if def.joins.len() > 6 {
            return rule("A report can combine up to seven sets of data.");
        }
        let mut sources = vec![("a".to_string(), dataset(&def.dataset)?)];
        for (i, j) in def.joins.iter().enumerate() {
            sources.push((format!("j{}", i + 1), dataset(&j.dataset)?));
        }
        if def.columns.len() > 100 || def.filters.len() > 100 {
            return rule("A report can have up to 100 columns and 100 filters.");
        }
        if def.calcs.len() > 20 {
            return rule("A report can have up to 20 worked-out columns.");
        }
        for (i, c) in def.calcs.iter().enumerate() {
            if c.key.is_empty() || c.key.len() > 16 || !c.key.chars().all(|x| x.is_ascii_lowercase() || x.is_ascii_digit()) || def.calcs[..i].iter().any(|o| o.key == c.key) {
                return rule("That worked-out column cannot be read.");
            }
            if c.label.trim().is_empty() || c.label.chars().count() > 60 {
                return rule("Give each worked-out column a name of up to 60 characters.");
            }
        }
        Ok(Plan { sources, calcs: def.calcs.clone() })
    }

    fn joined(&self) -> bool {
        self.sources.len() > 1
    }

    fn base(&self) -> &'static Dataset {
        self.sources[0].1
    }

    /// Which source a key names, and its name there. Only sources up to `within` can be named.
    fn place<'k>(&self, key: &'k str, within: usize) -> Result<(usize, &'k str)> {
        match key.split_once('.') {
            None => Ok((0, key)),
            Some((alias, name)) => self.sources[..within].iter().position(|s| s.0 == alias).map(|i| (i, name)).ok_or_else(|| AppError::Rule(format!("This report has no data called '{alias}'."))),
        }
    }

    /// Any column by its key: one of the data's own, or a worked-out one as `=name`.
    fn find(&self, key: &str) -> Result<Found> {
        match key.strip_prefix('=') {
            Some(name) => {
                let at = self.calcs.iter().position(|c| c.key == name).ok_or_else(|| AppError::Rule("This report uses a worked-out column that is no longer there.".into()))?;
                self.calc(at)
            }
            None => {
                let (_, c, sql) = self.col(key)?;
                Ok(Found { label: c.1.to_string(), kind: c.2, sql, total: false, lone: false })
            }
        }
    }

    /// A worked-out column as SQL. Its parts are only ever columns of the data, earlier worked-out columns and a
    /// number that has been read as one, so nothing typed becomes part of the query.
    fn calc(&self, at: usize) -> Result<Found> {
        let c = &self.calcs[at];
        let part = |key: &str| -> Result<Found> {
            // Only what was worked out before it, so two can never depend on each other.
            if let Some(name) = key.strip_prefix('=')
                && !self.calcs[..at].iter().any(|o| o.key == name)
            {
                return rule(format!("{} can only use worked-out columns that come before it.", c.label));
            }
            let f = self.find(key)?;
            if !matches!(f.kind, "money" | "qty") {
                return rule(format!("{} is worked out from figures, and {} is not one.", c.label, f.label));
            }
            if f.total {
                return rule(format!("{} uses {}, which is worked out from totals and can't be used again.", c.label, f.label));
            }
            Ok(f)
        };
        let left = part(&c.left)?;
        let wrap = |f: &Found| if c.of_totals { format!("sum({})", f.sql) } else { format!("({})::numeric", f.sql) };
        let (right_sql, right_kind) = match (&c.right, &c.value) {
            (Some(k), _) if !k.is_empty() => {
                let r = part(k)?;
                (wrap(&r), r.kind)
            }
            (_, Some(v)) => {
                let n: Decimal = v.trim().parse().map_err(|_| AppError::Rule(format!("{} needs a second column or a number.", c.label)))?;
                (format!("({n})::numeric"), "qty")
            }
            _ => return rule(format!("{} needs a second column or a number.", c.label)),
        };
        let l = wrap(&left);
        let (expr, guess) = match c.op.as_str() {
            "add" => (format!("{l} + {right_sql}"), left.kind),
            "sub" => (format!("{l} - {right_sql}"), left.kind),
            "mul" => (format!("{l} * {right_sql}"), if left.kind == "money" || right_kind == "money" { "money" } else { "qty" }),
            "div" => (format!("{l} / nullif({right_sql}, 0)"), "qty"),
            "pct" => (format!("100 * {l} / nullif({right_sql}, 0)"), "qty"),
            _ => return rule("A worked-out column adds, takes away, multiplies, divides or gives a percentage."),
        };
        // Each step carries the whole of the ones it rests on, so a few that double up would grow without end.
        if expr.len() > 20_000 {
            return rule(format!("{} is worked out in too many steps. Use fewer worked-out columns in it.", c.label));
        }
        let kind = match c.kind.as_deref() {
            Some("money") => "money",
            Some("qty") => "qty",
            _ => guess,
        };
        let lone = matches!(c.op.as_str(), "div" | "pct") || (c.of_totals && c.op == "mul");
        Ok(Found { label: c.label.trim().to_string(), kind, sql: format!("round(({expr})::numeric, {})", if kind == "money" { 2 } else { 4 }), total: c.of_totals, lone })
    }

    /// The columns of the data a key rests on, for checking each against the person's rights.
    fn leaves(&self, key: &str, out: &mut Vec<(&'static Dataset, &'static str)>) -> Result<()> {
        match key.strip_prefix('=') {
            Some(name) => {
                let c = self.calcs.iter().find(|c| c.key == name).ok_or_else(|| AppError::Rule("This report uses a worked-out column that is no longer there.".into()))?;
                self.leaves(&c.left, out)?;
                if let Some(r) = c.right.as_deref().filter(|r| !r.is_empty()) {
                    // A worked-out column can only name ones before it, so this always comes to an end.
                    if r.strip_prefix('=') != Some(name) {
                        self.leaves(r, out)?;
                    }
                }
            }
            None => {
                let (d, c, _) = self.col(key)?;
                out.push((d, c.0));
            }
        }
        Ok(())
    }

    /// A column, and the SQL that gives its value.
    fn col(&self, key: &str) -> Result<(&'static Dataset, &'static Col, String)> {
        let (i, name) = self.place(key, self.sources.len())?;
        let d = self.sources[i].1;
        let c = d.cols.iter().find(|c| c.0 == name).ok_or_else(|| AppError::Rule(format!("{} has no column '{name}'.", d.title)))?;
        let sql = if self.joined() { format!("{}.\"{}\"", self.sources[i].0, c.0) } else { c.3.to_string() };
        Ok((d, c, sql))
    }

    /// One side of a match. Two sides that each name a record are matched on the record; otherwise on what they show.
    fn side(&self, key: &str, within: usize, only: Option<usize>) -> Result<(usize, &'static str, bool)> {
        let (i, name) = self.place(key, within)?;
        if only.is_some_and(|o| o != i) {
            return rule("Match the new data by one of its own columns.");
        }
        let d = self.sources[i].1;
        if name == "_id" {
            return if d.id.is_some() { Ok((i, "_id", true)) } else { rule(format!("{} is not a list of records, so match it by one of its columns.", d.title)) };
        }
        let c = d.cols.iter().find(|c| c.0 == name).ok_or_else(|| AppError::Rule(format!("{} has no column '{name}'.", d.title)))?;
        Ok((i, c.0, d.refs.iter().any(|r| r.0 == c.0)))
    }

    /// The `from` of the query, ending in a `where` that more can be added to.
    fn from(&self, def: &Definition) -> Result<String> {
        if !self.joined() {
            return Ok(self.base().from.to_string());
        }
        // Each source is a query of its own columns under their own names, so the same name in two of them never clashes.
        let wrapped = |d: &Dataset| {
            let mut out: Vec<String> = d.cols.iter().map(|c| format!("{} as \"{}\"", c.3, c.0)).collect();
            out.extend(d.refs.iter().map(|r| format!("{} as \"{}__id\"", r.1, r.0)));
            out.extend(d.id.iter().map(|id| format!("{id} as \"_id\"")));
            format!("(select {} from {})", out.join(", "), d.from)
        };
        let mut sql = format!("{} a", wrapped(self.base()));
        for (n, j) in def.joins.iter().enumerate() {
            let (li, lname, lrec) = self.side(&j.left, n + 1, None)?;
            let (ri, rname, rrec) = self.side(&format!("j{}.{}", n + 1, j.right), n + 2, Some(n + 1))?;
            let stored = lrec && rrec;
            let name = |i: usize, k: &str| format!("{}.\"{k}{}\"", self.sources[i].0, if stored && k != "_id" { "__id" } else { "" });
            sql.push_str(&format!(" {} {} j{} on {}::text = {}::text", if j.keep_unmatched { "left join" } else { "join" }, wrapped(self.sources[n + 1].1), n + 1, name(li, lname), name(ri, rname)));
        }
        sql.push_str(" where true");
        Ok(sql)
    }

    /// Every column a definition touches, with the dataset it is in, so each can be checked against the person's rights.
    fn used(&self, def: &Definition) -> Result<Vec<(&'static Dataset, &'static str)>> {
        let mut out = vec![];
        let keys = def.columns.iter().map(|c| c.key.as_str()).chain(def.filters.iter().map(|f| f.key.as_str())).chain(def.group_by.iter().map(String::as_str)).chain(def.sort.iter().map(String::as_str)).chain(def.sorts.iter().map(|s| s.key.as_str())).chain(def.pivot.iter().flat_map(|p| [p.row.as_str(), p.column.as_str(), p.value.as_str()]));
        for k in keys {
            // Worked out first, which refuses anything that leans on itself, and then followed down to the data.
            self.find(k)?;
            self.leaves(k, &mut out)?;
        }
        for (n, j) in def.joins.iter().enumerate() {
            for (i, name, _) in [self.side(&j.left, n + 1, None)?, self.side(&format!("j{}.{}", n + 1, j.right), n + 2, Some(n + 1))?] {
                if name != "_id" {
                    out.push((self.sources[i].1, name));
                }
            }
        }
        Ok(out)
    }
}

fn like_text(v: &str) -> String {
    v.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn filters_sql(def: &Definition, plan: &Plan) -> Result<(Vec<String>, String)> {
    let mut binds: Vec<String> = vec![];
    let mut conds = vec![];
    for f in &def.filters {
        let found = plan.find(&f.key)?;
        if found.total {
            return rule(format!("{} is worked out from totals, so rows can't be filtered by it.", found.label));
        }
        let (c, sql) = ((f.key.as_str(), found.label.as_str(), found.kind), found.sql.as_str());
        let cast = match c.2 {
            "date" => "::date",
            "money" | "qty" => "::numeric",
            _ => "::text",
        };
        match f.op.as_str() {
            "empty" => {
                conds.push(format!("coalesce({sql}::text, '') = ''"));
                continue;
            }
            "not_empty" => {
                conds.push(format!("coalesce({sql}::text, '') <> ''"));
                continue;
            }
            _ => {}
        }
        if f.ask && f.value.trim().is_empty() {
            continue;
        }
        if f.op == "between" {
            let (lo, hi) = f.value.split_once(',').map(|(a, b)| (a.trim(), b.trim())).filter(|(a, b)| !(a.is_empty() && b.is_empty()) || f.ask).ok_or_else(|| AppError::Rule(format!("{} needs a first or a last value.", c.1)))?;
            // One end left blank is a range open at that end: from a date onwards, or up to one.
            let mut ends = vec![];
            for (v, op) in [(lo, ">="), (hi, "<=")].into_iter().filter(|(v, _)| !v.is_empty()) {
                binds.push(v.to_string());
                ends.push(format!("{sql}{cast} {op} ${}{cast}", binds.len()));
            }
            if !ends.is_empty() {
                conds.push(format!("({})", ends.join(" and ")));
            }
            continue;
        }
        let n = binds.len() + 1;
        let (bind, cond) = match f.op.as_str() {
            "eq" => (f.value.clone(), format!("{sql}{cast} = ${n}{cast}")),
            "ne" => (f.value.clone(), format!("{sql}{cast} is distinct from ${n}{cast}")),
            "gt" => (f.value.clone(), format!("{sql}{cast} > ${n}{cast}")),
            "ge" => (f.value.clone(), format!("{sql}{cast} >= ${n}{cast}")),
            "lt" => (f.value.clone(), format!("{sql}{cast} < ${n}{cast}")),
            "le" => (f.value.clone(), format!("{sql}{cast} <= ${n}{cast}")),
            "contains" => (format!("%{}%", like_text(&f.value)), format!("{sql}::text ilike ${n}")),
            "not_contains" => (format!("%{}%", like_text(&f.value)), format!("coalesce({sql}::text, '') not ilike ${n}")),
            "starts" => (format!("{}%", like_text(&f.value)), format!("{sql}::text ilike ${n}")),
            "ends" => (format!("%{}", like_text(&f.value)), format!("{sql}::text ilike ${n}")),
            _ => return rule("That filter does not exist."),
        };
        binds.push(bind);
        conds.push(cond);
    }
    let wheres = if conds.is_empty() { String::new() } else { format!(" and ({})", conds.join(if def.match_any { " or " } else { " and " })) };
    Ok((binds, wheres))
}

fn compile_pivot(def: &Definition, plan: &Plan) -> Result<(String, Vec<String>, Vec<Value>, &'static str)> {
    let p = def.pivot.as_ref().expect("checked by the caller");
    let (row, col, val) = (plan.find(&p.row)?, plan.find(&p.column)?, plan.find(&p.value)?);
    if row.total || col.total || val.total {
        return rule("A pivot can't use a column worked out from totals.");
    }
    let (row_sql, col_sql, val_sql) = (&row.sql, &col.sql, &val.sql);
    let fun = match p.agg.as_deref().unwrap_or("sum") {
        "sum" if val.kind != "text" => "sum",
        "avg" if val.kind != "text" => "avg",
        "count" | "sum" | "avg" => "count",
        _ => return rule("A pivot can total, average or count."),
    };
    let (binds, wheres) = filters_sql(def, plan)?;
    let sql = format!("select to_jsonb(x) from (select {row_sql} as r, {col_sql} as k, {fun}({val_sql}) as v from {}{wheres} group by 1, 2 order by 1 nulls last, 2 nulls last limit {}) x", plan.from(def)?, ON_SCREEN + 1);
    let cols = vec![json!({"key": "r", "label": row.label, "kind": row.kind})];
    Ok((sql, binds, cols, plan.base().module))
}

/// The most rows a report shows on screen, and in a file, unless it was made to show fewer.
const ON_SCREEN: usize = 5000;
const IN_A_FILE: usize = 20000;

/// Turns a definition into SQL using only known text. Returns the query, its bound values and its columns.
pub fn compile(def: &Definition) -> Result<(String, Vec<String>, Vec<Value>, &'static str)> {
    compile_up_to(def, ON_SCREEN)
}

/// Asks for one row more than will be shown, so a report that has been cut short is known to have been.
fn compile_up_to(def: &Definition, most: usize) -> Result<(String, Vec<String>, Vec<Value>, &'static str)> {
    let plan = Plan::of(def)?;
    let d = plan.base();
    if def.columns.is_empty() && def.pivot.is_none() {
        return rule("Choose at least one column.");
    }
    if def.pivot.is_some() {
        return compile_pivot(def, &plan);
    }
    let mut select = vec![];
    let mut group = vec![];
    let mut cols = vec![];
    let founds: Vec<Found> = def.columns.iter().map(|c| plan.find(&c.key)).collect::<Result<_>>()?;
    let any_agg = def.columns.iter().any(|c| c.agg.is_some()) || founds.iter().any(|f| f.total);
    for (i, choice) in def.columns.iter().enumerate() {
        let found = &founds[i];
        let (c, sql) = ((choice.key.as_str(), found.label.as_str(), found.kind), found.sql.as_str());
        // A figure worked out from totals is already one for each group, however it was asked to be shown.
        if found.total {
            select.push(format!("{sql} as c{i}"));
            cols.push(json!({"key": format!("c{i}"), "label": c.1, "kind": c.2, "no_total": found.lone}));
            continue;
        }
        match choice.agg.as_deref() {
            None if found.lone => {
                select.push(format!("{sql} as c{i}"));
                group.push(format!("{}", i + 1));
                cols.push(json!({"key": format!("c{i}"), "label": c.1, "kind": c.2, "no_total": true}));
            }
            None => {
                select.push(format!("{sql} as c{i}"));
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
                select.push(format!("{fun}({sql}) as c{i}"));
                cols.push(json!({"key": format!("c{i}"), "label": format!("{label} {}", c.1.to_lowercase()), "kind": kind}));
            }
        }
    }
    let (binds, wheres) = filters_sql(def, &plan)?;
    // A plain list of a screen's records knows which record each row is, so a click can open it.
    if !any_agg && !plan.joined() && screen_of(d).is_some() {
        select.push("t.id as _id".to_string());
    }
    let mut sql = format!("select to_jsonb(x) from (select {} from {}{wheres}", select.join(", "), plan.from(def)?);
    if any_agg && !group.is_empty() {
        sql.push_str(&format!(" group by {}", group.join(", ")));
    }
    let mut leading: Vec<String> = vec![];
    for g in &def.group_by {
        let i = def.columns.iter().position(|c| c.key == *g && c.agg.is_none()).ok_or_else(|| AppError::Rule("Group by one of the report's columns that is shown as itself.".into()))?;
        leading.push(format!("{}", i + 1));
    }
    let at = |k: &str| def.columns.iter().position(|c| c.key == *k).ok_or_else(|| AppError::Rule("Sort by one of the report's columns.".into()));
    let mut order = vec![];
    if def.sorts.is_empty() {
        order.push(match &def.sort {
            Some(k) => format!("{}{}", at(k)? + 1, if def.descending { " desc" } else { "" }),
            None => "1".to_string(),
        });
    } else {
        if def.sorts.len() > 5 {
            return rule("A report can be sorted by up to five columns.");
        }
        for k in &def.sorts {
            order.push(format!("{}{}", at(&k.key)? + 1, if k.descending { " desc" } else { "" }));
        }
    }
    let limit = def.limit.map_or(most as i64 + 1, |n| n.clamp(1, 20000));
    leading.extend(order);
    sql.push_str(&format!(" order by {} nulls last limit {limit}) x", leading.join(" nulls last, ")));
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
        .filter(|(i, c)| matches!(c["kind"].as_str(), Some("money" | "qty")) && c["no_total"] != true && matches!(def.columns.get(*i).and_then(|x| x.agg.as_deref()), None | Some("sum" | "count")))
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

/// A number as people write it: 5,000.
fn thousands(n: usize) -> String {
    let d = n.to_string();
    d.bytes().enumerate().flat_map(|(i, b)| (i > 0 && (d.len() - i).is_multiple_of(3)).then_some(',').into_iter().chain([b as char])).collect()
}

async fn execute(c: &mut PgConnection, ctx: &Ctx, def: &Definition) -> Result<Value> {
    execute_up_to(c, ctx, def, ON_SCREEN).await
}

async fn execute_up_to(c: &mut PgConnection, ctx: &Ctx, def: &Definition, most: usize) -> Result<Value> {
    let plan = Plan::of(def)?;
    let d = plan.base();
    // Every set of data in the report is one this person could open by itself, and every column one they could see there.
    // Asked before anything else, so a mistake in the report says nothing about data that is closed to them.
    if !may_use(ctx, d) {
        ctx.need(&format!("{}.read", d.module))?;
        return Err(AppError::Forbidden("Your role does not allow that data.".into()));
    }
    if plan.sources.iter().any(|s| !may_use(ctx, s.1)) {
        return Err(AppError::Forbidden("Your role does not allow some of this report's data.".into()));
    }
    let (sql, binds, cols, _) = compile_up_to(def, most)?;
    if let Some((_, k)) = plan.used(def)?.into_iter().find(|(d, k)| field_closed(ctx, d, k)) {
        return Err(AppError::Forbidden(format!("This report uses {k}, which your role cannot see.")));
    }
    let mut q = sqlx::query_scalar::<_, Value>(AssertSqlSafe(sql));
    for b in &binds {
        q = q.bind(b);
    }
    let mut rows = q.fetch_all(&mut *c).await?;
    let mut cut = Value::Null;
    let (cols, rows) = if def.pivot.is_some() {
        if rows.len() > ON_SCREEN {
            return rule("That is too much for one pivot. Choose something with fewer values, or add a filter.");
        }
        to_pivot(&cols[0], rows)?
    } else {
        let short = def.limit.is_none() && rows.len() > most;
        if short {
            rows.truncate(most);
        }
        let mut out = with_subtotals(def, rows, &cols);
        if short {
            // The last row is a total of what is shown, or a row to say so if nothing is totalled. Either way it says
            // what it leaves out, on screen, in a file and on paper, so it is never taken for the whole.
            let first = cols[0]["key"].as_str().unwrap_or("c0").to_string();
            let says = format!("Only the first {} rows", thousands(most));
            if out.last().is_none_or(|r| r["_style"] != "total") {
                out.push(json!({"_style": "total"}));
            }
            if let Some(Value::Object(last)) = out.last_mut() {
                last.insert(first, json!(says));
            }
            cut = json!(says);
        }
        (cols, out)
    };
    let chart = def.chart.as_ref().filter(|_| def.pivot.is_none()).and_then(|ch| {
        let at = |k: &str| def.columns.iter().position(|x| x.key == k).map(|i| format!("c{i}"));
        Some(json!({"kind": ch.kind, "x": at(&ch.x)?, "y": at(&ch.y)?}))
    });
    Ok(json!({"columns": cols, "rows": rows, "title": def.title, "chart": chart, "cut": cut, "link": screen_of(d).filter(|_| !plan.joined() && !def.columns.iter().any(|x| x.agg.is_some()) && def.pivot.is_none()).map(|r| r.name)}))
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
    execute_up_to(c, ctx, &def, IN_A_FILE).await
}

pub async fn run_saved(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let (def, _) = saved(&mut tx, &ctx, id).await?;
    let out = execute(&mut tx, &ctx, &with_answers(def, &q)).await?;
    tx.commit().await?;
    Ok(Json(out))
}

async fn saved_table(ctx: &Ctx, st: &AppState, id: Uuid, q: &HashMap<String, String>) -> Result<(crate::data_io::Table, String, Value)> {
    let mut tx = ctx.begin(st).await?;
    let (def, name) = saved(&mut tx, ctx, id).await?;
    let out = execute_up_to(&mut tx, ctx, &with_answers(def, q), IN_A_FILE).await?;
    tx.commit().await?;
    let table = crate::data_io::Table {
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
    Ok(attachment(&name, "csv", "text/csv; charset=utf-8", crate::data_io::to_csv(&table)?))
}

pub async fn export_saved_xlsx(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    let (table, name, _) = saved_table(&ctx, &st, id, &q).await?;
    Ok(attachment(&name, "xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", crate::data_io::to_xlsx(&table)?))
}

/// A report on its own designed page. The rows are the ones the report gave this person, and nothing else is read.
async fn designed_pdf(c: &mut PgConnection, ctx: &Ctx, def: &Definition, l: &crate::layout::Layout, out: &Value, title: &str) -> Result<Vec<u8>> {
    let l = &l.placed(&def.columns.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), &[])?;
    // A percentage is shown as a figure but never added up at the foot of a group.
    let columns: Vec<(String, String, String)> = out["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["label"].as_str().unwrap_or("").to_string(), if c["no_total"] == true { "ratio".to_string() } else { c["kind"].as_str().unwrap_or("text").to_string() })).collect();
    // Subtotals worked out for the screen are left out: the page adds up its own, where its design asks for them.
    let rows: Vec<Value> = out["rows"].as_array().into_iter().flatten().filter(|r| r.get("_style").is_none()).cloned().collect();
    let group = def.group_by.first().and_then(|g| def.columns.iter().position(|c| c.key == *g)).map(|i| format!("c{i}"));
    let brand = crate::documents::branding(c, ctx.tenant_id).await?;
    let date = crate::documents::fmt_date(chrono::Local::now().date_naive());
    // A page laid out by hand adds up its own figures, so it says at the top that it isn't all of them.
    let notice = out["cut"].as_str().map(|s| format!("{s} are here. Add a filter to see the rest.")).unwrap_or_default();
    let src = crate::layout::Source { columns: &columns, rows: &rows, group: group.as_deref(), title, company: &brand.name, date: &date, extras: &[], notice: &notice };
    Ok(crate::layout::to_pdf(l, &src, brand.logo.as_deref().and_then(crate::pdf::read_jpeg)))
}

pub async fn export_saved_pdf(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    let mut tx = ctx.begin(&st).await?;
    let (def, name) = saved(&mut tx, &ctx, id).await?;
    let def = with_answers(def, &q);
    let out = execute(&mut tx, &ctx, &def).await?;
    let title = out["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(&name).to_string();
    let bytes = match def.layout.as_ref().filter(|_| def.pivot.is_none()) {
        Some(l) => designed_pdf(&mut tx, &ctx, &def, l, &out, &title).await?,
        None => {
            let table = crate::data_io::Table {
                columns: out["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["label"].as_str().unwrap_or("").to_string(), c["kind"].as_str().unwrap_or("text").to_string())).collect(),
                rows: out["rows"].as_array().cloned().unwrap_or_default(),
            };
            crate::documents::report_pdf(&mut tx, ctx.tenant_id, &title, None, &table).await?
        }
    };
    tx.commit().await?;
    Ok(attachment(&name, "pdf", "application/pdf", bytes))
}

/// The page as it stands in the designer, before it is saved, to look at while laying it out.
pub async fn preview_pdf(ctx: Ctx, State(st): State<AppState>, Json(def): Json<Definition>) -> Result<Response> {
    let Some(l) = def.layout.clone() else { return rule("This report has no page laid out yet.") };
    if def.pivot.is_some() {
        return rule("A pivot prints as a table. Take the pivot off to lay out a page.");
    }
    let mut tx = ctx.begin(&st).await?;
    let out = execute(&mut tx, &ctx, &def).await?;
    let title = def.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Report".to_string());
    let bytes = designed_pdf(&mut tx, &ctx, &def, &l, &out, &title).await?;
    tx.commit().await?;
    Ok(axum::response::IntoResponse::into_response(([(axum::http::header::CONTENT_TYPE, "application/pdf".to_string()), (axum::http::header::CONTENT_DISPOSITION, "inline; filename=\"preview.pdf\"".to_string())], bytes)))
}

/// A dashboard's panels are checked on saving: each names a saved report and how to show it, and nothing else.
pub fn validate_dashboard(body: &serde_json::Map<String, Value>) -> Result<()> {
    let Some(widgets) = body.get("widgets") else { return Ok(()) };
    let Some(list) = widgets.as_array() else { return rule("A dashboard's panels are a list.") };
    if list.len() > 40 {
        return rule("A dashboard holds up to 40 panels.");
    }
    for w in list {
        let Some(o) = w.as_object() else { return rule("That panel cannot be read.") };
        if o.keys().any(|k| !matches!(k.as_str(), "kind" | "report_id" | "title" | "width" | "column" | "rows")) {
            return rule("That panel cannot be read.");
        }
        if !matches!(w["kind"].as_str(), Some("figure" | "chart" | "table")) {
            return rule("A panel is a figure, a chart or a table.");
        }
        if !matches!(w["width"].as_str(), None | Some("quarter" | "third" | "half" | "full")) {
            return rule("A panel is a quarter, a third, a half or the full width.");
        }
        if w["report_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()).is_none() {
            return rule("Choose a saved report for each panel.");
        }
        if [&w["title"], &w["column"]].iter().any(|v| !(v.is_null() || v.as_str().is_some_and(|s| s.chars().count() <= 80))) {
            return rule("A panel's title is up to 80 characters.");
        }
        if !(w["rows"].is_null() || w["rows"].as_i64().is_some_and(|n| (1..=100).contains(&n))) {
            return rule("A table panel shows between 1 and 100 rows.");
        }
    }
    Ok(())
}

/// Everything a dashboard's panels need, run for whoever is looking. Each saved report runs once, as them, through
/// the same checks as opening it: a report their role can't see, or built on data closed to them, gives that panel
/// a reason in place of figures, and the rest of the dashboard still draws.
pub async fn dashboard_data(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("reports.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row = sqlx::query("select name, role_id, widgets, version from dashboards where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let widgets: Value = row.get("widgets");
    let mut reports = serde_json::Map::new();
    let ids: Vec<Uuid> = widgets.as_array().into_iter().flatten().filter_map(|w| w["report_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())).collect();
    for rid in ids {
        if reports.contains_key(&rid.to_string()) {
            continue;
        }
        // Each in a step of its own, so one that fails leaves the others standing.
        let mut step = sqlx::Acquire::begin(&mut *tx).await?;
        let name: Option<String> = sqlx::query_scalar("select name from custom_reports where id = $1").bind(rid).fetch_optional(&mut *step).await?;
        let out = run_definition(&mut step, &ctx, rid).await;
        let entry = match out {
            Ok(mut v) => {
                step.commit().await?;
                v["name"] = json!(name);
                v
            }
            Err(e) => {
                step.rollback().await?;
                json!({"error": match e {
                    AppError::Forbidden(_) => "Your role can't see the data this panel shows.".to_string(),
                    AppError::NotFound => "This panel's report has been removed, or is kept for another role.".to_string(),
                    AppError::Rule(m) => m,
                    _ => "This panel couldn't be drawn.".to_string(),
                }})
            }
        };
        reports.insert(rid.to_string(), entry);
    }
    tx.commit().await?;
    Ok(Json(json!({"id": id, "name": row.get::<String, _>("name"), "role_id": row.get::<Option<Uuid>, _>("role_id"), "version": row.get::<i32, _>("version"), "widgets": widgets, "reports": reports})))
}

/// Checked on saving, so a broken report shows at once and only people who can see a dataset can save over it.
pub fn validate_saved(ctx: &Ctx, body: &serde_json::Map<String, Value>) -> Result<()> {
    let Some(def) = body.get("definition") else { return Ok(()) };
    let def: Definition = serde_json::from_value(def.clone()).map_err(|_| AppError::Rule("That report definition cannot be read.".into()))?;
    compile(&def)?;
    let plan = Plan::of(&def)?;
    plan.used(&def)?;
    if let Some(l) = &def.layout {
        l.placed(&def.columns.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), &[])?;
    }
    if plan.sources.iter().all(|s| may_use(ctx, s.1)) { Ok(()) } else { Err(AppError::Forbidden("Your role does not allow that data.".into())) }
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
