use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

async fn invoices(w: &mut World) -> (String, String) {
    let cust = w.customer.clone();
    let other = w.c.make("customers", json!({"code":"ZED","name":"Zed & Sons 100%"})).await;
    for (party, date, price, reference) in [(&cust, "2026-02-10", "100", "PO_ALPHA"), (&cust, "2026-03-10", "250", "PO-BETA"), (&other, "2026-04-10", "400", "po-gamma")] {
        let i = w.c.make("ar_invoices", json!({"party_id":party,"date":date,"reference":reference,"lines":[{"description":"X","qty":"1","unit_price":price}]})).await;
        w.c.act("ar_invoices", &i, "release", json!({})).await;
    }
    (cust, other)
}

async fn refs(w: &mut World, q: &str) -> Vec<String> {
    let d = w.c.get(&format!("/api/r/ar_invoices?{q}&sort=date&dir=asc")).await;
    d["rows"].as_array().unwrap_or_else(|| panic!("{d}")).iter().map(|r| r["reference"].as_str().unwrap_or("").to_string()).collect()
}

#[tokio::test]
async fn each_column_filters_by_what_it_shows() {
    let st = state().await;
    let mut w = world(&st).await;
    invoices(&mut w).await;
    assert_eq!(refs(&mut w, "").await.len(), 3);
    // Text: anywhere, any case.
    assert_eq!(refs(&mut w, "has.reference=beta").await, ["PO-BETA"]);
    assert_eq!(refs(&mut w, "has.reference=PO").await.len(), 3);
    // A wildcard is only a character.
    assert_eq!(refs(&mut w, "has.reference=%25").await.len(), 0);
    assert_eq!(refs(&mut w, "has.reference=_ALPHA").await, ["PO_ALPHA"]);
    // A column that points elsewhere filters on the name it shows, not the id behind it.
    assert_eq!(refs(&mut w, "has.party_id=zed").await, ["po-gamma"]);
    assert_eq!(refs(&mut w, "has.party_id=100%25").await, ["po-gamma"]);
    // Numbers, from either end or both.
    assert_eq!(refs(&mut w, "min.total=250").await, ["PO-BETA", "po-gamma"]);
    assert_eq!(refs(&mut w, "max.total=250").await, ["PO_ALPHA", "PO-BETA"]);
    assert_eq!(refs(&mut w, "min.total=200&max.total=300").await, ["PO-BETA"]);
    // Not a number: it's ignored, and can't reach the query.
    assert_eq!(refs(&mut w, "min.total=abc").await.len(), 3);
    assert_eq!(refs(&mut w, "min.total=1;drop%20table%20invoices").await.len(), 3);
    // Dates.
    assert_eq!(refs(&mut w, "from.date=2026-03-01&to.date=2026-03-31").await, ["PO-BETA"]);
    assert_eq!(refs(&mut w, "to.date=2026-03-10").await.len(), 2, "the last day counts");
    // Choices.
    assert_eq!(refs(&mut w, "filter.status=released").await.len(), 3);
    assert_eq!(refs(&mut w, "filter.status=draft").await.len(), 0);
    // Together, with the search box, and the count follows.
    assert_eq!(refs(&mut w, "has.party_id=customer&min.total=200&q=PO").await, ["PO-BETA"]);
    let d = w.c.get("/api/r/ar_invoices?min.total=200").await;
    assert_eq!(d["total"], json!(2));
    // A column that isn't there is ignored, and can't be used to reach into the query.
    assert_eq!(refs(&mut w, "has.nonsense=x").await.len(), 3);
    assert_eq!(refs(&mut w, "has.reference%20or%201=1=x").await.len(), 3);
    assert_eq!(refs(&mut w, "has.reference=%27%20or%201%3D1%20--").await.len(), 0);
}

#[tokio::test]
async fn figures_worked_out_can_be_filtered_and_hidden_ones_cant() {
    let st = state().await;
    let mut w = world(&st).await;
    // A figure the screen works out, rather than a stored column.
    let c = w.c.make("contracts", json!({"party_id":w.customer,"description":"Big","start_date":"2026-01-01","frequency":"monthly","lines":[{"item_id":w.service,"qty":"1","unit_price":"500"}]})).await;
    w.c.make("contracts", json!({"party_id":w.customer,"description":"Small","start_date":"2026-01-01","frequency":"monthly","lines":[{"item_id":w.service,"qty":"1","unit_price":"5"}]})).await;
    let rows = w.c.get("/api/r/contracts?min.period_value=100").await;
    assert_eq!(rows["total"], json!(1), "{rows}");
    assert_eq!(rows["rows"][0]["id"], c.as_str());
    // A field closed to someone by a rule can't be guessed at through a filter.
    let (mut u, _) = crate::access::with_perms(&st, &mut w.c, json!(["ar.*","screen:customers=edit","field:ar_invoices.reference=none"])).await;
    let (p, svc) = (w.customer.clone(), w.service.clone());
    w.c.make("ar_invoices", json!({"party_id":p,"reference":"SECRET","lines":[{"item_id":svc,"description":"X","qty":"1","unit_price":"10"}]})).await;
    let probe = u.get("/api/r/ar_invoices?has.reference=NOTTHERE").await;
    let plain = w.c.get("/api/r/ar_invoices?has.reference=NOTTHERE").await;
    assert_eq!(plain["total"], json!(0), "for someone who can see it, it filters");
    assert_ne!(probe["total"], json!(0), "the filter is dropped, so it can't confirm or deny a value: {probe}");
    for test in ["where.reference=starts:NOT", "where.reference=empty", "where.reference=eq:NOTTHERE"] {
        assert_eq!(w.c.get(&format!("/api/r/ar_invoices?{test}")).await["total"], json!(0), "{test}");
        assert_ne!(u.get(&format!("/api/r/ar_invoices?{test}")).await["total"], json!(0), "{test}");
    }
}

#[tokio::test]
async fn a_column_takes_a_test_chosen_from_its_menu() {
    let st = state().await;
    let mut w = world(&st).await;
    invoices(&mut w).await;
    let blank = w.customer.clone();
    w.c.make("ar_invoices", json!({"party_id":blank,"date":"2026-05-10","lines":[{"description":"X","qty":"1","unit_price":"7"}]})).await;
    // Text, whatever the case.
    assert_eq!(refs(&mut w, "where.reference=contains:beta").await, ["PO-BETA"]);
    assert_eq!(refs(&mut w, "where.reference=starts:po-").await, ["PO-BETA", "po-gamma"]);
    assert_eq!(refs(&mut w, "where.reference=ends:MMA").await, ["po-gamma"]);
    assert_eq!(refs(&mut w, "where.reference=eq:po_alpha").await, ["PO_ALPHA"]);
    assert_eq!(refs(&mut w, "where.reference=eq:po").await.len(), 0, "equals is the whole of it");
    // Something left blank doesn't equal or contain anything, so it is kept by the tests that say not.
    assert_eq!(refs(&mut w, "where.reference=ne:PO-BETA").await, ["PO_ALPHA", "po-gamma", ""]);
    assert_eq!(refs(&mut w, "where.reference=not_contains:po").await, [""]);
    assert_eq!(refs(&mut w, "where.reference=empty").await, [""]);
    assert_eq!(refs(&mut w, "where.reference=not_empty").await.len(), 3);
    // A wildcard is only a character.
    assert_eq!(refs(&mut w, "where.reference=contains:%25").await.len(), 0);
    assert_eq!(refs(&mut w, "where.reference=starts:PO_").await, ["PO_ALPHA"]);
    // A column that points elsewhere is tested on the name it shows.
    assert_eq!(refs(&mut w, "where.party_id=starts:zed").await, ["po-gamma"]);
    assert_eq!(refs(&mut w, "where.party_id=not_contains:zed").await.len(), 3);
    // Numbers.
    assert_eq!(refs(&mut w, "where.total=eq:250").await, ["PO-BETA"]);
    assert_eq!(refs(&mut w, "where.total=ne:250").await.len(), 3);
    assert_eq!(refs(&mut w, "where.total=gt:250").await, ["po-gamma"]);
    assert_eq!(refs(&mut w, "where.total=ge:250").await, ["PO-BETA", "po-gamma"]);
    assert_eq!(refs(&mut w, "where.total=lt:100").await, [""]);
    assert_eq!(refs(&mut w, "where.total=le:100").await, ["PO_ALPHA", ""]);
    assert_eq!(refs(&mut w, "where.total=between:100,250").await, ["PO_ALPHA", "PO-BETA"]);
    // Dates.
    assert_eq!(refs(&mut w, "where.date=eq:2026-03-10").await, ["PO-BETA"]);
    assert_eq!(refs(&mut w, "where.date=lt:2026-03-10").await, ["PO_ALPHA"]);
    assert_eq!(refs(&mut w, "where.date=ge:2026-04-10").await, ["po-gamma", ""]);
    assert_eq!(refs(&mut w, "where.date=between:2026-03-01,2026-04-10").await, ["PO-BETA", "po-gamma"]);
    // Choices: any of several, or none of them.
    assert_eq!(refs(&mut w, "where.status=in:released").await.len(), 3);
    assert_eq!(refs(&mut w, "where.status=in:draft").await, [""]);
    assert_eq!(refs(&mut w, "where.status=in:draft,released").await.len(), 4);
    assert_eq!(refs(&mut w, "where.status=not_in:released").await, [""]);
    // Several columns together, and the count follows.
    assert_eq!(refs(&mut w, "where.reference=starts:po&where.total=gt:100&where.party_id=not_contains:zed").await, ["PO-BETA"]);
    assert_eq!(w.c.get("/api/r/ar_invoices?where.total=ge:250").await["total"], json!(2));
    // Anything that isn't a test this column has, or a value of its kind, is ignored and can't reach the query.
    for odd in ["where.total=gt:abc", "where.total=between:1", "where.total=contains:2", "where.date=gt:yesterday", "where.reference=like:%25", "where.reference=contains:", "where.nonsense=eq:1",
        "where.total=gt:1;drop%20table%20invoices", "where.reference%20or%201=1=eq:x", "where.status=in:"] {
        assert_eq!(refs(&mut w, odd).await.len(), 4, "{odd}");
    }
    assert_eq!(refs(&mut w, "where.reference=eq:%27%20or%201%3D1%20--").await.len(), 0);
    assert_eq!(refs(&mut w, "where.status=in:x%27))%20or%201%3D1%20--").await.len(), 0);
    // And it carries into the export.
    let (_, _, bytes) = crate::external::get_bytes(&w.c, "/api/r/ar_invoices/export.csv?where.reference=starts:po-g").await;
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("po-gamma") && !text.contains("PO-BETA"), "{text}");
}

#[tokio::test]
async fn another_companys_names_arent_reachable_through_a_filter() {
    let st = state().await;
    let mut a = world(&st).await;
    invoices(&mut a).await;
    let mut b = world(&st).await;
    assert_eq!(refs(&mut b, "has.party_id=zed").await.len(), 0);
    assert_eq!(b.c.get("/api/r/ar_invoices").await["total"], json!(0));
}

#[tokio::test]
async fn column_filters_carry_into_the_export() {
    let st = state().await;
    let mut w = world(&st).await;
    invoices(&mut w).await;
    let (s, _, bytes) = crate::external::get_bytes(&w.c, "/api/r/ar_invoices/export.csv?has.party_id=zed").await;
    assert_eq!(s, StatusCode::OK);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("po-gamma") && !text.contains("PO-BETA"), "{text}");
}

#[tokio::test]
async fn column_widths_are_each_persons_own() {
    let st = state().await;
    let mut w = world(&st).await;
    let (mut u, _) = crate::access::with_perms(&st, &mut w.c, json!(["ar.*"])).await;
    assert_eq!(w.c.get("/api/meta").await["list_widths"], json!({}));
    let (s, m) = w.c.call("PUT", "/api/list-widths/ar_invoices", Some(json!({"number":200,"total":90}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let saved = w.c.get("/api/meta").await["list_widths"].clone();
    assert_eq!(saved["ar_invoices"]["number"], 200);
    assert_eq!(u.get("/api/meta").await["list_widths"], json!({}), "not anyone else's");
    for bad in [json!({"number":"wide"}), json!({"number":5}), json!({"number":99999}), json!(["number"])] {
        assert_ne!(w.c.call("PUT", "/api/list-widths/ar_invoices", Some(bad.clone())).await.0, StatusCode::OK, "{bad}");
    }
    // Any other table is kept under the page it is on.
    assert_eq!(w.c.call("PUT", "/api/list-widths/lines.sales_orders", Some(json!({"Item":220,"Qty":80}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/meta").await["list_widths"]["lines.sales_orders"]["Item"], 220);
    w.c.call("PUT", "/api/list-widths/lines.sales_orders", Some(json!({}))).await;
    for bad in ["Not%20A%20Key", "UPPER", &"x".repeat(121)] {
        assert_ne!(w.c.call("PUT", &format!("/api/list-widths/{bad}"), Some(json!({"a":100}))).await.0, StatusCode::OK, "{bad}");
    }
    // Empty puts it back.
    w.c.call("PUT", "/api/list-widths/ar_invoices", Some(json!({}))).await;
    assert_eq!(w.c.get("/api/meta").await["list_widths"], json!({}));
    assert_eq!(anon(&st).call("PUT", "/api/list-widths/ar_invoices", Some(json!({}))).await.0, StatusCode::UNAUTHORIZED);
}
