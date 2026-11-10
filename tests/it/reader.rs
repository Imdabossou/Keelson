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
        let line = &r["lines"][0];
        assert_eq!(num(&line["unit_price"]), d("523.00"));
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
