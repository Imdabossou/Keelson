use crate::support::*;
use axum::http::StatusCode;
use http_body_util::BodyExt;
use serde_json::{Value, json};

async fn read(c: &Client, file: &[u8]) -> (StatusCode, Value) {
    use tower::ServiceExt;
    let req = axum::http::Request::builder().method("POST").uri("/api/read/ap_bills").header("cookie", c.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(file.to_vec())).unwrap();
    let res = c.app.clone().oneshot(req).await.unwrap();
    let s = res.status();
    let b = res.into_body().collect().await.unwrap().to_bytes();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// A clean scan and a tilted, blurred phone photo of the same bill both read the same, and the bill saves from what was read.
/// Needs Tesseract with English, as the server image has; skipped where it isn't installed.
#[tokio::test]
async fn a_photo_of_a_bill_fills_in_the_bill() {
    if std::process::Command::new("tesseract").arg("--list-langs").output().map(|o| !String::from_utf8_lossy(&o.stdout).contains("eng")).unwrap_or(true) {
        eprintln!("skipped: no tesseract with English here");
        return;
    }
    let st = state().await;
    let mut w = world(&st).await;
    let timber = w.c.make("vendors", json!({"code":"NWT","name":"NW Timber","tax_number":"GB123456789"})).await;
    let expense = w.c.lookup_id("accounts", "5000").await;
    // Their last bill decides the account.
    let old = w.c.make("ap_bills", json!({"party_id":timber,"date":"2026-10-01","lines":[{"description":"Earlier","qty":"1","unit_price":"10","account_id":expense,"tax_code_id":w.std}]})).await;
    w.c.act("ap_bills", &old, "release", json!({})).await;

    for file in [&include_bytes!("../fixtures/bill-clean.png")[..], &include_bytes!("../fixtures/bill-photo.jpg")[..]] {
        let (s, r) = read(&w.c, file).await;
        assert_eq!(s, StatusCode::OK, "{r}");
        let f = &r["fields"];
        assert_eq!(f["party_id"], timber.as_str(), "matched by VAT number, though the name differs: {r}");
        assert_eq!(f["reference"], "NT-20417");
        assert_eq!(f["date"], "2026-11-03");
        assert_eq!(f["due_date"], "2026-12-03");
        // Each line of the bill is copied, because together they come to its amount before tax.
        let lines = r["lines"].as_array().unwrap();
        assert_eq!(lines.iter().map(|l| (num(&l["qty"]), num(&l["unit_price"]))).collect::<Vec<_>>(), vec![(d("12"), d("41.50")), (d("1"), d("25.00"))], "{r}");
        assert!(lines[0]["description"].as_str().unwrap().contains("Oak boards"), "{r}");
        let line = &lines[1];
        assert_eq!(line["account_id"], expense.as_str());
        assert_eq!(line["tax_code_id"], w.std.as_str());
        assert_eq!(num(&r["total"]), d("627.60"));
        assert_eq!(r["missing"], json!([]));

        let mut bill = f.clone();
        bill["lines"] = r["lines"].clone();
        let id = w.c.make("ap_bills", bill).await;
        let saved = w.c.read("ap_bills", &id).await;
        assert_eq!(num(&saved["total"]), d("627.60"), "the saved bill agrees with the paper");
    }

    let (s, _) = read(&w.c, b"just some words").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not a document");
    let mut other = company(&st, "GBP").await;
    let (s, r) = read(&other, include_bytes!("../fixtures/bill-clean.png")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(r["fields"]["party_id"].is_null(), "another company's vendors are never matched");
    let _ = &mut other;
}

/// One company's statement to its customer, read by that customer as a vendor's statement.
#[tokio::test]
async fn a_vendors_statement_pdf_fills_in_the_statement() {
    if std::process::Command::new("pdftotext").arg("-v").output().is_err() {
        eprintln!("skipped: no pdftotext here");
        return;
    }
    let st = state().await;
    // The vendor's side: two invoices and a payment of the first.
    let mut v = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let mut numbers = vec![];
    for price in ["120", "75.50"] {
        let inv = v.c.make("ar_invoices", json!({"party_id":v.customer,"date":today,"lines":[{"description":"Goods","qty":"1","unit_price":price}]})).await;
        v.c.act("ar_invoices", &inv, "release", json!({})).await;
        numbers.push(v.c.read("ar_invoices", &inv).await["number"].as_str().unwrap().to_string());
    }
    let (_, _, pdf) = crate::external::get_bytes(&v.c, &format!("/api/pdf/statement/{}", v.customer)).await;
    let name: String = v.c.get("/api/me").await["tenant"]["name"].as_str().unwrap().to_string();

    // Our side: that company is one of our vendors, known by name.
    let mut w = world(&st).await;
    let vendor = w.c.make("vendors", json!({"code":"STM","name":name})).await;
    let req = |uri: &str| axum::http::Request::builder().method("POST").uri(uri.to_string()).header("cookie", w.c.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(pdf.clone())).unwrap();
    use tower::ServiceExt;
    let res = w.c.app.clone().oneshot(req("/api/read/vendor_statements")).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let r: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(r["fields"]["party_id"], vendor.as_str(), "{r}");
    assert_eq!(num(&serde_json::from_str::<Value>(r["fields"]["closing_balance"].as_str().unwrap()).unwrap()), d("195.50"), "120 + 75.50: {r}");
    let lines = r["lines"].as_array().unwrap();
    // The amount of each invoice, not the running balance printed beside it.
    let got: Vec<(String, String)> = lines.iter().map(|l| (l["reference"].as_str().unwrap().to_string(), l["amount"].as_str().unwrap().to_string())).collect();
    assert_eq!(got, vec![(numbers[0].clone(), "120.00".to_string()), (numbers[1].clone(), "75.50".to_string())], "{r}");
    assert_eq!(lines[0]["date"], today.to_string());
    // What was read saves as a statement, and nothing was saved by reading.
    assert_eq!(w.c.get("/api/r/vendor_statements").await["total"], 0);
    let mut body = r["fields"].clone();
    body["lines"] = r["lines"].clone();
    let s = w.c.make("vendor_statements", body).await;
    let rows = w.c.report("vendor_statement_check", &format!("statement_id={s}")).await;
    assert_eq!(rows.iter().filter(|x| x["result"] == "Not on our books").count(), 2, "we hold neither bill yet: {rows:?}");
    // Someone who can't enter payables can't have documents read as them.
    let (seller, _) = crate::builder::join(&st, &mut w.c, "Sales").await;
    let req = axum::http::Request::builder().method("POST").uri("/api/read/vendor_statements").header("cookie", seller.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(pdf.clone())).unwrap();
    assert_eq!(seller.app.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
}

/// Another package's statement, as a PDF and as a poor photo, through the whole reader.
#[tokio::test]
async fn statements_from_other_systems_are_read_from_a_pdf_and_from_a_photo() {
    let have = |cmd: &str| std::process::Command::new(cmd).arg("-v").output().is_ok();
    if !have("pdftotext") || !have("tesseract") {
        eprintln!("skipped: no pdftotext or tesseract here");
        return;
    }
    let st = state().await;
    let mut w = world(&st).await;
    let vendor = w.c.make("vendors", json!({"code":"NWT","name":"Northwind Timber Ltd"})).await;
    use tower::ServiceExt;
    let read = async |file: &str| {
        let bytes = std::fs::read(format!("{}/tests/statements/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let req = axum::http::Request::builder().method("POST").uri("/api/read/vendor_statements").header("cookie", w.c.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(bytes)).unwrap();
        let res = w.c.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{file}");
        serde_json::from_slice::<Value>(&res.into_body().collect().await.unwrap().to_bytes()).unwrap()
    };
    let lines = |r: &Value| r["lines"].as_array().unwrap().iter().map(|l| (l["reference"].as_str().unwrap().to_string(), l["amount"].as_str().unwrap().to_string())).collect::<Vec<_>>();
    let own = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    // Everything in the month with a running balance: the invoices and the credit, not the payments, and it adds up.
    let r = read("cloud_activity.pdf").await;
    assert_eq!(lines(&r), own(&[("INV-20417", "627.60"), ("INV-20455", "1200.00"), ("CN-0031", "-60.00"), ("INV-20502", "84.30")]), "{r}");
    assert_eq!((r["fields"]["party_id"].as_str(), r["fields"]["date"].as_str(), r["fields"]["closing_balance"].as_str(), r["adds_up"].as_bool(), r["ocr"].as_bool()), (Some(vendor.as_str()), Some("2026-11-30"), Some("1451.90"), Some(true), Some(false)), "{r}");
    // A tilted, blurred photo of a debit-and-credit statement: which column a figure is in decides what it is.
    let r = read("desktop_debit_credit.photo.jpg").await;
    assert_eq!(lines(&r), own(&[("20417", "627.60"), ("20455", "1200.00"), ("CR31", "-60.00"), ("20502", "84.30")]), "{r}");
    assert_eq!((r["fields"]["date"].as_str(), r["fields"]["closing_balance"].as_str(), r["adds_up"].as_bool(), r["ocr"].as_bool()), (Some("2026-11-30"), Some("1141.90"), Some(true), Some(true)), "{r}");
}
