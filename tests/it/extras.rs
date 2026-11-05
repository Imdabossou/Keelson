use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

async fn three_vendors(w: &mut World) -> (String, String, String) {
    (
        w.c.make("vendors", json!({"code":"V-A","name":"Vendor A"})).await,
        w.c.make("vendors", json!({"code":"V-B","name":"Vendor B"})).await,
        w.c.make("vendors", json!({"code":"V-C","name":"Vendor C","currency":"EUR"})).await,
    )
}

#[tokio::test]
async fn a_request_goes_to_several_vendors_and_the_chosen_answer_becomes_an_order() {
    let st = state().await;
    let mut w = world(&st).await;
    let (a, b, c) = three_vendors(&mut w).await;
    let rfq = w.c.make("rfqs", json!({"description":"Widgets for June","lines":[{"item_id":w.widget,"qty":"10"}]})).await;
    let ask = |v: &String| json!({"vendor_id":v});
    let (qa, qb, qc) = (ask(&a), ask(&b), ask(&c));
    let id_a = w.c.act("rfqs", &rfq, "invite", qa.clone()).await["redirect"]["id"].as_str().unwrap().to_string();
    let id_b = w.c.act("rfqs", &rfq, "invite", qb).await["redirect"]["id"].as_str().unwrap().to_string();
    let id_c = w.c.act("rfqs", &rfq, "invite", qc).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.act_raw("rfqs", &rfq, "invite", qa).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    // The customer is not a vendor.
    let cust = json!({"vendor_id":w.customer});
    assert_eq!(w.c.act_raw("rfqs", &rfq, "invite", cust).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    let quote = w.c.get(&format!("/api/r/vendor_quotes/{id_c}")).await;
    assert_eq!(quote["currency"], "EUR", "in the vendor's currency");
    assert_eq!(quote["lines"].as_array().unwrap().len(), 1);
    // Not back until it is priced, and can't be accepted before that.
    assert_eq!(w.c.act_raw("vendor_quotes", &id_a, "mark_received", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.act_raw("vendor_quotes", &id_a, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    for (id, price, lead) in [(&id_a, "12.50", 5), (&id_b, "11.00", 20), (&id_c, "9", 7)] {
        let mut row = w.c.get(&format!("/api/r/vendor_quotes/{id}")).await;
        row["lines"][0]["unit_price"] = json!(price);
        row["lines"][0]["lead_days"] = json!(lead);
        let (s, v) = w.c.call("PUT", &format!("/api/r/vendor_quotes/{id}"), Some(json!({"lines":row["lines"]}))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        w.c.act("vendor_quotes", id, "mark_received", json!({})).await;
    }
    // Side by side. Lowest is by currency: 11.00 of the pounds, and the euro one on its own.
    let cmp = w.c.get(&format!("/api/reports/rfq_comparison?rfq_id={rfq}")).await;
    let rows = cmp["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let by = |n: &str| rows.iter().find(|r| r["vendor"] == n).unwrap().clone();
    assert_eq!(by("Vendor A")["note"], "");
    assert_eq!(by("Vendor B")["note"], "Lowest");
    assert_eq!(by("Vendor C")["note"], "Lowest");
    assert_eq!(num(&by("Vendor A")["line_total"]), d("125"));

    let po = w.c.act("vendor_quotes", &id_b, "accept", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let order = w.c.get(&format!("/api/r/purchase_orders/{po}")).await;
    assert_eq!(order["party_id"], json!(b));
    assert_eq!(num(&order["subtotal"]), d("110"));
    assert_eq!(order["status"], "draft", "still needs approving like any order");
    assert_eq!(w.c.get(&format!("/api/r/vendor_quotes/{id_a}")).await["status"], "declined");
    assert_eq!(w.c.get(&format!("/api/r/rfqs/{rfq}")).await["status"], "closed");
    assert_eq!(w.c.act_raw("vendor_quotes", &id_b, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.act_raw("vendor_quotes", &id_a, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // An expired one can't be accepted.
    let late = w.c.make("rfqs", json!({"lines":[{"item_id":w.widget,"qty":"1"}]})).await;
    let q = w.c.act("rfqs", &late, "invite", json!({"vendor_id":a})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut row = w.c.get(&format!("/api/r/vendor_quotes/{q}")).await;
    row["lines"][0]["unit_price"] = json!("1");
    w.c.call("PUT", &format!("/api/r/vendor_quotes/{q}"), Some(json!({"lines":row["lines"],"valid_until":"2020-01-01"}))).await;
    w.c.act("vendor_quotes", &q, "mark_received", json!({})).await;
    assert_eq!(w.c.act_raw("vendor_quotes", &q, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn substitutes_show_up_for_what_is_short() {
    let st = state().await;
    let mut w = world(&st).await;
    let spare = w.c.make("items", json!({"sku":"ALT","name":"Alternative","type":"stock","sale_price":"5"})).await;
    let short = w.c.make("items", json!({"sku":"SHORT","name":"Short item","type":"stock","sale_price":"5"})).await;
    assert_eq!(w.c.call("POST", "/api/r/item_substitutes", Some(json!({"item_id":short,"substitute_id":short}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not itself");
    w.c.make("item_substitutes", json!({"item_id":short,"substitute_id":spare})).await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    let receipt = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":spare,"qty":"8","unit_cost":"1"}]})).await;
    w.c.act("stock_docs", &receipt, "release", json!({})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":short,"qty":"3"}]})).await;
    assert!(w.c.get("/api/reports/short_with_substitutes").await["rows"].as_array().unwrap().is_empty(), "a draft wants nothing yet");
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let r = w.c.get("/api/reports/short_with_substitutes").await;
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{r}");
    assert_eq!(rows[0]["sku"], "SHORT");
    assert_eq!(num(&rows[0]["wanted"]), d("3"));
    assert_eq!(num(&rows[0]["substitute_on_hand"]), d("8"));
}

#[tokio::test]
async fn a_promotion_discounts_what_qualifies_and_only_while_it_does() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"PR","name":"On offer","type":"service","sale_price":"100"})).await;
    w.c.make("promotions", json!({"code":"JUN","name":"June","start_date":"2026-06-01","end_date":"2026-06-30","item_id":item,"min_qty":"5","discount_percent":"20"})).await;
    let order = |date: &str, qty: &str, w: &World| json!({"party_id":w.customer,"date":date,"lines":[{"item_id":item,"qty":qty}]});

    // In the dates and enough of them: 5 x 100, less 20%.
    let so = w.c.make("sales_orders", order("2026-06-15", "5", &w)).await;
    let row = w.c.get(&format!("/api/r/sales_orders/{so}")).await;
    assert_eq!(num(&row["subtotal"]), d("400"));
    assert_eq!(num(&row["lines"][0]["discount_percent"]), d("20"));
    assert!(row["lines"][0]["promotion_id__label"].as_str().unwrap().contains("JUN"));
    // Too few, or outside the dates: full price.
    let few = w.c.make("sales_orders", order("2026-06-15", "4", &w)).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{few}")).await["subtotal"]), d("400"));
    let late = w.c.make("sales_orders", order("2026-07-01", "5", &w)).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{late}")).await["subtotal"]), d("500"));
    // Change the order so that it stops qualifying, and the discount comes off.
    let mut lines = row["lines"].clone();
    lines[0]["qty"] = json!("2");
    w.c.call("PUT", &format!("/api/r/sales_orders/{so}"), Some(json!({"lines":lines}))).await;
    let row = w.c.get(&format!("/api/r/sales_orders/{so}")).await;
    assert_eq!(num(&row["subtotal"]), d("200"));
    assert!(row["lines"][0]["promotion_id"].is_null());
    // A discount someone typed is theirs, and stands.
    let typed = w.c.make("sales_orders", json!({"party_id":w.customer,"date":"2026-06-15","lines":[{"item_id":item,"qty":"5","discount_percent":"5"}]})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{typed}")).await["subtotal"]), d("475"));
    // The customer's own better discount stands too.
    let loyal = w.c.make("customers", json!({"code":"LOY","name":"Loyal","discount_percent":"30"})).await;
    let theirs = w.c.make("sales_orders", json!({"party_id":loyal,"date":"2026-06-15","lines":[{"item_id":item,"qty":"5"}]})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{theirs}")).await["subtotal"]), d("350"));
    // A direct invoice gets it, and the ledger agrees. A credit note does not.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-06-15","lines":[{"item_id":item,"qty":"5"}]})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{inv}")).await["subtotal"]), d("400"));
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let credit = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-06-15","doc_type":"credit","lines":[{"item_id":item,"qty":"5"}]})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{credit}")).await["subtotal"]), d("500"));
    // Once confirmed and invoiced, the discount stays what was agreed.
    let keep = w.c.make("sales_orders", order("2026-06-15", "5", &w)).await;
    w.c.act("sales_orders", &keep, "confirm", json!({})).await;
    let billed = w.c.act("sales_orders", &keep, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{billed}")).await["subtotal"]), d("400"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_pro_forma_is_only_for_a_draft_and_says_what_it_is() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Stage one","qty":"1","unit_price":"750"}]})).await;
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pro-forma/{inv}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
    let path = std::env::temp_dir().join(format!("{}.pdf", uuid::Uuid::new_v4()));
    std::fs::write(&path, &pdf).unwrap();
    if let Ok(o) = std::process::Command::new("pdftotext").args([path.to_str().unwrap(), "-"]).output() {
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(text.contains("Pro forma invoice") && text.contains("not a tax invoice") && text.contains("750"), "{text}");
    }
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.call("GET", &format!("/api/pdf/pro-forma/{inv}"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_company_can_word_its_own_emails() {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Work","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let to = json!({"to":"pay@example.com"});
    w.c.act("ar_invoices", &inv, "email", to.clone()).await;
    assert!(outbox.lock().unwrap().last().unwrap().subject.starts_with("Invoice INV-"), "built-in wording first");
    w.c.make("email_templates", json!({"kind":"invoice","subject":"Your bill {{number}}","body":"Hello {{customer}}, {{currency}} {{total}} is due on {{due_date}}. From {{company}}. {{nonsense}}"})).await;
    w.c.act("ar_invoices", &inv, "email", to).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert!(sent.subject.starts_with("Your bill INV-"), "{}", sent.subject);
    assert!(sent.body.contains("Hello Customer One, GBP") && !sent.body.contains("{{"), "{}", sent.body);
    // One kind at a time, and only known kinds.
    assert_eq!(w.c.call("POST", "/api/r/email_templates", Some(json!({"kind":"invoice","subject":"x","body":"y"}))).await.0.as_u16(), 409);
    assert_eq!(w.c.call("POST", "/api/r/email_templates", Some(json!({"kind":"nonsense","subject":"x","body":"y"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Vendors are asked in the company's words too.
    w.c.make("email_templates", json!({"kind":"vendor_quote","subject":"Quote please {{number}}","body":"{{vendor}}: {{lines}}"})).await;
    let v = w.c.make("vendors", json!({"code":"VM","name":"Mail Vendor","email":"v@example.com"})).await;
    let rfq = w.c.make("rfqs", json!({"lines":[{"item_id":w.widget,"qty":"10"}]})).await;
    let q = w.c.act("rfqs", &rfq, "invite", json!({"vendor_id":v})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("vendor_quotes", &q, "email_quote", json!({})).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.to, "v@example.com");
    assert!(sent.body.starts_with("Mail Vendor: ") && sent.body.contains("x 10"), "{}", sent.body);
}

#[tokio::test]
async fn the_knowledge_base_shows_customers_only_what_is_for_them() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("kb_articles", json!({"title":"How returns work","body":"Send it back within 30 days.","published":true,"for_customers":true})).await;
    w.c.make("kb_articles", json!({"title":"Internal pricing","body":"Margin rules.","published":true})).await;
    w.c.make("kb_articles", json!({"title":"Draft for customers","body":"Not ready.","for_customers":true})).await;
    assert_eq!(w.c.get("/api/r/kb_articles?q=margin").await["total"], json!(1), "staff can search the text");
    // Staff don't get the portal's list, as it is for a customer's sign-in.
    assert_eq!(w.c.call("GET", "/api/portal/articles", None).await.0, StatusCode::FORBIDDEN);
    let inv = w.c.post("/api/admin/portal-invite", json!({"customer_id":w.customer,"email":"kb@customer.example"})).await;
    let mut portal = anon(&st);
    portal.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    let list = portal.get("/api/portal/articles").await;
    let rows = list["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{list}");
    assert_eq!(rows[0]["title"], "How returns work");
    assert_eq!(portal.get("/api/portal/articles?q=nothing-like-it").await["rows"], json!([]));
    assert_eq!(portal.call("GET", "/api/r/kb_articles", None).await.0, StatusCode::FORBIDDEN);
}
