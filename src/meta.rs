//! Screen and API definitions. Each resource is described once here; the generic API, the web UI,
//! CSV import/export and the OpenAPI document are all driven from these definitions.
//! Identifiers in generated SQL come only from this file, never from a request.
use serde::Serialize;
use std::sync::LazyLock;

#[derive(Serialize, Clone, Debug)]
pub struct Field {
    pub name: &'static str,
    pub label: &'static str,
    pub kind: &'static str, // text longtext int decimal money qty date bool enum ref tags
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub readonly: bool,
    pub list: bool,
    /// Tucked under More details on the form, unless it has a value.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<&'static str>,
    /// When a reference is picked, copy these columns of the chosen record into sibling fields: (field, source column).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fill: Vec<(&'static str, &'static str)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<&'static str>,
}

fn f(name: &'static str, label: &'static str, kind: &'static str) -> Field {
    Field { name, label, kind, required: false, readonly: false, list: false, more: false, options: vec![], target: None, fill: vec![], default: None }
}
impl Field {
    fn req(mut self) -> Self {
        self.required = true;
        self
    }
    fn ro(mut self) -> Self {
        self.readonly = true;
        self
    }
    fn more_(mut self) -> Self {
        self.more = true;
        self
    }
    fn ls(mut self) -> Self {
        self.list = true;
        self
    }
    fn def(mut self, d: &'static str) -> Self {
        self.default = Some(d);
        self
    }
    fn fill(mut self, m: &[(&'static str, &'static str)]) -> Self {
        self.fill = m.to_vec();
        self
    }
}
fn text(n: &'static str, l: &'static str) -> Field {
    f(n, l, "text")
}
fn long(n: &'static str, l: &'static str) -> Field {
    f(n, l, "longtext")
}
fn date(n: &'static str, l: &'static str) -> Field {
    f(n, l, "date")
}
fn money(n: &'static str, l: &'static str) -> Field {
    f(n, l, "money")
}
fn qty(n: &'static str, l: &'static str) -> Field {
    f(n, l, "qty")
}
fn dec(n: &'static str, l: &'static str) -> Field {
    f(n, l, "decimal")
}
fn int(n: &'static str, l: &'static str) -> Field {
    f(n, l, "int")
}
fn boolean(n: &'static str, l: &'static str) -> Field {
    f(n, l, "bool")
}
fn en(n: &'static str, l: &'static str, o: &[&'static str]) -> Field {
    let mut x = f(n, l, "enum");
    x.options = o.to_vec();
    x
}
fn rf(n: &'static str, l: &'static str, t: &'static str) -> Field {
    let mut x = f(n, l, "ref");
    x.target = Some(t);
    x
}
/// Where an income or expense account counts in a sole trader's quarterly updates to HMRC.
pub const INCOME_TAX_CATEGORIES: &[&str] = &[
    "turnover", "other_income", "not_reported", "cost_of_goods", "subcontractors", "wages_and_staff", "car_van_and_travel", "premises",
    "repairs_and_maintenance", "office_and_admin", "entertainment", "advertising", "loan_interest", "bank_and_finance_charges", "bad_debts",
    "professional_fees", "depreciation", "other_expenses",
];

fn status(o: &[&'static str]) -> Field {
    en("status", "Status", o).ro().ls()
}

#[derive(Serialize, Clone, Debug)]
pub struct Action {
    pub name: &'static str,
    pub label: &'static str,
    /// The statuses a record's action shows in. On a collection action, company settings it shows under, as
    /// "setting:value"; the server still decides.
    pub when: Vec<&'static str>,
    pub perm: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<&'static str>,
    pub params: Vec<Field>,
    pub primary: bool,
}

fn act(name: &'static str, label: &'static str, when: &[&'static str], perm: &'static str) -> Action {
    Action { name, label, when: when.to_vec(), perm, confirm: None, params: vec![], primary: false }
}
impl Action {
    fn confirm(mut self, c: &'static str) -> Self {
        self.confirm = Some(c);
        self
    }
    fn params(mut self, p: Vec<Field>) -> Self {
        self.params = p;
        self
    }
    fn primary(mut self) -> Self {
        self.primary = true;
        self
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Lines {
    pub table: &'static str,
    pub fk: &'static str,
    pub title: &'static str,
    pub fields: Vec<Field>,
    /// Lines come from the source document: they can be edited or removed, but not added.
    pub fixed: bool,
    /// Every line has to stay, like a budget's twelve months: none can be removed either.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
    /// Only shown while a field on the record has this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_when: Option<(&'static str, &'static str)>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Link {
    pub label: &'static str,
    pub path: &'static str,
    pub when: Vec<&'static str>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Res {
    pub name: &'static str,
    pub title: &'static str,
    pub singular: &'static str,
    pub module: &'static str,
    #[serde(skip)]
    pub table: &'static str,
    #[serde(skip)]
    pub label_sql: &'static str,
    #[serde(skip)]
    pub search: Vec<&'static str>,
    #[serde(skip)]
    pub fixed: Vec<(&'static str, &'static str)>,
    pub order: &'static str,
    #[serde(skip)]
    pub hidden: Vec<&'static str>,
    #[serde(skip)]
    pub number: Option<(&'static str, &'static str)>,
    /// Kept on the row so a lookup can fill sibling fields.
    #[serde(skip)]
    pub lookup_extra: Vec<&'static str>,
    #[serde(skip)]
    pub recalc: Option<&'static str>,
    /// Read-only figures worked out when a row is read: (field, SQL over the row alias t).
    #[serde(skip)]
    pub computed: Vec<(&'static str, &'static str)>,
    pub fields: Vec<Field>,
    pub lines: Option<Lines>,
    pub actions: Vec<Action>,
    pub collection_actions: Vec<Action>,
    /// Files to download for a record.
    pub links: Vec<Link>,
    pub edit_when: Vec<&'static str>,
    pub delete_when: Vec<&'static str>,
    pub can_create: bool,
    pub can_edit: bool,
    pub can_delete: bool,
    pub importable: bool,
    pub nav: bool,
    pub printable: bool,
}

impl Res {
    pub fn perm(&self, op: &str) -> String {
        format!("{}.{}", self.module, op)
    }
    pub fn field(&self, n: &str) -> Option<&Field> {
        self.fields.iter().find(|x| x.name == n)
    }
    /// A stored column, as opposed to a computed figure. Only these can be sorted or filtered on.
    pub fn column(&self, n: &str) -> Option<&Field> {
        self.field(n).filter(|f| !self.computed.iter().any(|c| c.0 == f.name))
    }
}

fn base(name: &'static str, title: &'static str, singular: &'static str, module: &'static str, table: &'static str, label: &'static str, order: &'static str) -> Res {
    Res {
        name,
        title,
        singular,
        module,
        table,
        label_sql: label,
        order,
        can_create: true,
        can_edit: true,
        can_delete: true,
        nav: true,
        ..Default::default()
    }
}

fn master(r: Res, search: &[&'static str], fields: Vec<Field>) -> Res {
    Res { search: search.to_vec(), fields, importable: true, ..r }
}

fn doc_lines_open(mut r: Res) -> Res {
    r.edit_when = vec!["open"];
    r.delete_when = vec!["open"];
    r
}

fn doc_status_rules(mut r: Res) -> Res {
    r.edit_when = vec!["draft"];
    r.delete_when = vec!["draft"];
    r
}

fn doc_status_only(mut r: Res, when: &'static [&'static str]) -> Res {
    r.edit_when = when.to_vec();
    r.delete_when = when.to_vec();
    r
}

fn doc_status_rules_holiday(mut r: Res) -> Res {
    r.edit_when = vec!["requested"];
    r.delete_when = vec!["requested"];
    r
}

fn invoice_lines_meta(ar: bool) -> Lines {
    let item = rf("item_id", "Item", "items").fill(if ar {
        &[("description", "name"), ("unit_price", "sale_price"), ("tax_code_id", "tax_code_id")]
    } else {
        &[("description", "name"), ("unit_price", "last_cost"), ("tax_code_id", "tax_code_id")]
    });
    Lines {
        table: "invoice_lines",
        fk: "invoice_id",
        show_when: None,
        title: "Lines",
        fixed: false,
        whole: false,
        fields: vec![
            item,
            text("description", "Description"),
            qty("qty", "Quantity").def("1"),
            dec("unit_price", "Unit price"),
            rf("tax_code_id", "Tax", "tax_codes"),
            rf("account_id", "Account", "accounts"),
            rf("project_id", "Project", "projects"),
            rf("cost_code_id", "Cost code", "cost_codes"),
            rf("cost_center_id", "Cost centre", "cost_centers"),
            dec("discount_percent", "Discount %"),
            boolean("is_materials", "Materials, no CIS"),
            int("defer_months", "Spread over months"),
            date("defer_start", "Spread from"),
            rf("promotion_id", "Promotion", "promotions").ro(),
            money("amount", "Amount").ro(),
            money("tax_amount", "Tax amount").ro(),
        ],
    }
}

fn recurring_action(perm: &'static str) -> Action {
    act("make_recurring", "Make recurring", &[], perm).params(vec![
        text("name", "Name this series").req(),
        en("frequency", "How often", &["weekly", "monthly", "quarterly", "yearly"]).req().def("monthly"),
        date("next_date", "First date").req().def("today"),
        date("end_date", "Last date, blank to keep going"),
        boolean("auto_release", "Release each one automatically"),
    ])
}

fn invoice(side: &'static str) -> Res {
    let ar = side == "ar";
    let (name, title, singular, module, party, party_label): (_, _, _, _, _, _) = if ar {
        ("ar_invoices", "Invoices", "Invoice", "ar", "customers", "Customer")
    } else {
        ("ap_bills", "Bills", "Bill", "ap", "vendors", "Vendor")
    };
    let void = act("void", "Void", &["released"], if ar { "ar.post" } else { "ap.post" })
        .confirm("Void this document? Its ledger entries are reversed.")
        .params(vec![date("date", "Reversal date").req().def("today")]);
    let release = act("release", "Release", &["draft"], if ar { "ar.post" } else { "ap.post" }).primary();
    let duplicate = act("duplicate", "Duplicate", &[], if ar { "ar.write" } else { "ap.write" });
    let repeat = recurring_action(if ar { "ar.post" } else { "ap.post" });
    let undo = act("undo", "Undo settlements", &["released"], if ar { "ar.post" } else { "ap.post" })
        .confirm("Take back the payments, credits and write-offs on this document? It reopens, and the money goes back on account.")
        .params(vec![rf("payment_id", "Only this payment, blank for all", if ar { "ar_payments" } else { "ap_payments" }), date("date", "Date").req().def("today")]);
    let release_held = act("release_retention", "Release retention", &["released"], if ar { "ar.post" } else { "ap.post" })
        .confirm("Bring the retention back into what is owed?")
        .params(vec![date("date", "Date").req().def("today"), date("due_date", "Now due")]);
    let write_off = act("write_off", "Write off", &["released"], if ar { "ar.post" } else { "ap.post" })
        .confirm("Write this off? It stops being owed, and the ledger records why.")
        .params(vec![money("amount", "Amount, blank for all that is open"), date("date", "Date").req().def("today"), rf("account_id", "Account, blank for the usual one", "accounts"), rf("reason_code_id", "Reason", "reason_codes")]);
    let apply = act("apply_credit", "Apply credit", &["released"], if ar { "ar.post" } else { "ap.post" }).params(vec![
        rf("invoice_id", "Open invoice", if ar { "ar_invoices" } else { "ap_bills" }).req(),
        money("amount", "Amount").req(),
        date("date", "Date").req().def("today"),
    ]);
    let refund = act("refund", "Refund", &["released"], if ar { "ar.post" } else { "ap.post" }).params(vec![
        rf("bank_account_id", "From bank account", "bank_accounts").req(),
        money("amount", "Amount, blank for all that is open"),
        date("date", "Date").req().def("today"),
        dec("rate", "Exchange rate, for another currency. Blank uses the rate for the day"),
    ]);
    let undo_refund = act("undo_refund", "Undo last refund", &["released"], if ar { "ar.post" } else { "ap.post" }).confirm("Undo the latest refund against this credit note? Its journal is reversed and the credit is open again. A refund given at a till is undone as a whole: the credit note and the return are voided, and the goods leave stock again.").params(vec![date("date", "Date").req().def("today")]);
    let fields = vec![
        text("number", "Number").ro().ls(),
        en("doc_type", "Type", &["invoice", "credit"]).def("invoice").ls(),
        rf("party_id", party_label, party).req().fill(&[("currency", "currency")]).ls(),
        date("date", "Date").req().def("today").ls(),
        date("due_date", "Due").ls(),
        rf("currency", "Currency", "currencies"),
        dec("rate", "Exchange rate"),
        rf("branch_id", "Branch", "branches"),
        rf("terms_id", "Terms", "payment_terms"),
        rf("salesperson_id", "Salesperson", "employees"),
        rf("reason_code_id", "Reason for a credit note", "reason_codes"),
        text("reference", if ar { "Customer reference" } else { "Vendor reference" }),
        long("notes", "Notes"),
        money("subtotal", "Subtotal").ro(),
        money("tax_total", "Tax").ro(),
        money("total", "Total").ro().ls(),
        money("open_balance", "Open balance").ro().ls(),
        dec("retainage_percent", "Retention %"),
        money("retained", "Retention held").ro(),
        date("discount_date", "Settlement discount until").ro(),
        money("discount_amount", "Settlement discount").ro(),
        status(&["draft", "released", "void"]),
    ];
    doc_status_rules(Res {
        search: vec!["number", "reference"],
        fixed: vec![("side", side)],
        number: Some(if ar { ("ar_invoice", "INV-") } else { ("ap_bill", "BILL-") }),
        recalc: Some(if ar { "ar" } else { "ap" }),
        fields,
        lines: Some(invoice_lines_meta(ar)),
        links: if ar {
            vec![Link { label: "Pro forma", path: "/api/pdf/pro-forma/{id}", when: vec!["draft"] }, Link { label: "PDF", path: "/api/pdf/ar_invoices/{id}", when: vec!["draft", "released", "void"] }, Link { label: "EDI file", path: "/api/edi/outbound/invoice/{id}", when: vec!["released"] }]
        } else {
            vec![Link { label: "PDF", path: "/api/pdf/ap_bills/{id}", when: vec!["draft", "released", "void"] }]
        },
        actions: if ar {
            vec![release, act("send_to_printer", "Send to printer", &["released"], "ar.post").params(vec![rf("printer_id", "Printer", "printers").req(), int("copies", "Copies").def("1")]), act("email", "Email", &["released"], "ar.post").params(vec![text("to", "Send to")]), act("pay_link", "Card payment link", &["released"], "ar.post"), apply, refund, undo_refund.clone(), act("cis_suffered", "CIS held back by the customer", &["released"], "ar.post").params(vec![money("amount", "Tax they held back").req(), date("date", "Date they paid").req().def("today")]), write_off, undo, release_held, void, duplicate, repeat]
        } else {
            vec![release, act("deduct_cis", "Make CIS deduction", &["released"], "ap.post").params(vec![money("paying", "Paying this much now, blank for the whole bill"), date("date", "Date of payment").req().def("today")]), apply, refund, undo_refund.clone(), write_off, undo, release_held, void, duplicate, repeat]
        },
        printable: true,
        collection_actions: if ar {
            vec![act("charge_interest", "Charge late payment interest", &[], "ar.post")
                .confirm("Raise interest invoices for overdue amounts, for customers marked for it?")
                .params(vec![date("date", "Up to").req().def("today"), dec("annual_percent", "Yearly rate, %").req()])]
        } else {
            vec![]
        },
        computed: vec![("retained", "(select coalesce(sum(a.amount), 0) from invoice_adjustments a where a.invoice_id = t.id and a.kind = 'retention')")],
        hidden: vec!["cash_vat_closed"],
        ..base(name, title, singular, module, "invoices", "number", "date desc, number desc")
    })
}

fn payment(side: &'static str) -> Res {
    let ar = side == "ar";
    let (name, title, singular, module, party, party_label) = if ar {
        ("ar_payments", "Customer payments", "Customer payment", "ar", "customers", "Customer")
    } else {
        ("ap_payments", "Vendor payments", "Vendor payment", "ap", "vendors", "Vendor")
    };
    let post = if ar { "ar.post" } else { "ap.post" };
    doc_status_rules(Res {
        search: vec!["number", "reference"],
        fixed: vec![("side", side)],
        number: Some(if ar { ("ar_payment", "RCPT-") } else { ("ap_payment", "PAY-") }),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", party_label, party).req().ls(),
            rf("bank_account_id", "Bank account", "bank_accounts").req().ls(),
            date("date", "Date").req().def("today").ls(),
            dec("rate", "Exchange rate"),
            money("amount", "Amount").req().ls(),
            money("unapplied", "Unapplied").ro().ls(),
            text("reference", "Reference"),
            status(&["draft", "released", "void"]),
        ],
        lines: Some(Lines {
            table: "payment_lines",
            fk: "payment_id",
            show_when: None,
            title: "Apply to",
            fixed: false,
            whole: false,
            fields: vec![
                rf("invoice_id", if ar { "Invoice" } else { "Bill" }, if ar { "ar_invoices" } else { "ap_bills" }).req().fill(&[("amount", "open_balance")]),
                money("amount", "Amount").req(),
                money("discount", "Discount taken").def("0"),
            ],
        }),
        collection_actions: {
            let mut v = vec![act("auto_apply", "Apply to oldest automatically", &[], post).confirm("Set unapplied payments and credits against each party's oldest open documents?").params(vec![date("date", "Date").req().def("today")])];
            if ar {
                v.push(act("email_receipts", "Email receipts for a day", &[], post).confirm("Email a receipt to every customer whose payment was received on this date?").params(vec![date("date", "Payments dated").req().def("today")]));
            }
            v
        },
        actions: vec![
            act("release", "Release", &["draft"], post).primary(),
            act("apply", "Apply", &["released"], post).params(vec![
                rf("invoice_id", if ar { "Open invoice" } else { "Open bill" }, if ar { "ar_invoices" } else { "ap_bills" }).req(),
                money("amount", "Amount").req(),
                date("date", "Date").req().def("today"),
            ]),
            act("email", if ar { "Email receipt" } else { "Email remittance advice" }, &["released"], post).params(vec![text("to", "Send to")]),
            act("undo", "Undo applications", &["released"], post)
                .confirm("Take this payment back off what it settled? Those documents reopen, and any discount it took is reversed.")
                .params(vec![rf("invoice_id", "Only this document, blank for all", if ar { "ar_invoices" } else { "ap_bills" }), date("date", "Date").req().def("today")]),
            act("void", "Void", &["released"], post)
                .confirm("Void this payment? Its ledger entries are reversed.")
                .params(vec![date("date", "Reversal date").req().def("today")]),
        ],
        links: vec![if ar { Link { label: "Receipt", path: "/api/pdf/ar_payments/{id}", when: vec!["released", "void"] } } else { Link { label: "Remittance advice", path: "/api/pdf/ap_payments/{id}", when: vec!["released", "void"] } }],
        ..base(name, title, singular, module, "payments", "number", "date desc, number desc")
    })
}

fn order_lines(ar: bool) -> Lines {
    let item = rf("item_id", "Item", "items").req().fill(if ar {
        &[("description", "name"), ("unit_price", "sale_price"), ("tax_code_id", "tax_code_id")]
    } else {
        &[("description", "name"), ("unit_price", "last_cost"), ("tax_code_id", "tax_code_id")]
    });
    let mut fields = vec![
        item,
        text("description", "Description"),
        qty("qty", "Quantity").req().def("1"),
        text("uom", "Unit"),
        dec("unit_price", "Unit price"),
        rf("tax_code_id", "Tax", "tax_codes"),
        money("amount", "Amount").ro(),
        money("tax_amount", "Tax amount").ro(),
    ];
    if !ar {
        fields.push(rf("cost_code_id", "Cost code", "cost_codes"));
    }
    if ar {
        fields.insert(5, dec("discount_percent", "Discount %"));
        fields.push(rf("promotion_id", "Promotion", "promotions").ro());
        fields.push(rf("configured_bom_id", "Parts for this one", "boms").ro());
        fields.push(boolean("drop_ship", "Drop ship"));
        fields.push(rf("vendor_id", "Drop ship vendor", "vendors"));
    }
    fields.push(date("due_date", if ar { "Wanted by" } else { "Expected" }));
    fields.push(if ar { qty("shipped_qty", "Shipped").ro() } else { qty("received_qty", "Received").ro() });
    Lines { table: if ar { "sales_order_lines" } else { "purchase_order_lines" }, fk: "order_id", show_when: None, title: "Lines", fixed: false, whole: false, fields }
}

// Built one module at a time, so the definitions read in menu order.
#[allow(clippy::vec_init_then_push)]
fn all() -> Vec<Res> {
    let mut v: Vec<Res> = vec![];
    // ---------- General ledger
    v.push(doc_status_rules(Res {
        search: vec!["number", "description"],
        number: Some(("journal", "JE-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            date("date", "Date").req().def("today").ls(),
            text("description", "Description").ls(),
            text("source", "Source").ro().ls(),
            money("debit_total", "Debits").ro().ls(),
            money("credit_total", "Credits").ro(),
            text("posted_by", "Posted by").ro(),
            status(&["draft", "posted", "reversed"]),
        ],
        lines: Some(Lines {
            table: "journal_lines",
            fk: "journal_id",
            show_when: None,
            title: "Lines",
            fixed: false,
            whole: false,
            fields: vec![
                rf("account_id", "Account", "accounts").req(),
                text("description", "Description"),
                money("debit", "Debit").def("0"),
                money("credit", "Credit").def("0"),
                rf("branch_id", "Branch", "branches"),
                rf("project_id", "Project", "projects"),
                rf("cost_code_id", "Cost code", "cost_codes"),
                rf("cost_center_id", "Cost centre", "cost_centers"),
            ],
        }),
        actions: vec![
            act("post", "Post", &["draft"], "gl.post").primary(),
            act("reverse", "Reverse", &["posted"], "gl.post")
                .confirm("Post a mirror-image journal to reverse this one?")
                .params(vec![date("date", "Reversal date").req().def("today")]),
            act("reclassify", "Move to another account", &["posted"], "gl.post").params(vec![
                rf("from_account", "From account", "accounts").req(),
                rf("to_account", "To account", "accounts").req(),
                money("amount", "Amount").req(),
                date("date", "Date").req().def("today"),
            ]),
            act("duplicate", "Duplicate", &[], "gl.write"),
            recurring_action("gl.post"),
        ],
        ..base("journals", "Journal entries", "Journal entry", "gl", "journals", "number", "date desc, number desc")
    }));
    v.push(master(
        Res { lookup_extra: vec!["type"], ..base("accounts", "Chart of accounts", "Account", "gl", "accounts", "code || ' ' || name", "code") },
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("type", "Type", &["asset", "liability", "equity", "income", "expense"]).req().ls(),
            text("section", "Report section").ls(),
            en("control", "Control account for", &["ar", "ap", "inventory", "grni"]).ls(),
            boolean("intercompany", "Intercompany, eliminated in group reports"),
            boolean("group_investment", "Holds what was paid for a group company. Tick Intercompany too"),
            en("income_tax_category", "Counts for Income Tax as", INCOME_TAX_CATEGORIES).more_(),
            dec("income_tax_disallowable", "Share not allowed for Income Tax, %").def("0").more_(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(Res {
        search: vec!["role"],
        fields: vec![text("role", "Purpose").req().ls(), rf("account_id", "Account", "accounts").req().ls()],
        ..base("account_defaults", "Default accounts", "Default account", "gl", "account_defaults", "role", "role")
    });
    v.push(Res {
        search: vec!["name"],
        can_delete: true,
        // A closed period only changes through Reopen, which needs the stronger permission.
        edit_when: vec!["open"],
        delete_when: vec!["open"],
        fields: vec![
            text("name", "Name").req().ls(),
            date("start_date", "Start").req().ls(),
            date("end_date", "End").req().ls(),
            status(&["open", "closed"]),
        ],
        actions: vec![
            act("close", "Close period", &["open"], "gl.post").confirm("Close this period? Nothing can post into it until it is reopened."),
            act("reopen", "Reopen period", &["closed"], "gl.post").confirm("Reopen this closed period?"),
        ],
        collection_actions: vec![act("close_year", "Close a year", &[], "gl.post").confirm("Close every period of this financial year? Nothing can post into it until a period is reopened.").params(vec![date("year_end", "Last day of the year").req()]), act("generate_year", "Generate year", &[], "gl.post").params(vec![int("year", "Calendar year").req()])],
        ..base("fiscal_periods", "Financial periods", "Financial period", "gl", "fiscal_periods", "name", "start_date desc")
    });
    v.push(Res {
        importable: true,
        fields: vec![
            rf("account_id", "Account", "accounts").req().ls(),
            int("year", "Financial year starting in").req().def("fy_now").ls(),
            en("spread", "Spread", &["evenly", "by_month"]).req().def("evenly").ls(),
            money("amount", "Amount for the year").req().ls(),
        ],
        lines: Some(Lines {
            table: "budget_months",
            fk: "budget_id",
            show_when: Some(("spread", "by_month")),
            title: "Each month, adding up to the year",
            fixed: true,
            whole: true,
            fields: vec![text("month_label", "Month").ro(), money("amount", "Amount").req()],
        }),
        recalc: Some("bud"),
        ..base("budgets", "Budgets", "Budget", "gl", "budgets", "year::text", "year desc")
    });
    v.push(master(
        base("branches", "Branches", "Branch", "gl", "branches", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![text("code", "Code").req().ls(), text("name", "Name").req().ls(), boolean("active", "Active").def("true").ls()],
    ));
    v.push(Res {
        search: vec!["code", "name"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        nav: false,
        fields: vec![text("code", "Code").ls(), text("name", "Name").ls(), int("decimals", "Decimal places").ls()],
        ..base("currencies", "Currencies", "Currency", "gl", "currencies", "code", "code")
    });
    v.push(master(
        base("exchange_rates", "Exchange rates", "Exchange rate", "gl", "exchange_rates", "currency", "rate_date desc, currency"),
        &["currency"],
        vec![
            rf("currency", "Currency", "currencies").req().ls(),
            date("rate_date", "Date").req().def("today").ls(),
            dec("rate", "Base currency per unit").req().ls(),
        ],
    ));
    v.push(master(
        Res { lookup_extra: vec!["rate"], ..base("tax_codes", "Tax codes", "Tax code", "gl", "tax_codes", "code", "code") },
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            dec("rate", "Rate %").req().ls(),
            rf("sales_account_id", "Output tax account", "accounts"),
            rf("purchase_account_id", "Input tax account", "accounts"),
            boolean("reverse_charge", "Reverse charge").ls(),
            boolean("ni_eu_goods", "Northern Ireland goods trade with the EU"),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    if let Some(t) = v.last_mut() {
        t.lines = Some(Lines {
            table: "tax_components",
            fk: "tax_code_id",
            show_when: None,
            title: "Components, for tax made of several parts",
            fixed: false,
            whole: false,
            fields: vec![
                text("name", "Name").req(),
                dec("rate", "Rate %").req(),
                boolean("compound", "Charged on tax so far"),
                rf("sales_account_id", "Output tax account", "accounts"),
                rf("purchase_account_id", "Input tax account", "accounts"),
            ],
        });
    }
    v.push(master(
        base("payment_terms", "Payment terms", "Payment term", "gl", "payment_terms", "code", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            int("net_days", "Days to pay").req().ls(),
            int("discount_days", "Discount if paid within days").ls(),
            dec("discount_percent", "Discount %").ls(),
        ],
    ));
    v.push(Res {
        search: vec![],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            date("date", "Date").ro().ls(),
            money("total_adjustment", "Net change").ro().ls(),
            int("documents", "Balances changed").ro().ls(),
            text("posted_by", "Run by").ro().ls(),
        ],
        collection_actions: vec![act("run", "Revalue open balances", &[], "gl.post")
            .confirm("Bring every open foreign currency balance to the latest rate on this date?")
            .params(vec![date("date", "Revalue as of").req().def("today")])],
        ..base("fx_revaluations", "Currency revaluations", "Currency revaluation", "gl", "fx_revaluations", "date::text", "date desc")
    });
    v.push(Res {
        search: vec!["number"],
        number: Some(("tax_return", "TAX-")),
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        fields: vec![
            text("number", "Number").ro().ls(),
            date("from_date", "From").req().ls(),
            date("to_date", "To").req().ls(),
            text("period_key", "Filing period key").more_(),
            money("box1", "1. Output tax on sales").ro(),
            money("box2", "2. Tax on goods from the EU").ro(),
            money("box3", "3. Total tax due").ro().ls(),
            money("box4", "4. Input tax reclaimed").ro().ls(),
            money("box5", "5. Net to pay or reclaim").ro().ls(),
            money("box6", "6. Net sales").ro(),
            money("box7", "7. Net purchases").ro(),
            money("box8", "8. Goods supplied to the EU").ro(),
            money("box9", "9. Goods acquired from the EU").ro(),
            text("filing_reference", "Filing reference").ro(),
            status(&["draft", "final", "filed"]),
        ],
        actions: vec![
            act("calculate", "Calculate", &["draft"], "gl.post").primary(),
            act("finalise", "Finalise", &["draft"], "gl.post").confirm("Lock this return? Its figures can no longer change."),
            act("file", "File with HMRC", &["final"], "gl.post").primary().confirm("Send this return to HMRC? This is a legal declaration and cannot be undone."),
        ],
        collection_actions: vec![act("leave_cash_accounting", "Leave cash accounting", &["vat_scheme:cash"], "gl.post")
            .confirm("Leave VAT cash accounting? VAT still waiting on unpaid invoices and bills becomes due on the date you give, and the company moves to invoice accounting.")
            .params(vec![date("date", "VAT still waiting falls due on").req().def("today")])],
        ..base("tax_returns", "Tax returns", "Tax return", "gl", "tax_returns", "number", "to_date desc")
    });
    v.push(Res {
        search: vec!["number", "tax_year"],
        number: Some(("income_tax_update", "ITU-")),
        // The body HMRC is sent, kept so what was sent is exactly what was worked out; the lines show it.
        hidden: vec!["figures"],
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        fields: vec![
            text("number", "Number").ro().ls(),
            text("tax_year", "Tax year").ro().ls(),
            date("period_start", "From").ro(),
            date("period_end", "To, the end of a quarter").req().def("tax_quarter_end").ls(),
            boolean("consolidated", "Expenses as one figure, with turnover under £90,000"),
            money("turnover", "Turnover").ro().ls(),
            money("other_income", "Other business income").ro(),
            money("expenses", "Expenses").ro().ls(),
            money("disallowable", "Not allowed for tax").ro(),
            money("profit", "Profit for tax so far").ro().ls(),
            f("sent_at", "Sent", "datetime").ro(),
            text("filing_reference", "HMRC reference").ro(),
            status(&["draft", "final", "sent"]),
        ],
        lines: Some(Lines {
            table: "income_tax_update_lines",
            fk: "update_id",
            show_when: None,
            title: "What HMRC is sent, from 6 April",
            fixed: true,
            whole: true,
            fields: vec![text("label", "Category").ro(), money("amount", "Amount").ro(), money("disallowable", "Not allowed").ro(), text("accounts", "Accounts").ro()],
        }),
        actions: vec![
            act("calculate", "Calculate", &["draft"], "gl.post").primary(),
            act("finalise", "Finalise", &["draft"], "gl.post").confirm("Lock this update? Its figures can no longer change."),
            act("send_update", "Send to HMRC", &["final"], "gl.post").primary().confirm("Send this update to HMRC? It replaces any update already sent for this tax year."),
            act("tax_estimate", "Tax estimate from HMRC", &["sent"], "gl.read"),
        ],
        ..base("income_tax_updates", "Income Tax updates", "Income Tax update", "gl", "income_tax_updates", "number", "period_end desc, number desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![text("code", "Code").req().ls(), text("name", "Name").req().ls()],
        lines: Some(Lines {
            table: "tax_zone_rules",
            fk: "zone_id",
            show_when: None,
            title: "Tax rules",
            fixed: false,
            whole: false,
            fields: vec![text("category", "Item category, blank for all"), rf("tax_code_id", "Tax code", "tax_codes").req()],
        }),
        ..base("tax_zones", "Tax zones", "Tax zone", "gl", "tax_zones", "code || ' ' || name", "code")
    });
    v.push(Res {
        search: vec!["name"],
        can_create: false,
        fields: vec![
            text("name", "Name").req().ls(),
            en("resource", "Document", &["ar_invoices", "ap_bills", "journals"]).ro().ls(),
            en("frequency", "How often", &["weekly", "monthly", "quarterly", "yearly"]).req().ls(),
            date("next_date", "Next date").req().ls(),
            date("end_date", "Last date").ls(),
            boolean("auto_release", "Release automatically").ls(),
            boolean("active", "Active").ls(),
            int("runs", "Raised so far").ro().ls(),
            text("last_error", "Last problem").ro(),
        ],
        actions: vec![act("run_now", "Raise what is due", &[], "gl.post")],
        collection_actions: vec![act("run_due", "Raise everything due", &[], "gl.post").params(vec![date("through", "Up to").req().def("today")])],
        ..base("recurring_templates", "Recurring documents", "Recurring document", "gl", "recurring_templates", "name", "next_date")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "notes"],
        number: Some(("mfg_estimate", "EST-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("item_id", "Makes item", "items").req().ls(),
            rf("party_id", "Customer", "customers").ls(),
            qty("qty", "Quantity").req().def("1").ls(),
            dec("overhead_percent", "Overhead %").def("0"),
            dec("markup_percent", "Markup %").def("0"),
            long("notes", "Notes"),
            money("cost_total", "Cost, whole quantity").ro(),
            money("overhead_total", "Overhead").ro(),
            money("price_total", "Price, whole quantity").ro().ls(),
            dec("price_each", "Price each").ro().ls(),
            rf("sales_order_id", "Quote", "sales_quotes").ro(),
            rf("bom_id", "Bill of material", "boms").ro(),
            status(&["draft", "quoted", "lost"]),
        ],
        computed: vec![
            ("cost_total", "(select round(coalesce(sum(l.qty * l.unit_cost), 0) * t.qty, 2) from mfg_estimate_lines l where l.estimate_id = t.id)"),
            ("overhead_total", "(select round(round(coalesce(sum(l.qty * l.unit_cost), 0) * t.qty, 2) * t.overhead_percent / 100, 2) from mfg_estimate_lines l where l.estimate_id = t.id)"),
            ("price_total", "(select round((round(coalesce(sum(l.qty * l.unit_cost), 0) * t.qty, 2) + round(round(coalesce(sum(l.qty * l.unit_cost), 0) * t.qty, 2) * t.overhead_percent / 100, 2)) * (1 + t.markup_percent / 100), 2) from mfg_estimate_lines l where l.estimate_id = t.id)"),
            ("price_each", "(select round(round((round(coalesce(sum(l.qty * l.unit_cost), 0) * t.qty, 2) + round(round(coalesce(sum(l.qty * l.unit_cost), 0) * t.qty, 2) * t.overhead_percent / 100, 2)) * (1 + t.markup_percent / 100), 2) / t.qty, 4) from mfg_estimate_lines l where l.estimate_id = t.id)"),
        ],
        lines: Some(Lines {
            table: "mfg_estimate_lines",
            fk: "estimate_id",
            show_when: None,
            title: "What goes in one",
            fixed: false,
            whole: false,
            fields: vec![
                en("kind", "Kind", &["material", "labour", "outside"]).def("material"),
                rf("item_id", "Material", "items").fill(&[("description", "name"), ("unit_cost", "last_cost")]),
                rf("work_center_id", "Work centre", "work_centers"),
                text("description", "Description"),
                qty("qty", "Quantity or hours").req().def("1"),
                dec("unit_cost", "Cost each, blank for the usual"),
            ],
        }),
        actions: vec![
            act("to_quote", "Make a quote", &["draft"], "sales.write").primary().confirm("Put this price on a quote for the customer?"),
            act("to_bom", "Make a bill of material", &["draft", "quoted"], "manufacturing.write"),
            act("lost", "Mark as lost", &["draft", "quoted"], "manufacturing.write"),
        ],
        ..base("mfg_estimates", "Estimates", "Estimate", "manufacturing", "mfg_estimates", "number", "number desc")
    }));
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("item_id", "Sold as item", "items").req().ls(),
            dec("base_price", "Base price").def("0").ls(),
            rf("base_bom_id", "Usual parts", "boms"),
            boolean("active", "Offered").def("true").ls(),
        ],
        lines: Some(Lines {
            table: "configurator_options",
            fk: "configurator_id",
            show_when: None,
            title: "Choices",
            fixed: false,
            whole: false,
            fields: vec![
                text("feature", "Feature").req(),
                text("choice", "Choice").req(),
                dec("price_add", "Adds to price").def("0"),
                rf("component_id", "Brings this part", "items"),
                qty("component_qty", "How many"),
            ],
        }),
        links: vec![Link { label: "Add to an order", path: "/#/configure/{id}", when: vec![""] }],
        ..base("configurators", "Configured products", "Configured product", "sales", "configurators", "code || ' ' || name", "code")
    });
    v.push(master(
        base("configurator_rules", "Configuration rules", "Configuration rule", "sales", "configurator_rules", "if_feature || ' ' || if_choice", "if_feature"),
        &["if_feature", "if_choice", "then_feature", "then_choice"],
        vec![
            rf("configurator_id", "Product", "configurators").req().ls(),
            text("if_feature", "If this feature").req().ls(),
            text("if_choice", "Is this choice").req().ls(),
            en("rule", "Then it", &["requires", "excludes"]).req().ls(),
            text("then_feature", "This feature").req().ls(),
            text("then_choice", "Being this choice").req().ls(),
        ],
    ));
    v.push(master(
        Res { hidden: vec!["current_order_id", "run_started_at"], ..base("machines", "Machines", "Machine", "manufacturing", "machines", "code || ' ' || name", "code") },
        &["code", "name"],
        vec![text("code", "Code").req().ls(), text("name", "Name").req().ls(), rf("work_center_id", "Work centre", "work_centers").ls(), boolean("reports_output", "Its counts go into stock as the order's output. For the machine at the last step only").ls(), boolean("active", "Active").def("true").ls()],
    ));
    v.push(Res {
        can_create: false,
        can_edit: false,
        can_delete: false,
        search: vec!["reason"],
        fields: vec![
            rf("machine_id", "Machine", "machines").ro().ls(),
            text("at", "When").ro().ls(),
            en("state", "State", &["running", "idle", "fault"]).ro().ls(),
            qty("good_qty", "Good").ro().ls(),
            qty("scrap_qty", "Scrap").ro().ls(),
            text("reason", "Reason").ro().ls(),
            rf("order_id", "Production order", "production_orders").ro().ls(),
            text("problem", "Could not book").ro(),
            text("ref", "Sender's reference").ro(),
        ],
        ..base("machine_events", "Machine messages", "Machine message", "manufacturing", "machine_events", "at::text", "at desc")
    });
    v.push(master(
        base("pos_registers", "Tills", "Till", "sales", "pos_registers", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("cash_account_id", "Cash goes to", "bank_accounts").req().ls(),
            rf("card_account_id", "Card takings go to", "bank_accounts").req(),
            rf("warehouse_id", "Sells from", "warehouses").req().ls(),
            rf("customer_id", "Customer when none is given", "customers").req(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(Res {
        search: vec![],
        can_edit: false,
        can_delete: false,
        fields: vec![
            rf("register_id", "Till", "pos_registers").req().ls(),
            text("opened_at", "Opened").ro().ls(),
            text("closed_at", "Closed").ro().ls(),
            money("opening_float", "Float in the drawer").def("0").ls(),
            money("expected_cash", "Should be in the drawer").ro().ls(),
            money("counted_cash", "Counted").ro().ls(),
            money("difference", "Over or short").ro().ls(),
            rf("cash_txn_id", "Cash entry", "cash_txns").ro(),
            status(&["open", "closed"]),
        ],
        actions: vec![act("close", "Count and close", &["open"], "sales.post").primary().params(vec![money("counted", "Cash counted").req()])],
        ..base("pos_sessions", "Till sessions", "Till session", "sales", "pos_sessions", "opened_at::text", "opened_at desc")
    });
    v.push(doc_lines_open(Res {
        search: vec!["number", "description"],
        number: Some(("rfq", "RFQ-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            text("description", "Description").ls(),
            date("needed_by", "Needed by").ls(),
            status(&["open", "closed", "cancelled"]),
        ],
        lines: Some(Lines {
            table: "rfq_lines",
            fk: "rfq_id",
            show_when: None,
            title: "What is wanted",
            fixed: false,
            whole: false,
            fields: vec![rf("item_id", "Item", "items").req().fill(&[("description", "name")]), text("description", "Description"), qty("qty", "Quantity").req().def("1")],
        }),
        actions: vec![
            act("invite", "Ask a vendor", &["open"], "purchasing.write").primary().params(vec![rf("vendor_id", "Vendor", "vendors").req()]),
            act("cancel", "Cancel request", &["open"], "purchasing.write"),
        ],
        ..base("rfqs", "Requests for quotation", "Request for quotation", "purchasing", "rfqs", "number", "number desc")
    }));
    v.push(Res {
        search: vec!["number"],
        number: Some(("vendor_quote", "VQ-")),
        can_create: false,
        edit_when: vec!["invited", "received"],
        delete_when: vec!["invited"],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("rfq_id", "Request", "rfqs").ro().ls(),
            rf("party_id", "Vendor", "vendors").ro().ls(),
            rf("currency", "Currency", "currencies").ls(),
            date("valid_until", "Valid until").ls(),
            long("notes", "Notes"),
            money("total_quoted", "Total").ro().ls(),
            rf("purchase_order_id", "Purchase order", "purchase_orders").ro(),
            status(&["invited", "received", "accepted", "declined"]),
        ],
        computed: vec![("total_quoted", "(select coalesce(sum(round(l.qty * l.unit_price, 2)), 0) from vendor_quote_lines l where l.quote_id = t.id)")],
        lines: Some(Lines {
            table: "vendor_quote_lines",
            fk: "quote_id",
            show_when: None,
            title: "Their prices",
            fixed: false,
            whole: false,
            fields: vec![rf("item_id", "Item", "items").req(), text("description", "Description"), qty("qty", "Quantity").req(), dec("unit_price", "Unit price"), int("lead_days", "Lead time, days")],
        }),
        actions: vec![
            act("email_quote", "Email the vendor", &["invited"], "purchasing.write"),
            act("mark_received", "Prices are in", &["invited"], "purchasing.write").primary(),
            act("accept", "Accept and raise order", &["received"], "purchasing.post").primary().confirm("Raise a purchase order from this quote, and close the request for the others?"),
        ],
        ..base("vendor_quotes", "Vendor quotes", "Vendor quote", "purchasing", "vendor_quotes", "number", "number desc")
    });
    v.push(master(
        base("item_substitutes", "Item substitutes", "Item substitute", "inventory", "item_substitutes", "item_id::text", "item_id"),
        &["notes"],
        vec![rf("item_id", "Item", "items").req().ls(), rf("substitute_id", "Can be replaced by", "items").req().ls(), text("notes", "Notes").ls()],
    ));
    v.push(master(
        base("customer_classes", "Customer classes", "Customer class", "ar", "customer_classes", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("currency", "Currency", "currencies"),
            rf("terms_id", "Payment terms", "payment_terms").ls(),
            rf("tax_code_id", "Tax", "tax_codes").ls(),
            rf("tax_zone_id", "Tax zone", "tax_zones"),
            rf("price_list_id", "Price list", "price_lists").ls(),
            dec("discount_percent", "Discount %"),
            money("credit_limit", "Credit limit"),
        ],
    ));
    v.push(master(
        base("vendor_classes", "Vendor classes", "Vendor class", "ap", "vendor_classes", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("currency", "Currency", "currencies"),
            rf("terms_id", "Payment terms", "payment_terms").ls(),
            rf("tax_code_id", "Tax", "tax_codes").ls(),
            rf("tax_zone_id", "Tax zone", "tax_zones"),
        ],
    ));
    v.push(master(
        base("item_classes", "Item classes", "Item class", "inventory", "item_classes", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("tracking", "Tracking", &["none", "lot", "serial"]),
            en("cost_method", "Costing", &["average", "standard", "fifo"]),
            text("uom", "Unit"),
            rf("tax_code_id", "Tax", "tax_codes").ls(),
            text("tax_category", "Tax category"),
            rf("revenue_account_id", "Revenue account", "accounts"),
            rf("expense_account_id", "Expense account", "accounts"),
            rf("cogs_account_id", "Cost of sales account", "accounts"),
            rf("inventory_account_id", "Inventory account", "accounts"),
            rf("preferred_vendor_id", "Usual vendor", "vendors"),
        ],
    ));
    v.push(master(
        base("vendor_items", "Vendor prices", "Vendor price", "purchasing", "vendor_items", "vendor_sku", "item_id"),
        &["vendor_sku"],
        vec![
            rf("party_id", "Vendor", "vendors").req().ls(),
            rf("item_id", "Item", "items").req().ls(),
            text("vendor_sku", "Their code").ls(),
            rf("currency", "Currency, blank for any", "currencies"),
            qty("min_qty", "From quantity").def("0").ls(),
            dec("price", "Price").ls(),
            int("lead_days", "Lead time, days").ls(),
            date("valid_to", "Valid until").ls(),
        ],
    ));
    v.push(master(
        base("promotions", "Discounts and promotions", "Discount or promotion", "sales", "promotions", "code || ' ' || name", "start_date desc"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            date("start_date", "From").req().ls(),
            date("end_date", "To").req().ls(),
            rf("item_id", "Item, blank for all", "items").ls(),
            rf("party_id", "Customer, blank for all", "customers").ls(),
            rf("customer_class_id", "Customer class, blank for all", "customer_classes"),
            rf("item_class_id", "Item class, blank for all", "item_classes"),
            qty("min_qty", "From quantity").def("0"),
            dec("discount_percent", "Discount %").req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(Res {
        search: vec!["name", "subject"],
        importable: false,
        fields: vec![
            text("name", "Name").req().ls(),
            en("resource", "For", &["ar_invoices", "ar_payments", "customers", "sales_orders", "sales_quotes", "shipments", "purchase_orders", "ap_payments", "requisitions", "vendor_quotes", "service_orders", "service_appointments", "cases", "holiday_requests"]).req().ls(),
            en("task", "Sends from the account for, blank for the usual", &["invoices", "statements", "reminders", "sales", "purchasing", "service", "support", "people", "campaigns", "reports", "notices"]).ls(),
            text("to_expr", "Send to, blank for the usual. Can use {{customer.email}}"),
            text("subject", "Subject").req().ls(),
            en("format", "Sent as", &["formatted", "plain"]).def("formatted").ls(),
            long("body", "Message").req(),
            boolean("attach_pdf", "Attach the PDF, if it has one").def("true"),
            boolean("is_default", "The usual one for this kind of record").def("true").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("email_templates", "Email templates", "Email template", "admin", "email_templates", "name", "name")
    });
    v.push(Res {
        search: vec!["to_address", "subject"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        importable: false,
        fields: vec![
            f("sent_at", "When", "datetime").ro().ls(),
            text("task", "What for").ro().ls(),
            text("from_address", "From").ro().ls(),
            text("to_address", "To").ro().ls(),
            text("subject", "Subject").ro().ls(),
            en("status", "How it went", &["sent", "failed"]).ro().ls(),
            text("error", "What went wrong").ro().ls(),
        ],
        ..base("email_log", "Emails sent", "Email sent", "admin", "email_log", "subject", "sent_at desc")
    });

    v.push(master(
        Res { hidden: vec!["updated_at"], ..base("kb_articles", "Knowledge base", "Article", "crm", "kb_articles", "title", "title") },
        &["title", "category", "body"],
        vec![
            text("title", "Title").req().ls(),
            text("category", "Category").ls(),
            long("body", "Text").req(),
            boolean("published", "Published").ls(),
            boolean("for_customers", "Customers can read it in the portal").ls(),
        ],
    ));
    v.push(Res {
        search: vec!["number", "description"],
        number: Some(("contract", "CON-")),
        edit_when: vec!["draft", "active"],
        delete_when: vec!["draft"],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", "Customer", "customers").req().fill(&[("currency", "currency")]).ls(),
            text("description", "Description").ls(),
            rf("currency", "Currency", "currencies"),
            rf("branch_id", "Branch", "branches"),
            date("start_date", "Starts").req().ls(),
            date("end_date", "Term ends, blank for no end").ls(),
            en("frequency", "Billed", &["monthly", "quarterly", "yearly"]).def("monthly").ls(),
            en("billing", "Charged", &["advance", "arrears"]).def("advance"),
            boolean("auto_release", "Release bills automatically"),
            boolean("defer_revenue", "Spread each charge over its period"),
            boolean("auto_renew", "Renew automatically").ls(),
            int("renewal_periods", "Renews for this many periods").def("12"),
            dec("uplift_percent", "Price rise on renewal, %").def("0"),
            int("notice_days", "Remind this many days before the end").def("30"),
            money("period_value", "Fixed charge per period").ro().ls(),
            date("next_bill_date", "Next bill").ro().ls(),
            date("cancelled_on", "Last day of service").ro(),
            text("last_error", "Last problem").ro(),
            status(&["draft", "active", "ended", "cancelled"]),
        ],
        hidden: vec!["noticed_end", "billed_to"],
        computed: vec![("period_value", "(select coalesce(sum(round(l.qty * l.unit_price, 2)), 0) from contract_lines l where l.contract_id = t.id)")],
        lines: Some(Lines {
            table: "contract_lines",
            fk: "contract_id",
            show_when: None,
            title: "Charges",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req().fill(&[("description", "name"), ("unit_price", "sale_price"), ("tax_code_id", "tax_code_id")]),
                text("description", "Description"),
                qty("qty", "Quantity").def("1"),
                dec("unit_price", "Price per period"),
                rf("tax_code_id", "Tax", "tax_codes"),
                dec("usage_price", "Price per unit used"),
                qty("included_usage", "Units included each period").def("0"),
            ],
        }),
        actions: vec![
            act("activate", "Start", &["draft"], "ar.post").primary(),
            act("bill_now", "Raise what is due", &["active"], "ar.post"),
            act("renew", "Renew now", &["active"], "ar.post").confirm("Move the end date on and apply the price rise?"),
            act("cancel", "Cancel", &["active"], "ar.post").params(vec![date("last_day", "Last day of service").req().def("today"), boolean("credit_unused", "Credit what was billed beyond that day")]),
        ],
        collection_actions: vec![act("run_due", "Raise everything due", &[], "ar.post").params(vec![date("through", "Up to").req().def("today")])],
        ..base("contracts", "Service contracts", "Service contract", "ar", "contracts", "number", "number desc")
    });
    v.push(Res {
        search: vec!["notes"],
        fields: vec![
            rf("contract_id", "Contract", "contracts").req().ls(),
            rf("item_id", "Item", "items").req().ls(),
            date("date", "Date").req().def("today").ls(),
            qty("qty", "Quantity").req().ls(),
            text("notes", "Notes"),
        ],
        hidden: vec!["bill_id"],
        computed: vec![("billed", "(t.bill_id is not null)")],
        ..base("contract_usage", "Contract usage", "Usage record", "ar", "contract_usage", "date::text", "date desc")
    });
    v.push(Res {
        search: vec!["description"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            en("side", "Type", &["ar", "ap"]).ro().ls(),
            text("description", "Description").ro().ls(),
            rf("account_id", "Goes to account", "accounts").ro().ls(),
            money("total_base", "Total").ro().ls(),
            int("months", "Months").ro().ls(),
            date("start_date", "From").ro().ls(),
            money("recognized", "Recognised so far").ro().ls(),
            status(&["active", "complete", "cancelled"]),
        ],
        collection_actions: vec![act("recognize", "Recognise up to a date", &[], "gl.post").params(vec![date("through", "Through").req().def("today")])],
        ..base("deferrals", "Deferred amounts", "Deferred amount", "gl", "deferrals", "description", "start_date desc")
    });
    v.push(master(
        Res { importable: false, ..base("approval_rules", "Approval rules", "Approval rule", "admin", "approval_rules", "resource", "resource, min_amount") },
        &["resource"],
        vec![
            int("step", "Step, lowest signs first").def("1").ls(),
            en("resource", "Document", &["purchase_orders", "sales_orders", "ap_bills", "ar_invoices", "ap_payments", "journals", "expense_claims", "payment_runs", "requisitions", "project_changes", "engineering_changes"]).req().ls(),
            money("min_amount", "From amount, base currency").req().ls(),
            rf("role_id", "Approved by role", "roles").req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(Res {
        search: vec!["doc_number", "entity", "requested_by_name"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            f("on_behalf_of", "Decided while covering for", "text").ro(),
            text("doc_number", "Document").ro().ls(),
            text("entity", "Type").ro().ls(),
            money("amount", "Amount").ro().ls(),
            rf("role_id", "Needs role", "roles").ro().ls(),
            text("requested_by_name", "Asked by").ro().ls(),
            text("decided_by_name", "Decided by").ro().ls(),
            text("comment", "Comment").ro(),
            status(&["pending", "approved", "rejected", "superseded"]),
        ],
        actions: vec![
            act("approve", "Approve", &["pending"], "approvals.read").primary().params(vec![text("comment", "Comment")]),
            act("reject", "Reject", &["pending"], "approvals.read").params(vec![text("comment", "Reason").req()]),
        ],
        ..base("approval_requests", "Approvals", "Approval request", "approvals", "approval_requests", "doc_number", "created_at desc")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "notes"],
        number: Some(("expense_claim", "EXP-")),
        recalc: Some("exp"),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("employee_id", "Employee", "employees").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("notes", "Notes"),
            money("subtotal", "Subtotal").ro(),
            money("tax_total", "Tax").ro(),
            money("total", "Total").ro().ls(),
            status(&["draft", "released", "paid"]),
        ],
        lines: Some(Lines {
            table: "expense_claim_lines",
            fk: "claim_id",
            show_when: None,
            title: "Receipts",
            fixed: false,
            whole: false,
            fields: vec![
                date("spent_on", "Spent on"),
                rf("account_id", "Expense type", "accounts").req(),
                text("description", "Description"),
                money("amount", "Amount before tax").req(),
                rf("tax_code_id", "Tax", "tax_codes"),
                money("tax_amount", "Tax").ro(),
                rf("project_id", "Project", "projects"),
                rf("cost_code_id", "Cost code", "cost_codes"),
            ],
        }),
        actions: vec![
            act("release", "Release", &["draft"], "expenses.post").primary(),
            act("pay", "Pay", &["released"], "expenses.post").primary().params(vec![rf("bank_account_id", "Pay from", "bank_accounts").req(), date("date", "Date").req().def("today")]),
        ],
        ..base("expense_claims", "Expense claims", "Expense claim", "expenses", "expense_claims", "number", "date desc, number desc")
    }));
    v.push(Res {
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            date("date", "Date").ro().ls(),
            rf("employee_id", "Salesperson", "employees").ro().ls(),
            rf("invoice_id", "Invoice", "ar_invoices").ro().ls(),
            money("net_base", "Net sale").ro().ls(),
            dec("rate", "Rate %").ro().ls(),
            money("amount", "Commission").ro().ls(),
            status(&["accrued", "paid"]),
        ],
        collection_actions: vec![act("settle", "Pay commissions", &[], "sales.post").params(vec![
            date("through", "Earned up to").req().def("today"),
            rf("bank_account_id", "Pay from", "bank_accounts").req(),
            date("date", "Pay date").req().def("today"),
        ])],
        ..base("commission_entries", "Commissions", "Commission", "sales", "commission_entries", "date::text", "date desc")
    });
    // ---------- Receivables
    let party_fields = |extra: Vec<Field>| {
        let mut x = vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            text("email", "Email").ls(),
            text("phone", "Phone").ls(),
            long("address", "Address"),
            text("tax_number", "Tax number"),
            rf("currency", "Currency", "currencies"),
            rf("terms_id", "Payment terms", "payment_terms"),
            rf("tax_code_id", "Default tax", "tax_codes"),
            rf("tax_zone_id", "Tax zone", "tax_zones"),
        ];
        x.extend(extra);
        x.push(boolean("active", "Active").def("true").ls());
        x
    };
    v.push(master(
        Res {
            fixed: vec![("is_customer", "true")],
            hidden: vec!["cis_status", "cis_utr", "cis_verification", "vendor_class_id", "bank_name", "sort_code", "account_number", "iban", "bic", "bank_changed_by", "bank_changed_at", "bank_confirmed_by", "bank_confirmed_at"],
            lookup_extra: vec!["currency", "terms_id", "tax_code_id"],
            computed: vec![("balance", "(select coalesce(sum(case i.doc_type when 'credit' then -i.open_base else i.open_base end),0) from invoices i where i.party_id = t.id and i.side = 'ar' and i.status = 'released') - (select coalesce(sum(p.unapplied_base),0) from payments p where p.party_id = t.id and p.side = 'ar' and p.status = 'released')")],
            ..base("customers", "Customers", "Customer", "ar", "business_accounts", "code || ' ' || name", "code")
        },
        &["code", "name", "email"],
        party_fields(vec![
            rf("customer_class_id", "Class", "customer_classes").ls(),
            money("credit_limit", "Credit limit"),
            boolean("charge_interest", "Charge interest on late payment"),
            dec("latitude", "Latitude"),
            dec("longitude", "Longitude"),
            boolean("on_hold", "On hold").ls(),
            rf("salesperson_id", "Salesperson", "employees"),
            rf("price_list_id", "Price list", "price_lists"),
            dec("discount_percent", "Discount %"),
            money("balance", "Balance").ro().ls(),
        ]),
    ));
    if let Some(c) = v.last_mut() {
        c.links = vec![Link { label: "Statement", path: "/api/pdf/statement/{id}", when: vec![""] }];
        c.collection_actions = vec![act("email_statements", "Email all statements", &[], "ar.post").confirm("Email a statement to every customer with a balance?").params(vec![date("from", "From").req().def("year_start")])];
        c.actions = vec![act("email_statement", "Email statement", &[], "ar.post").params(vec![date("from", "Since").req(), text("to", "Send to, blank for their email")])];
    }
    v.push(invoice("ar"));
    v.push(payment("ar"));
    v.push(master(
        Res { importable: false, ..base("dunning_levels", "Reminder levels", "Reminder level", "ar", "dunning_levels", "subject", "level") },
        &["subject"],
        vec![int("level", "Level").req().ls(), int("days_overdue", "Days overdue").req().ls(), text("subject", "Subject").req().ls(), long("body", "Wording").req()],
    ));
    v.push(Res {
        search: vec!["number"],
        can_create: false,
        can_edit: false,
        number: Some(("dunning", "REM-")),
        links: vec![Link { label: "PDF", path: "/api/pdf/dunning_letters/{id}", when: vec![""] }],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", "Customer", "customers").ro().ls(),
            int("level", "Level").ro().ls(),
            date("date", "Date").ro().ls(),
            money("total_overdue", "Overdue").ro().ls(),
            text("emailed_to", "Emailed to").ro().ls(),
            f("emailed_at", "Emailed at", "datetime").ro(),
        ],
        actions: vec![act("email_letter", "Email letter", &[], "ar.post").primary()],
        collection_actions: vec![act("run", "Write reminder letters", &[], "ar.post").params(vec![date("date", "As of").req().def("today")])],
        ..base("dunning_letters", "Reminder letters", "Reminder letter", "ar", "dunning_letters", "number", "date desc, number desc")
    });
    // ---------- Payables
    v.push(master(
        Res {
            fixed: vec![("is_vendor", "true")],
            lookup_extra: vec!["currency", "terms_id", "tax_code_id"],
            hidden: vec!["charge_interest", "customer_class_id", "latitude", "longitude", "credit_limit", "salesperson_id", "price_list_id", "discount_percent", "bank_changed_by", "bank_confirmed_by"],
            computed: vec![("bank_check", "(case when t.bank_changed_at is null then 'No details' when t.bank_confirmed_at is null then 'Waiting for a second person' else 'Confirmed' end)"), ("balance", "(select coalesce(sum(case i.doc_type when 'credit' then -i.open_base else i.open_base end),0) from invoices i where i.party_id = t.id and i.side = 'ap' and i.status = 'released') - (select coalesce(sum(p.unapplied_base),0) from payments p where p.party_id = t.id and p.side = 'ap' and p.status = 'released')")],
            links: vec![Link { label: "CIS statement", path: "/api/pdf/cis/{id}", when: vec![""] }],
            ..base("vendors", "Vendors", "Vendor", "ap", "business_accounts", "code || ' ' || name", "code")
        },
        &["code", "name", "email"],
        party_fields(vec![
            rf("vendor_class_id", "Class", "vendor_classes").ls(),
            en("cis_status", "CIS status", &["gross", "standard", "higher"]),
            text("cis_utr", "CIS tax reference"),
            text("cis_verification", "CIS verification number"),
            boolean("on_hold", "On hold, leave out of payment runs").ls(),
            text("bank_name", "Bank name"),
            text("sort_code", "Sort code"),
            text("account_number", "Account number"),
            text("iban", "IBAN"),
            text("bic", "BIC"),
            text("bank_check", "Bank details check").ro().ls(),
            f("bank_changed_at", "Bank details changed", "date").ro(),
            f("bank_confirmed_at", "Bank details confirmed", "date").ro(),
            money("balance", "Balance").ro().ls(),
        ]),
    ));
    if let Some(i) = v.last_mut() {
        i.actions = vec![act("confirm_bank", "Confirm bank details", &[], "ap.post").confirm("Have you checked these details with the vendor, by a route you already trust? Do not use a phone number or email from the request to change them.")];
    }
    v.push(invoice("ap"));
    v.push(payment("ap"));
    v.push(Res {
        search: vec!["number"],
        can_create: false,
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        recalc: Some("run"),
        number: Some(("payment_run", "RUN-")),
        links: vec![Link { label: "Bank file (CSV)", path: "/api/pay-runs/{id}/bacs.csv", when: vec!["released"] }, Link { label: "Bank file (SEPA)", path: "/api/pay-runs/{id}/sepa.xml", when: vec!["released"] }],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("bank_account_id", "Pay from", "bank_accounts").ro().ls(),
            date("date", "Pay date").req().ls(),
            money("total", "Total").ro().ls(),
            status(&["draft", "released"]),
        ],
        lines: Some(Lines {
            table: "payment_run_lines",
            fk: "run_id",
            show_when: None,
            title: "Bills to pay",
            fixed: true,
            whole: false,
            fields: vec![rf("party_id", "Vendor", "vendors").ro(), rf("invoice_id", "Bill", "ap_bills").ro(), money("amount", "Pay").req(), money("discount", "Discount taken").ro()],
        }),
        actions: vec![
            act("release", "Release", &["draft"], "ap.post").primary().confirm("Pay these bills? A payment is recorded for each vendor."),
            act("email_remittances", "Email remittance advice", &["released"], "ap.post").confirm("Email each vendor in this run a remittance advice showing which bills were paid?"),
        ],
        collection_actions: vec![act("propose", "Propose a run", &[], "ap.post").params(vec![
            rf("bank_account_id", "Pay from", "bank_accounts").req(),
            date("date", "Pay date").req().def("today"),
            date("through", "Due by").req().def("today"),
        ])],
        ..base("payment_runs", "Payment runs", "Payment run", "ap", "payment_runs", "number", "date desc, number desc")
    });
    v.push(Res {
        search: vec!["notes"],
        links: vec![Link { label: "Check against our books", path: "#/report/vendor_statement_check?statement_id={id}", when: vec![""] }],
        fields: vec![
            rf("party_id", "Vendor", "vendors").req().ls(),
            date("date", "Statement date").req().def("today").ls(),
            money("closing_balance", "Balance the statement shows").ls(),
            text("notes", "Notes").ls(),
        ],
        lines: Some(Lines {
            table: "vendor_statement_lines",
            fk: "statement_id",
            show_when: None,
            title: "What the statement lists as unpaid. Enter credits as minus amounts",
            fixed: false,
            whole: false,
            fields: vec![text("reference", "Their invoice number").req(), date("date", "Date"), money("amount", "Amount they say is owed").req()],
        }),
        ..base("vendor_statements", "Vendor statements", "Vendor statement", "ap", "vendor_statements", "date::text", "date desc, created_at desc")
    });
    // ---------- Cash
    v.push(master(
        Res {
            lookup_extra: vec!["currency"],
            // In the account's own currency. A revaluation line carries no foreign amount, as it moves no money.
            computed: vec![("balance", "(select coalesce(sum(case when t.currency = (select base_currency from tenants where id = app_tenant()) then l.debit - l.credit else coalesce(l.txn_amount, 0) end),0) from journal_lines l join journals j on j.id = l.journal_id where l.account_id = t.account_id and j.status <> 'draft')")],
            ..base("bank_accounts", "Bank accounts", "Bank account", "cash", "bank_accounts", "code || ' ' || name", "code")
        },
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("account_id", "Ledger account", "accounts").req().ls(),
            rf("currency", "Currency", "currencies").req().def("base").ls(),
            rf("branch_id", "Branch", "branches"),
            money("balance", "Balance").ro().ls(),
            text("iban", "Account number"),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    if let Some(b) = v.last_mut() {
        b.actions = vec![
            act("connect_feed", "Connect bank feed", &[], "cash.post").params(vec![text("institution_id", "Bank's institution id").req()]),
            act("sync_feed", "Fetch from bank", &[], "cash.post"),
        ];
    }
    v.push(master(
        base("bank_rules", "Bank rules", "Bank rule", "cash", "bank_rules", "match_text", "match_text"),
        &["match_text"],
        vec![
            text("match_text", "When the description contains").req().ls(),
            rf("account_id", "Book to account", "accounts").req().ls(),
            rf("tax_code_id", "Tax", "tax_codes").ls(),
            rf("project_id", "Project", "projects"),
            rf("cost_center_id", "Cost centre", "cost_centers"),
            text("description", "Description").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(doc_status_rules(Res {
        search: vec!["number", "reference"],
        number: Some(("bank_transfer", "BT-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("from_bank_account_id", "From", "bank_accounts").req().ls(),
            rf("to_bank_account_id", "To", "bank_accounts").req().ls(),
            date("date", "Date").req().def("today").ls(),
            money("amount", "Amount leaving").req().ls(),
            money("to_amount", "Amount arriving, if another currency"),
            dec("rate", "Exchange rate"),
            text("reference", "Reference").ls(),
            status(&["draft", "released", "void"]),
        ],
        hidden: vec!["journal_id"],
        actions: vec![
            act("release", "Release", &["draft"], "cash.post").primary(),
            act("void", "Void", &["released"], "cash.post").confirm("Reverse this transfer?").params(vec![date("date", "Date").req().def("today")]),
        ],
        ..base("bank_transfers", "Bank transfers", "Bank transfer", "cash", "bank_transfers", "number", "date desc, number desc")
    }));
    v.push(doc_status_rules(Res {
        search: vec!["number", "description"],
        number: Some(("cash_txn", "CASH-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("bank_account_id", "Bank account", "bank_accounts").req().ls(),
            date("date", "Date").req().def("today").ls(),
            en("direction", "Direction", &["in", "out"]).req().ls(),
            money("amount", "Amount").req().ls(),
            dec("rate", "Exchange rate"),
            rf("account_id", "Offset account", "accounts").req().ls(),
            rf("tax_code_id", "Tax", "tax_codes"),
            money("net_amount", "Net").ro(),
            money("tax_amount", "Tax amount").ro().ls(),
            rf("project_id", "Project", "projects"),
            rf("cost_center_id", "Cost centre", "cost_centers"),
            text("description", "Description").ls(),
            status(&["draft", "released"]),
        ],
        actions: vec![act("release", "Release", &["draft"], "cash.post").primary()],
        recalc: Some("cash"),
        ..base("cash_txns", "Cash transactions", "Cash transaction", "cash", "cash_txns", "number", "date desc, number desc")
    }));
    v.push(Res {
        search: vec!["description"],
        can_create: false,
        can_edit: false,
        can_delete: true,
        delete_when: vec!["unmatched"],
        fields: vec![
            rf("bank_account_id", "Bank account", "bank_accounts").ro().ls(),
            date("date", "Date").ro().ls(),
            text("description", "Description").ro().ls(),
            money("amount", "Amount").ro().ls(),
            status(&["unmatched", "matched"]),
        ],
        actions: vec![act("unmatch", "Unmatch", &["matched"], "cash.post")],
        collection_actions: vec![
            act("import_statement", "Import statement", &[], "cash.post").params(vec![
                rf("bank_account_id", "Bank account", "bank_accounts").req(),
                long("csv", "Paste the statement: OFX, camt.053, MT940, or CSV of date, description, amount").req(),
            ]),
            act("auto_match", "Match automatically", &[], "cash.post").params(vec![rf("bank_account_id", "Bank account", "bank_accounts").req()]),
        ],
        ..base("bank_statement_lines", "Bank statements", "Statement line", "cash", "bank_statement_lines", "description", "date desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("source_account_id", "Move out of", "accounts").req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        lines: Some(Lines {
            table: "allocation_lines",
            fk: "rule_id",
            show_when: None,
            title: "Where it goes",
            fixed: false,
            whole: false,
            fields: vec![rf("target_account_id", "To account", "accounts").req(), rf("cost_center_id", "Cost centre", "cost_centers"), rf("project_id", "Project", "projects"), dec("percent", "Share %").req()],
        }),
        actions: vec![act("run", "Run allocation", &[], "gl.post").primary().confirm("Post this allocation? It moves the period's balance by these shares.").params(vec![date("from", "From").req(), date("to", "To").req().def("today")])],
        ..base("allocation_rules", "Allocations", "Allocation", "gl", "allocation_rules", "code || ' ' || name", "code")
    });
    v.push(master(
        base("cost_centers", "Cost centres", "Cost centre", "gl", "cost_centers", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![text("code", "Code").req().ls(), text("name", "Name").req().ls(), boolean("active", "Active").def("true").ls()],
    ));
    v.push(Res {
        search: vec!["name"],
        hidden: vec!["secret_enc"],
        links: vec![Link { label: "Download", path: "/api/data-exports/{id}/download", when: vec![""] }],
        fields: vec![
            text("name", "Name").req().ls(),
            en("source_kind", "From", &["screen", "report", "saved"]).def("saved").ls(),
            text("source", "Screen or report name, like customers"),
            rf("saved_report_id", "Saved report", "custom_reports"),
            en("format", "As", &["csv", "json", "xlsx"]).def("csv").ls(),
            en("destination", "Goes to", &["download", "email", "sftp", "https"]).def("download").ls(),
            text("email_to", "Email to"),
            text("url", "HTTPS address"),
            text("sftp_host", "SFTP host"),
            int("sftp_port", "SFTP port").def("22"),
            text("sftp_user", "SFTP user"),
            text("sftp_host_key", "SFTP host key, like SHA256:..."),
            text("directory", "SFTP folder"),
            f("last_run_at", "Last ran", "datetime").ro().ls(),
            text("last_status", "Result").ro().ls(),
            text("last_message", "Said").ro(),
        ],
        actions: vec![
            act("run", "Run now", &[], "admin.write").primary(),
            act("set_export_secret", "Set password, key or secret", &[], "admin.write").params(vec![long("secret", "Password, private key or signing secret").req()]),
        ],
        ..base("data_exports", "Data exports", "Data export", "admin", "data_exports", "name", "name")
    });
    v.push(Res {
        search: vec!["name"],
        fields: vec![text("name", "Name").req().ls(), text("resource", "Screen to import into, like customers").req().ls()],
        lines: Some(Lines {
            table: "import_mappings",
            fk: "import_id",
            show_when: None,
            title: "Columns",
            fixed: false,
            whole: false,
            fields: vec![text("field", "Our field").req(), text("source_column", "Their column"), text("constant", "Or always this value")],
        }),
        actions: vec![act("run", "Import a file", &[], "admin.write").primary().params(vec![long("csv", "Paste the CSV file").req()])],
        ..base("data_imports", "Data imports", "Data import", "admin", "data_imports", "name", "name")
    });
    v.push(Res {
        search: vec!["name"],
        hidden: vec!["created_by", "anchor_day"],
        fields: vec![
            text("name", "Name").req().ls(),
            en("what", "Does", &["export", "report_email", "report_alert", "action"]).req().ls(),
            rf("data_export_id", "Export to run", "data_exports"),
            rf("saved_report_id", "Saved report", "custom_reports"),
            text("email_to", "Email to"),
            en("action_key", "Job to run", &["recurring_templates.run_due", "contracts.run_due", "maintenance_plans.run_due", "deferrals.recognize", "assets.depreciate", "fx_revaluations.run", "dunning_letters.run", "production_orders.schedule_plant", "pension_letters.enrol_due", "requisitions.replenish"]),
            en("frequency", "How often", &["hourly", "daily", "weekly", "monthly"]).def("daily").ls(),
            f("next_run_at", "Next run", "datetime").req().ls(),
            boolean("active", "Active").def("true").ls(),
            f("last_run_at", "Last ran", "datetime").ro().ls(),
            text("last_status", "Result").ro().ls(),
            text("last_message", "Said").ro(),
        ],
        ..base("automation_schedules", "Automation schedules", "Automation schedule", "admin", "automation_schedules", "name", "next_run_at")
    });
    v.push(Res {
        search: vec!["name", "kind"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            f("started_at", "When", "datetime").ro().ls(),
            text("kind", "Kind").ro().ls(),
            text("name", "What").ro().ls(),
            en("status", "Result", &["ok", "failed"]).ro().ls(),
            long("message", "Said").ro().ls(),
        ],
        hidden: vec!["finished_at"],
        ..base("job_runs", "Background work", "Background job", "admin", "job_runs", "name", "started_at desc")
    });
    v.push(Res {
        search: vec!["name", "resource"],
        fields: vec![
            text("name", "Name").req().ls(),
            en("resource", "Screen", &["sales_orders", "purchase_orders", "ar_invoices", "ap_bills", "customers", "vendors", "leads", "opportunities", "cases", "projects", "service_orders", "production_orders", "requisitions", "expense_claims", "items"]).req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        lines: Some(Lines {
            table: "workflow_states",
            fk: "workflow_id",
            show_when: None,
            title: "Stages, first one first",
            fixed: false,
            whole: false,
            fields: vec![text("name", "Stage").req()],
        }),
        ..base("workflows", "Workflows", "Workflow", "admin", "workflows", "name", "name")
    });
    v.push(Res {
        nav: false,
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![rf("workflow_id", "Workflow", "workflows").ro().ls(), text("name", "Stage").ro().ls()],
        ..base("workflow_states", "Stages", "Stage", "admin", "workflow_states", "name", "line_no")
    });
    v.push(Res {
        search: vec!["label"],
        fields: vec![
            rf("workflow_id", "Workflow", "workflows").req().ls(),
            rf("from_state", "From", "workflow_states").req().ls(),
            rf("to_state", "To", "workflow_states").req().ls(),
            text("label", "Button says").req().ls(),
            rf("role_id", "Only this role", "roles").ls(),
        ],
        ..base("workflow_transitions", "Workflow moves", "Workflow move", "admin", "workflow_transitions", "label", "label")
    });
    v.push(Res {
        search: vec!["name", "resource"],
        fields: vec![
            text("name", "Name").req().ls(),
            text("resource", "Screen, like ar_invoices").req().ls(),
            text("action", "When: created, updated, changed:field, enter:stage, or an action like release").req().ls(),
            text("field", "Only if this field").ls(),
            en("op", "Is", &["always", "eq", "ne", "gt", "lt", "empty", "not_empty"]).def("always").ls(),
            text("value", "This value").ls(),
            en("effect", "Then", &["block", "task", "email", "webhook"]).req().ls(),
            text("message", "Message. {{number}} fills in a field"),
            rf("template_id", "Email template", "email_templates"),
            text("email_to", "Email to. Blank with a template sends to the usual person"),
            long("email_body", "Email text if there's no template. {{status}} fills in a field"),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("automation_rules", "Triggers", "Trigger", "admin", "automation_rules", "name", "name")
    });
    v.push(Res {
        search: vec!["name", "url"],
        hidden: vec!["secret_enc"],
        fields: vec![
            text("name", "Name").req().ls(),
            text("url", "Address").req().ls(),
            text("events", "Events, or * for all").def("*").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        actions: vec![
            act("new_secret", "New signing secret", &[], "admin.write").confirm("Make a new signing secret? The old one stops working."),
            act("ping", "Send a test", &[], "admin.write"),
        ],
        ..base("webhook_endpoints", "Webhooks", "Webhook", "admin", "webhook_endpoints", "name", "name")
    });
    v.push(Res {
        search: vec!["event"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            text("event", "Event").ro().ls(),
            rf("endpoint_id", "Webhook", "webhook_endpoints").ro().ls(),
            en("status", "Status", &["pending", "sent", "failed"]).ro().ls(),
            int("attempts", "Tries").ro().ls(),
            int("last_status", "Answer").ro().ls(),
            text("last_error", "Problem").ro().ls(),
        ],
        ..base("webhook_deliveries", "Webhook deliveries", "Webhook delivery", "admin", "webhook_deliveries", "event", "created_at desc")
    });
    // ---------- Pricing
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("currency", "Only for currency", "currencies").ls(),
            date("valid_from", "From").ls(),
            date("valid_to", "To").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        lines: Some(Lines {
            table: "price_list_lines",
            fk: "list_id",
            show_when: None,
            title: "Prices, per base unit",
            fixed: false,
            whole: false,
            fields: vec![rf("item_id", "Item", "items").req(), qty("min_qty", "From quantity").def("0"), dec("price", "Price").req()],
        }),
        ..base("price_lists", "Price lists", "Price list", "sales", "price_lists", "code || ' ' || name", "code")
    });
    v.push(master(
        base("customer_sites", "Delivery sites", "Delivery site", "ar", "customer_sites", "code || ' ' || name", "code"),
        &["code", "name", "address"],
        vec![
            rf("party_id", "Customer", "customers").req().ls(),
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            long("address", "Address"),
            text("contact", "Contact").ls(),
            text("phone", "Phone"),
            text("email", "Email"),
            boolean("is_default", "Usual site").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    // ---------- Inventory
    v.push(master(
        Res {
            lookup_extra: vec!["name", "sale_price", "last_cost", "tax_code_id"],
            computed: vec![
                ("on_hand", "(select coalesce(sum(b.qty),0) from stock_balances b where b.item_id = t.id)"),
                ("promised", "(select coalesce(sum(r.open_qty),0) from stock_reservations r where r.item_id = t.id)"),
                ("available", "((select coalesce(sum(b.qty),0) from stock_balances b where b.item_id = t.id) - (select coalesce(sum(r.open_qty),0) from stock_reservations r where r.item_id = t.id))"),
            ],
            ..base("items", "Items", "Item", "inventory", "items", "sku || ' ' || name", "sku")
        },
        &["sku", "name"],
        vec![
            text("sku", "SKU").req().ls(),
            boolean("portal_visible", "Customers can order this online"),
            text("name", "Name").req().ls(),
            text("barcode", "Barcode"),
            rf("variant_of", "Variant of", "items"),
            text("attributes", "Options"),
            rf("class_id", "Class", "item_classes").ls(),
            en("type", "Type", &["stock", "nonstock", "service", "kit"]).req().def("stock").ls(),
            en("tracking", "Tracking", &["none", "lot", "serial"]).def("none"),
            en("cost_method", "Costing", &["average", "standard", "fifo"]).def("average"),
            money("std_cost", "Standard cost").ro(),
            text("uom", "Unit").def("each"),
            money("sale_price", "Sale price").ls(),
            money("last_cost", "Last cost").ls(),
            qty("on_hand", "On hand").ro().ls(),
            qty("promised", "Promised to orders").ro(),
            qty("available", "Available").ro().ls(),
            qty("reorder_point", "Reorder point"),
            rf("tax_code_id", "Tax", "tax_codes"),
            text("tax_category", "Tax category"),
            rf("revenue_account_id", "Revenue account", "accounts"),
            rf("expense_account_id", "Expense account", "accounts"),
            rf("cogs_account_id", "Cost of sales account", "accounts"),
            rf("inventory_account_id", "Inventory account", "accounts"),
            rf("preferred_vendor_id", "Usual vendor", "vendors"),
            f("last_counted_on", "Last counted", "date").ro(),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    if let Some(i) = v.last_mut() {
        i.lines = Some(Lines {
            table: "kit_components",
            fk: "kit_id",
            show_when: Some(("type", "kit")),
            title: "Kit contents",
            fixed: false,
            whole: false,
            fields: vec![rf("component_id", "Part", "items").req(), qty("qty", "Quantity in each kit").req()],
        });
        i.actions = vec![act("set_standard_cost", "Set standard cost", &[], "inventory.post").params(vec![money("cost", "New standard cost").req(), date("date", "Effective").req().def("today")]), act("make_variants", "Make variants", &[], "inventory.write").params(vec![text("options", "Options: Red, Blue; S, M, L").req()])];
    }
    v.push(master(
        base("warehouses", "Warehouses", "Warehouse", "inventory", "warehouses", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            long("address", "Address"),
            rf("branch_id", "Branch", "branches").ls(),
            boolean("use_bins", "Uses bins").ls(),
            boolean("require_packing", "Check everything at packing"),
            rf("subcontractor_id", "Held by subcontractor", "vendors"),
            text("default_bin", "Default bin"),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(master(
        base("item_uoms", "Units of measure", "Unit of measure", "inventory", "item_uoms", "uom", "uom"),
        &["uom"],
        vec![rf("item_id", "Item", "items").req().ls(), text("uom", "Unit").req().ls(), dec("factor", "Base units in one").req().ls()],
    ));
    v.push(master(
        base("bins", "Bins", "Bin", "inventory", "bins", "code", "code"),
        &["code", "description"],
        vec![rf("warehouse_id", "Warehouse", "warehouses").req().ls(), text("code", "Code").req().ls(), text("description", "Description").ls(), text("aisle", "Aisle or building").ls(), int("pick_seq", "Order when walking the aisles").ls(), boolean("receiving", "Goods arrive here, to be put away").ls()],
    ));
    v.push(Res {
        search: vec!["number", "notes"],
        number: Some(("stock_count", "CNT-")),
        edit_when: vec!["draft", "counting"],
        delete_when: vec!["draft"],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").req().ls(),
            date("date", "Date").req().def("today").ls(),
            long("notes", "Notes"),
            status(&["draft", "counting", "released"]),
        ],
        lines: Some(Lines {
            table: "stock_count_lines",
            fk: "count_id",
            show_when: None,
            title: "Count sheet",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req(),
                text("bin", "Bin"),
                text("lot", "Lot or serial"),
                qty("expected", "On the books").ro(),
                qty("counted", "Counted"),
                qty("variance", "Difference").ro(),
                money("value", "Value").ro(),
            ],
        }),
        actions: vec![
            act("start", "Start count", &["draft"], "inventory.post").primary().params(vec![int("limit", "Only this many items, longest since counted. Blank for all")]),
            act("release", "Release", &["counting"], "inventory.post").primary().confirm("Book the differences to stock and the ledger? Lines left blank are not changed."),
        ],
        ..base("stock_counts", "Stock counts", "Stock count", "inventory", "stock_counts", "number", "date desc, number desc")
    });
    v.push(Res {
        search: vec!["number", "notes"],
        number: Some(("transfer_order", "TRF-")),
        edit_when: vec!["draft", "in_transit"],
        delete_when: vec!["draft"],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("from_warehouse_id", "From", "warehouses").req().ls(),
            rf("to_warehouse_id", "To", "warehouses").req().ls(),
            date("date", "Ships on").req().def("today").ls(),
            date("received_on", "Arrived on").ro().ls(),
            long("notes", "Notes"),
            status(&["draft", "in_transit", "received"]),
        ],
        lines: Some(Lines {
            table: "transfer_order_lines",
            fk: "transfer_id",
            show_when: None,
            title: "Lines",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req(),
                qty("qty", "Quantity").req(),
                text("lots", "Lots or serials"),
                text("bin", "From bin"),
                text("to_bin", "To bin"),
                qty("received_qty", "Arrived, blank for all"),
                money("value", "Value").ro(),
            ],
        }),
        hidden: vec!["ship_journal_id", "receive_journal_id"],
        actions: vec![
            act("ship", "Ship", &["draft"], "inventory.post").primary(),
            act("receive", "Receive", &["in_transit"], "inventory.post").primary().confirm("Book this in? Anything short is written off to stock adjustments.").params(vec![date("date", "Arrived on").req().def("today")]),
        ],
        ..base("transfer_orders", "Transfers in transit", "Transfer", "inventory", "transfer_orders", "number", "date desc, number desc")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "reason"],
        number: Some(("engineering_change", "ECO-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("bom_id", "Bill of material", "boms").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("reason", "Why").req().ls(),
            int("revision", "Became revision").ro().ls(),
            status(&["draft", "approved", "rejected"]),
        ],
        lines: Some(Lines {
            table: "engineering_change_lines",
            fk: "change_id",
            show_when: None,
            title: "The new list of components",
            fixed: false,
            whole: false,
            fields: vec![rf("item_id", "Component", "items").req(), qty("qty", "Quantity").req(), text("uom", "Unit")],
        }),
        actions: vec![
            act("approve", "Approve", &["draft"], "manufacturing.post").primary().confirm("Replace the bill of material with this list? Orders not yet completed will use it."),
            act("reject", "Reject", &["draft"], "manufacturing.post").confirm("Reject this change?"),
        ],
        ..base("engineering_changes", "Engineering changes", "Engineering change", "manufacturing", "engineering_changes", "number", "date desc, number desc")
    }));
    v.push(Res {
        search: vec!["notes"],
        edit_when: vec!["open"],
        delete_when: vec!["open"],
        fields: vec![
            rf("order_id", "Production order", "production_orders").req().ls(),
            rf("work_center_id", "Work center", "work_centers").req().ls(),
            rf("employee_id", "Who", "employees").ls(),
            f("started_at", "Started", "date").ro().ls(),
            f("hours", "Hours", "qty").ro().ls(),
            qty("scrap_qty", "Scrap").ro().ls(),
            long("notes", "Notes"),
            status(&["open", "closed"]),
        ],
        hidden: vec!["ended_at"],
        actions: vec![act("clock_out", "Clock off", &["open"], "manufacturing.post").primary().params(vec![f("hours", "Hours, blank to work it out", "qty"), qty("scrap_qty", "Scrapped")])],
        ..base("shop_floor_logs", "Shop floor", "Shop floor entry", "manufacturing", "shop_floor_logs", "started_at::text", "started_at desc")
    });
    v.push(Res {
        search: vec!["number"],
        can_create: false,
        can_edit: false,
        delete_when: vec!["open"],
        links: vec![Link { label: "Pick list", path: "/api/pdf/pick_waves/{id}", when: vec!["open", "picked"] }],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").ro().ls(),
            date("date", "Date").ro().ls(),
            status(&["open", "picked", "released"]),
        ],
        actions: vec![
            act("send_to_printer", "Send to printer", &[], "inventory.post").params(vec![rf("printer_id", "Printer", "printers").req(), int("copies", "Copies").def("1")]),
            act("picked", "Mark picked", &["open"], "inventory.post").primary(),
            act("release", "Release all", &["picked"], "inventory.post").primary().confirm("Release every shipment in this wave? If one cannot go, none will."),
        ],
        collection_actions: vec![act("create", "Gather waiting shipments", &[], "inventory.post").params(vec![rf("warehouse_id", "Warehouse", "warehouses").req(), date("date", "Date").req().def("today")])],
        ..base("pick_waves", "Pick waves", "Pick wave", "inventory", "pick_waves", "number", "date desc, number desc")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "notes"],
        number: Some(("stock_doc", "STK-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            en("type", "Type", &["receipt", "issue", "transfer"]).req().ls(),
            date("date", "Date").req().def("today").ls(),
            rf("warehouse_id", "Warehouse", "warehouses").req().ls(),
            rf("to_warehouse_id", "To warehouse", "warehouses").ls(),
            rf("offset_account_id", "Offset account", "accounts"),
            rf("reason_code_id", "Reason", "reason_codes"),
            rf("project_id", "Used on project", "projects"),
            rf("cost_code_id", "Cost code", "cost_codes"),
            long("notes", "Notes"),
            status(&["draft", "released"]),
        ],
        lines: Some(Lines {
            table: "stock_doc_lines",
            fk: "doc_id",
            show_when: None,
            title: "Lines",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req().fill(&[("unit_cost", "last_cost")]),
                qty("qty", "Quantity").req(),
                text("uom", "Unit"),
                dec("unit_cost", "Unit cost (receipts)"),
                text("lots", "Lots or serials"),
                text("bin", "Bin"),
                text("to_bin", "To bin"),
                date("expires_on", "Expires"),
            ],
        }),
        actions: vec![act("release", "Release", &["draft"], "inventory.post").primary()],
        ..base("stock_docs", "Stock adjustments", "Stock adjustment", "inventory", "stock_docs", "number", "date desc, number desc")
    }));
    v.push(Res {
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            date("date", "Date").ro().ls(),
            rf("item_id", "Item", "items").ro().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").ro().ls(),
            qty("qty", "Quantity").ro().ls(),
            money("value", "Value").ro().ls(),
            qty("qty_after", "Quantity after").ro().ls(),
            money("value_after", "Value after").ro().ls(),
            text("source", "Source").ro().ls(),
            rf("kit_id", "Sold in kit", "items").ro(),
        ],
        ..base("stock_moves", "Stock movements", "Stock movement", "inventory", "stock_moves", "source", "created_at desc")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "description"],
        number: Some(("landed_cost", "LC-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("receipt_id", "Purchase receipt", "receipts").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("description", "Description").ls(),
            money("amount", "Amount").req().ls(),
            en("method", "Spread by", &["value", "quantity"]).def("value").ls(),
            status(&["draft", "released"]),
        ],
        actions: vec![act("release", "Release", &["draft"], "inventory.post").primary()],
        ..base("landed_costs", "Landed costs", "Landed cost", "inventory", "landed_costs", "number", "date desc, number desc")
    }));
    v.push(doc_status_rules(Res {
        search: vec!["number", "reason"],
        number: Some(("customer_return", "RMA-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", "Customer", "customers").req().fill(&[("currency", "currency")]).ls(),
            rf("warehouse_id", "Return to", "warehouses").req().ls(),
            date("date", "Date").req().def("today").ls(),
            rf("currency", "Currency", "currencies").def("base"),
            text("reason", "Reason").ls(),
            status(&["draft", "released", "credited", "void"]),
        ],
        lines: Some(Lines {
            table: "customer_return_lines",
            fk: "return_id",
            show_when: None,
            title: "Lines",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req().fill(&[("unit_price", "sale_price"), ("tax_code_id", "tax_code_id")]),
                qty("qty", "Quantity").req().def("1"),
                text("uom", "Unit"),
                dec("unit_price", "Credit price"),
                rf("tax_code_id", "Tax", "tax_codes"),
                boolean("restock", "Back to stock").def("true"),
                dec("unit_cost", "Unit cost, blank for average"),
                text("lots", "Lots or serials"),
                text("bin", "Bin"),
            ],
        }),
        actions: vec![
            act("release", "Release", &["draft"], "inventory.post").primary(),
            act("create_credit", "Create credit note", &["released"], "ar.post").primary(),
            act("void", "Void", &["released"], "inventory.post").confirm("Void this return? What it put back on the shelf leaves stock again.").params(vec![date("date", "Date").req().def("today")]),
        ],
        ..base("customer_returns", "Customer returns", "Customer return", "inventory", "customer_returns", "number", "date desc, number desc")
    }));
    v.push(doc_status_rules(Res {
        search: vec!["number", "reason"],
        number: Some(("vendor_return", "VRT-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", "Vendor", "vendors").req().ls(),
            rf("warehouse_id", "Return from", "warehouses").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("reason", "Reason").ls(),
            status(&["draft", "released", "credited"]),
        ],
        lines: Some(Lines {
            table: "vendor_return_lines",
            fk: "return_id",
            show_when: None,
            title: "Lines",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req().fill(&[("unit_price", "last_cost"), ("tax_code_id", "tax_code_id")]),
                qty("qty", "Quantity").req().def("1"),
                text("uom", "Unit"),
                dec("unit_price", "Credit expected, base currency"),
                rf("tax_code_id", "Tax", "tax_codes"),
                text("lots", "Lots or serials"),
                text("bin", "Bin"),
            ],
        }),
        actions: vec![act("release", "Release", &["draft"], "inventory.post").primary(), act("create_credit", "Create credit note", &["released"], "ap.post").primary()],
        ..base("vendor_returns", "Vendor returns", "Vendor return", "inventory", "vendor_returns", "number", "date desc, number desc")
    }));
    // ---------- Sales
    // Quotes share the order's table, so a price, its lines and its tax are worked out exactly the same way, with their own Q numbers.
    // Accepting one makes a separate order and keeps the quote as it was sent.
    v.push(doc_status_only(Res {
        search: vec!["number", "reference"],
        // The order's own columns on the shared table, which mean nothing on a quote.
        hidden: vec!["order_type", "priority", "from_portal", "quote_id", "due_date"],
        fixed: vec![("order_type", "quote")],
        number: Some(("sales_quote", "Q-")),
        recalc: Some("so"),
        printable: true,
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", "Customer", "customers").req().fill(&[("currency", "currency")]).ls(),
            date("date", "Date").req().def("today").ls(),
            date("valid_until", "Valid until").def("in_30_days").ls(),
            rf("currency", "Currency", "currencies"),
            rf("ship_to_id", "Deliver to site", "customer_sites"),
            rf("warehouse_id", "Ship from", "warehouses"),
            rf("branch_id", "Branch", "branches"),
            rf("project_id", "Project", "projects"),
            rf("salesperson_id", "Salesperson", "employees"),
            text("reference", "Customer reference"),
            long("notes", "Notes"),
            money("subtotal", "Subtotal").ro(),
            money("tax_total", "Tax").ro(),
            money("total", "Total").ro().ls(),
            rf("order_id", "Became order", "sales_orders").ro(),
            status(&["draft", "sent", "accepted", "declined", "cancelled"]),
        ],
        lines: Some(order_lines(true)),
        links: vec![Link { label: "PDF", path: "/api/pdf/sales_quotes/{id}", when: vec!["draft", "sent", "accepted", "declined"] }],
        actions: vec![
            act("mark_sent", "Mark as sent", &["draft"], "sales.write").primary(),
            act("accept", "Accept and make order", &["draft", "sent"], "sales.post").primary().confirm("The customer has accepted? This makes a sales order from the quote."),
            act("send_email", "Email", &["draft", "sent", "accepted"], "sales.write").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]),
            act("decline", "Mark as declined", &["draft", "sent"], "sales.write").confirm("The customer turned this quote down?"),
            act("reopen", "Reopen", &["declined", "cancelled"], "sales.write"),
            act("cancel", "Cancel quote", &["draft", "sent"], "sales.write").confirm("Cancel this quote?"),
            act("duplicate", "Duplicate", &[], "sales.write"),
        ],
        ..base("sales_quotes", "Quotes", "Quote", "sales", "sales_orders", "number", "date desc, number desc")
    }, &["draft", "sent"]));
    v.push(doc_status_rules(Res {
        search: vec!["number", "reference"],
        // The quote's own columns on the shared table.
        hidden: vec!["order_type", "valid_until", "order_id"],
        fixed: vec![("order_type", "order")],
        number: Some(("sales_order", "SO-")),
        recalc: Some("so"),
        printable: true,
        fields: vec![
            f("from_portal", "Ordered online", "bool").ro(),
            text("number", "Number").ro().ls(),
            rf("party_id", "Customer", "customers").req().fill(&[("currency", "currency")]).ls(),
            date("date", "Date").req().def("today").ls(),
            date("due_date", "Wanted by"),
            rf("currency", "Currency", "currencies"),
            rf("ship_to_id", "Deliver to site", "customer_sites"),
            rf("warehouse_id", "Ship from", "warehouses"),
            int("priority", "Stock priority, 1 first").def("5"),
            rf("branch_id", "Branch", "branches"),
            rf("project_id", "Project", "projects"),
            rf("salesperson_id", "Salesperson", "employees"),
            text("reference", "Customer reference"),
            rf("quote_id", "From quote", "sales_quotes").ro(),
            long("notes", "Notes"),
            money("subtotal", "Subtotal").ro(),
            money("tax_total", "Tax").ro(),
            money("total", "Total").ro().ls(),
            status(&["draft", "open", "closed", "cancelled"]),
        ],
        lines: Some(order_lines(true)),
        links: vec![Link { label: "PDF", path: "/api/pdf/sales_orders/{id}", when: vec!["draft", "open", "closed"] }],
        actions: vec![
            act("confirm", "Confirm order", &["draft"], "sales.post").primary(),
            act("create_shipment", "Create shipment", &["open"], "inventory.post").primary(),
            act("send_email", "Email", &["draft", "open", "closed"], "sales.post").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]),
            act("send_to_printer", "Send to printer", &["open"], "inventory.post").params(vec![rf("printer_id", "Printer", "printers").req(), int("copies", "Copies").def("1")]),
            act("create_invoice", "Create invoice", &["open"], "sales.post"),
            act("create_drop_ship", "Create drop ship order", &["open"], "purchasing.post"),
            act("close", "Close order", &["open"], "sales.post").confirm("Close this order? Anything not shipped stays unshipped."),
            act("cancel", "Cancel order", &["draft", "open"], "sales.post").confirm("Cancel this order?"),
            act("duplicate", "Duplicate", &[], "sales.write"),
        ],
        ..base("sales_orders", "Sales orders", "Sales order", "sales", "sales_orders", "number", "date desc, number desc")
    }));
    v.push(Res {
        hidden: vec!["picker_id"],
        search: vec!["number"],
        can_create: false,
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        number: Some(("shipment", "SHP-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("order_id", "Order", "sales_orders").ro().ls(),
            rf("party_id", "Customer", "customers").ro().ls(),
            text("ship_name", "Deliver to").ro().ls(),
            long("ship_address", "Delivery address").ro(),
            rf("warehouse_id", "Warehouse", "warehouses").req().ls(),
            date("date", "Date").req().ls(),
            text("carrier", "Carrier").ls(),
            text("tracking_number", "Tracking number").ls(),
            int("packages", "Packages"),
            dec("weight", "Weight"),
            rf("wave_id", "Pick wave", "pick_waves").ro(),
            f("picked_at", "Picked", "date").ro(),
            status(&["draft", "released"]),
        ],
        lines: Some(Lines {
            table: "shipment_lines",
            fk: "shipment_id",
            show_when: None,
            title: "Lines",
            fixed: true,
            whole: false,
            fields: vec![rf("item_id", "Item", "items").ro(), qty("qty", "Quantity").req(), text("lots", "Lots or serials"), text("bin", "Bin"), money("value", "Cost").ro(), qty("packed_qty", "Packed").ro()],
        }),
        links: vec![Link { label: "Pick list", path: "/api/pdf/shipments/{id}", when: vec!["draft"] }, Link { label: "Delivery note", path: "/api/pdf/shipments/{id}", when: vec!["released"] }, Link { label: "EDI file", path: "/api/edi/outbound/shipment/{id}", when: vec!["released"] }],
        actions: vec![act("release", "Release", &["draft"], "inventory.post").primary(), act("send_email", "Email", &["draft", "released"], "inventory.post").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]), act("send_to_printer", "Send to printer", &["draft", "released"], "inventory.post").params(vec![rf("printer_id", "Printer", "printers").req(), int("copies", "Copies").def("1")])],
        // Sales raises the shipment; the warehouse confirms what actually left.
        ..base("shipments", "Shipments", "Shipment", "inventory", "shipments", "number", "date desc, number desc")
    });
    v.push(master(
        Res { importable: false, ..base("edi_partners", "EDI partners", "EDI partner", "sales", "edi_partners", "partner_code", "partner_code") },
        &["partner_code"],
        vec![
            rf("customer_id", "Customer", "customers").req().ls(),
            en("standard", "Standard", &["x12", "edifact"]).def("x12").ls(),
            text("partner_code", "Their sender id").req().ls(),
            text("our_code", "Our id").def("KEELSON").ls(),
            rf("warehouse_id", "Ship from", "warehouses"),
            en("transport", "How files travel", &["manual", "https", "as2", "sftp"]).def("manual").ls(),
            boolean("auto_send", "Send documents when released").def("true"),
            text("url", "Address, for HTTPS or AS2"),
            text("as2_from", "Our AS2 id"),
            text("as2_to", "Their AS2 id"),
            long("as2_certificate", "Our AS2 certificate, to sign with"),
            text("sftp_host", "SFTP host"),
            int("sftp_port", "SFTP port").def("22"),
            text("sftp_user", "SFTP user"),
            text("sftp_host_key", "SFTP host key, like SHA256:..."),
            text("out_dir", "Folder to send to"),
            text("in_dir", "Folder to collect from"),
            f("polled_at", "Last collected", "datetime").ro(),
            text("poll_error", "Last problem collecting").ro(),
        ],
    ));
    if let Some(p) = v.last_mut() {
        p.hidden = vec!["secret_enc"];
        p.computed = vec![("inbound_path", "('/api/edi/' || t.tenant_id || '/' || t.id || '/in')")];
        p.fields.push(text("inbound_path", "They can post signed files to this path").ro());
        p.actions = vec![
            act("set_transport_secret", "Set password, key or secret", &[], "sales.write").params(vec![long("secret", "Password, private key, or signing secret").req()]),
            act("read_host_key", "Read the server's key", &[], "sales.write"),
            act("collect_now", "Collect files now", &[], "sales.post"),
        ];
    }
    v.push(Res {
        search: vec!["reference", "partner_code", "doc_type"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            f("created_at", "When", "datetime").ro().ls(),
            en("direction", "Direction", &["in", "out"]).ro().ls(),
            text("standard", "Standard").ro().ls(),
            text("doc_type", "Type").ro().ls(),
            text("partner_code", "Partner").ro().ls(),
            text("reference", "Reference").ro().ls(),
            status(&["done", "refused"]),
            en("send_status", "Sending", &["none", "pending", "sent", "failed"]).ro().ls(),
            text("send_error", "Sending problem").ro(),
            text("error", "Problem").ro(),
            long("content", "Content").ro(),
        ],
        hidden: vec!["attempts", "next_at"],
        actions: vec![act("resend", "Send again", &["done"], "sales.post")],
        collection_actions: vec![act("receive", "Receive EDI file", &[], "sales.post").params(vec![long("content", "Paste the X12 or EDIFACT file").req()])],
        ..base("edi_messages", "EDI messages", "EDI message", "sales", "edi_messages", "reference", "created_at desc")
    });
    v.push(Res {
        search: vec!["external_id"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            text("external_id", "Shop order").ro().ls(),
            rf("connection_id", "Shop", "shop_connections").ro().ls(),
            rf("shipment_id", "Shipment", "shipments").ro().ls(),
            text("carrier", "Carrier").ro(),
            text("tracking_number", "Tracking number").ro().ls(),
            en("status", "Status", &["pending", "sent", "failed"]).ro().ls(),
            int("attempts", "Tries").ro(),
            text("last_error", "Problem").ro().ls(),
        ],
        hidden: vec!["next_at"],
        ..base("shop_fulfilments", "Tracking sent to shops", "Tracking update", "sales", "shop_fulfilments", "external_id", "created_at desc")
    });
    v.push(Res {
        search: vec!["name"],
        hidden: vec!["secret_enc", "api_token_enc"],
        computed: vec![("webhook_path", "('/api/shop/' || t.tenant_id || '/' || t.id || '/orders')")],
        fields: vec![
            text("name", "Name").req().ls(),
            en("platform", "Platform", &["shopify", "woocommerce"]).def("shopify").ls(),
            text("webhook_path", "Send order webhooks to this path").ro().ls(),
            rf("warehouse_id", "Ship from", "warehouses"),
            rf("shipping_item_id", "Item for shipping charges", "items"),
            text("shop_url", "Shop address, for sending tracking back"),
            boolean("prices_include_tax", "Shop prices include tax"),
            boolean("auto_confirm", "Confirm orders automatically").def("true"),
            boolean("active", "Active").def("true").ls(),
        ],
        actions: vec![act("set_shop_token", "Set shop access token", &[], "sales.write").params(vec![text("token", "Shopify token, or WooCommerce key:secret").req()]), act("set_secret", "Set webhook secret", &[], "sales.write").params(vec![text("secret", "Webhook signing secret").req()])],
        ..base("shop_connections", "Web shops", "Web shop", "sales", "shop_connections", "name", "name")
    });
    v.push(Res {
        search: vec!["external_number"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            f("created_at", "When", "datetime").ro().ls(),
            rf("connection_id", "Shop", "shop_connections").ro().ls(),
            text("external_number", "Shop order").ro().ls(),
            rf("sales_order_id", "Sales order", "sales_orders").ro().ls(),
            status(&["imported", "refused"]),
            text("error", "Problem").ro().ls(),
        ],
        ..base("shop_orders", "Web shop orders", "Web shop order", "sales", "shop_orders", "external_number", "created_at desc")
    });
    // ---------- Purchasing
    v.push(doc_status_rules(Res {
        search: vec!["number", "reference"],
        number: Some(("purchase_order", "PO-")),
        recalc: Some("po"),
        printable: true,
        fields: vec![
            rf("project_id", "Project", "projects"),
            text("number", "Number").ro().ls(),
            rf("party_id", "Vendor", "vendors").req().fill(&[("currency", "currency")]).ls(),
            date("date", "Date").req().def("today").ls(),
            date("due_date", "Expected"),
            rf("currency", "Currency", "currencies"),
            dec("rate", "Exchange rate"),
            rf("warehouse_id", "Deliver to", "warehouses"),
            rf("branch_id", "Branch", "branches"),
            text("reference", "Vendor reference"),
            long("notes", "Notes"),
            money("subtotal", "Subtotal").ro(),
            money("tax_total", "Tax").ro(),
            money("total", "Total").ro().ls(),
            status(&["draft", "open", "closed", "cancelled"]),
        ],
        lines: Some(order_lines(false)),
        links: vec![Link { label: "PDF", path: "/api/pdf/purchase_orders/{id}", when: vec!["draft", "open", "closed"] }],
        actions: vec![
            act("send_email", "Email", &[], "purchasing.post").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]),
            act("approve", "Approve order", &["draft"], "purchasing.post").primary(),
            act("create_receipt", "Create receipt", &["open"], "inventory.post").primary(),
            act("create_bill", "Create bill", &["open"], "purchasing.post"),
            act("close", "Close order", &["open"], "purchasing.post").confirm("Close this order? Anything not received stays unreceived."),
            act("cancel", "Cancel order", &["draft", "open"], "purchasing.post").confirm("Cancel this order?"),
            act("duplicate", "Duplicate", &[], "purchasing.write"),
        ],
        ..base("purchase_orders", "Purchase orders", "Purchase order", "purchasing", "purchase_orders", "number", "date desc, number desc")
    }));
    v.push(Res {
        search: vec!["number"],
        can_create: false,
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        number: Some(("receipt", "RCV-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("order_id", "Order", "purchase_orders").ro().ls(),
            rf("party_id", "Vendor", "vendors").ro().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").ls(),
            date("date", "Date").req().ls(),
            status(&["draft", "released"]),
        ],
        lines: Some(Lines {
            table: "receipt_lines",
            fk: "receipt_id",
            show_when: None,
            title: "Lines",
            fixed: true,
            whole: false,
            fields: vec![rf("item_id", "Item", "items").ro(), qty("qty", "Quantity").req(), text("lots", "Lots or serials"), text("bin", "Bin"), date("expires_on", "Expires"), money("value", "Value").ro(), qty("billed_qty", "Billed").ro(), money("billed_value", "Billed value").ro()],
        }),
        actions: vec![act("release", "Release", &["draft"], "inventory.post").primary()],
        // Purchasing raises the receipt; the warehouse confirms what actually arrived.
        ..base("receipts", "Purchase receipts", "Purchase receipt", "inventory", "receipts", "number", "date desc, number desc")
    });
    v.push(Res {
        search: vec!["number", "notes"],
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        number: Some(("requisition", "REQ-")),
        recalc: Some("req"),
        fields: vec![
            text("number", "Number").ro().ls(),
            date("date", "Date").req().def("today").ls(),
            date("needed_by", "Needed by").ls(),
            rf("requested_by", "Requested by", "employees").ls(),
            money("total", "Estimated total").ro().ls(),
            long("notes", "Why it is needed"),
            status(&["draft", "approved", "ordered", "rejected"]),
        ],
        lines: Some(Lines {
            table: "requisition_lines",
            fk: "requisition_id",
            show_when: None,
            title: "What is needed",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req().fill(&[("description", "name"), ("unit_price", "last_cost")]),
                text("description", "Description"),
                qty("qty", "Quantity").req(),
                dec("unit_price", "Estimated price"),
                rf("vendor_id", "Vendor", "vendors"),
                money("amount", "Amount").ro(),
                rf("order_id", "Purchase order", "purchase_orders").ro(),
            ],
        }),
        collection_actions: vec![act("replenish", "Raise from reorder points", &[], "purchasing.post")],
        actions: vec![
            act("send_email", "Email", &[], "purchasing.write").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]),
            act("approve", "Approve", &["draft"], "purchasing.post").primary(),
            act("reject", "Reject", &["draft"], "purchasing.post").confirm("Reject this requisition?"),
            act("create_orders", "Raise purchase orders", &["approved"], "purchasing.post").primary(),
        ],
        ..base("requisitions", "Requisitions", "Requisition", "purchasing", "requisitions", "number", "date desc, number desc")
    });
    for ar in [true, false] {
        let (name, title, singular, module, party, label, perm) = if ar {
            ("blanket_sales", "Blanket sales orders", "Blanket sales order", "sales", "customers", "Customer", "sales.post")
        } else {
            ("blanket_purchases", "Blanket purchase orders", "Blanket purchase order", "purchasing", "vendors", "Vendor", "purchasing.post")
        };
        v.push(Res {
            search: vec!["number", "notes"],
            edit_when: vec!["draft"],
            delete_when: vec!["draft"],
            number: Some(("blanket", "BLK-")),
            fixed: vec![("side", if ar { "ar" } else { "ap" })],
            fields: vec![
                text("number", "Number").ro().ls(),
                rf("party_id", label, party).req().fill(&[("currency", "currency")]).ls(),
                rf("currency", "Currency", "currencies").ls(),
                date("date", "Date").req().def("today").ls(),
                date("valid_to", "Runs until").ls(),
                long("notes", "Notes"),
                status(&["draft", "open", "closed"]),
            ],
            lines: Some(Lines {
                table: "blanket_lines",
                fk: "blanket_id",
                show_when: None,
                title: "What was agreed",
                fixed: false,
                whole: false,
                fields: vec![
                    rf("item_id", "Item", "items").req().fill(if ar { &[("unit_price", "sale_price")] } else { &[("unit_price", "last_cost")] }),
                    qty("qty", "Agreed quantity").req(),
                    dec("unit_price", "Agreed price").req(),
                    qty("called_qty", "Called off").ro(),
                ],
            }),
            actions: vec![
                act("activate", "Open", &["draft"], perm).primary(),
                act("call_off", "Call off", &["open"], perm).primary(),
                act("close", "Close", &["open"], perm).confirm("Close this blanket order? Nothing more can be called off."),
            ],
            ..base(name, title, singular, module, "blanket_orders", "number", "date desc, number desc")
        });
    }
    // ---------- Projects
    v.push(master(
        base("projects", "Projects", "Project", "projects", "projects", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            rf("branch_id", "Branch", "branches"),
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("customer_id", "Customer", "customers").ls(),
            en("status", "Status", &["planned", "active", "on_hold", "completed", "cancelled"]).def("active").ls(),
            date("start_date", "Start"),
            date("end_date", "End"),
            money("budget_hours", "Budget hours").ls(),
            money("budget_cost", "Budget cost").ls(),
            money("budget_revenue", "Budget revenue").ls(),
            boolean("is_template", "A template for new projects"),
        ],
    ));
    if let Some(p) = v.last_mut() {
        p.actions = vec![
            act("bill_time", "Bill unbilled time", &["active", "on_hold", "completed"], "projects.post"),
            act("new_from_template", "New project from this", &[], "projects.write").params(vec![text("code", "New project's code").req(), text("name", "Name").req(), rf("customer_id", "Customer", "customers"), date("start_date", "Start")]),
        ];
    }
    v.push(Res {
        fields: vec![
            rf("item_id", "Item", "items").req().ls(),
            date("month", "First day of the month").req().ls(),
            qty("qty", "Expected to sell").req().ls(),
        ],
        ..base("demand_forecasts", "Forecasts", "Forecast", "manufacturing", "demand_forecasts", "month::text", "month, item_id")
    });
    v.push(Res {
        fields: vec![
            rf("work_center_id", "Work center", "work_centers").req().ls(),
            text("name", "Shift").req().ls(),
            int("weekday", "Day, 1 for Monday to 7 for Sunday").req().ls(),
            f("hours", "Hours", "qty").req().ls(),
        ],
        ..base("work_center_shifts", "Shifts", "Shift", "manufacturing", "work_center_shifts", "name", "work_center_id, weekday")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "notes"],
        hidden: vec!["journal_id"],
        number: Some(("disassembly", "DIS-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("bom_id", "Bill of material", "boms").req().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").req().ls(),
            date("date", "Date").req().def("today").ls(),
            qty("qty", "How many to take apart").req().ls(),
            text("notes", "Why"),
            money("value", "Value moved").ro().ls(),
            status(&["draft", "released"]),
        ],
        actions: vec![act("release", "Take apart", &["draft"], "manufacturing.post").primary().confirm("Take these apart? The parts go back into stock.")],
        ..base("disassemblies", "Taking apart", "Taking apart", "manufacturing", "disassemblies", "number", "date desc, number desc")
    }));
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![text("code", "Code").req().ls(), text("name", "Name").req().ls(), boolean("active", "Active").def("true").ls()],
        ..base("ledgers", "Other ledgers", "Ledger", "gl", "ledgers", "code || ' ' || name", "code")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "description"],
        number: Some(("ledger_adjustment", "ADJ-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("ledger_id", "Ledger", "ledgers").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("description", "What it's for").ls(),
            rf("reverses_id", "Reverses", "ledger_adjustments").ro(),
            status(&["draft", "posted", "reversed"]),
        ],
        lines: Some(Lines { table: "ledger_adjustment_lines", fk: "adjustment_id", show_when: None, title: "Lines", fixed: false, whole: false, fields: vec![rf("account_id", "Account", "accounts").req(), text("description", "Description"), money("debit", "Debit").def("0"), money("credit", "Credit").def("0")] }),
        actions: vec![
            act("post", "Post to this ledger", &["draft"], "gl.post").primary(),
            act("reverse", "Reverse", &["posted"], "gl.post").confirm("Add a mirror image of this to the ledger?").params(vec![date("date", "Date").req().def("today")]),
        ],
        ..base("ledger_adjustments", "Ledger adjustments", "Ledger adjustment", "gl", "ledger_adjustments", "number", "date desc, number desc")
    }));
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![text("code", "Code").req().ls(), text("name", "Name").req().ls()],
        ..base("skills", "Skills and licences", "Skill or licence", "service", "skills", "name", "name")
    });
    v.push(Res {
        fields: vec![
            rf("employee_id", "Technician", "employees").req().ls(),
            rf("skill_id", "Skill or licence", "skills").req().ls(),
            text("licence_no", "Licence number").ls(),
            date("expires_on", "Runs out, if it does").ls(),
        ],
        ..base("employee_skills", "Who holds what", "Skill held", "service", "employee_skills", "licence_no", "expires_on nulls last")
    });
    v.push(Res {
        search: vec!["registration", "name"],
        fields: vec![
            text("registration", "Registration").req().ls(),
            text("name", "Description").ls(),
            date("mot_due", "MOT due").ls(),
            date("service_due", "Service due").ls(),
            date("insurance_due", "Insurance due").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("vehicles", "Vehicles", "Vehicle", "service", "vehicles", "registration", "registration")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("required_skill_id", "Needs", "skills").ls(),
            long("description", "What the job is"),
        ],
        lines: Some(Lines { table: "service_template_lines", fk: "template_id", show_when: None, title: "Parts and labour", fixed: false, whole: false, fields: vec![rf("item_id", "Item", "items").req(), qty("qty", "Quantity").def("1")] }),
        actions: vec![act("create_order", "New service order from this", &[], "service.post").primary().params(vec![rf("party_id", "Customer", "customers").req(), rf("equipment_id", "Equipment", "equipment"), rf("warehouse_id", "Parts from", "warehouses"), date("date", "Date").req().def("today")])],
        ..base("service_templates", "Service templates", "Service template", "service", "service_templates", "code || ' ' || name", "code")
    });
    v.push(Res {
        fields: vec![
            rf("equipment_id", "Equipment", "equipment").req().ls(),
            rf("template_id", "Job", "service_templates").req().ls(),
            rf("contract_id", "Under contract", "contracts").ls(),
            rf("warehouse_id", "Parts from", "warehouses"),
            int("every_months", "Every this many months").req().ls(),
            date("next_due", "Next due").req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        collection_actions: vec![act("run_due", "Raise everything due", &[], "service.post").params(vec![date("through", "Up to").req().def("today")])],
        hidden: vec!["anchor_day"],
        ..base("maintenance_plans", "Maintenance plans", "Maintenance plan", "service", "maintenance_plans", "next_due::text", "next_due")
    });
    v.push(Res {
        can_create: false,
        can_edit: false,
        can_delete: false,
        importable: false,
        fields: vec![
            f("created_at", "When", "datetime").ro().ls(),
            rf("item_id", "Item", "items").ro().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").ro().ls(),
            text("from_bin", "From").ro().ls(),
            text("to_bin", "To").ro().ls(),
            text("lot", "Lot").ro(),
            f("qty", "Quantity", "qty").ro().ls(),
            text("moved_by", "By").ro().ls(),
        ],
        ..base("bin_moves", "Moves between bins", "Move between bins", "inventory", "bin_moves", "to_bin", "created_at desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![text("code", "Code").req().ls(), text("name", "Name").req().ls(), boolean("active", "Active").def("true").ls()],
        ..base("cost_codes", "Cost codes", "Cost code", "projects", "cost_codes", "code || ' ' || name", "code")
    });
    v.push(Res {
        fields: vec![
            rf("project_id", "Project", "projects").req().ls(),
            rf("cost_code_id", "Cost code", "cost_codes").req().ls(),
            money("budget_cost", "Budget cost").ls(),
            money("budget_revenue", "Budget revenue").ls(),
            money("changes_cost", "Cost from change orders").ro().ls(),
            money("changes_revenue", "Revenue from change orders").ro(),
            money("cost_to_complete", "Cost still to come, blank to go by the budget").ls(),
        ],
        ..base("project_budgets", "Budgets by cost code", "Budget by cost code", "projects", "project_budgets", "project_id::text", "project_id")
    });
    v.push(Res {
        fields: vec![
            rf("project_id", "Project", "projects").req().ls(),
            rf("employee_id", "Employee", "employees").req().ls(),
            money("bill_rate", "Billed at, blank for their usual rate").ls(),
            money("cost_rate", "Costed at, blank for their usual rate").ls(),
        ],
        ..base("project_rates", "Rates on projects", "Rate on a project", "projects", "project_rates", "project_id::text", "project_id")
    });
    v.push(doc_status_only(Res {
        search: vec!["number", "subject"],
        number: Some(("project_rfi", "RFI-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("project_id", "Project", "projects").req().ls(),
            text("subject", "Subject").req().ls(),
            rf("asked_of", "Asked of", "contacts").ls(),
            date("due_date", "Answer needed by").ls(),
            long("question", "Question"),
            long("answer", "Answer").ro(),
            status(&["open", "answered", "closed"]),
        ],
        actions: vec![
            act("answer", "Record the answer", &["open"], "projects.write").primary().params(vec![long("answer", "Answer").req()]),
            act("close", "Close", &["open", "answered"], "projects.write"),
        ],
        ..base("project_rfis", "Requests for information", "Request for information", "projects", "project_rfis", "number || ' ' || subject", "created_at desc")
    }, &["open"]));
    v.push(doc_status_only(Res {
        search: vec!["number", "title"],
        number: Some(("project_submittal", "SUB-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("project_id", "Project", "projects").req().ls(),
            text("title", "What is being submitted").req().ls(),
            int("revision", "Revision").ro().ls(),
            date("due_date", "Decision needed by").ls(),
            long("comments", "Comments").ro(),
            status(&["draft", "submitted", "approved", "rejected"]),
        ],
        actions: vec![
            act("submit", "Submit", &["draft"], "projects.write").primary(),
            act("approve", "Approve", &["submitted"], "projects.post").primary().params(vec![long("comments", "Comments")]),
            act("reject", "Reject", &["submitted"], "projects.post").params(vec![long("comments", "Why").req()]),
            act("resubmit", "Start the next revision", &["rejected"], "projects.write"),
        ],
        ..base("project_submittals", "Submittals", "Submittal", "projects", "project_submittals", "number || ' ' || title", "number desc")
    }, &["draft"]));
    v.push(Res {
        search: vec!["drawing_no", "title"],
        can_delete: false,
        fields: vec![
            rf("project_id", "Project", "projects").req().ls(),
            text("drawing_no", "Drawing number").req().ls(),
            text("title", "Title").req().ls(),
            text("revision", "Revision").req().ls(),
            date("received_on", "Received").req().def("today").ls(),
            f("current", "Current", "bool").ro().ls(),
        ],
        ..base("project_drawings", "Drawings", "Drawing", "projects", "project_drawings", "drawing_no || ' rev ' || revision", "drawing_no, received_on desc")
    });
    v.push(Res {
        search: vec!["work_done", "problems"],
        fields: vec![
            rf("project_id", "Project", "projects").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("weather", "Weather").ls(),
            int("workforce", "People on site").ls(),
            long("work_done", "Work done"),
            long("problems", "Problems and delays"),
        ],
        ..base("daily_reports", "Daily site reports", "Daily site report", "projects", "daily_reports", "date::text", "date desc")
    });
    v.push(master(
        base("project_tasks", "Project tasks", "Project task", "projects", "project_tasks", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            rf("project_id", "Project", "projects").req().ls(),
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            money("budget_hours", "Budget hours").ls(),
            en("status", "Status", &["open", "completed"]).def("open").ls(),
        ],
    ));
    v.push(master(
        // Everyone with a project can see who people are. Pay and personal details are for payroll only.
        Res {
            hidden: vec!["pay_group_id", "holiday_basis", "holiday_days", "hours_per_day", "overtime_multiplier", "overtime_after", "hours_per_week", "timesheets_from", "payroll_active", "annual_salary", "hourly_wage", "tax_code", "tax_reference", "date_of_birth", "gender", "address", "postcode", "student_loan_plan", "postgraduate_loan", "pension_member", "pay_basis", "start_date", "leave_date", "ni_category", "director", "pension_method", "hours_band", "starter_declaration", "director_from", "pension_enrolled_on", "pension_postponed_until", "pension_opted_out_on", "pension_refund_due"],
            ..base("employees", "Employees", "Employee", "projects", "employees", "code || ' ' || name", "code")
        },
        &["code", "name", "email"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            text("email", "Email").ls(),
            money("cost_rate", "Hourly cost").ls(),
            money("bill_rate", "Hourly bill rate").ls(),
            dec("commission_rate", "Commission %"),
            boolean("is_technician", "Goes on the technicians' board"),
            boolean("active", "Active").def("true").ls(),
        ],
    ));
    v.push(doc_status_rules(Res {
        search: vec!["notes"],
        hidden: vec!["pay_line_id", "wage_run_id"],
        fields: vec![
            rf("employee_id", "Employee", "employees").req().ls(),
            rf("project_id", "Project", "projects").req().ls(),
            rf("task_id", "Task", "project_tasks").ls(),
            rf("cost_code_id", "Cost code", "cost_codes").ls(),
            date("date", "Date").req().def("today").ls(),
            f("hours", "Hours", "money").req().ls(),
            boolean("billable", "Billable").def("true").ls(),
            boolean("overtime", "Overtime"),
            text("notes", "Notes"),
            f("rejected_reason", "Sent back because", "text").ro(),
            money("cost_amount", "Cost").ro().ls(),
            money("bill_amount", "Billable value").ro().ls(),
            status(&["draft", "submitted", "released", "billed"]),
        ],
        actions: vec![
            act("release", "Release", &["draft"], "projects.post").primary(),
            act("submit", "Submit for approval", &["draft"], "projects.write").primary(),
            act("approve", "Approve", &["submitted"], "projects.post").primary(),
            act("reject", "Send back", &["submitted"], "projects.post").params(vec![text("reason", "Why").req()]),
        ],
        ..base("time_entries", "Time entries", "Time entry", "projects", "time_entries", "date::text", "date desc")
    }));
    v.push(doc_status_rules_holiday(Res {
        search: vec!["notes"],
        hidden: vec!["pay_line_id"],
        fields: vec![
            rf("employee_id", "Employee", "employees").req().ls(),
            date("start_date", "First day").req().ls(),
            date("end_date", "Last day").req().ls(),
            f("amount", "Days, or hours if on irregular hours. Blank to count working days", "qty").ls(),
            text("notes", "Notes"),
            status(&["requested", "approved", "declined", "cancelled"]),
        ],
        actions: vec![
            act("approve", "Approve", &["requested"], "projects.post").primary(),
            act("decline", "Decline", &["requested"], "projects.post"),
            act("cancel", "Cancel", &["requested", "approved"], "projects.write").confirm("Cancel this holiday? The time goes back on their balance."),
        ],
        ..base("holiday_requests", "Holiday requests", "Holiday request", "projects", "holiday_requests", "start_date::text", "start_date desc")
    }));
    v.push(Res {
        search: vec!["reason"],
        fields: vec![
            rf("employee_id", "Employee", "employees").req().ls(),
            date("date", "Date, which sets the leave year").req().def("today").ls(),
            f("amount", "Days or hours, minus to take away", "qty").req().ls(),
            text("reason", "Reason, such as carried over").req().ls(),
        ],
        ..base("holiday_adjustments", "Holiday adjustments", "Holiday adjustment", "projects", "holiday_adjustments", "date::text", "date desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("applies_to", "Used for", &["stock", "write_off", "credit"]).req().ls(),
            rf("account_id", "Account, blank for the usual one", "accounts").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("reason_codes", "Reasons", "Reason", "gl", "reason_codes", "code || ' ' || name", "code")
    });
    v.push(Res {
        hidden: vec!["turn"],
        fields: vec![
            en("resource", "For new", &["cases", "leads", "opportunities"]).req().ls(),
            text("field", "When this field, blank for all").ls(),
            en("op", "Is", &["eq", "ne", "gt", "lt", "contains"]).def("eq").ls(),
            text("value", "This value").ls(),
            int("priority", "Order, lowest first").def("100").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        lines: Some(Lines { table: "assignment_rule_people", fk: "rule_id", show_when: None, title: "Goes to, taking turns", fixed: false, whole: false, fields: vec![rf("employee_id", "Person", "employees").req()] }),
        ..base("assignment_rules", "Assignment rules", "Assignment rule", "crm", "assignment_rules", "resource", "resource, priority")
    });
    v.push(Res {
        fields: vec![
            rf("from_membership_id", "Covering for", "memberships").req().ls(),
            rf("to_membership_id", "Who decides instead", "memberships").req().ls(),
            date("from_date", "From").req().ls(),
            date("to_date", "To").req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("approval_delegates", "Approval cover", "Approval cover", "admin", "approval_delegates", "from_date::text", "from_date desc")
    });
    v.push(Res {
        search: vec!["name"],
        hidden: vec!["token_hash"],
        can_create: false,
        fields: vec![text("name", "PC it runs on").req().ls(), f("last_seen_at", "Last heard from", "datetime").ro().ls(), boolean("active", "Active").def("true").ls()],
        collection_actions: vec![
            act("add", "Add a print agent", &[], "admin.write").params(vec![text("name", "PC it runs on").req()]),
            act("new_key", "Replace an agent's key", &[], "admin.write").confirm("The old key stops working straight away.").params(vec![rf("agent_id", "Print agent", "print_agents").req()]),
        ],
        ..base("print_agents", "Print agents", "Print agent", "admin", "print_agents", "name", "name")
    });
    v.push(Res {
        search: vec!["name", "device_name"],
        fields: vec![
            text("name", "Name").req().ls(),
            rf("agent_id", "Print agent", "print_agents").req().ls(),
            text("device_name", "Printer's name on that PC").req().ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("printers", "Printers", "Printer", "inventory", "printers", "name", "name")
    });
    v.push(Res {
        fields: vec![
            en("print_when", "Print", &["order_pick_list", "order_copy", "shipment_created", "wave_created", "invoice_released"]).req().ls(),
            rf("warehouse_id", "Only for this warehouse", "warehouses").ls(),
            rf("printer_id", "On", "printers").req().ls(),
            int("copies", "Copies").def("1").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        ..base("print_rules", "Automatic printing", "Automatic print", "inventory", "print_rules", "print_when", "print_when")
    });
    v.push(Res {
        search: vec!["label"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        importable: false,
        fields: vec![
            f("created_at", "Queued", "datetime").ro().ls(),
            text("label", "Document").ro().ls(),
            rf("printer_id", "Printer", "printers").ro().ls(),
            int("copies", "Copies").ro().ls(),
            status(&["queued", "sent", "printed", "failed", "cancelled"]),
            f("attempts", "Tries", "int").ro(),
            f("error", "What went wrong", "text").ro().ls(),
            f("printed_at", "Printed", "datetime").ro(),
        ],
        hidden: vec!["document", "record_id", "claimed_at"],
        links: vec![Link { label: "PDF", path: "/api/pdf/print_jobs/{id}", when: vec!["queued", "sent", "printed", "failed", "cancelled"] }],
        actions: vec![
            act("retry", "Try again", &["failed", "cancelled"], "inventory.post").primary(),
            act("cancel", "Cancel", &["queued", "failed"], "inventory.post"),
        ],
        ..base("print_jobs", "Print queue", "Print job", "inventory", "print_jobs", "label", "created_at desc")
    });
    v.push(Res {
        search: vec!["name"],
        fields: vec![date("date", "Date").req().ls(), text("name", "Name").req().ls()],
        collection_actions: vec![act("load_bank_holidays", "Load UK bank holidays", &[], "projects.write").params(vec![en("region", "Where", &["england-and-wales", "scotland", "northern-ireland"]).req().def("england-and-wales")])],
        ..base("non_working_days", "Days not worked", "Day not worked", "projects", "non_working_days", "name", "date")
    });
    v.push(Res {
        search: vec!["name"],
        edit_when: vec!["planned"],
        delete_when: vec!["planned"],
        fields: vec![
            rf("project_id", "Project", "projects").req().ls(),
            text("name", "Milestone").req().ls(),
            date("due_date", "Due").ls(),
            money("amount", "Amount to bill").req().ls(),
            rf("invoice_id", "Invoice", "ar_invoices").ro().ls(),
            status(&["planned", "billed"]),
        ],
        actions: vec![act("bill", "Bill this milestone", &["planned"], "projects.post").primary()],
        ..base("project_milestones", "Milestones", "Milestone", "projects", "project_milestones", "name", "due_date nulls last, name")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "description"],
        number: Some(("project_change", "CHG-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("project_id", "Project", "projects").req().ls(),
            date("date", "Date").req().def("today").ls(),
            text("description", "What changed").req().ls(),
            rf("cost_code_id", "Cost code", "cost_codes"),
            f("hours", "Extra hours", "money").ls(),
            money("cost", "Extra cost").ls(),
            money("revenue", "Extra revenue").ls(),
            en("status", "Status", &["draft", "approved"]).ro().ls(),
        ],
        actions: vec![act("approve", "Approve", &["draft"], "projects.post").primary().confirm("Approve this change? The project budget moves by these amounts.")],
        ..base("project_changes", "Change orders", "Change order", "projects", "project_changes", "number", "date desc, number desc")
    }));
    // ---------- CRM
    v.push(Res {
        search: vec!["number", "subject"],
        number: Some(("case", "CAS-")),
        can_delete: false,
        fields: vec![
            text("number", "Number").ro().ls(),
            text("subject", "Subject").req().ls(),
            rf("account_id", "Customer", "customers").ls(),
            rf("contact_id", "Contact", "contacts"),
            en("priority", "Priority", &["low", "normal", "high", "urgent"]).def("normal").ls(),
            rf("assigned_to", "Assigned to", "employees").ls(),
            f("due_at", "Due", "date").ro().ls(),
            f("resolved_at", "Resolved", "date").ro(),
            en("status", "Status", &["open", "waiting", "resolved", "closed"]).def("open").ls(),
            long("description", "What is wrong"),
            long("resolution", "Answer, which the customer sees"),
        ],
        actions: vec![
            act("send_email", "Email", &[], "crm.post").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]),
            act("resolve", "Resolve", &["open", "waiting"], "crm.post").primary().params(vec![long("resolution", "Answer, which the customer sees")]),
            act("reopen", "Reopen", &["resolved", "closed"], "crm.post"),
            act("close", "Close", &["resolved"], "crm.post"),
        ],
        ..base("cases", "Support cases", "Support case", "crm", "cases", "number || ' ' || subject", "created_at desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("status", "Status", &["planned", "active", "done"]).def("planned").ls(),
            date("start_date", "Start").ls(),
            date("end_date", "End").ls(),
            money("budget", "Budget").ls(),
            money("actual_cost", "Spent").ls(),
            long("notes", "Notes"),
            text("email_subject", "Email subject"),
            long("email_body", "Email message"),
        ],
        actions: vec![act("email_members", "Email everyone", &[], "crm.post").confirm("Email everyone on this campaign who has not had it yet? People who asked to stop are left out.")],
        lines: Some(Lines {
            table: "campaign_members",
            fk: "campaign_id",
            show_when: None,
            title: "Who it reached",
            fixed: false,
            whole: false,
            fields: vec![rf("lead_id", "Lead", "leads"), rf("contact_id", "Contact", "contacts"), boolean("responded", "Responded"), f("emailed_at", "Emailed", "date").ro()],
        }),
        ..base("campaigns", "Campaigns", "Campaign", "crm", "campaigns", "code || ' ' || name", "start_date desc nulls last, code")
    });
    v.push(master(
        base("leads", "Leads", "Lead", "crm", "leads", "name", "created_at desc"),
        &["name", "company", "email"],
        vec![
            text("name", "Name").req().ls(),
            rf("assigned_to", "Assigned to", "employees").ls(),
            text("company", "Company").ls(),
            text("email", "Email").ls(),
            text("phone", "Phone"),
            text("source", "Source").ls(),
            rf("campaign_id", "From campaign", "campaigns"),
            boolean("do_not_contact", "Do not market to"),
            en("status", "Status", &["new", "contacted", "qualified", "converted", "lost"]).def("new").ls(),
            long("notes", "Notes"),
        ],
    ));
    if let Some(p) = v.last_mut() {
        p.actions = vec![act("convert", "Convert to customer", &["new", "contacted", "qualified"], "crm.post")
            .primary()
            .params(vec![money("amount", "Opportunity value")])];
    }
    v.push(master(
        base("contacts", "Contacts", "Contact", "crm", "contacts", "name", "name"),
        &["name", "email"],
        vec![
            text("name", "Name").req().ls(),
            rf("account_id", "Business account", "customers").ls(),
            text("title", "Job title").ls(),
            text("email", "Email").ls(),
            text("phone", "Phone").ls(),
            boolean("do_not_contact", "Do not market to"),
        ],
    ));
    v.push(Res {
        search: vec!["number", "name"],
        number: Some(("opportunity", "OPP-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            text("name", "Name").req().ls(),
            rf("assigned_to", "Assigned to", "employees").ls(),
            rf("account_id", "Customer", "customers").ls(),
            rf("campaign_id", "From campaign", "campaigns"),
            en("stage", "Stage", &["prospect", "qualified", "proposal", "negotiation", "won", "lost"]).def("prospect").ls(),
            money("amount", "Value").ls(),
            int("probability", "Probability %").def("10").ls(),
            date("close_date", "Expected close").ls(),
            long("notes", "Notes"),
        ],
        actions: vec![act("create_quote", "Create quote", &[], "crm.post").primary()],
        ..base("opportunities", "Opportunities", "Opportunity", "crm", "opportunities", "number || ' ' || name", "created_at desc")
    });
    v.push(master(
        base("activities", "Activities", "Activity", "crm", "activities", "subject", "due_date desc nulls last"),
        &["subject"],
        vec![
            en("type", "Type", &["task", "call", "email", "meeting", "note"]).def("task").ls(),
            text("subject", "Subject").req().ls(),
            date("due_date", "Due").ls(),
            boolean("done", "Done").ls(),
            rf("account_id", "Customer", "customers").ls(),
            rf("opportunity_id", "Opportunity", "opportunities"),
            long("notes", "Notes"),
        ],
    ));
    // ---------- Manufacturing
    v.push(Res {
        search: vec!["code", "notes"],
        fields: vec![
            text("code", "Code").req().ls(),
            int("revision", "Revision").ro().ls(),
            rf("item_id", "Makes item", "items").req().ls(),
            qty("output_qty", "Output quantity").def("1").ls(),
            long("notes", "Notes"),
            boolean("active", "Active").def("true").ls(),
        ],
        lines: Some(Lines {
            table: "bom_lines",
            fk: "bom_id",
            show_when: None,
            title: "Components",
            fixed: false,
            whole: false,
            fields: vec![rf("item_id", "Component", "items").req(), qty("qty", "Quantity").req(), text("uom", "Unit")],
        }),
        ..base("boms", "Bills of material", "Bill of material", "manufacturing", "boms", "code", "code")
    });
    v.push(doc_status_rules(Res {
        search: vec!["number", "notes"],
        number: Some(("production_order", "MO-")),
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("bom_id", "Bill of material", "boms").req().ls(),
            qty("qty", "Quantity to make").req().ls(),
            rf("warehouse_id", "Warehouse", "warehouses").req().ls(),
            text("output_lot", "Finished goods lots or serials"),
            text("output_bin", "Finished goods bin"),
            date("date", "Date").req().def("today").ls(),
            date("due_date", "Due").ls(),
            int("priority", "Priority, 1 first").def("5").ls(),
            rf("component_warehouse_id", "Components come from, if not above", "warehouses"),
            date("start_date", "Scheduled start").ro().ls(),
            date("end_date", "Scheduled end").ro().ls(),
            rf("parent_id", "For order", "production_orders").ro(),
            money("material_cost", "Material cost").ro(),
            money("labor_cost", "Labour cost").ro(),
            money("overhead_cost", "Overhead cost").ro(),
            money("total_cost", "Total cost").ro().ls(),
            long("notes", "Notes"),
            qty("good_qty", "Good output").ro(),
            qty("scrap_qty", "Scrap").ro(),
            money("subcontract_cost", "Outside cost").ro(),
            status(&["draft", "completed", "cancelled"]),
        ],
        lines: Some(Lines {
            table: "production_operations",
            fk: "order_id",
            show_when: None,
            title: "Operations",
            fixed: true,
            whole: false,
            fields: vec![
                rf("work_center_id", "Work center", "work_centers").ro(),
                text("description", "Operation").ro(),
                f("planned_hours", "Planned hours", "qty").ro(),
                f("actual_hours", "Actual hours", "qty"),
                date("start_date", "Start").ro(),
                date("end_date", "End").ro(),
                rf("vendor_id", "Outside vendor", "vendors").ro(),
                money("subcontract_amount", "Outside cost").ro(),
                rf("subcontract_bill_id", "Bill", "ap_bills").ro(),
            ],
        }),
        actions: vec![
            act("bill_subcontract", "Bill outside work", &["completed"], "manufacturing.post"),
            act("send_materials", "Send materials to subcontractor", &["draft"], "manufacturing.post"),
            act("schedule", "Schedule", &["draft"], "manufacturing.post").params(vec![date("start", "Earliest start").req().def("today")]),
            act("plan_components", "Plan components", &["draft"], "manufacturing.post"),
            act("complete", "Complete production", &["draft"], "manufacturing.post")
                .primary()
                .confirm("Consume the components and add the finished goods to stock?")
                .params(vec![qty("good_qty", "Good output, blank for all less logged scrap")]),
            act("report_output", "Report output", &["draft"], "manufacturing.post")
                .confirm("Add these to stock now, and take the components they used? The order stays open for the rest.")
                .params(vec![qty("good_qty", "Good ones made").req(), qty("scrap_qty", "Scrapped with them"), date("date", "Made on").req().def("today")]),
            act("finish_short", "Finish with what has been made", &["draft"], "manufacturing.post").confirm("Close this order at the quantity made so far? Nothing more is taken from stock.").params(vec![date("date", "Date").req().def("today")]),
            act("cancel", "Cancel", &["draft"], "manufacturing.post").confirm("Cancel this production order?"),
        ],
        collection_actions: vec![act("plan_from_schedule", "Plan from the master schedule", &[], "manufacturing.post").params(vec![date("from", "From").req().def("today"), int("months", "Months").def("6"), rf("warehouse_id", "Make at", "warehouses").req()]), act("schedule_plant", "Schedule everything", &[], "manufacturing.post").confirm("Replan every open production order, most urgent first? Dates on open orders will change.").params(vec![date("start", "Earliest start").req().def("today")])],
        ..base("production_orders", "Production orders", "Production order", "manufacturing", "production_orders", "number", "date desc, number desc")
    }));
    v.push(Res {
        search: vec![],
        can_create: false,
        can_edit: false,
        can_delete: false,
        importable: false,
        hidden: vec!["journal_id", "machine_event_id"],
        fields: vec![
            rf("order_id", "Production order", "production_orders").ro().ls(),
            date("date", "Made on").ro().ls(),
            qty("good_qty", "Good").ro().ls(),
            qty("scrap_qty", "Scrap").ro().ls(),
            money("material_cost", "Materials").ro().ls(),
            money("labor_cost", "Labour").ro().ls(),
            money("overhead_cost", "Overhead").ro().ls(),
            money("subcontract_cost", "Outside work").ro(),
            money("total_cost", "Cost").ro().ls(),
        ],
        ..base("production_outputs", "Production output", "Production output", "manufacturing", "production_outputs", "date::text", "date desc, created_at desc")
    });
    v.push(master(
        base("work_centers", "Work centers", "Work center", "manufacturing", "work_centers", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            money("labor_rate", "Labour per hour").ls(),
            money("overhead_rate", "Overhead per hour").ls(),
            f("hours_per_day", "Hours per day", "qty").def("8").ls(),
            text("group_code", "Group, for centers that can stand in for each other").ls(),
        ],
    ));
    v.push(master(
        base("routing_steps", "Routing steps", "Routing step", "manufacturing", "routing_steps", "description", "seq"),
        &["description"],
        vec![
            rf("bom_id", "Bill of material", "boms").req().ls(),
            int("seq", "Sequence").def("10").ls(),
            rf("work_center_id", "Work center", "work_centers").req().ls(),
            text("description", "Operation").ls(),
            f("setup_hours", "Setup hours", "qty").ls(),
            f("run_hours_per_unit", "Hours per unit", "qty").ls(),
            rf("vendor_id", "Done outside by", "vendors").ls(),
            money("unit_cost", "Outside cost per unit").ls(),
        ],
    ));
    // ---------- Payroll
    v.push(Res {
        search: vec!["number"],
        number: Some(("pay_run", "PAY-RUN-")),
        edit_when: vec!["draft"],
        delete_when: vec!["draft"],
        printable: false,
        fields: vec![
            text("number", "Number").ro().ls(),
            date("tax_year_start", "Tax year starts").req().def("tax_year_now").ls(),
            int("period_no", "Period number").req().def("tax_month_now").ls(),
            en("periods_per_year", "Pay frequency", &["12", "52", "26", "13"]).def("12").ls(),
            date("pay_date", "Pay date").req().def("today").ls(),
            rf("pay_group_id", "Pay group", "pay_groups").fill(&[("periods_per_year", "periods_per_year"), ("bank_account_id", "bank_account_id")]).ls(),
            date("period_start", "Period from, blank for the pay date's month"),
            date("period_end", "Period to"),
            rf("bank_account_id", "Pay from", "bank_accounts").req(),
            money("gross", "Gross pay").ro().ls(),
            money("deductions", "Deductions").ro().ls(),
            money("employer_cost", "Employer costs").ro().ls(),
            money("levy_amount", "Apprenticeship Levy").ro(),
            money("net", "Net pay").ro().ls(),
            status(&["draft", "released", "paid"]),
            long("to_check", "To check").ro(),
        ],
        lines: Some(Lines {
            table: "pay_run_lines",
            fk: "run_id",
            show_when: None,
            title: "Employees",
            fixed: true,
            whole: false,
            fields: vec![
                rf("employee_id", "Employee", "payroll_employees").ro(),
                f("hours", "Hours, on top of timesheets", "qty"),
                f("overtime_hours", "Overtime hours, on top of timesheets", "qty"),
                f("timesheet_hours", "Hours from timesheets", "qty").ro(),
                f("timesheet_overtime", "Overtime from timesheets", "qty").ro(),
                f("holiday_hours", "Holiday hours", "qty").ro(),
                money("overtime_pay", "Overtime pay").ro(),
                money("holiday_pay", "Holiday pay").ro(),
                money("extra_pay", "Bonus or adjustment"),
                money("statutory_pay", "Statutory pay").ro(),
                money("gross", "Gross").ro(),
                money("deductions", "Deductions").ro(),
                money("employer_cost", "Employer cost").ro(),
                money("net", "Net").ro(),
            ],
        }),
        actions: vec![
            act("submit_fps", "Send FPS to HMRC", &["released", "paid"], "payroll.post").confirm("Send this pay run's Full Payment Submission to HMRC? Unless this server is set to live, it goes to HMRC's test service."),
            act("calculate", "Calculate", &["draft"], "payroll.post").primary(),
            act("release", "Release", &["draft"], "payroll.post").confirm("Post this pay run to the ledger? Its figures can no longer change."),
            act("pay", "Record payment", &["released"], "payroll.post").primary().confirm("Record the net pay as paid from the bank?"),
        ],
        links: vec![Link { label: "Payslips", path: "/api/pdf/pay_runs/{id}", when: vec!["released", "paid"] }, Link { label: "FPS file", path: "/api/payroll/runs/{id}/fps.xml", when: vec!["released", "paid"] }],
        ..base("pay_runs", "Pay runs", "Pay run", "payroll", "pay_runs", "number", "pay_date desc, number desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("periods_per_year", "Pay frequency", &["12", "52", "26", "13"]).def("12").ls(),
            rf("bank_account_id", "Pay from", "bank_accounts").ls(),
            boolean("active", "Active").def("true").ls(),
        ],
        lookup_extra: vec!["periods_per_year", "bank_account_id"],
        ..base("pay_groups", "Pay groups", "Pay group", "payroll", "pay_groups", "code || ' ' || name", "code")
    });
    v.push(master(
        Res { computed: vec![], ..base("payroll_employees", "Payroll employees", "Payroll employee", "payroll", "employees", "code || ' ' || name", "code") },
        &["code", "name", "email"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            text("email", "Email"),
            boolean("payroll_active", "On payroll").def("true").ls(),
            rf("pay_group_id", "Pay group", "pay_groups").ls(),
            en("pay_basis", "Paid", &["salary", "hourly"]).def("salary").ls(),
            money("annual_salary", "Annual salary").ls(),
            money("hourly_wage", "Hourly wage"),
            f("overtime_multiplier", "Overtime pays this many times the hourly wage", "qty").def("1"),
            f("overtime_after", "Hours in a week before timesheet hours become overtime. Blank to mark overtime by hand", "qty"),
            f("hours_per_week", "Contracted hours a week, for a salary. Blank for five days at the hours below", "qty"),
            date("timesheets_from", "Pay from timesheets, starting"),
            en("holiday_basis", "Holiday", &["fixed", "irregular"]).def("fixed"),
            f("holiday_days", "Holiday days a year, including bank holidays unless they're days not worked", "qty").def("28"),
            f("hours_per_day", "Hours in a day of holiday", "qty").def("7.5"),
            text("tax_code", "Tax code").ls(),
            text("tax_reference", "National Insurance number"),
            date("date_of_birth", "Date of birth"),
            en("gender", "Gender as held by HMRC", &["M", "F"]),
            long("address", "Address"),
            text("postcode", "Postcode"),
            date("start_date", "Started"),
            date("leave_date", "Left"),
            en("student_loan_plan", "Student loan plan", &["1", "2", "4", "5"]),
            boolean("postgraduate_loan", "Has a postgraduate loan"),
            boolean("pension_member", "In the workplace pension").ls(),
            en("pension_method", "Pension paid by", &["net_pay", "relief_at_source", "salary_sacrifice"]).def("net_pay"),
            en("ni_category", "National Insurance letter", &["A", "B", "C", "D", "E", "F", "H", "I", "J", "K", "L", "M", "N", "S", "V", "X", "Z"]).def("A").ls(),
            boolean("director", "Company director, on the annual method"),
            date("director_from", "Became a director"),
            en("hours_band", "Normal weekly hours for HMRC", &["A", "B", "C", "D", "E"]).def("D"),
            en("starter_declaration", "Starter declaration", &["A", "B", "C"]),
            f("pension_enrolled_on", "Enrolled in the pension", "date").ro(),
            f("pension_postponed_until", "Pension postponed until", "date").ro(),
            f("pension_opted_out_on", "Opted out of the pension", "date").ro(),
        ],
    ));
    if let Some(e) = v.last_mut() {
        e.hidden = vec!["pension_refund_due", "is_technician"];
        e.actions = vec![
            act("postpone_pension", "Postpone the pension", &[], "payroll.post").params(vec![date("until", "Until, up to three months").req()]),
            act("opt_out_pension", "Opt out of the pension", &[], "payroll.post").confirm("Record that they have opted out? Within a month of enrolling, the next pay run refunds what was paid.").params(vec![date("date", "Date they asked").req().def("today")]),
        ];
    }
    v.push(Res {
        search: vec!["period", "irmark"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            f("created_at", "Sent", "datetime").ro().ls(),
            en("kind", "What", &["fps", "eps"]).ro().ls(),
            text("period", "For").ro().ls(),
            boolean("test", "Test").ro().ls(),
            status(&["pending", "accepted", "rejected"]),
            text("irmark", "Receipt mark").ro(),
            long("message", "HMRC said").ro(),
        ],
        hidden: vec!["run_id", "correlation_id", "endpoint", "next_at", "attempts"],
        actions: vec![act("poll", "Check now", &["pending"], "payroll.post")],
        collection_actions: vec![act("submit_eps", "Send EPS to HMRC", &[], "payroll.post").confirm("Send the Employer Payment Summary for this tax month to HMRC?").params(vec![date("date", "A date in the tax month").req().def("today")])],
        ..base("rti_submissions", "HMRC submissions", "HMRC submission", "payroll", "rti_submissions", "period", "created_at desc")
    });
    v.push(Res {
        search: vec!["code", "name"],
        collection_actions: vec![act("load_uk", "Load UK 2026 to 2027 rates", &[], "payroll.post").confirm("Add UK income tax and National Insurance for 2026 to 2027? Check them against GOV.UK before paying anyone.")],
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("paid_by", "Paid by", &["employee", "employer"]).def("employee").ls(),
            en("method", "Worked out", &["period_bands", "cumulative_bands"]).def("period_bands").ls(),
            en("applies_to", "Only for", &["scotland", "plan_1", "plan_2", "plan_4", "plan_5", "postgraduate", "pension", "pension_net", "pension_ras", "pension_sacrifice"]).ls(),
            text("ni_letters", "Only for National Insurance letters"),
            boolean("reduces_pay", "Given up from pay, before tax and National Insurance"),
            money("allowance_annual", "Yearly allowance"),
            boolean("pre_tax", "Taken before income tax"),
            boolean("round_down", "Whole pounds"),
            boolean("exact_limits", "Loan-style limits"),
            rf("expense_account_id", "Employer cost account", "accounts"),
            rf("liability_account_id", "Owed to account", "accounts"),
            boolean("active", "Active").def("true").ls(),
        ],
        lines: Some(Lines {
            table: "payroll_rate_bands",
            fk: "rate_id",
            show_when: None,
            title: "Yearly bands",
            fixed: false,
            whole: false,
            fields: vec![money("from_annual", "From").def("0"), money("to_annual", "To, blank for no limit"), dec("rate", "Rate %").req()],
        }),
        ..base("payroll_rates", "Taxes and deductions", "Tax or deduction", "payroll", "payroll_rates", "code", "code")
    });
    v.push(master(
        Res { importable: false, ..base("statutory_absences", "Statutory absences", "Statutory absence", "payroll", "statutory_absences", "kind", "start_date desc") },
        &["kind", "notes"],
        vec![
            rf("employee_id", "Employee", "employees").req().ls(),
            en("kind", "Type", &["ssp", "smp", "spp", "sap", "shpp", "spbp", "sncp"]).req().ls(),
            date("start_date", "From").req().ls(),
            date("end_date", "To").req().ls(),
            money("average_weekly_earnings", "Average weekly earnings").def("0").ls(),
            int("days_per_week", "Working days a week (sick pay)").def("5"),
            date("expected_date", "Baby due, date matched, or date of death"),
            boolean("adoption", "An adoption"),
            text("eligibility", "Check result").ro().ls(),
            text("notes", "Notes"),
        ],
    ));
    if let Some(a) = v.last_mut() {
        a.actions = vec![act("check", "Work out earnings and check", &[], "payroll.post").primary()];
    }
    v.push(Res {
        can_create: false,
        can_edit: false,
        can_delete: false,
        links: vec![Link { label: "Letter", path: "/api/pdf/pension_letters/{id}", when: vec![""] }],
        fields: vec![
            rf("employee_id", "Employee", "payroll_employees").ro().ls(),
            en("kind", "About", &["enrolled", "postponed", "not_enrolled"]).ro().ls(),
            date("date", "Date").ro().ls(),
        ],
        collection_actions: vec![act("enrol_due", "Enrol everyone who is due", &[], "payroll.post").confirm("Enrol everyone the rules say must be in the pension, and write their letters?").params(vec![date("date", "Enrol from").req().def("today")])],
        ..base("pension_letters", "Pension letters", "Pension letter", "payroll", "pension_letters", "date::text", "date desc, created_at desc")
    });
    v.push(Res {
        search: vec!["name"],
        can_create: false,
        can_delete: false,
        fields: vec![
            en("kind", "Type", &["ssp", "smp", "spp", "sap", "shpp", "spbp", "sncp"]).ro().ls(),
            text("name", "Name").ro().ls(),
            money("weekly_rate", "Flat weekly rate").req().ls(),
            dec("percent", "Percent of earnings").req().ls(),
            int("first_weeks", "Weeks at the percentage alone").ls(),
            int("max_weeks", "Most weeks paid").ls(),
            boolean("recoverable", "Can be reclaimed").ls(),
        ],
        ..base("statutory_rates", "Statutory pay rates", "Statutory pay rate", "payroll", "statutory_rates", "name", "kind")
    });
    v.push(Res {
        fields: vec![int("from_age", "From this age").req().ls(), dec("hourly_rate", "An hour").req().ls()],
        ..base("minimum_wages", "Minimum wage", "Minimum wage rate", "payroll", "minimum_wages", "from_age::text", "from_age")
    });
    // ---------- Field service
    v.push(doc_status_rules(Res {
        search: vec!["number", "description"],
        number: Some(("service_order", "SVC-")),
        edit_when: vec!["draft", "open"],
        delete_when: vec!["draft"],
        fields: vec![
            text("number", "Number").ro().ls(),
            rf("party_id", "Customer", "customers").req().fill(&[("currency", "currency")]).ls(),
            rf("equipment_id", "Equipment", "equipment").ls(),
            date("date", "Date").req().def("today").ls(),
            en("priority", "Priority", &["low", "normal", "high", "urgent"]).def("normal").ls(),
            rf("warehouse_id", "Parts from", "warehouses"),
            rf("currency", "Currency", "currencies").def("base"),
            boolean("under_warranty", "Under warranty").ls(),
            rf("required_skill_id", "Needs", "skills"),
            long("description", "Problem"),
            long("resolution", "What was done"),
            status(&["draft", "open", "completed", "invoiced", "cancelled"]),
        ],
        lines: Some(Lines {
            table: "service_order_lines",
            fk: "order_id",
            show_when: None,
            title: "Parts and labour",
            fixed: false,
            whole: false,
            fields: vec![
                rf("item_id", "Item", "items").req().fill(&[("description", "name"), ("unit_price", "sale_price"), ("tax_code_id", "tax_code_id")]),
                text("description", "Description"),
                qty("qty", "Quantity").def("1"),
                dec("unit_price", "Unit price"),
                rf("tax_code_id", "Tax", "tax_codes"),
                text("lots", "Lots or serials"),
                text("bin", "Bin"),
            ],
        }),
        actions: vec![
            act("open", "Open", &["draft"], "service.post").primary(),
            act("send_email", "Email", &["draft", "open", "completed"], "service.post").params(vec![rf("template_id", "Template, blank for the usual", "email_templates"), text("to", "Send to, blank for the usual")]),
            act("complete", "Complete", &["open"], "service.post").primary().confirm("Complete this job? Parts on it leave stock."),
            act("create_invoice", "Create invoice", &["completed"], "service.post").primary(),
            act("cancel", "Cancel", &["draft", "open"], "service.post").confirm("Cancel this service order?"),
        ],
        ..base("service_orders", "Service orders", "Service order", "service", "service_orders", "number", "date desc, number desc")
    }));
    v.push(master(
        Res { edit_when: vec!["scheduled"], delete_when: vec!["scheduled"], importable: false, collection_actions: vec![act("plan_routes", "Plan the day's routes", &[], "service.post").params(vec![date("date", "Day").req().def("today")])], ..base("service_appointments", "Appointments", "Appointment", "service", "service_appointments", "notes", "starts_at desc") },
        &["notes"],
        vec![
            rf("order_id", "Service order", "service_orders").req().ls(),
            rf("employee_id", "Technician", "employees").req().ls(),
            rf("vehicle_id", "Vehicle", "vehicles").ls(),
            f("starts_at", "Starts", "datetime_edit").req().ls(),
            f("ends_at", "Ends", "datetime_edit").req().ls(),
            text("notes", "Notes"),
            int("route_stop", "Stop on the day's route").ro().ls(),
            dec("route_km", "Kilometres from the stop before").ro(),
            status(&["scheduled", "done", "cancelled"]),
        ],
    ));
    v.push(master(
        base("equipment", "Equipment", "Equipment", "service", "equipment", "code || ' ' || name", "code"),
        &["code", "name", "serial_number"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("customer_id", "Customer", "customers").ls(),
            text("serial_number", "Serial number").ls(),
            text("location", "Location"),
            date("warranty_until", "Warranty until").ls(),
        ],
    ));
    // ---------- Fixed assets
    v.push(master(
        base("asset_classes", "Asset classes", "Asset class", "assets", "asset_classes", "code || ' ' || name", "code"),
        &["code", "name"],
        vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            en("method", "Method", &["straight_line", "reducing_balance"]).req().def("straight_line").ls(),
            int("useful_life_months", "Useful life, months").def("60").ls(),
            dec("annual_rate", "Reducing balance rate %"),
            rf("asset_account_id", "Asset account", "accounts").req(),
            rf("accumulated_account_id", "Accumulated depreciation account", "accounts").req(),
            rf("expense_account_id", "Depreciation expense account", "accounts").req(),
        ],
    ));
    v.push(Res {
        search: vec!["code", "name"],
        edit_when: vec!["active"],
        delete_when: vec!["active"],
        importable: true,
        fields: vec![
            text("code", "Code").req().ls(),
            text("name", "Name").req().ls(),
            rf("class_id", "Class", "asset_classes").req().ls(),
            date("acquired_on", "Acquired").req().def("today").ls(),
            money("cost", "Cost").req().ls(),
            money("salvage", "Residual value"),
            money("accumulated", "Depreciated to date").ro().ls(),
            date("disposed_on", "Disposed").ro(),
            status(&["active", "fully_depreciated", "disposed"]),
        ],
        hidden: vec!["depreciated_through"],
        actions: vec![act("transfer", "Transfer to another class", &["active", "fully_depreciated"], "assets.post").params(vec![rf("class_id", "New class", "asset_classes").req(), date("date", "Date").req().def("today")]), act("split", "Split off a part", &["active", "fully_depreciated"], "assets.post").params(vec![text("code", "New asset's code").req(), text("name", "Name, blank for the same"), dec("percent", "Share to split off, %").req()]), act("dispose", "Dispose", &["active", "fully_depreciated"], "assets.post")
            .confirm("Dispose of this asset? Its cost and depreciation leave the ledger.")
            .params(vec![date("date", "Disposal date").req().def("today"), money("proceeds", "Proceeds"), rf("bank_account_id", "Paid into", "bank_accounts")])],
        collection_actions: vec![act("depreciate", "Run depreciation", &[], "assets.post").params(vec![date("through", "Through date").req().def("today")])],
        ..base("assets", "Fixed assets", "Fixed asset", "assets", "assets", "code || ' ' || name", "code")
    });
    v.push(Res {
        search: vec!["code", "name"],
        fields: vec![text("code", "Code").req().ls(), text("name", "Name").req().ls()],
        collection_actions: vec![act("run", "Run a book", &[], "assets.post").params(vec![rf("book_id", "Book", "asset_books").req(), date("through", "Through date").req().def("today")])],
        ..base("asset_books", "Other depreciation books", "Depreciation book", "assets", "asset_books", "code || ' ' || name", "code")
    });
    v.push(Res {
        fields: vec![
            rf("book_id", "Book", "asset_books").req().ls(),
            rf("class_id", "Asset class", "asset_classes").req().ls(),
            en("method", "Method", &["straight_line", "reducing_balance"]).def("reducing_balance").ls(),
            int("useful_life_months", "Life in months, for straight line").def("60").ls(),
            dec("annual_rate", "Yearly rate %, for reducing balance").ls(),
        ],
        ..base("asset_book_classes", "Book rules by class", "Book rule", "assets", "asset_book_classes", "method", "book_id")
    });
    // ---------- Customisation
    v.push(Res {
        search: vec!["name", "label"],
        fields: vec![
            en("resource", "On screen", &[]).req().ls(),
            text("name", "Field name, lower case").req().ls(),
            text("label", "Label").req().ls(),
            en("kind", "Type", &["text", "number", "date", "bool", "enum"]).def("text").ls(),
            text("options", "Choices, comma separated"),
            boolean("required", "Required").ls(),
            boolean("show_in_list", "Show in lists").ls(),
        ],
        ..base("custom_fields", "Custom fields", "Custom field", "admin", "custom_fields", "label", "resource, name")
    });
    v.push(Res {
        search: vec!["name"],
        nav: false,
        fields: vec![text("name", "Name").req().ls(), text("dataset", "Dataset").req().ls(), rf("role_id", "Only for this role", "roles"), f("definition", "Definition", "json").req()],
        ..base("custom_reports", "Custom reports", "Custom report", "reports", "custom_reports", "name", "name")
    });
    v.push(Res {
        search: vec!["name"],
        nav: false,
        fields: vec![text("name", "Name").req().ls(), rf("role_id", "Only for this role", "roles"), f("widgets", "Panels", "json").req()],
        ..base("dashboards", "Dashboards", "Dashboard", "reports", "dashboards", "name", "name")
    });
    // ---------- Administration
    v.push(Res {
        search: vec!["name"],
        hidden: vec![],
        fields: vec![text("name", "Name").req().ls(), f("perms", "Permissions", "tags"), f("builtin", "Standard role", "bool").ro().ls()],
        edit_when: vec![],
        ..base("roles", "Roles", "Role", "admin", "roles", "name", "name")
    });
    v.push(master(
        base("branch_access", "Branch limits", "Branch limit", "admin", "branch_access", "membership_id::text", "membership_id"),
        &[],
        vec![rf("membership_id", "User", "memberships").req().ls(), rf("branch_id", "Limited to branch", "branches").req().ls()],
    ));
    v.push(Res {
        can_create: false,
        nav: false,
        lookup_extra: vec![],
        hidden: vec![],
        fields: vec![
            rf("user_id", "User", "users_public").ro().ls(),
            rf("role_id", "Role", "roles").req().ls(),
            boolean("active", "Active").ls(),
        ],
        ..base("memberships", "Users", "User", "admin", "memberships", "user_id::text", "created_at")
    });
    v.push(Res {
        search: vec!["email"],
        can_create: false,
        can_edit: false,
        hidden: vec!["token_hash", "branch_ids"],
        fields: vec![
            text("name", "Name").ro().ls(),
            text("email", "Email").ro().ls(),
            rf("role_id", "Role", "roles").ro().ls(),
            f("expires_at", "Expires", "datetime").ro().ls(),
            f("accepted_at", "Accepted", "datetime").ro().ls(),
        ],
        ..base("invites", "Invitations", "Invitation", "admin", "invites", "email", "created_at desc")
    });
    v.push(Res {
        search: vec!["name"],
        can_create: false,
        can_edit: false,
        hidden: vec!["token_hash"],
        fields: vec![text("name", "Name").ro().ls(), f("last_used_at", "Last used", "datetime").ro().ls(), f("created_at", "Created", "datetime").ro().ls()],
        ..base("api_tokens", "API tokens", "API token", "admin", "api_tokens", "name", "created_at desc")
    });
    v.push(Res {
        search: vec!["entity", "action", "user_name"],
        can_create: false,
        can_edit: false,
        can_delete: false,
        fields: vec![
            f("at", "When", "datetime").ro().ls(),
            text("user_name", "Who").ro().ls(),
            text("entity", "Record type").ro().ls(),
            text("action", "Action").ro().ls(),
        ],
        ..base("audit_log", "Audit trail", "Audit entry", "admin", "audit_log", "action", "at desc")
    });
    // Custom fields can go on any screen with records of its own.
    let names: Vec<&'static str> = v.iter().filter(|r| r.can_edit && r.table != "custom_fields").map(|r| r.name).collect();
    if let Some(cf) = v.iter_mut().find(|r| r.name == "custom_fields") {
        cf.fields[0].options = names;
    }
    v
}

/// What most people never need to see on a form to get their work done.
const MORE_DETAILS: &[(&str, &[&str])] = &[
    ("ar_invoices", &["reason_code_id", "rate", "branch_id", "salesperson_id", "retainage_percent", "retained", "discount_date", "discount_amount"]),
    ("ap_bills", &["reason_code_id", "rate", "branch_id", "retainage_percent", "retained", "discount_date", "discount_amount"]),
    ("sales_orders", &["from_portal", "rate", "branch_id", "project_id", "salesperson_id", "priority"]),
    ("purchase_orders", &["rate", "branch_id", "project_id"]),
    ("items", &["variant_of", "attributes", "std_cost", "tax_category", "revenue_account_id", "expense_account_id", "cogs_account_id", "inventory_account_id", "last_counted_on"]),
    ("customers", &["tax_zone_id", "salesperson_id", "price_list_id", "discount_percent", "latitude", "longitude"]),
    ("vendors", &["tax_zone_id", "cis_status", "cis_utr", "cis_verification"]),
];

fn all_with_details() -> Vec<Res> {
    let mut v = all();
    for r in v.iter_mut() {
        if let Some((_, names)) = MORE_DETAILS.iter().find(|(n, _)| *n == r.name) {
            for f in r.fields.iter_mut().filter(|f| names.contains(&f.name)) {
                f.more = true;
            }
        }
        // A bill is not sold by anyone.
        if r.name == "ap_bills" {
            r.fields.retain(|f| f.name != "salesperson_id");
            r.hidden.push("salesperson_id");
        }
        if r.name == "shipments" {
            r.hidden.push("ship_to_id");
        }
        if matches!(r.name, "ar_invoices" | "ap_bills") {
            r.hidden.push("opening");
        }
        // New records start with the company's usual tax.
        if matches!(r.name, "items" | "customers" | "vendors") {
            for f in r.fields.iter_mut().filter(|f| f.name == "tax_code_id") {
                f.default = Some("company_tax");
            }
        }
    }
    v
}

pub static RESOURCES: LazyLock<Vec<Res>> = LazyLock::new(all_with_details);

pub fn find(name: &str) -> Option<&'static Res> {
    RESOURCES.iter().find(|r| r.name == name)
}

// ---------- Reports

#[derive(Serialize, Clone, Debug)]
pub struct Report {
    pub name: &'static str,
    pub title: &'static str,
    pub module: &'static str,
    pub params: Vec<Field>,
}

pub static REPORTS: LazyLock<Vec<Report>> = LazyLock::new(|| {
    let rep = |name, title, module, params| Report { name, title, module, params };
    let range = || vec![date("from", "From").req().def("year_start"), date("to", "To").req().def("today")];
    let asof = || vec![date("as_of", "As of").req().def("today")];
    vec![
        rep("trial_balance", "Trial balance", "gl", asof()),
        rep("income_statement", "Income statement", "gl", {
            let mut p = range();
            p.push(rf("branch_id", "Branch", "branches"));
            p.push(rf("cost_center_id", "Cost centre", "cost_centers"));
            p.push(rf("ledger_id", "With the adjustments of this ledger", "ledgers"));
            p.push(en("compare", "Compare with", &["same_period_last_year", "previous_period"]));
            p
        }),
        rep("balance_sheet", "Balance sheet", "gl", {
            let mut p = asof();
            p.push(rf("ledger_id", "With the adjustments of this ledger", "ledgers"));
            p
        }),
        rep("cash_flow", "Cash flow", "gl", range()),
        rep("cash_forecast", "Cash forecast", "cash", vec![]),
        rep("general_ledger", "General ledger", "gl", {
            let mut p = vec![rf("account_id", "Account", "accounts").req()];
            p.extend(range());
            p
        }),
        rep("budget_vs_actual", "Budget against actual", "gl", range()),
        rep("tax_summary", "Tax summary", "gl", range()),
        rep("tax_detail", "Tax detail", "gl", range()),
        rep("deferred_schedule", "Deferred amounts by month", "gl", vec![]),
        rep("ar_aging", "Receivables aging", "ar", asof()),
        rep("customer_statement", "Customer statement", "ar", {
            let mut p = vec![rf("party_id", "Customer", "customers").req()];
            p.extend(range());
            p
        }),
        rep("ap_aging", "Payables aging", "ap", asof()),
        rep("vendor_statement_check", "Vendor statement check", "ap", vec![rf("statement_id", "Vendor statement", "vendor_statements").req(), boolean("today", "Compare with our books as they stand today, not on the statement's date")]),
        rep("bank_reconciliation", "Bank reconciliation", "cash", vec![rf("bank_account_id", "Bank account", "bank_accounts").req(), date("as_of", "As of").req().def("today")]),
        rep("stock_valuation", "Stock valuation", "inventory", vec![]),
        rep("stock_on_date", "Stock on a past date", "inventory", asof()),
        rep("abc_analysis", "ABC analysis", "inventory", range()),
        rep("stock_turnover", "Stock turnover", "inventory", range()),
        rep("dead_stock", "Stock not moving", "inventory", vec![int("days", "Not moved for this many days").def("180")]),
        rep("margin_by_item", "Margin by item", "sales", range()),
        rep("sales_by_salesperson", "Sales by salesperson", "sales", range()),
        rep("purchases_by_vendor", "Purchases by vendor", "ap", range()),
        rep("reorder", "Items to reorder", "inventory", vec![]),
        rep("stock_availability", "Stock availability", "inventory", vec![]),
        rep("back_orders", "Back orders", "sales", vec![]),
        rep("stock_by_location", "Stock by lot and bin", "inventory", vec![]),
        rep("open_cases", "Open cases", "crm", vec![]),
        rep("contract_renewals", "Contracts coming to an end", "ar", vec![]),
        rep("cis_return", "CIS monthly return figures", "ap", range()),
        rep("cis_suffered", "CIS held back by customers", "ar", range()),
        rep("holiday_balances", "Holiday balances", "projects", asof()),
        rep("possible_duplicates", "Possible duplicates", "crm", vec![]),
        rep("by_reason", "Adjustments by reason", "gl", range()),
        rep("machine_utilisation", "Machine use", "manufacturing", range()),
        rep("rfq_comparison", "Vendor quotes side by side", "purchasing", vec![rf("rfq_id", "Request", "rfqs").req()]),
        rep("short_with_substitutes", "Short items and their substitutes", "inventory", vec![]),
        rep("recurring_revenue", "Recurring revenue", "ar", vec![]),
        rep("campaign_results", "Campaign results", "crm", vec![]),
        rep("lot_trace", "Lot and serial trace", "inventory", vec![text("lot", "Lot or serial").req()]),
        rep("expiring_stock", "Expiring stock", "inventory", vec![int("days", "Within days").def("90")]),
        rep("sales_by_customer", "Sales by customer", "sales", range()),
        rep("sales_by_item", "Sales by item", "sales", range()),
        rep("open_purchase_lines", "Open purchase lines", "purchasing", vec![]),
        rep("received_not_billed", "Received, not yet billed", "purchasing", asof()),
        rep("purchases_due", "Purchases expected", "purchasing", asof()),
        rep("orders_due", "Orders to ship", "sales", asof()),
        rep("project_profitability", "Project profitability", "projects", vec![]),
        rep("bom_costs", "Cost to make", "manufacturing", vec![]),
        rep("where_used", "Where used", "manufacturing", vec![rf("item_id", "Item", "items").req()]),
        rep("capable_to_promise", "When it could be promised", "manufacturing", vec![rf("item_id", "Item", "items").req(), qty("qty", "Quantity").req().def("1"), date("from", "From").req().def("today")]),
        rep("master_schedule", "Master schedule", "manufacturing", vec![date("from", "From").req().def("today"), int("months", "Months").def("6")]),
        rep("who_can_do", "Who can do a job", "service", vec![rf("order_id", "Service order", "service_orders").req(), date("date", "On").req().def("today")]),
        rep("due_soon", "Coming due", "service", vec![int("days", "Within this many days").def("30")]),
        rep("ledger_trial_balance", "Trial balance with a ledger", "gl", vec![rf("ledger_id", "Ledger", "ledgers").req(), date("as_of", "As of").req().def("today")]),
        rep("branch_balances", "Branches level", "gl", asof()),
        rep("asset_book_register", "Assets in another book", "assets", vec![rf("book_id", "Book", "asset_books").req(), date("as_of", "As of").req().def("today")]),
        rep("job_cost", "Job cost", "projects", vec![rf("project_id", "Project", "projects").req()]),
        rep("pipeline", "Sales pipeline", "crm", vec![]),
        rep("mrp", "Material requirements", "manufacturing", vec![]),
        rep("capacity_load", "Work center load", "manufacturing", vec![]),
        rep("schedule_plan", "Production schedule", "manufacturing", vec![]),
        rep("stock_at_subcontractors", "Stock at subcontractors", "inventory", vec![]),
        rep("payslips", "Payslips", "payroll", vec![rf("run_id", "Pay run", "pay_runs").req()]),
        rep("payroll_summary", "Payroll year to date", "payroll", vec![date("tax_year_start", "Tax year starts").req().def("tax_year_now")]),
        rep("p32", "Payments due to HMRC (P32)", "payroll", vec![date("tax_year_start", "Tax year starts").req().def("tax_year_now")]),
        rep("p60", "End of year figures (P60)", "payroll", vec![date("tax_year_start", "Tax year starts").req().def("tax_year_last")]),
        rep("pension_assessment", "Pension auto-enrolment", "payroll", vec![date("as_of", "As of").req().def("today")]),
        rep("service_schedule", "Technician schedule", "service", vec![date("from", "From").req().def("today"), date("to", "To").req()]),
        rep("asset_register", "Asset register", "assets", vec![]),
    ]
});

/// Where a company makes things of its own. These screens are shown together in the menu, under one area, whichever
/// module's rights they answer to: being listed here changes where a screen is found, never who may open it.
pub const MAKER_TITLE: &str = "Customise";
pub const MAKER: &[(&str, &[&str])] = &[
    ("Fields and wording", &["custom_fields", "email_templates"]),
    ("How work flows", &["workflows", "workflow_states", "workflow_transitions", "approval_rules", "automation_rules", "automation_schedules"]),
    ("Data in and out", &["data_imports", "data_exports"]),
];

/// The menu area a screen is found under.
pub fn menu_area(r: &Res) -> String {
    if MAKER.iter().any(|g| g.1.contains(&r.name)) || r.module == "reports" {
        return MAKER_TITLE.to_string();
    }
    MODULES.iter().find(|(k, _)| *k == r.module).map_or(String::new(), |(_, t)| t.to_string())
}

pub const MODULES: &[(&str, &str)] = &[
    ("gl", "General ledger"),
    ("ar", "Receivables"),
    ("ap", "Payables"),
    ("cash", "Cash"),
    ("sales", "Sales"),
    ("purchasing", "Purchasing"),
    ("inventory", "Inventory"),
    ("projects", "Projects"),
    ("crm", "Customers & leads"),
    ("manufacturing", "Manufacturing"),
    ("payroll", "Payroll"),
    ("service", "Field service"),
    ("assets", "Fixed assets"),
    ("reports", "Custom reports"),
    ("approvals", "Approvals"),
    ("expenses", "Expenses"),
    ("admin", "Administration"),
];
