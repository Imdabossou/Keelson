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
    w.c.make("email_templates", json!({"name":"Invoice","resource":"ar_invoices","subject":"Your bill {{number}}","body":"Hello {{customer}}, {{currency}} {{total}} is due on {{due_date}}. From {{company}}."})).await;
    w.c.act("ar_invoices", &inv, "email", to).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert!(sent.subject.starts_with("Your bill INV-"), "{}", sent.subject);
    assert!(sent.body.contains("Hello Customer One, GBP") && !sent.body.contains("{{"), "{}", sent.body);
    // Only known kinds of record.
    assert_eq!(w.c.call("POST", "/api/r/email_templates", Some(json!({"name":"Odd","resource":"nonsense","subject":"x","body":"y"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Vendors are asked in the company's words too.
    w.c.make("email_templates", json!({"name":"Quote","resource":"vendor_quotes","subject":"Quote please {{number}}","body":"{{vendor}}: {{lines}}"})).await;
    let v = w.c.make("vendors", json!({"code":"VM","name":"Mail Vendor","email":"v@example.com"})).await;
    let rfq = w.c.make("rfqs", json!({"lines":[{"item_id":w.widget,"qty":"10"}]})).await;
    let q = w.c.act("rfqs", &rfq, "invite", json!({"vendor_id":v})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("vendor_quotes", &q, "email_quote", json!({})).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.to, "v@example.com");
    assert!(sent.body.starts_with("Mail Vendor: ") && sent.body.contains("x 10"), "{}", sent.body);
}

#[tokio::test]
async fn a_formatted_template_carries_its_formatting_safely_and_says_the_same_in_plain_text() {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut w = world(&st).await;
    let odd = w.c.make("customers", json!({"code":"SS","name":"Smith & <Sons>"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":odd,"lines":[{"description":"Work","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    // What a browser's editor sends, with things in it an email must never carry.
    let body = "<h2 style=\"color:red\">Your bill</h2><p>Hello <b>{{customer}}</b>,<br>please pay <u>{{total}}</u> by {{due_date}}.</p><script>steal()</script><ul><li>Pay at <a href=\"https://pay.example/{{number}}\" onclick=\"x()\">our site</a></li></ul>";
    let t = w.c.make("email_templates", json!({"name":"Rich invoice","resource":"ar_invoices","subject":"Bill {{number}}","body":body})).await;
    let saved = w.c.read("email_templates", &t).await;
    assert_eq!(saved["format"], "formatted", "formatted unless chosen otherwise");
    assert_eq!(saved["body"], "<h2 style=\"color:red\">Your bill</h2><p>Hello <b>{{customer}}</b>,<br>please pay <u>{{total}}</u> by {{due_date}}.</p><ul><li>Pay at <a href=\"https://pay.example/{{number}}\" rel=\"noopener noreferrer\">our site</a></li></ul>");
    w.c.act("ar_invoices", &inv, "email", json!({"to":"pay@example.com"})).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    let html = sent.html.clone().expect("a page");
    // A customer's name goes in as words, never as markup.
    assert!(html.contains("Hello <b>Smith &amp; &lt;Sons&gt;</b>,<br>please pay <u>10.00</u>") && !html.contains("<script") && html.contains("<h2 style=\"color:red\">"), "{html}");
    assert!(html.contains("<a href=\"https://pay.example/INV-"), "{html}");
    assert!(sent.body.starts_with("Your bill\n\nHello Smith & <Sons>,\nplease pay 10.00 by ") && sent.body.contains("\n\n- Pay at our site (https://pay.example/INV-"), "{}", sent.body);
    // The preview is the page as it will arrive.
    let p = w.c.get(&format!("/api/email-templates/{t}/preview")).await;
    assert!(p["page"].as_str().unwrap().contains(">Your bill</h2>"), "{p}");
    // And as a page of its own to frame in the app: the email's own styles show, nothing in it can run, and only the app can frame it.
    let req = axum::http::Request::builder().uri(format!("/api/email-templates/{t}/preview.html?theme=dark")).header(axum::http::header::COOKIE, w.c.cookie.clone().unwrap()).header(axum::http::header::HOST, "erp.test").body(axum::body::Body::empty()).unwrap();
    let res = tower::ServiceExt::oneshot(w.c.app.clone(), req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let policy = res.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(policy.contains("default-src 'none'") && policy.contains("sandbox") && policy.contains("frame-ancestors 'self'") && !policy.contains("script-src"), "{policy}");
    assert_eq!(res.headers()["x-frame-options"], "SAMEORIGIN");
    let page = String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
    assert!(page.contains("color-scheme:dark") && page.contains("<h2 style=\"color:red\">Your bill</h2>") && page.contains("Smith &amp; &lt;Sons&gt;"), "{page}");
    // Every other page still can't be framed at all.
    let req = axum::http::Request::builder().uri("/api/me").header(axum::http::header::COOKIE, w.c.cookie.clone().unwrap()).header(axum::http::header::HOST, "erp.test").body(axum::body::Body::empty()).unwrap();
    let res = tower::ServiceExt::oneshot(w.c.app.clone(), req).await.unwrap();
    assert_eq!(res.headers()["x-frame-options"], "DENY");
    assert!(res.headers()["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"));
    // Formatting over part of a variable splits it, and saving says so rather than sending a blank.
    let v = saved["version"].clone();
    let (code, e) = w.c.call("PUT", &format!("/api/r/email_templates/{t}"), Some(json!({"body":"<p>Hi {{cust<b>omer</b>}}</p>","version":v}))).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(e["error"].as_str().unwrap().contains("splits it"), "{e}");
    // Switched to plain text, it keeps its words and sends no page.
    w.c.call("PUT", &format!("/api/r/email_templates/{t}"), Some(json!({"format":"plain","version":v}))).await;
    let plain = w.c.read("email_templates", &t).await;
    assert_eq!(plain["body"], "Your bill\n\nHello {{customer}},\nplease pay {{total}} by {{due_date}}.\n\n- Pay at our site (https://pay.example/{{number}})");
    w.c.act("ar_invoices", &inv, "email", json!({"to":"pay@example.com"})).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert!(sent.html.is_none() && sent.body.starts_with("Your bill\n\nHello Smith & <Sons>,"), "{sent:?}");
    // And back again, its words become paragraphs.
    let v = plain["version"].clone();
    w.c.call("PUT", &format!("/api/r/email_templates/{t}"), Some(json!({"format":"formatted","body":"Hi {{customer}}\n\nThanks & bye","version":v}))).await;
    assert_eq!(w.c.read("email_templates", &t).await["body"], "<p>Hi {{customer}}</p><p>Thanks &amp; bye</p>");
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
