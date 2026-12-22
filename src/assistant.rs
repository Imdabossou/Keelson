//! Ask Keelson: a helper that answers "where do I..." and "how do I..." with links to the right pages.
//!
//! It never acts. It can't save, post, approve or delete anything, and it never sees a record. What it is given is the
//! list of screens this person's role can open, the screen they are on, and short how-to articles kept with the code.
//! The model has to answer in a fixed shape whose links can only be ids from that list, and the server checks them again
//! before anything is shown. So the worst a wrong answer can do is send someone to a page they could open anyway.
//!
//! The model runs on the company's own server, behind an OpenAI-compatible API (llama.cpp in the optional `ai` service).
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::meta;
use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// One place the assistant can send someone.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub href: String,
    pub title: String,
    pub area: String,
    /// What the model reads about it: short, plain facts drawn from the screen's own definition.
    pub about: String,
    /// What the search looks through.
    words: Vec<String>,
}

#[derive(Debug)]
pub struct Article {
    pub key: &'static str,
    pub title: String,
    pub pages: Vec<String>,
    /// Pages the guide only mentions, marked `~` in its pages line. Help beside a page shows a guide about it first.
    pub mentioned: Vec<String>,
    pub body: String,
    words: Vec<String>,
}

/// Pages that aren't a list of records. The same ones the menu shows, with what each is for.
/// (id, path, title, area key, right needed, what it's for)
const TOOLS: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("page:scan", "#/scan", "Scan", "inventory", "inventory.read", "scan a barcode to look up an item, where it is and how much is in stock"),
    ("page:pick", "#/pick", "Pick", "inventory", "inventory.read", "pick the items for shipments in the warehouse, shipment by shipment"),
    ("page:put-away", "#/put-away", "Put away", "inventory", "inventory.read", "put received stock away into bins"),
    ("page:board", "#/board", "Technicians' board", "service", "service.read", "who is booked where each day: service appointments by technician"),
    ("page:shop-board", "#/shop-board", "Schedule board", "manufacturing", "manufacturing.read", "what each work center is doing day by day, drag a production order to another day, plan every open order, see which will be late"),
    ("page:pos", "#/pos", "Till", "sales", "sales.post", "the till, for shop and counter sales paid on the spot by cash or card"),
    ("page:users", "#/users", "Users", "admin", "admin.read", "add people, invite staff, choose their role, reset a password, switch someone off"),
    ("page:identity", "#/identity", "Sign-in and directory", "admin", "admin.read", "single sign-on, proving an email domain, LDAP and Active Directory sync, SCIM"),
    ("page:email-accounts", "#/email-accounts", "Email accounts", "admin", "admin.read", "connect Microsoft 365, Google or SMTP to send email, and choose what sends from where"),
    ("page:themes", "#/themes", "Themes", "admin", "admin.read", "the company's colours, a custom theme, the sign-in screen, animations"),
    ("page:companies", "#/companies", "Companies and access", "admin", "admin.read", "your companies, start a new company, test companies, copy to a test company, who can get into which"),
    ("page:system", "#/system", "System monitor", "admin", "admin.read", "is everything running, what is waiting to go out, background work, who is signed in"),
    ("page:opening", "#/opening", "Opening balances", "admin", "admin.write", "bring balances across from an old system: what customers owe, what you owe vendors, stock, the ledger"),
    ("page:group", "#/group", "Group accounts and intercompany", "gl", "gl.read", "combined balance sheet and income statement across several companies, and payments between them"),
    ("page:designer", "#/designer/new", "New custom report", "reports", "reports.read", "build your own report: combine data from several places, groups, subtotals, charts, pivots, and a printed page laid out by hand"),
    ("page:dash-new", "#/dash/new", "New dashboard", "reports", "reports.write", "make a dashboard of your own: panels showing a figure, a chart or a table from your saved reports, shared with everyone or one role"),
    ("page:doc-layouts", "#/doc-layouts", "Printed documents", "admin", "admin.read", "lay out your own page for invoices, credit notes, quotations, order confirmations and purchase orders: move the logo, addresses, columns and totals"),
    ("page:arrange", "#/arrange", "Home screen", "", "", "arrange your home screen dashboard: choose and order its panels, tiles, charts and saved reports"),
    ("page:assistant", "#/assistant", "Assistant", "admin", "admin.read", "switch Ask Keelson on or off for the company, and download or remove the model it uses"),
    ("page:settings", "#/settings", "Settings", "", "", "your password, two-factor sign-in, light or dark, the menu layout, animations; and the company's details for documents, VAT scheme, financial year, usual tax code and which areas are in the menu"),
];

/// Words people use that the screens don't. Each maps to words the screens do use.
const SAME: &[(&str, &str)] = &[
    ("supplier", "vendor"), ("suppliers", "vendor"), ("purchase invoice", "bill"), ("supplier invoice", "bill"), ("sales invoice", "invoice"),
    ("po", "purchase order"), ("quotation", "quote"), ("estimate", "quote"), ("inventory", "stock"), ("wages", "payroll pay run"),
    ("salary", "payroll pay run"), ("salaries", "payroll pay run"), ("payslip", "payslips"), ("holiday", "holiday"), ("leave", "holiday"),
    ("vacation", "holiday"), ("vat", "tax"), ("goods in", "receipt"), ("delivery", "shipment"), ("dispatch", "shipment"),
    ("profit and loss", "income statement"), ("p&l", "income statement"), ("pnl", "income statement"), ("money owed", "aging"),
    ("debtors", "receivables aging customer"), ("creditors", "payables aging vendor"), ("reconcile", "reconciliation"),
    ("staff", "employee user"), ("login", "sign-in user"), ("password", "settings password"), ("dark mode", "settings"),
    ("logo", "settings branding"), ("csv", "export"), ("excel", "export csv"), ("spreadsheet", "export csv"), ("pivot", "export csv custom report"),
    ("barcode", "scan"), ("receive payment", "customer payment"), ("chase", "reminder"), ("overdue", "aging reminder"),
    ("refund", "credit"), ("write off", "write off"), ("stocktake", "stock count"), ("cheque", "payment"),
    ("what goes into", "bill material component"), ("recipe", "bill material"), ("components", "bill material"), ("parts list", "bill material"),
    ("we make", "production order bill material"), ("making", "production order"), ("manufacture", "production order"), ("batch of", "production order"),
    ("special price", "price list"), ("customer price", "price list"), ("prices for", "price list"),
    ("posting", "general ledger"), ("transactions on", "general ledger"), ("one account", "general ledger"),
    ("statement", "customer statement"), ("in one go", "payment run"), ("all the bills", "payment run"), ("technician", "appointment service"),
    ("product", "item"), ("order stock", "purchase order"), ("order from", "purchase order"), ("to be bought", "requisition purchase"),
    ("we owe", "payables aging"), ("paye", "payroll p32"), ("move stock", "transfer order"), ("other warehouse", "transfer order"), ("between warehouses", "transfer order"),
];

static ARTICLES: LazyLock<Vec<Article>> = LazyLock::new(|| {
    HELP.iter()
        .map(|(key, text)| {
            let mut lines = text.lines();
            let title = lines.next().unwrap_or("").trim_start_matches("# ").to_string();
            let listed: Vec<&str> = lines.next().unwrap_or("").trim_start_matches("pages:").split_whitespace().collect();
            let pages = listed.iter().map(|p| p.trim_start_matches('~').to_string()).collect();
            let mentioned = listed.iter().filter_map(|p| p.strip_prefix('~')).map(str::to_string).collect();
            let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
            let words = tokens(&format!("{title} {title} {title} {title} {body}"));
            Article { key, title, pages, mentioned, body, words }
        })
        .collect()
});

macro_rules! help {
    ($($k:literal),*) => { &[$(($k, include_str!(concat!("../docs/help/", $k, ".md")))),*] };
}
const HELP: &[(&str, &str)] = help!(
    "getting-started", "selling", "quotes", "buying", "paying-vendors", "getting-paid", "bank", "vat", "income-tax", "month-end", "stock", "payroll",
    "people-and-access", "reports-and-exports", "companies-and-look", "reading-bills", "expenses-and-approvals", "projects-and-service", "customers-and-crm", "making-things",
    "fixed-assets", "service-contracts", "tills", "web-shops-and-edi", "budgets", "printing", "custom-fields-and-workflows",
    "ledger-setup", "prices-and-classes", "returns-and-blanket-orders", "warehouse-work", "construction", "field-service", "employees-and-holidays",
    "estimates-and-engineering", "running-the-system"
);

fn stem(w: &str) -> String {
    let w = w.trim_matches(|c: char| !c.is_alphanumeric());
    for end in ["ings", "ing", "ies", "es", "ed", "s"] {
        if w.len() > end.len() + 3 && w.ends_with(end) {
            let root = &w[..w.len() - end.len()];
            return if end == "ies" { format!("{root}y") } else { root.to_string() };
        }
    }
    w.to_string()
}

const STOP: &[&str] = &[
    "the", "a", "an", "to", "of", "and", "or", "in", "on", "for", "is", "are", "i", "my", "we", "our", "do", "does", "how", "where", "what", "can",
    "you", "it", "this", "that", "with", "from", "by", "be", "me", "want", "need", "find", "see", "get", "make", "should", "which", "there",
    "keelson", "page", "screen", "go", "at", "up", "into", "as", "if", "would", "like", "please", "help", "show",
];

/// Whether someone used this word or phrase, in any of its everyday endings: refund, refunds, refunded. Short ones only
/// count as they stand, or a report would hold a "po" and a purchase a "chase".
fn says(text: &str, phrase: &str) -> bool {
    text.match_indices(phrase).any(|(at, _)| {
        let rest = &text[at + phrase.len()..];
        let end = &rest[..rest.find(|c: char| !c.is_alphanumeric()).unwrap_or(rest.len())];
        !text[..at].ends_with(char::is_alphanumeric) && (end.is_empty() || (phrase.len() > 3 && ["s", "es", "d", "ed", "r", "ing"].contains(&end)))
    })
}

pub(crate) fn tokens(text: &str) -> Vec<String> {
    // "POs" are purchase orders; "pos" and "POS" are tills.
    static ORDERS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\bPOs\b").unwrap());
    let mut low = ORDERS.replace_all(text, "PO").to_lowercase();
    for (from, to) in SAME {
        if says(&low, from) {
            low.push(' ');
            low.push_str(to);
        }
    }
    low.split(|c: char| !c.is_alphanumeric() && c != '&').filter(|w| !w.is_empty() && !STOP.contains(w)).map(stem).filter(|w| !w.is_empty()).collect()
}

/// The places this person can go: the screens and reports their role reaches and their company hasn't hidden, and the
/// other pages they have the right for. Built from the same definitions as the menu, so it can't drift from it.
pub fn catalogue(can: &dyn Fn(&str) -> bool, can_res: &dyn Fn(&meta::Res) -> bool, can_report: &dyn Fn(&meta::Report) -> bool, hidden: &[String]) -> Vec<Entry> {
    // Where the menu shows it, so the area named in an answer is the one the person will find it under.
    let area = |key: &str| if key == "reports" { meta::MAKER_TITLE.to_string() } else { meta::MODULES.iter().find(|(k, _)| *k == key).map_or(String::new(), |(_, t)| t.to_string()) };
    let shown = |m: &str| !hidden.iter().any(|h| h == m);
    let mut out = vec![];
    for r in meta::RESOURCES.iter().filter(|r| r.nav && shown(r.module) && can_res(r)) {
        let doc = r.fields.iter().any(|f| f.name == "number");
        let fields: Vec<&str> = r.fields.iter().filter(|f| !matches!(f.name, "status" | "number" | "version")).take(8).map(|f| f.label).collect();
        let actions: Vec<&str> = r.actions.iter().chain(r.collection_actions.iter()).map(|a| a.label).collect();
        let mut about = if doc { format!("A list of {}; open or create one", r.title.to_lowercase()) } else { format!("Records and setup: {}", r.title.to_lowercase()) };
        if !fields.is_empty() {
            about.push_str(&format!(". Holds {}", fields.join(", ").to_lowercase()));
        }
        if !actions.is_empty() {
            about.push_str(&format!(". You can: {}", actions.join(", ").to_lowercase()));
        }
        if r.importable {
            about.push_str(". Can be imported from CSV");
        }
        let text = format!("{0} {0} {0} {1} {2} {3} {4}", r.title, r.singular, area(r.module), fields.join(" "), actions.join(" "));
        out.push(Entry { id: format!("r:{}", r.name), href: format!("#/r/{}", r.name), title: r.title.to_string(), area: meta::menu_area(r), about, words: tokens(&text) });
    }
    for r in meta::REPORTS.iter().filter(|r| shown(r.module) && can_report(r)) {
        let text = format!("{0} {0} {0} report {1}", r.title, area(r.module));
        out.push(Entry { id: format!("report:{}", r.name), href: format!("#/report/{}", r.name), title: r.title.to_string(), area: area(r.module), about: "A report; it can be exported to CSV".into(), words: tokens(&text) });
    }
    for (id, href, title, module, right, what) in TOOLS {
        if (!module.is_empty() && !shown(module)) || (!right.is_empty() && !can(right)) {
            continue;
        }
        let text = format!("{title} {title} {title} {what} {}", area(module));
        let found_under = if matches!(*id, "page:themes" | "page:arrange" | "page:doc-layouts") { meta::MAKER_TITLE.to_string() } else if module.is_empty() { "Your account".into() } else { area(module) };
        out.push(Entry { id: id.to_string(), href: href.to_string(), title: title.to_string(), area: found_under, about: what.to_string(), words: tokens(&text) });
    }
    out
}

/// The question's words for choosing guides. A word with a one-word synonym counts as that synonym only: the guides say
/// "vendor", so "supplier", rare in them, would otherwise count for a lot and pick whichever guide used it in passing.
fn guide_words(q: &[String]) -> Vec<String> {
    let swapped: Vec<String> = SAME.iter().filter(|(from, to)| !from.contains(' ') && !to.contains(' ') && from != to).map(|(from, _)| stem(from)).collect();
    q.iter().filter(|w| !swapped.contains(w)).cloned().collect()
}

/// Plain keyword search with rarer words counting for more, which is plenty for a few hundred short entries.
pub(crate) fn rank<'a, T>(items: &'a [T], words_of: impl Fn(&T) -> &[String], question: &[String]) -> Vec<(f64, &'a T)> {
    let n = items.len() as f64;
    let mut df: HashMap<&str, f64> = HashMap::new();
    for it in items {
        for w in words_of(it).iter().collect::<HashSet<_>>() {
            *df.entry(w.as_str()).or_default() += 1.0;
        }
    }
    let avg = items.iter().map(|i| words_of(i).len() as f64).sum::<f64>() / n.max(1.0);
    let mut scored: Vec<(f64, &T)> = items
        .iter()
        .map(|it| {
            let ws = words_of(it);
            let len = ws.len() as f64;
            let score = question
                .iter()
                .collect::<HashSet<_>>()
                .iter()
                .map(|q| {
                    let tf = ws.iter().filter(|w| *w == *q).count() as f64;
                    if tf == 0.0 {
                        return 0.0;
                    }
                    let idf = ((n - df.get(q.as_str()).copied().unwrap_or(0.0) + 0.5) / (df.get(q.as_str()).copied().unwrap_or(0.0) + 0.5) + 1.0).ln();
                    idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * len / avg.max(1.0)))
                })
                .sum();
            (score, it)
        })
        .filter(|(s, _)| *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored
}

/// The guides, to read in the app. Each keeps only the pages this person can open, and a guide with none of those
/// is left out, so help matches their menu. Needs no assistant: the guides are written by hand.
pub async fn guides(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    if ctx.party_id.is_some() {
        return Err(AppError::Forbidden("Help is for staff.".into()));
    }
    let mut tx = ctx.begin(&st).await?;
    let hidden: Vec<String> = sqlx::query_scalar("select hidden_modules from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let cat = catalogue(&|p| ctx.can(p), &|r| ctx.can_res(r, "read"), &|r| ctx.can_report(r.name, r.module), &hidden);
    let out: Vec<Value> = ARTICLES
        .iter()
        .filter_map(|a| {
            let pages: Vec<Value> = a.pages.iter().filter_map(|p| cat.iter().find(|e| &e.id == p)).map(|e| json!({"id": e.id, "href": e.href, "title": e.title, "area": e.area, "mention": a.mentioned.contains(&e.id)})).collect();
            (!pages.is_empty()).then(|| json!({"key": a.key, "title": a.title, "body": a.body, "pages": pages}))
        })
        .collect();
    Ok(Json(json!({"guides": out})))
}

/// What the model is shown: the best matching places, the screen they're on, and the articles that fit.
pub struct Found<'a> {
    pub pages: Vec<&'a Entry>,
    pub articles: Vec<&'a Article>,
    pub here: Option<&'a Entry>,
}

pub fn retrieve<'a>(cat: &'a [Entry], question: &str, here: Option<&str>) -> Found<'a> {
    let q = tokens(question);
    let here = here.and_then(|h| cat.iter().find(|e| e.href == h || h.starts_with(&format!("{}/", e.href)) || h.starts_with(&format!("{}?", e.href))));
    let articles: Vec<&Article> = rank(&ARTICLES, |a| &a.words, &guide_words(&q)).into_iter().take(2).map(|(_, a)| a).collect();
    let mut pages: Vec<&Entry> = rank(cat, |e| &e.words, &q).into_iter().take(14).map(|(_, e)| e).collect();
    // The pages an article names come along too, if this person can open them.
    for a in &articles {
        for id in &a.pages {
            if let Some(e) = cat.iter().find(|e| &e.id == id)
                && !pages.iter().any(|p| p.id == e.id)
            {
                pages.push(e);
            }
        }
    }
    if let Some(h) = here
        && !pages.iter().any(|p| p.id == h.id)
    {
        pages.push(h);
    }
    pages.truncate(24);
    let mut found = Found { pages, articles, here };
    fit(&mut found, question);
    found
}

/// Drops the least likely pages until the prompt fits comfortably in the engine's context, whatever was asked.
pub fn fit(found: &mut Found, question: &str) {
    while found.pages.len() > 4 {
        let (system, user) = prompt(found, question);
        if system.len() + user.len() <= MAX_PROMPT_CHARS {
            break;
        }
        let here = found.here.map(|h| h.id.clone());
        // The page they are on stays; the last of the rest goes.
        if let Some(at) = found.pages.iter().rposition(|p| Some(&p.id) != here.as_ref()) {
            found.pages.remove(at);
        } else {
            break;
        }
    }
}

pub fn prompt(found: &Found, question: &str) -> (String, String) {
    let mut system = String::from(
        "You help people find their way around Keelson, a business system for accounts, sales, buying, stock and payroll. \
         Answer in two or three short, plain sentences, in British English. If the question isn't about using Keelson, say so in one sentence, set sure to false and give no pages. Use only the pages and guides given below: if they don't cover \
         the question, say you aren't sure and set sure to false. Never invent pages, buttons or steps. In the answer, call pages by their title, never by their id. You cannot do anything in the system \
         yourself, so never say you have done something; tell the person where to go and what to press. Put the ids of up to three pages \
         that help most in pages, most useful first. Give no accounting, tax or legal advice: point to the page and suggest checking with \
         their accountant.\n\n",
    );
    if let Some(h) = found.here {
        system.push_str(&format!("They are on: {} ({}). {}.\n\n", h.title, h.area, h.about));
    }
    for a in &found.articles {
        system.push_str(&format!("Guide, {}:\n{}\n\n", a.title, a.body));
    }
    system.push_str("Pages they can open (id: title, area: what it is):\n");
    for p in &found.pages {
        system.push_str(&format!("{}: {}, {}: {}\n", p.id, p.title, p.area, p.about));
    }
    (system, question.trim().to_string())
}

/// The only shape the model may answer in. Its page ids are limited to the ones it was shown.
pub fn schema(found: &Found) -> Value {
    let ids: Vec<&str> = found.pages.iter().map(|p| p.id.as_str()).collect();
    json!({
        "type": "object",
        "properties": {
            "answer": {"type": "string", "maxLength": 700},
            "pages": {"type": "array", "items": {"type": "string", "enum": ids}, "maxItems": 3},
            "sure": {"type": "boolean"}
        },
        "required": ["answer", "pages", "sure"]
    })
}

/// Text only: anything that looks like a link or markup is taken out, so an answer can't carry one of its own.
fn plain(answer: &str) -> String {
    static LINK: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\bhttps?://\S+|\bwww\.\S+|\[([^\]]*)\]\([^)]*\)|[<>`*#]").unwrap());
    LINK.replace_all(answer, |c: &regex::Captures| c.get(1).map_or(String::new(), |m| m.as_str().to_string())).split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Reply {
    pub answer: String,
    pub links: Vec<Value>,
    pub sure: bool,
    pub ms: u128,
}

/// Asks the model and checks what comes back. Only ids from what it was shown survive, so its links are always real pages
/// this person can open.
/// One question to the model, answered in one fixed shape and nothing else.
pub(crate) async fn chat(base: &str, model: &str, system: &str, user: &str, shape: Value, max_tokens: u32) -> Result<Value> {
    let body = json!({
        "model": model,
        // Its likeliest answer every time, so the same question gets the same one.
        "temperature": 0,
        "max_tokens": max_tokens,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "response_format": {"type": "json_schema", "json_schema": {"name": "reply", "strict": true, "schema": shape}},
        // Small models answer faster and no worse here without a long think first.
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let mut req = HTTP.post(format!("{}/v1/chat/completions", base.trim_end_matches('/'))).json(&body);
    // The engine on the stack's own network still asks for its key, in case anything else ever reaches it.
    if let Ok(key) = std::env::var("AI_KEY")
        && !key.is_empty()
    {
        req = req.bearer_auth(key);
    }
    let res = req
        .send()
        .await
        .map_err(|_| AppError::Rule("The assistant isn't answering. Ask your administrator to check it is running.".into()))?;
    if !res.status().is_success() {
        tracing::warn!("assistant: model server said {}", res.status());
        return rule("The assistant couldn't answer just now. Try again in a moment.");
    }
    let v: Value = res.json().await.map_err(|_| AppError::Rule("The assistant's answer couldn't be read.".into()))?;
    let content = v["choices"][0]["message"]["content"].as_str().unwrap_or("");
    Ok(serde_json::from_str(content).unwrap_or(Value::Null))
}

pub async fn ask(base: &str, model: &str, found: &Found<'_>, question: &str) -> Result<Reply> {
    let (system, user) = prompt(found, question);
    let started = Instant::now();
    let parsed = chat(base, model, &system, &user, schema(found), 400).await?;
    let shown: HashMap<&str, &Entry> = found.pages.iter().map(|p| (p.id.as_str(), *p)).collect();
    let raw = parsed["answer"].as_str().unwrap_or("").to_lowercase();
    // Its own picks first, most useful first, then any other page its words send people to, so the words and the links agree.
    // Either way only pages it was shown.
    let mut named: Vec<(usize, &Entry)> = found.pages.iter().filter_map(|p| raw.find(&p.title.to_lowercase()).map(|at| (at, *p))).collect();
    named.sort_by_key(|(at, p)| (*at, std::cmp::Reverse(p.title.len())));
    let picked = parsed["pages"].as_array().into_iter().flatten().filter_map(Value::as_str).filter_map(|id| shown.get(id).copied());
    let mut links: Vec<Value> = vec![];
    for e in picked.chain(named.into_iter().map(|(_, e)| e)) {
        if links.len() < 3 && !links.iter().any(|l| l["id"] == e.id.as_str()) {
            links.push(json!({"id": e.id, "href": e.href, "title": e.title, "area": e.area}));
        }
    }
    // A page named by its id reads as its title instead.
    let mut answer = parsed["answer"].as_str().unwrap_or("").to_string();
    for p in &found.pages {
        answer = answer.replace(&format!("({})", p.id), "").replace(&format!("'{}'", p.id), &p.title).replace(&p.id, &p.title);
        // Its internal name on its own, like ap_payments, quoted or not.
        let bare = p.id.split_once(':').map_or(p.id.as_str(), |(_, n)| n);
        if bare.contains('_') || bare.contains('-') {
            answer = answer.replace(&format!("'{bare}'"), &p.title).replace(bare, &p.title);
        }
    }
    let answer = plain(&answer);
    if answer.is_empty() {
        return rule("The assistant couldn't answer that. Try asking another way.");
    }
    Ok(Reply { answer, links, sure: parsed["sure"].as_bool().unwrap_or(false), ms: started.elapsed().as_millis() })
}

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| reqwest::Client::builder().timeout(Duration::from_secs(90)).redirect(reqwest::redirect::Policy::none()).build().expect("client"));

#[derive(Deserialize)]
pub struct Question {
    pub question: String,
    /// The page they are on, as the app's address, so the answer can start from there.
    pub page: Option<String>,
}

pub async fn answer(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Question>) -> Result<Json<Value>> {
    let Some(base) = st.cfg.ai_url.clone() else { return Err(AppError::NotFound) };
    if ctx.party_id.is_some() {
        return Err(AppError::Forbidden("The assistant is for staff.".into()));
    }
    let q = b.question.trim();
    if q.is_empty() || q.chars().count() > 500 {
        return rule("Ask a question of up to 500 characters.");
    }
    st.limiter.hit(&format!("assistant:{}", ctx.user_id), 40, Duration::from_secs(600))?;
    let mut tx = ctx.begin(&st).await?;
    let (hidden, on): (Vec<String>, bool) = sqlx::query_as("select hidden_modules, assistant from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    if !on {
        return rule("The assistant isn't switched on for this company.");
    }
    // Only that it was used, never what was asked or answered.
    crate::gl::audit(&mut tx, &ctx, "assistant", None, "asked", None, None).await?;
    tx.commit().await?;
    // A model named for the server wins; otherwise the one downloaded and chosen here.
    let model = st.cfg.ai_model.clone().or_else(|| chosen(&st).map(engine_name)).unwrap_or_else(|| "keelson".into());
    // Asked to make something, it drafts the form for it: unsaved, with every doubt marked, for them to check and create.
    if crate::form_fill::wants_record(q)
        && let Some(d) = draft_record(&ctx, &st, &base, &model, &hidden, q).await?
    {
        let stops = d.stops();
        let says = match stops {
            0 => format!("Here is a draft {}. Check every value before you create it: Ask Keelson can get things wrong.", d.title.to_lowercase()),
            1 => format!("Here is a draft {}. One thing needs your check before it can be created.", d.title.to_lowercase()),
            n => format!("Here is a draft {}. {n} things need your check before it can be created.", d.title.to_lowercase()),
        };
        return Ok(Json(json!({"answer": says, "links": [], "sure": stops == 0, "draft": d})));
    }
    // Asked for a table of their own data, it drafts a report for them to open. It is told only the names of the data
    // and columns their role can use, never anything in them; the draft is then run as them, by the same code as a
    // report built by hand, so it can show nothing they couldn't have built themselves. Nothing is saved.
    if ctx.can("reports.read") && crate::drafting::wants_table(q) {
        let sets = crate::designer::offered(&ctx);
        let today = chrono::Local::now().date_naive();
        if let Some(draft) = crate::drafting::draft(&base, &model, &sets, q, today).await?
            && let Ok(def) = serde_json::from_value::<crate::designer::Definition>(draft.definition.clone())
        {
            let mut tx = ctx.begin(&st).await?;
            let ran = crate::designer::rows_of(&mut tx, &ctx, &def).await;
            tx.commit().await.ok();
            // A draft that won't run is dropped, and they get directions instead.
            if let Ok(n) = ran {
                let mut draft = draft;
                // One row makes no chart.
                if n < 2 && let Some(o) = draft.definition.as_object_mut() {
                    o.remove("chart");
                }
                let found = match n {
                    0 => "It finds no rows as it stands.".to_string(),
                    1 => "It finds one row.".to_string(),
                    n => format!("It finds {n} rows."),
                };
                // Reports that are already made and read like the request are offered beside the draft, found by
                // their words alone and only among the ones this person can open.
                let cat = catalogue(&|p| ctx.can(p), &|r| ctx.can_res(r, "read"), &|r| ctx.can_report(r.name, r.module), &hidden);
                let asked = tokens(q);
                let ready: Vec<Value> = retrieve(&cat, q, None).pages.iter().filter(|e| e.id.starts_with("report:") && tokens(&e.title).iter().filter(|t| asked.contains(t)).count() >= 2).take(2).map(|e| json!({"id": e.id, "href": e.href, "title": e.title, "area": e.area})).collect();
                return Ok(Json(json!({"answer": format!("{} {found} Open it to check it, change it or save it.", draft.says), "links": ready, "sure": true, "report": draft.definition})));
            }
        }
    }
    let cat = catalogue(&|p| ctx.can(p), &|r| ctx.can_res(r, "read"), &|r| ctx.can_report(r.name, r.module), &hidden);
    let found = retrieve(&cat, q, b.page.as_deref());
    let reply = ask(&base, &model, &found, q).await?;
    Ok(Json(json!({"answer": reply.answer, "links": reply.links, "sure": reply.sure})))
}

/// Which screen, then what goes on it: each step told only what this person could see and pick for themselves.
async fn draft_record(ctx: &Ctx, st: &AppState, base: &str, model: &str, hidden: &[String], q: &str) -> Result<Option<crate::form_fill::Draft>> {
    use crate::form_fill as ff;
    let all = ff::screens(&|r, op| ctx.can_res(r, op), hidden);
    let mut tx = ctx.begin(st).await?;
    let named = ff::accounts_named(&mut tx, ctx, q).await?;
    let things = ff::candidates(&mut tx, ctx, "items", q, 24).await?;
    tx.commit().await?;
    let named = ff::prune_named(named, &things, &all, q);
    let short = ff::shortlist(&all, q, &named);
    let Some(s) = ff::pick_screen(base, model, &short, q, &named).await? else { return Ok(None) };
    let mut tx = ctx.begin(st).await?;
    let refs = ff::gather(&mut tx, ctx, s.res, q).await?;
    tx.commit().await?;
    let today = chrono::Local::now().date_naive();
    let name = s.res.name;
    Ok(Some(ff::fill(base, model, s.res, &refs, &named, q, today, &|f| ctx.field_hidden(name, f)).await?))
}

// ---------- the model engine and its files

/// The models Keelson offers to download, each file pinned by its SHA-256 so nothing else can be put in its place.
/// One for now: Qwen3.5 9B scored best of four against tests/ai/questions.json on an 8 GB graphics card, and the smaller
/// ones were wrong too often for an ERP. It needs about 5.6 GB of graphics memory with an 8K context, all of it on the card.
/// (key, name, file, url, sha256, bytes, what it needs)
pub const MODELS: &[(&str, &str, &str, &str, &str, u64, &str)] = &[
    ("qwen3.5-9b", "Qwen3.5 9B", "Qwen3.5-9B-Q4_K_M.gguf", "https://huggingface.co/lmstudio-community/Qwen3.5-9B-GGUF/resolve/main/Qwen3.5-9B-Q4_K_M.gguf",
     "cd76ec205963b3b33350093e6904d9de16c4e666fd104e1f632d25c7f15f2a13", 5_627_044_256, "Runs entirely on a graphics card with 8 GB of memory or more."),
];

/// The engine's context is 8,192 tokens. The largest prompt in testing was 1,653, and the answer is held to 400, so the
/// prompt is kept under about 4,500 tokens whatever is asked: the least likely pages go first if it ever gets near.
const MAX_PROMPT_CHARS: usize = 16_000;

#[derive(Clone, Default, serde::Serialize)]
pub struct Download {
    pub done: u64,
    pub total: u64,
    pub error: Option<String>,
}
static DOWNLOADS: LazyLock<std::sync::Mutex<HashMap<String, Download>>> = LazyLock::new(Default::default);

fn models_dir(st: &AppState) -> Result<std::path::PathBuf> {
    st.cfg.ai_models_dir.clone().map(std::path::PathBuf::from).ok_or_else(|| AppError::Rule("This server has no folder for model files. See the README on the ai service.".into()))
}

/// Which model the engine answers with, kept beside the files so it belongs to the server, not to one company.
fn chosen(st: &AppState) -> Option<&'static str> {
    let dir = st.cfg.ai_models_dir.as_ref()?;
    let key = std::fs::read_to_string(std::path::Path::new(dir).join("keelson-model.txt")).ok()?;
    let key = key.trim();
    let m = MODELS.iter().find(|m| m.0 == key)?;
    std::path::Path::new(dir).join(m.2).exists().then_some(m.0)
}

/// The engine's own name for a model: in router mode, the file's name without .gguf.
fn engine_name(key: &str) -> String {
    MODELS.iter().find(|m| m.0 == key).map_or(key.to_string(), |m| m.2.trim_end_matches(".gguf").to_string())
}

/// The chosen model's state in the engine: "loaded" while it is on the graphics card, otherwise unloaded or asleep.
pub async fn engine_state(st: &AppState) -> Option<String> {
    let base = st.cfg.ai_url.as_ref()?;
    let name = st.cfg.ai_model.clone().or_else(|| chosen(st).map(engine_name))?;
    let mut req = HTTP.get(format!("{}/v1/models", base.trim_end_matches('/'))).timeout(Duration::from_secs(3));
    if let Ok(key) = std::env::var("AI_KEY")
        && !key.is_empty()
    {
        req = req.bearer_auth(key);
    }
    let v: Value = req.send().await.ok()?.json().await.ok()?;
    v["data"].as_array()?.iter().find(|m| m["id"] == name.as_str()).and_then(|m| m["status"]["value"].as_str().map(str::to_string))
}

/// Managing model files changes the whole server, so it's only for someone running their own.
fn need_own_server(ctx: &Ctx, st: &AppState) -> Result<()> {
    ctx.need("admin.write")?;
    if !st.cfg.self_hosted {
        return Err(AppError::Forbidden("Model files are managed by whoever runs this server.".into()));
    }
    Ok(())
}

pub async fn status(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let on: bool = sqlx::query_scalar("select assistant from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let engine = match &st.cfg.ai_url {
        Some(u) => HTTP.get(format!("{}/health", u.trim_end_matches('/'))).timeout(Duration::from_secs(3)).send().await.is_ok_and(|r| r.status().is_success()),
        None => false,
    };
    let dir = st.cfg.ai_models_dir.clone();
    let downloads = DOWNLOADS.lock().map(|d| d.clone()).unwrap_or_default();
    let models: Vec<Value> = MODELS
        .iter()
        .map(|(key, name, file, _, _, bytes, needs)| {
            let present = dir.as_ref().is_some_and(|d| std::path::Path::new(d).join(file).exists());
            json!({"key": key, "name": name, "bytes": bytes, "needs": needs, "present": present, "download": downloads.get(*key)})
        })
        .collect();
    Ok(Json(json!({
        "configured": st.cfg.ai_url.is_some(),
        "engine": engine,
        "manage": st.cfg.self_hosted && dir.is_some() && ctx.can("admin.write"),
        "chosen": chosen(&st),
        "keyed": std::env::var("AI_KEY").is_ok_and(|k| !k.is_empty()),
        "models": models,
        "on": on,
    })))
}

#[derive(Deserialize)]
pub struct Switch {
    pub on: bool,
}

pub async fn switch(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Switch>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if b.on && (st.cfg.ai_url.is_none() || (st.cfg.ai_model.is_none() && chosen(&st).is_none())) {
        return rule("Download a model first: there is nothing for the assistant to answer with yet.");
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set assistant = $2 where id = $1").bind(ctx.tenant_id).bind(b.on).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "assistant", None, Some(&json!({"on": b.on}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct Pick {
    pub model: String,
}

/// Starts fetching a model, checks it against its pinned SHA-256, and only then puts it where the engine looks.
pub async fn download(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Pick>) -> Result<Json<Value>> {
    need_own_server(&ctx, &st)?;
    let Some(&(key, _, file, url, sha, bytes, _)) = MODELS.iter().find(|m| m.0 == b.model) else { return rule("Choose one of the models offered.") };
    let dir = models_dir(&st)?;
    {
        let mut d = DOWNLOADS.lock().map_err(|_| AppError::Internal(anyhow::anyhow!("downloads lock")))?;
        if d.get(key).is_some_and(|x| x.error.is_none() && x.done < x.total) {
            return Ok(Json(json!({"ok": true})));
        }
        d.insert(key.to_string(), Download { done: 0, total: bytes, error: None });
    }
    tokio::spawn(async move {
        let result = fetch(&dir, key, file, url, sha).await;
        if let Ok(mut d) = DOWNLOADS.lock() {
            match result {
                Ok(()) => {
                    d.remove(key);
                }
                Err(e) => {
                    tracing::warn!("model download failed: {e:#}");
                    d.insert(key.to_string(), Download { done: 0, total: bytes, error: Some(e.to_string()) });
                }
            }
        }
    });
    Ok(Json(json!({"ok": true})))
}

async fn fetch(dir: &std::path::Path, key: &str, file: &str, url: &str, sha: &str) -> anyhow::Result<()> {
    use sha2::Digest;
    use tokio::io::AsyncWriteExt;
    let part = dir.join(format!("{file}.part"));
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build()?;
    let mut res = client.get(url).send().await?.error_for_status().map_err(|e| anyhow::anyhow!("The download was refused: {e}"))?;
    let mut out = tokio::fs::File::create(&part).await?;
    let mut hash = sha2::Sha256::new();
    let mut done = 0u64;
    while let Some(chunk) = res.chunk().await? {
        hash.update(&chunk);
        out.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if let Ok(mut d) = DOWNLOADS.lock()
            && let Some(x) = d.get_mut(key)
        {
            x.done = done;
        }
    }
    out.flush().await?;
    drop(out);
    let got = hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>();
    if got != sha {
        let _ = tokio::fs::remove_file(&part).await;
        anyhow::bail!("The file didn't match the one Keelson expects, so it was thrown away. Try again later.");
    }
    tokio::fs::rename(&part, dir.join(file)).await?;
    // The first model downloaded becomes the one the assistant uses.
    let marker = dir.join("keelson-model.txt");
    if !marker.exists() {
        tokio::fs::write(&marker, key).await?;
    }
    Ok(())
}

pub async fn choose(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Pick>) -> Result<Json<Value>> {
    need_own_server(&ctx, &st)?;
    let Some(m) = MODELS.iter().find(|m| m.0 == b.model) else { return rule("Choose one of the models offered.") };
    let dir = models_dir(&st)?;
    if !dir.join(m.2).exists() {
        return rule("Download that model first.");
    }
    std::fs::write(dir.join("keelson-model.txt"), m.0).map_err(|e| AppError::Internal(e.into()))?;
    Ok(Json(json!({"ok": true})))
}

/// Takes a model's file off the disk. If it was the one in use, the assistant waits until another is chosen.
pub async fn remove(ctx: Ctx, State(st): State<AppState>, axum::extract::Path(key): axum::extract::Path<String>) -> Result<Json<Value>> {
    need_own_server(&ctx, &st)?;
    let Some(m) = MODELS.iter().find(|m| m.0 == key) else { return Err(AppError::NotFound) };
    let dir = models_dir(&st)?;
    let _ = std::fs::remove_file(dir.join(m.2));
    let _ = std::fs::remove_file(dir.join(format!("{}.part", m.2)));
    if std::fs::read_to_string(dir.join("keelson-model.txt")).is_ok_and(|k| k.trim() == m.0) {
        let next = MODELS.iter().find(|o| dir.join(o.2).exists());
        match next {
            Some(o) => std::fs::write(dir.join("keelson-model.txt"), o.0).map_err(|e| AppError::Internal(e.into()))?,
            None => {
                let _ = std::fs::remove_file(dir.join("keelson-model.txt"));
            }
        }
    }
    if let Ok(mut d) = DOWNLOADS.lock() {
        d.remove(m.0);
    }
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_inside_another_is_not_that_word() {
        for (text, phrase) in [("report of sales", "po"), ("purchase order", "chase"), ("production order", "product"), ("private", "vat")] {
            assert!(!says(text, phrase), "{phrase} in {text}");
        }
        for (text, phrase) in [("raise a po", "po"), ("chase it", "chase"), ("give refunds", "refund"), ("refunded it", "refund"), ("what we make.", "we make"), ("p&l?", "p&l")] {
            assert!(says(text, phrase), "{phrase} in {text}");
        }
    }

    #[test]
    fn purchase_orders_by_their_short_name() {
        assert!(tokens("show me open POs").contains(&"purchase".to_string()));
        assert!(tokens("raise a po").contains(&"purchase".to_string()));
        assert!(!tokens("POS takings").contains(&"purchase".to_string()));
    }

    fn everything() -> Vec<Entry> {
        catalogue(&|_| true, &|_| true, &|_| true, &[])
    }

    #[test]
    fn the_catalogue_only_holds_what_a_role_reaches() {
        let all = everything();
        assert!(all.iter().any(|e| e.id == "r:payroll_employees"));
        let sales_only = catalogue(&|p| p.starts_with("sales."), &|r| r.module == "sales", &|r| r.module == "sales", &[]);
        // Arranging their own home screen is open to everyone, and is found under Customise.
        assert!(sales_only.iter().all(|e| e.area == "Sales" || e.area == "Your account" || e.id == "page:arrange"), "nothing from other areas");
        assert!(!sales_only.iter().any(|e| e.id == "r:payroll_employees"));
        let hidden = catalogue(&|_| true, &|_| true, &|_| true, &["payroll".to_string()]);
        assert!(!hidden.iter().any(|e| e.area == "Payroll"), "a hidden area isn't offered");
    }

    #[test]
    fn everyday_words_find_the_right_screens() {
        let all = everything();
        let ids = |q: &str| retrieve(&all, q, None).pages.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert!(ids("how do I pay a supplier").contains(&"r:ap_payments".to_string()));
        assert!(ids("where do I enter a purchase invoice").contains(&"r:ap_bills".to_string()));
        assert!(ids("run the wages").contains(&"r:pay_runs".to_string()));
        assert!(ids("export sales by customer to excel").contains(&"report:sales_by_customer".to_string()));
    }

    #[test]
    fn the_model_can_only_name_pages_it_was_shown() {
        let all = everything();
        let found = retrieve(&all, "send a quote", Some("#/r/sales_quotes/new"));
        assert_eq!(found.here.map(|h| h.id.as_str()), Some("r:sales_quotes"));
        let s = schema(&found);
        let ids = s["properties"]["pages"]["items"]["enum"].as_array().unwrap();
        assert!(ids.iter().all(|i| all.iter().any(|e| e.id == i.as_str().unwrap())));
        assert_eq!(plain("Go to [Bills](http://evil.example) or https://x.y/z <b>now</b>"), "Go to Bills or bnow/b");
        assert_eq!(plain("open sales_orders"), "open sales_orders", "ordinary characters stay");
    }

    #[test]
    fn no_question_can_overflow_the_engine() {
        let all = everything();
        // The longest question allowed, made of words that match as many pages as possible.
        let q = "account invoice payment report stock item vendor customer bank tax order ".repeat(7);
        let q = &q[..500];
        let found = retrieve(&all, q, Some("#/r/ar_invoices"));
        let (system, user) = prompt(&found, q);
        assert!(system.len() + user.len() <= MAX_PROMPT_CHARS, "{} characters", system.len() + user.len());
        assert_eq!(found.here.map(|h| h.id.as_str()), Some("r:ar_invoices"), "the page they're on stays");
        assert!(found.pages.iter().any(|p| p.id == "r:ar_invoices"));
    }

    #[test]
    fn the_engine_knows_every_model_keelson_offers() {
        let presets = include_str!("../deploy/ai-models.ini");
        for (_, _, file, ..) in MODELS {
            let name = file.trim_end_matches(".gguf");
            assert!(presets.contains(&format!("[{name}]")) && presets.contains(&format!("model = /models/{file}")), "{file} is missing from deploy/ai-models.ini");
        }
    }

    #[test]
    fn every_page_in_the_menu_has_a_guide() {
        let covered: HashSet<&str> = ARTICLES.iter().flat_map(|a| a.pages.iter().map(String::as_str)).collect();
        let missing: Vec<String> = catalogue(&|_| true, &|_| true, &|_| true, &[]).into_iter().map(|e| e.id).filter(|id| !covered.contains(id.as_str())).collect();
        assert!(missing.is_empty(), "{} pages have no guide: {}", missing.len(), missing.join(" "));
    }

    #[test]
    fn every_guide_points_at_real_pages() {
        let all = everything();
        for a in ARTICLES.iter() {
            assert!(!a.pages.is_empty(), "{}", a.key);
            for p in &a.pages {
                assert!(all.iter().any(|e| &e.id == p), "{} names {p}, which doesn't exist", a.key);
            }
        }
    }
}
