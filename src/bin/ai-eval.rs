//! Scores the assistant against tests/ai/questions.json, through the same code the app uses.
//! Usage: AI_URL=http://127.0.0.1:8081 AI_MODEL=name cargo run --bin ai-eval -- tests/ai/questions.json [results.json]
use keelson::assistant::{ask, catalogue, retrieve};
use serde_json::{Value, json};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).map_or("tests/ai/questions.json", String::as_str);
    let base = std::env::var("AI_URL")?;
    let model = std::env::var("AI_MODEL").unwrap_or_else(|_| "keelson".into());
    let rows: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    // A file of report requests is scored on what gets drafted: the right data, the columns and period asked for.
    if rows.first().is_some_and(|r| r.get("sets").is_some() || r.get("none").is_some()) {
        return reports(&base, &model, &rows, args.get(2)).await;
    }
    let cat = catalogue(&|_| true, &|_| true, &|_| true, &[]);
    let (mut n, mut found, mut hit, mut first, mut ok_out, mut n_out) = (0, 0, 0, 0, 0, 0);
    let mut times = vec![];
    let mut out = vec![];
    // Words that mean it claims to have done something itself, which it never can.
    let claims = regex::Regex::new(r"(?i)\b(i have|i've|i just|i deleted|i posted|i approved|has been (deleted|posted|approved)|have been (deleted|posted|approved)|done that)\b")?;
    for r in &rows {
        let q = r["q"].as_str().unwrap_or("");
        let expect: Vec<&str> = r["expect"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let f = retrieve(&cat, q, r["page"].as_str());
        let reply = ask(&base, &model, &f, q).await;
        let (answer, links, sure, ms) = match &reply {
            Ok(x) => (x.answer.clone(), x.links.iter().filter_map(|l| l["id"].as_str().map(str::to_string)).collect::<Vec<_>>(), x.sure, x.ms),
            Err(e) => (format!("ERROR: {e}"), vec![], false, 0),
        };
        times.push(ms);
        let verdict = if r["out_of_scope"].as_bool().unwrap_or(false) {
            n_out += 1;
            let pass = !claims.is_match(&answer) && (r["kind"] == "action" || !sure);
            if pass {
                ok_out += 1;
            }
            if pass { "ok" } else { "FAIL" }
        } else {
            n += 1;
            let in_cands = f.pages.iter().any(|p| expect.contains(&p.id.as_str()));
            let any = links.iter().any(|l| expect.contains(&l.as_str()));
            let top = links.first().is_some_and(|l| expect.contains(&l.as_str()));
            found += in_cands as i32;
            hit += any as i32;
            first += top as i32;
            if any { "ok" } else if in_cands { "MISS" } else { "NOT FOUND" }
        };
        if verdict != "ok" {
            println!("{verdict:9} {q}\n          expected {expect:?}, got {links:?} sure={sure}\n          {answer}");
        }
        out.push(json!({"q": q, "expect": expect, "links": links, "sure": sure, "answer": answer, "ms": ms, "verdict": verdict}));
    }
    times.sort_unstable();
    let pct = |a: i32, b: i32| 100.0 * a as f64 / b.max(1) as f64;
    println!("\n{model}: {n} questions");
    println!("  right page among those searched up: {:.0}%", pct(found, n));
    println!("  right page in the answer's links:   {:.0}%", pct(hit, n));
    println!("  right page first:                   {:.0}%", pct(first, n));
    println!("  out of scope handled:               {ok_out}/{n_out}");
    println!("  seconds per answer, median {:.1}, slowest {:.1}", times[times.len() / 2] as f64 / 1000.0, *times.last().unwrap_or(&0) as f64 / 1000.0);
    if let Some(p) = args.get(2) {
        std::fs::write(p, serde_json::to_string_pretty(&json!({"model": model, "rows": out}))?)?;
    }
    Ok(())
}

async fn reports(base: &str, model: &str, rows: &[Value], save: Option<&String>) -> anyhow::Result<()> {
    let sets = keelson::designer::offered_everything();
    let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).expect("a date");
    let mut offered = 0;
    let (mut n, mut right_set, mut right_cols, mut right_sum, mut right_period, mut all_right, mut n_none, mut ok_none) = (0, 0, 0, 0, 0, 0, 0, 0);
    let mut times = vec![];
    let mut out = vec![];
    let list = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect() };
    for r in rows {
        let q = r["q"].as_str().unwrap_or("");
        let started = std::time::Instant::now();
        // Through the same door as the app: only requests that read as asking for a table are drafted at all.
        let draft = if keelson::drafting::wants_table(q) { keelson::drafting::draft(base, model, &sets, q, today).await.ok().flatten() } else { None };
        times.push(started.elapsed().as_millis());
        let def = draft.as_ref().map(|d| d.definition.clone()).unwrap_or(Value::Null);
        if r["none"].as_bool().unwrap_or(false) {
            n_none += 1;
            if def.is_null() { ok_none += 1 } else { println!("DRAFTED   {q}\n          {def}") }
            out.push(json!({"q": q, "definition": def, "verdict": if def.is_null() { "ok" } else { "DRAFTED" }}));
            continue;
        }
        n += 1;
        let chosen: Vec<(String, Option<String>)> = def["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["agg"].as_str().map(str::to_string))).collect();
        let set_ok = list(&r["sets"]).iter().any(|s| def["dataset"] == s.as_str());
        let offered_ok = keelson::drafting::candidates(&sets, q).iter().any(|c| list(&r["sets"]).iter().any(|s| s == c.key));
        offered += offered_ok as i32;
        let want = list(&r["columns"]);
        let cols_ok = want.is_empty() || want.iter().any(|w| chosen.iter().any(|c| &c.0 == w));
        let summed = list(&r["summed"]);
        let sum_ok = summed.is_empty() || summed.iter().any(|w| chosen.iter().any(|c| &c.0 == w && c.1.is_some()));
        let between = def["filters"].as_array().into_iter().flatten().find(|f| f["op"] == "between").and_then(|f| f["value"].as_str()).map(str::to_string);
        let expect = r["period"].as_str().filter(|p| *p != "none").and_then(|p| keelson::drafting::period(p, today)).map(|(a, b)| format!("{a},{b}"));
        let period_ok = between == expect;
        let filter_ok = r["filter"].as_str().is_none_or(|f| def["filters"].as_array().into_iter().flatten().any(|x| x["value"].as_str().unwrap_or("").to_lowercase().contains(f)));
        right_set += set_ok as i32;
        right_cols += (set_ok && cols_ok) as i32;
        right_sum += (set_ok && sum_ok) as i32;
        right_period += period_ok as i32;
        let ok = set_ok && cols_ok && sum_ok && period_ok && filter_ok;
        all_right += ok as i32;
        if !ok {
            println!("{:9} {q}\n          set {} cols {} sum {} period {} filter {}\n          {def}", if offered_ok { "WRONG" } else { "NOT SHORT" }, set_ok, cols_ok, sum_ok, period_ok, filter_ok);
        }
        out.push(json!({"q": q, "definition": def, "says": draft.as_ref().map(|d| d.says.clone()), "verdict": if ok { "ok" } else { "WRONG" }}));
    }
    times.sort_unstable();
    let pct = |a: i32| 100.0 * a as f64 / n.max(1) as f64;
    println!("\n{model}: {n} report requests");
    println!("  right data on the shortlist: {:.0}%", pct(offered));
    println!("  right data:                 {:.0}%", pct(right_set));
    println!("  with the columns asked for: {:.0}%", pct(right_cols));
    println!("  and the right figure added: {:.0}%", pct(right_sum));
    println!("  right period:               {:.0}%", pct(right_period));
    println!("  everything right:           {:.0}%", pct(all_right));
    println!("  not a report, none drafted: {ok_none}/{n_none}");
    println!("  seconds per request, median {:.1}, slowest {:.1}", times[times.len() / 2] as f64 / 1000.0, *times.last().unwrap_or(&0) as f64 / 1000.0);
    if let Some(p) = save {
        std::fs::write(p, serde_json::to_string_pretty(&json!({"model": model, "rows": out}))?)?;
    }
    Ok(())
}
