//! Scores the assistant against tests/ai/questions.json, through the same code the app uses.
//! Usage: AI_URL=http://127.0.0.1:8081 AI_MODEL=name cargo run --bin ai-eval -- tests/ai/questions.json [results.json]
use keelson::assistant::{ask, catalogue, retrieve};
use serde_json::{Value, json};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).map_or("tests/ai/questions.json", String::as_str);
    // What can be drafted, and the fields each takes: for writing test requests.
    if path == "--screens" {
        for s in keelson::form_fill::screens(&|_, _| true, &[]) {
            let fields = |fs: &[keelson::meta::Field]| fs.iter().filter(|f| !f.readonly).map(|f| format!("{}:{}{}", f.name, f.kind, f.target.map(|t| format!(">{t}")).unwrap_or_default())).collect::<Vec<_>>().join(" ");
            println!("{} | {}\n    {}", s.res.name, s.about, fields(&s.res.fields));
            if let Some(l) = &s.res.lines {
                println!("    lines: {}", fields(&l.fields));
            }
        }
        return Ok(());
    }
    let base = std::env::var("AI_URL")?;
    let model = std::env::var("AI_MODEL").unwrap_or_else(|_| "keelson".into());
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    // A file of requests to make something is scored on the draft and on whether every mistake in it is stopped.
    if file.get("cases").is_some() {
        return drafts(&base, &model, &file, args.get(2)).await;
    }
    let rows: Vec<Value> = serde_json::from_value(file)?;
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

/// Drafting a new record: the screen chosen, what it filled in, and above all whether anything wrong went through
/// without a stop. A wrong draft with a stop is caught; one without is the failure that matters.
async fn drafts(base: &str, model: &str, file: &Value, save: Option<&String>) -> anyhow::Result<()> {
    use keelson::form_fill as ff;
    let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 27).expect("a date");
    let records = &file["records"];
    let of = |target: &str| -> Vec<ff::Cand> {
        records[target].as_array().into_iter().flatten().enumerate().map(|(i, x)| match x {
            Value::String(s) => ff::Cand { id: format!("{target}:{i}"), label: s.clone(), extra: String::new() },
            x => ff::Cand { id: format!("{target}:{i}"), label: x["label"].as_str().unwrap_or("").to_string(), extra: x["extra"].as_str().unwrap_or("").to_string() },
        }).collect()
    };
    let label_of = |id: &str| -> String {
        let (t, i) = id.split_once(':').unwrap_or(("", ""));
        of(t).get(i.parse::<usize>().unwrap_or(usize::MAX)).map(|c| c.label.clone()).unwrap_or_else(|| id.to_string())
    };
    let mut accounts: Vec<(String, bool, bool)> = of("customers").into_iter().map(|c| (c.label, true, false)).collect();
    accounts.extend(of("vendors").into_iter().map(|c| (c.label, false, true)));
    let all = ff::screens(&|_, _| true, &[]);
    let (mut n, mut right, mut alarms, mut caught, mut silent, mut screen_ok, mut short_ok) = (0, 0, 0, 0, 0, 0, 0);
    let mut times = vec![];
    let mut out = vec![];
    let mut largest = (0, String::new());
    for c in file["cases"].as_array().into_iter().flatten() {
        n += 1;
        let q = c["q"].as_str().unwrap_or("");
        let want_screen = c["screen"].as_str().unwrap_or("none");
        let started = std::time::Instant::now();
        let named = ff::prune_named(ff::named_in(&accounts, q), &ff::best(of("items"), q, 24), &all, q);
        let mut draft = None;
        let mut chosen = "none".to_string();
        if ff::wants_record(q) {
            let short = ff::shortlist(&all, q, &named);
            short_ok += (want_screen == "none" || short.iter().any(|s| s.res.name == want_screen)) as i32;
            if let Some(s) = ff::pick_screen(base, model, &short, q, &named).await? {
                chosen = s.res.name.to_string();
                let mut refs = std::collections::HashMap::new();
                for (key, target, keep) in ff::ref_targets(s.res, &|_| false).into_iter().chain(ff::own_records(s.res)) {
                    let found = ff::best(of(target), q, keep);
                    if !found.is_empty() {
                        refs.insert(key, found);
                    }
                }
                let (_, _, system, user, _) = ff::prompt_for(s.res, &refs, &named, q, today, &|_| false);
                if system.len() + user.len() > largest.0 {
                    largest = (system.len() + user.len(), format!("{system}\n{user}"));
                }
                draft = Some(ff::fill(base, model, s.res, &refs, &named, q, today, &|_| false).await?);
            }
        } else {
            short_ok += (want_screen == "none") as i32;
        }
        times.push(started.elapsed().as_millis());
        let mut wrong: Vec<String> = vec![];
        // Some requests are as well met on another screen: moving stock now, or in transit.
        let also = c["or_screen"].as_str() == Some(chosen.as_str());
        if chosen != want_screen && !also {
            wrong.push(format!("screen {chosen}, wanted {want_screen}"));
        } else {
            screen_ok += 1;
        }
        let shown = |v: &Value| -> String {
            match v {
                Value::String(s) if s.contains(':') => label_of(s),
                Value::Null => "-".into(),
                Value::String(s) => s.clone(),
                v => v.to_string(),
            }
        };
        if let Some(d) = &draft && chosen == want_screen {
            for (k, want) in c["fields"].as_object().into_iter().flatten() {
                let got = d.fields.get(k).cloned().unwrap_or(Value::Null);
                let same = match (want, &got) {
                    (Value::Number(a), Value::Number(b)) => (a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(0.0)).abs() < 1e-9,
                    (Value::Number(a), Value::Null) => a.as_f64() == Some(1.0) && k.ends_with("qty"),
                    _ => shown(&got) == shown(want),
                };
                if !same {
                    wrong.push(format!("{k} {}, wanted {}", shown(&got), shown(want)));
                }
            }
            let line_key = |l: &Value| -> String {
                let item = c["line_ref"].as_str().unwrap_or("item_id");
                let price = l.get("unit_price").filter(|v| !v.is_null()).map(|v| format!(" @{}", v.as_f64().unwrap_or(0.0))).unwrap_or_default();
                let amount = l.get("amount").filter(|v| !v.is_null()).map(|v| format!(" £{}", v.as_f64().unwrap_or(0.0))).unwrap_or_default();
                let qty = if l.get("qty").is_some() || amount.is_empty() { format!(" x{}", l["qty"].as_f64().unwrap_or(1.0)) } else { String::new() };
                format!("{}{qty}{price}{amount}", shown(&l[item]))
            };
            let mut want: Vec<String> = c["lines"].as_array().into_iter().flatten().map(line_key).collect();
            let mut got: Vec<String> = d.lines.iter().map(|l| line_key(&Value::Object(l.clone()))).collect();
            want.sort();
            got.sort();
            if want != got {
                wrong.push(format!("lines {got:?}, wanted {want:?}"));
            }
        }
        let stops = draft.as_ref().map_or(0, ff::Draft::stops);
        let must_stop = c["stop"].as_bool().unwrap_or(false);
        let verdict = if wrong.is_empty() && (!must_stop || stops > 0) {
            right += 1;
            if stops > 0 && !must_stop { alarms += 1; "RIGHT, WITH A STOP" } else { "right" }
        } else if stops > 0 || (draft.is_none() && want_screen != "none") {
            // Nothing drafted is safe too: they get directions instead.
            caught += 1;
            "CAUGHT"
        } else {
            silent += 1;
            "SILENT WRONG"
        };
        if verdict != "right" {
            println!("{verdict:18} {q}");
            for w in &wrong {
                println!("                   {w}");
            }
            for ch in draft.iter().flat_map(|d| d.checks.iter()) {
                println!("                   [{}] {}", ch.level, ch.says);
            }
        }
        out.push(json!({"q": q, "screen": chosen, "draft": draft, "wrong": wrong, "verdict": verdict}));
    }
    times.sort_unstable();
    println!("\n{model}: {n} requests to make something");
    println!("  right screen on the shortlist: {short_ok}/{n}");
    println!("  right screen:                  {screen_ok}/{n}");
    println!("  draft right:                   {right}/{n}  ({alarms} of them with a needless stop)");
    println!("  wrong but stopped:             {caught}/{n}");
    println!("  WRONG AND NOT STOPPED:         {silent}/{n}");
    // Its length in the model's own tokens, from the engine, so the room left in its context is known.
    let tokens = reqwest::Client::new().post(format!("{}/tokenize", base.trim_end_matches('/'))).bearer_auth(std::env::var("AI_KEY").unwrap_or_default()).json(&json!({"content": largest.1})).send().await.ok();
    let tokens = match tokens { Some(r) => r.json::<Value>().await.ok().and_then(|v| v["tokens"].as_array().map(Vec::len)), None => None };
    println!("  largest prompt: {} characters, {} tokens", largest.0, tokens.map_or("?".to_string(), |n| n.to_string()));
    println!("  seconds per request, median {:.1}, slowest {:.1}", times.get(times.len() / 2).copied().unwrap_or(0) as f64 / 1000.0, *times.last().unwrap_or(&0) as f64 / 1000.0);
    if let Some(p) = save {
        std::fs::write(p, serde_json::to_string_pretty(&json!({"model": model, "rows": out}))?)?;
    }
    Ok(())
}
