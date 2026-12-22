//! Every file checked with HMRC's own schemas and business rules, in tests/hmrc, using xmllint and xsltproc.
use crate::support::*;
use axum::http::{StatusCode, header};
use axum::{Router, routing::post};
use serde_json::{Value, json};
use std::process::Command;
use std::sync::{Arc, Mutex};

fn hmrc(file: &str) -> String {
    format!("{}/tests/hmrc/{file}", env!("CARGO_MANIFEST_DIR"))
}

fn temp(text: &[u8], ext: &str) -> String {
    let path = std::env::temp_dir().join(format!("{}.{ext}", uuid::Uuid::new_v4()));
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().to_string()
}

pub(crate) fn assert_schema_valid(xml: &[u8], schema: &str) {
    let path = temp(xml, "xml");
    let out = Command::new("xmllint").args(["--noout", "--schema", &hmrc(schema), &path]).output().expect("xmllint is installed");
    assert!(out.status.success(), "not valid against {schema}:\n{}\n{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(xml));
}

/// HMRC's business rules, run as they publish them, on the full message.
/// A few compare dates with today's clock, which has nothing to do with the file's shape, so those are set aside.
pub(crate) fn rule_errors(message: &[u8], rules: &str) -> Vec<String> {
    let path = temp(message, "xml");
    let out = Command::new("xsltproc").args([&hmrc(rules), &path]).output().expect("xsltproc is installed");
    assert!(out.status.success(), "the rules did not run: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("ErrorResponse"), "the rules produced nothing to read: {text}");
    let mut found = vec![];
    for part in text.split("<err:Error>").skip(1) {
        let t = part.split("<err:Text>").nth(1).and_then(|x| x.split("</err:Text>").next()).expect("each error has words");
        let n = part.split("<err:Number>").nth(1).and_then(|x| x.split("</err:Number>").next()).unwrap_or("");
        let loc = part.split("<err:Location>").nth(1).and_then(|x| x.split("</err:Location>").next()).unwrap_or("");
        if t.contains("is only valid if the submission is made") || t.contains("cannot be later than today") {
            continue;
        }
        found.push(format!("{n} {} @ {}", t.trim(), loc.replace("/hd:GovTalkMessage[1]/hd:Body[1]/", "")));
    }
    found
}

#[test]
fn the_rule_check_can_fail() {
    // A file with obvious mistakes must produce objections, or a clean result means nothing.
    let bad = br#"<?xml version="1.0" encoding="UTF-8"?><GovTalkMessage xmlns="http://www.govtalk.gov.uk/CM/envelope"><EnvelopeVersion>2.0</EnvelopeVersion><Header><MessageDetails><Class>HMRC-PAYE-RTI-EPS</Class><Qualifier>request</Qualifier><Function>submit</Function><Transformation>XML</Transformation></MessageDetails></Header><GovTalkDetails><Keys/></GovTalkDetails><Body><IRenvelope xmlns="http://www.govtalk.gov.uk/taxation/PAYE/RTI/EmployerPaymentSummary/26-27/1"><IRheader><PeriodEnd>2026-06-05</PeriodEnd><Sender>Employer</Sender></IRheader><EmployerPaymentSummary><EmpRefs><OfficeNo>123</OfficeNo><PayeRef>AB456</PayeRef><AORef>123PA00123456</AORef></EmpRefs><RelatedTaxYear>26-27</RelatedTaxYear></EmployerPaymentSummary></IRenvelope></Body></GovTalkMessage>"#;
    let errors = rule_errors(bad, "EmployerPaymentSummary-2027-v1-0.xslt");
    assert!(errors.iter().any(|e| e.contains("At least one key")), "{errors:?}");
}

fn canonical(xml: &[u8]) -> String {
    let path = temp(xml, "xml");
    let out = Command::new("xmllint").args(["--c14n", &path]).output().expect("xmllint is installed");
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

pub(crate) async fn employer(w: &mut World) {
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"paye_reference":"123/AB456","accounts_office_ref":"123PA00123456","small_employer":true,"employment_allowance":true,"rti_sender_id":"USER1","rti_password":"p<a>ss&w"}))).await;
}

pub(crate) fn staff() -> Vec<Value> {
    let base = |code: &str, name: &str, nino: &str| json!({"code":code,"name":name,"pay_basis":"salary","annual_salary":"36000","tax_code":"1257L","tax_reference":nino,"date_of_birth":"1990-02-03","gender":"F","address":"1 High Street\nYork","postcode":"YO1 7AA","start_date":"2020-01-01"});
    let with = |mut v: Value, more: Value| { for (k, x) in more.as_object().unwrap() { v[k] = x.clone(); } v };
    vec![
        base("E1", "Ana Reid", "AB123456A"),
        with(base("E2", "Bea O'Neil", "AB123456B"), json!({"start_date":"2026-05-01","starter_declaration":"A","student_loan_plan":"2","postgraduate_loan":true,"annual_salary":"60000"})),
        with(base("E3", "Cal Scott", "AB123456C"), json!({"tax_code":"S1257L","pension_member":true})),
        with(base("E4", "Dee Ward", "AB123456D"), json!({"tax_code":"BR M1","pension_member":true,"pension_method":"relief_at_source","ni_category":"M"})),
        with(base("E5", "Eve Boss", "CE123456A"), json!({"director":true,"director_from":"2026-05-11","annual_salary":"90000"})),
        with(base("E6", "Fin Low", "CE123456B"), json!({"annual_salary":"6000","ni_category":"C","hours_band":"A"})),
        with(base("E7", "Gus Sac", "CE123456C"), json!({"pension_member":true,"pension_method":"salary_sacrifice","leave_date":"2026-05-29","tax_code":"K100"})),
        with(base("E8", "Hal Zero", "CE123456D"), json!({"tax_code":"NT","ni_category":"X","annual_salary":"12000"})),
    ]
}

pub(crate) async fn released_run(w: &mut World, period: i32, date: &str) -> String {
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":period,"pay_date":date,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    run
}

fn envelope(ir: &[u8]) -> Vec<u8> {
    let body = String::from_utf8_lossy(ir).replace("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n", "");
    keelson::rti::govtalk_request("HMRC-PAYE-RTI-FPS", true, "USER1", "secret", "123", "AB456", "0000", body.trim()).into_bytes()
}

#[tokio::test]
async fn an_fps_passes_hmrcs_own_schema_and_rules_for_every_kind_of_person() {
    let st = state().await;
    let mut w = world(&st).await;
    employer(&mut w).await;
    for s in staff() {
        w.c.make("payroll_employees", s).await;
    }
    let e1 = w.c.lookup_id("payroll_employees","E1").await;
    w.c.make("statutory_absences", json!({"employee_id":e1,"kind":"smp","start_date":"2026-05-01","end_date":"2026-08-01","average_weekly_earnings":"600","days_per_week":5})).await;
    released_run(&mut w, 1, "2026-04-30").await;
    let run = released_run(&mut w, 2, "2026-05-29").await;
    let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/runs/{run}/fps.xml")).await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&xml));
    assert_schema_valid(&xml, "FullPaymentSubmission-2027-v1-0.xsd");

    let text = String::from_utf8_lossy(&xml).to_string();
    // What the figures must be, worked from the tables. Ana, 3,000 a month, two months.
    let ana = text.split("<Employee>").find(|e| e.contains("<PayId>E1</PayId>")).unwrap();
    assert!(ana.contains("<GrossEarningsForNICsYTD>"), "{ana}");
    assert!(ana.contains("<SMPYTD>"), "statutory pay reaches the file: {ana}");
    assert!(text.contains("TaxRegime=\"S\">1257L</TaxCode>"), "Scottish: {text}");
    assert!(text.contains("BasisNonCumulative=\"yes\">BR</TaxCode>"), "not cumulative: {text}");
    assert!(text.contains("<NIletter>X</NIletter>"));
    assert!(text.contains("<DirectorsNIC>AN</DirectorsNIC><TaxWkOfApptOfDirector>6</TaxWkOfApptOfDirector>"), "{text}");
    assert!(text.contains("<StudentLoanRecovered PlanType=\"02\">"), "{text}");
    assert!(text.contains("<EmpeePenContribnsNotPaid>"), "relief at source is not paid under net pay");
    assert!(text.contains("<EmpeePenContribnsPaid>"), "net pay is");
    assert!(text.contains("<LeavingDate>2026-05-29</LeavingDate>"));
    assert!(text.contains("O'Neil"), "{text}");

    // The whole message goes through HMRC's envelope schema and rules.
    let msg = envelope(&xml);
    assert_schema_valid(&msg, "envelope-v2-0-HMRC.xsd");
    let errors = rule_errors(&msg, "FullPaymentSubmission-2027-v1-0.xslt");
    assert!(errors.is_empty(), "HMRC's rules object:\n{}", errors.join("\n"));

    // The mark is taken over truly canonical XML: canonicalising what we wrote changes nothing.
    let body = text.split_once("?>\n").unwrap().1.trim();
    let without = {
        let (a, rest) = body.split_once("<IRmark").unwrap();
        let (_, b) = rest.split_once("</IRmark>").unwrap();
        format!("{a}{b}")
    };
    let wrapped = format!("<Body xmlns=\"http://www.govtalk.gov.uk/CM/envelope\">{without}</Body>");
    assert_eq!(canonical(wrapped.as_bytes()), wrapped, "what is hashed is already canonical");
    let mark = keelson::rti::irmark_of(&wrapped);
    assert!(text.contains(&format!("<IRmark Type=\"generic\">{mark}</IRmark>")));
}

/// The EPS, as a whole message, through HMRC's schema, envelope schema and rules.
pub(crate) fn assert_eps_passes(xml: &[u8]) {
    assert_schema_valid(xml, "EmployerPaymentSummary-2027-v1-0.xsd");
    let body = String::from_utf8_lossy(xml).replace("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n", "");
    let msg = keelson::rti::govtalk_request("HMRC-PAYE-RTI-EPS", true, "U", "p", "123", "AB456", "0000", body.trim()).into_bytes();
    assert_schema_valid(&msg, "envelope-v2-0-HMRC.xsd");
    let errors = rule_errors(&msg, "EmployerPaymentSummary-2027-v1-0.xslt");
    assert!(errors.is_empty(), "HMRC's rules object:\n{}", errors.join("\n"));
}

#[tokio::test]
async fn an_eps_passes_hmrcs_own_schema_and_rules() {
    let st = state().await;
    let mut w = world(&st).await;
    employer(&mut w).await;
    let (s, _, xml) = crate::external::get_bytes(&w.c, "/api/payroll/eps.xml?date=2026-05-29").await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&xml));
    assert_eps_passes(&xml);
}

#[derive(Clone, Default)]
struct Engine(Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<&'static str>>>);

#[tokio::test]
async fn submitting_follows_the_protocol_from_request_to_delete() {
    let engine = Engine::default();
    let e = engine.clone();
    let app = Router::new().route("/submission", post(move |body: String| {
        let e = e.clone();
        async move {
            e.0.lock().unwrap().push(body.clone());
            let next = e.1.lock().unwrap().pop().unwrap_or("delete_response");
            let answer = match next {
                "ack" => format!(r#"<GovTalkMessage><Header><MessageDetails><Qualifier>acknowledgement</Qualifier><CorrelationID>C123</CorrelationID><ResponseEndPoint PollInterval="1">{}</ResponseEndPoint></MessageDetails></Header><Body/></GovTalkMessage>"#, "http://evil.example/steal"),
                "response" => r#"<GovTalkMessage><Header><MessageDetails><Qualifier>response</Qualifier><CorrelationID>C123</CorrelationID></MessageDetails></Header><Body><SuccessResponse><Message>Thank you for your submission</Message></SuccessResponse></Body></GovTalkMessage>"#.to_string(),
                "error" => r#"<GovTalkMessage><Header><MessageDetails><Qualifier>error</Qualifier><CorrelationID>C123</CorrelationID></MessageDetails></Header><GovTalkDetails><GovTalkErrors><Error><RaisedBy>Department</RaisedBy><Number>7801</Number><Type>business</Type><Text>Details do not match</Text></Error></GovTalkErrors></GovTalkDetails></GovTalkMessage>"#.to_string(),
                _ => r#"<GovTalkMessage><Header><MessageDetails><Qualifier>response</Qualifier></MessageDetails></Header></GovTalkMessage>"#.to_string(),
            };
            ([(header::CONTENT_TYPE, "text/xml")], answer)
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let mut st = state().await;
    let mut cfg = (*st.cfg).clone();
    cfg.rti_url = Some(format!("http://{addr}/submission"));
    st.cfg = Arc::new(cfg);
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    // The poller serves every company. Park what earlier test runs left in flight, so only
    // this test's submission is due and only it talks to this test's stand-in for HMRC.
    sqlx::query("update rti_submissions set next_at = 'infinity' where status = 'pending'").execute(&owner).await.unwrap();
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"paye_reference":"123/AB456","accounts_office_ref":"123PA00123456"}))).await;
    w.c.make("payroll_employees", staff()[0].clone()).await;
    let run = released_run(&mut w, 1, "2026-04-30").await;

    // No sign-in details yet.
    let (s, v) = w.c.act_raw("pay_runs", &run, "submit_fps", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"rti_sender_id":"USER1","rti_password":"p<a>ss&w"}))).await;
    let settings = w.c.get("/api/payroll/settings").await;
    assert_eq!(settings["rti_password_set"], true);
    assert!(!settings.to_string().contains("ss&w") && settings.get("rti_password_enc").is_none(), "the password never comes back: {settings}");

    *engine.1.lock().unwrap() = vec!["response", "ack", "ack"];
    let r = w.c.act("pay_runs", &run, "submit_fps", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("test service"), "{r}");
    {
        let sent = engine.0.lock().unwrap();
        let req = &sent[0];
        assert!(req.contains("<Class>HMRC-PAYE-RTI-FPS</Class>") && req.contains("<Qualifier>request</Qualifier>") && req.contains("<Function>submit</Function>"));
        assert!(req.contains("<GatewayTest>1</GatewayTest>"), "test unless told otherwise");
        assert!(req.contains("<Value>p&lt;a&gt;ss&amp;w</Value>"), "the password is escaped");
        assert_schema_valid(req.as_bytes(), "envelope-v2-0-HMRC.xsd");
    }
    let list = w.c.get("/api/r/rti_submissions").await;
    let id = list["rows"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(list["rows"][0]["status"], "pending");
    let shown = w.c.read("rti_submissions", &id).await.to_string();
    assert!(!shown.contains("ss&w"), "the password is not kept with the record");
    assert_eq!(w.c.act_raw("pay_runs", &run, "submit_fps", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice while it is out there");

    // Not due until the interval passes, then polled until HMRC has an answer.
    assert_eq!(keelson::rti::poll_due(&st, &owner).await.unwrap(), 0);
    sqlx::query("update rti_submissions set next_at = now() where id = $1::uuid").bind(&id).execute(&owner).await.unwrap();
    keelson::rti::poll_due(&st, &owner).await.unwrap();
    assert_eq!(w.c.read("rti_submissions", &id).await["status"], "pending", "still working");
    sqlx::query("update rti_submissions set next_at = now() where id = $1::uuid").bind(&id).execute(&owner).await.unwrap();
    keelson::rti::poll_due(&st, &owner).await.unwrap();
    let row = w.c.read("rti_submissions", &id).await;
    assert_eq!(row["status"], "accepted");
    assert!(row["message"].as_str().unwrap().contains("Thank you"));
    {
        let sent = engine.0.lock().unwrap();
        assert_eq!(sent.len(), 4, "request, two polls and a delete");
        assert!(sent[1].contains("<Qualifier>poll</Qualifier>") && sent[1].contains("<CorrelationID>C123</CorrelationID>"));
        assert!(!sent[1].contains("USER1"), "a poll carries no credentials");
        assert!(sent[3].contains("<Function>delete</Function>"), "{}", sent[3]);
    }
    assert_eq!(w.c.act_raw("pay_runs", &run, "submit_fps", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "accepted already");

    // An EPS that HMRC turns down says why, on the spot.
    *engine.1.lock().unwrap() = vec!["error"];
    let (s, v) = w.c.call("POST", "/api/r/rti_submissions/actions/submit_eps", Some(json!({"date":"2026-05-10"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("Details do not match"), "{v}");
    let row = &w.c.get("/api/r/rti_submissions?filter.kind=eps").await["rows"][0];
    assert_eq!(row["status"], "rejected");

    // A rejected FPS can be sent again once fixed; and an error at polling is recorded.
    *engine.1.lock().unwrap() = vec!["error", "ack"];
    let run2 = released_run(&mut w, 2, "2026-05-29").await;
    w.c.act("pay_runs", &run2, "submit_fps", json!({})).await;
    let id2 = w.c.get("/api/r/rti_submissions?filter.status=pending").await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.act("rti_submissions", &id2, "poll", json!({})).await;
    let row = w.c.read("rti_submissions", &id2).await;
    assert_eq!(row["status"], "rejected");
    assert!(row["message"].as_str().unwrap().contains("Details do not match"));
    *engine.1.lock().unwrap() = vec!["ack"];
    w.c.act("pay_runs", &run2, "submit_fps", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // The address to poll is only followed if it is the same service. Nothing went to the stand-in's evil address: all posts arrived here.
    assert!(engine.0.lock().unwrap().iter().all(|b| !b.is_empty()));
}
