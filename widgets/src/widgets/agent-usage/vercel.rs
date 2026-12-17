// opscope - small dependency-free terminal widgets
// Copyright (C) 2026 William Li
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

use crate::parse::{
    parse_vercel_credits, parse_vercel_page, parse_vercel_period, TokenPass, VercelCredits,
    VercelRequests,
};
use crate::shared::{
    account_tag, cached, kept, remember_refusal, secret, taken_at, Caches, LIVE_TTL,
};
use crate::{ago, Config, Palette};
use chrono::{DateTime, Local, Utc};
use opscope_core as tc;
use serde_json::{json, Value};

pub const KEY_ENV: &str = "AI_GATEWAY_API_KEY";
const URL: &str = "https://ai-gateway.vercel.sh/v1/credits";
const UNREADABLE: &str = "Could not read Vercel's credit response";

#[derive(Clone)]
pub struct Data {
    credits: Option<VercelCredits>,
    spend: Option<Result<Spend, String>>,
    at: f64,
    why: String,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            credits: None,
            spend: None,
            at: 0.0,
            why: "Waiting for Vercel credits".into(),
        }
    }
}

pub fn api_key(cfg: &Config) -> String {
    let key = cfg.vercel_api_key.trim();
    if !key.is_empty() {
        return key.to_owned();
    }
    let name = cfg.vercel_api_key_env.trim();
    std::env::var(if name.is_empty() { KEY_ENV } else { name })
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn failure(message: &str) -> String {
    // Never copy a server body or curl diagnostic into the shared store.
    let status = message
        .rsplit_once("error: ")
        .and_then(|(_, tail)| tail.split_whitespace().next())
        .and_then(|s| s.parse::<u16>().ok());
    match status {
        Some(401 | 403) => "Vercel refused the key · check the AI Gateway key in settings".into(),
        Some(429) => "Vercel received too many requests".into(),
        Some(code) => format!("Vercel: the server answered {code}"),
        None if message.contains("timed out") => "Vercel request timed out".into(),
        None => "Could not reach Vercel AI Gateway · check curl and the connection".into(),
    }
}

pub fn read(caches: &mut Caches, cfg: &Config, shown: bool) -> Data {
    let mut data = read_with(caches, cfg, shown, |key| {
        let auth = format!("Bearer {key}");
        tc::get_without_redirects(
            URL,
            &[("Authorization", &auth), ("Accept", "application/json")],
            15,
        )
    });
    let team = cfg.vercel_usage_team.trim();
    if let Some(credits) = &data.credits {
        if !team.is_empty() {
            data.spend = Some(read_spend(caches, team, cfg, credits));
        }
    }
    data
}

fn read_with(
    caches: &mut Caches,
    cfg: &Config,
    shown: bool,
    fetch: impl FnOnce(&str) -> Result<String, String>,
) -> Data {
    let unavailable = |why: &str| Data {
        why: why.to_owned(),
        ..Data::default()
    };
    if !shown {
        return unavailable("Vercel is excluded from this widget's agents");
    }
    let key = api_key(cfg);
    if key.is_empty() {
        return unavailable(
            "Press , to set vercel_api_key or use AI_GATEWAY_API_KEY (vercel_api_key_env)",
        );
    }
    if !key.bytes().all(|b| b.is_ascii_graphic()) {
        return unavailable("Enter the AI Gateway key without spaces or line breaks");
    }
    secret(caches, &key);
    let slot = format!("vercel:credits:{}", account_tag(&key));
    let mut why = String::new();
    let mut value = cached(caches, &slot, LIVE_TTL, || {
        match fetch(&key) {
            Ok(body) if parse_vercel_credits(&body).is_some() => {
                return Some(serde_json::json!({ "body": body }));
            }
            Ok(_) => why = UNREADABLE.into(),
            Err(message) => why = failure(&message),
        }
        None
    });
    remember_refusal(caches, &slot, &why);
    if let Some(reason) = value.as_ref().and_then(|v| v["why"].as_str()) {
        why = reason.to_owned();
    }
    let mut at = taken_at(caches, &slot);
    if let Some((last, stale)) = kept(caches, &slot, &why) {
        value = Some(last);
        at = stale.at;
    }
    let credits = value
        .as_ref()
        .and_then(|v| v["body"].as_str())
        .and_then(parse_vercel_credits);
    if credits.is_none() && why.is_empty() {
        why = "Waiting for Vercel credits".into();
    }
    Data {
        credits,
        at,
        why,
        spend: None,
    }
}

#[derive(Clone)]
struct Spend {
    team: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    through: DateTime<Utc>,
    models: Vec<(String, f64)>,
    total: f64,
}

const INCOMPLETE: &str = "Incomplete Vercel request logs · cycle spend unavailable";
const PERIOD: &str = "Vercel did not return a current billing cycle within the 32-day log window";

fn collect_spend(
    team: &str,
    mut run: impl FnMut(&[&str]) -> Result<String, &'static str>,
) -> Result<Value, &'static str> {
    let billing = run(&["vercel", "billing", "usage", "--scope", team, "--json"])?;
    let through = Utc::now().timestamp_millis();
    let (start, end) = parse_vercel_period(&billing, through).ok_or(PERIOD)?;
    let iso = |ms| {
        DateTime::<Utc>::from_timestamp_millis(ms)
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .ok_or(PERIOD)
    };
    let (since, until) = (iso(start)?, iso(through)?);
    let mut requests = VercelRequests::default();
    let mut cursors = std::collections::HashSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut args = vec![
            "vercel",
            "ai-gateway",
            "requests",
            "list",
            "--scope",
            team,
            "--json",
            "--limit",
            "1000",
        ];
        if let Some(token) = &cursor {
            args.extend(["--next", token]);
        } else {
            args.extend(["--since", &since, "--until", &until]);
        }
        let page = run(&args)?;
        cursor = parse_vercel_page(&page, start, through, &mut requests).map_err(|_| INCOMPLETE)?;
        match &cursor {
            None => break,
            Some(token) if !cursors.insert(token.clone()) => return Err(INCOMPLETE),
            _ => {}
        }
    }
    // Shared readings must never contain request IDs, CLI output or cursors.
    Ok(json!({"start":start, "end":end, "through":through, "models": requests.models}))
}

fn read_spend(
    caches: &mut Caches,
    team: &str,
    cfg: &Config,
    credits: &VercelCredits,
) -> Result<Spend, String> {
    if !team.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !team
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("Set vercel_usage_team to the Gateway team's slug or ID".into());
    }
    let slot = format!(
        "vercel:spend:{}:{}",
        account_tag(team),
        account_tag(&api_key(cfg))
    );
    let value = cached(caches, &slot, 600.0, || {
        let started = std::time::Instant::now();
        let result = collect_spend(team, |args| {
            let remaining = 30u64.saturating_sub(started.elapsed().as_secs());
            if remaining == 0 {
                return Err(INCOMPLETE);
            }
            let output = tc::run_full(args, remaining)
                .map_err(|_| "Vercel CLI unavailable or timed out · check vercel on PATH")?;
            if !output.status.success() {
                return Err(
                    "Vercel CLI could not read spend · check CLI version, login and team access",
                );
            }
            String::from_utf8(output.stdout).map_err(|_| INCOMPLETE)
        });
        Some(result.unwrap_or_else(|why| json!({"why":why})))
    })
    .ok_or(INCOMPLETE)?;
    spend_from_reading(&value, team, credits)
}

fn spend_from_reading(value: &Value, team: &str, credits: &VercelCredits) -> Result<Spend, String> {
    if let Some(why) = value["why"].as_str() {
        return Err(why.into());
    }
    let time = |key: &str| {
        value[key]
            .as_i64()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .ok_or(INCOMPLETE)
    };
    let (start, end, through) = (time("start")?, time("end")?, time("through")?);
    if !(start..end).contains(&through) || end <= Utc::now() {
        return Err("Billing cycle changed · refresh for current spend".into());
    }
    if let TokenPass::Active { resets_at, .. } = &credits.pass {
        if (end.timestamp() - resets_at.timestamp()).abs() > 1 {
            return Err(
                "CLI billing cycle differs from Token Pass · check vercel_usage_team and refresh"
                    .into(),
            );
        }
    }
    let mut models: Vec<_> = value["models"]
        .as_object()
        .ok_or(INCOMPLETE)?
        .iter()
        .map(|(model, cost)| {
            cost.as_f64()
                .filter(|n| *n > 0.0)
                .map(|n| (model.clone(), n))
        })
        .collect::<Option<_>>()
        .ok_or(INCOMPLETE)?;
    models.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total = models.iter().fold(0.0, |sum, row| sum + row.1);
    if !total.is_finite() {
        return Err(INCOMPLETE.into());
    }
    Ok(Spend {
        team: team.to_owned(),
        start,
        end,
        through,
        models,
        total,
    })
}

fn usd(amount: &str) -> String {
    let (sign, amount) = match amount.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", amount),
    };
    let (whole, fraction) = amount.split_once('.').unwrap_or((amount, ""));
    format!("{sign}${whole}.{:0<2}", fraction.trim_end_matches('0'))
}

fn available(amount: &Option<String>) -> String {
    amount
        .as_deref()
        .map(usd)
        .unwrap_or_else(|| "unavailable".into())
}

fn reset_passed(credits: &VercelCredits) -> bool {
    matches!(&credits.pass, TokenPass::Active { resets_at, .. } if *resets_at <= chrono::Utc::now())
}

pub fn summary(d: &Data) -> (String, bool) {
    let Some(credits) = &d.credits else {
        return (d.why.clone(), true);
    };
    let mut note = format!("Team balance {}", usd(&credits.balance));
    if reset_passed(credits) {
        note.push_str(" · Token Pass awaiting refresh");
    } else if let TokenPass::Active {
        remaining,
        resets_at,
        ..
    } = &credits.pass
    {
        note.push_str(&format!(
            " · Token Pass left {} · resets {}",
            available(remaining),
            resets_at.with_timezone(&chrono::Local).format("%Y-%m-%d")
        ));
    }
    if !d.why.is_empty() {
        note = format!("Cached {} ago · {} · {note}", ago(d.at), d.why);
    }
    (note, !d.why.is_empty())
}

// Remaining includes every active credit. It can exceed this cycle's grant,
// and the difference between the two amounts is never a spend reading.
pub fn push_meter(
    rows: &mut Vec<String>,
    plots: &mut Vec<tc::Plot>,
    d: &Data,
    w: usize,
    p: &Palette,
) {
    let Some(c) = &d.credits else { return };
    let TokenPass::Active {
        granted: Some(grant),
        remaining: Some(left),
        ..
    } = &c.pass
    else {
        return;
    };
    let (Ok(grant), Ok(left)) = (grant.parse::<f64>(), left.parse::<f64>()) else {
        return;
    };
    if reset_passed(c) || !grant.is_finite() || grant <= 0.0 || left > grant {
        return;
    }
    let fraction = left / grant;
    let label = format!("   {}% left ", percent(fraction));
    push_bar(rows, plots, label, fraction, w, p);
}

fn percent(fraction: f64) -> String {
    match fraction {
        n if n > 0.0 && n < 0.01 => "<1".to_owned(),
        n if n > 0.99 && n < 1.0 => ">99".to_owned(),
        n => format!("{:.0}", n * 100.0),
    }
}

fn push_bar(
    rows: &mut Vec<String>,
    plots: &mut Vec<tc::Plot>,
    label: String,
    fraction: f64,
    w: usize,
    p: &Palette,
) {
    let room = w.saturating_sub(tc::display_width(&label) + 1);
    if room < 3 {
        return;
    }
    let mut line = vec![(p.txt.clone(), label)];
    line.extend(crate::paced_bar_with_plot(
        plots,
        rows.len(),
        &line,
        fraction,
        None,
        room,
        crate::agent_hue("vercel"),
        p,
    ));
    let refs: Vec<_> = line.iter().map(|(c, t)| (c.as_str(), t.clone())).collect();
    rows.push(tc::seg(&refs, w - 1));
}

fn push_line(rows: &mut Vec<String>, w: usize, colour: &str, text: &str) {
    let width = w.saturating_sub(3).max(1);
    let parts = if tc::display_width(text) <= width {
        vec![text.to_owned()]
    } else {
        tc::wrap_words(text, width)
    };
    for part in parts {
        rows.push(tc::seg(
            &[(colour, format!("  {part}"))],
            w.saturating_sub(1),
        ));
    }
}

fn billed(n: f64) -> String {
    if n > 0.0 && n < 0.01 {
        "<$0.01".into()
    } else {
        format!("${n:.2}")
    }
}

fn push_spend(
    rows: &mut Vec<String>,
    plots: &mut Vec<tc::Plot>,
    result: &Result<Spend, String>,
    w: usize,
    p: &Palette,
) {
    rows.push(String::new());
    push_line(rows, w, &p.lbl, "CURRENT BILLING CYCLE");
    let spend = match result {
        Err(why) => return push_line(rows, w, &p.warn, why),
        Ok(s) if s.end <= Utc::now() => {
            return push_line(rows, w, &p.warn, "Billing cycle changed · awaiting refresh")
        }
        Ok(s) => s,
    };
    let date = |t: DateTime<Utc>| t.with_timezone(&Local).format("%Y-%m-%d").to_string();
    push_line(
        rows,
        w,
        &p.dim,
        &format!(
            "{} · {} to {}",
            spend.team,
            date(spend.start),
            date(spend.end)
        ),
    );
    push_line(
        rows,
        w,
        &p.dim,
        &format!(
            "Requests through {}",
            spend
                .through
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M %:z")
        ),
    );
    push_line(
        rows,
        w,
        &p.txt,
        &format!("Total spend     {}", billed(spend.total)),
    );
    if spend.models.is_empty() {
        return;
    }
    push_line(rows, w, &p.lbl, "MODEL · SHARE OF SPEND");
    let widest = spend
        .models
        .iter()
        .map(|(model, _)| tc::display_width(model))
        .max()
        .unwrap_or(0);
    for (model, cost) in &spend.models {
        let share = cost / spend.total;
        let amount = format!("{:>8}  {:>3}% ", billed(*cost), percent(share));
        let name = format!("{model}{}", " ".repeat(widest - tc::display_width(model)));
        let mut label = format!("  {name}  {amount}");
        if tc::display_width(&label) + 9 > w {
            push_line(rows, w, &p.txt, model);
            label = format!("  {amount}");
        }
        if tc::display_width(&label) + 4 <= w {
            push_bar(rows, plots, label, share, w, p);
        } else {
            push_line(rows, w, &p.txt, amount.trim());
        }
    }
}

#[cfg(test)]
fn tab(d: &Data, w: usize, p: &Palette) -> Vec<String> {
    tab_with_plots(d, w, p, &mut Vec::new())
}

pub fn tab_with_plots(d: &Data, w: usize, p: &Palette, plots: &mut Vec<tc::Plot>) -> Vec<String> {
    let mut rows = Vec::new();
    let mut line = |colour: &str, text: &str| push_line(&mut rows, w, colour, text);
    line(&p.lbl, "VERCEL AI GATEWAY · TEAM");
    if !d.why.is_empty() {
        line(&p.warn, &d.why);
    }
    if let Some(c) = &d.credits {
        let source = if d.why.is_empty() {
            "Read"
        } else {
            "Last good reading"
        };
        line(&p.dim, &format!("{source} {} ago", ago(d.at)));
        line(&p.txt, &format!("Balance         {}", usd(&c.balance)));
        line(&p.txt, &format!("Lifetime spend  {}", usd(&c.total_used)));
        match &c.pass {
            TokenPass::Unreported => line(&p.dim, "Token Pass not reported"),
            TokenPass::Inactive => line(&p.dim, "No active Token Pass"),
            TokenPass::Active { .. } if reset_passed(c) => {
                line(
                    &p.warn,
                    "Token Pass reset time passed · waiting for the next reading",
                );
            }
            TokenPass::Active {
                granted,
                remaining,
                resets_at,
            } => {
                line(&p.lbl, "TOKEN PASS");
                line(&p.txt, &format!("Remaining       {}", available(remaining)));
                line(&p.txt, &format!("Cycle grant     {}", available(granted)));
                line(
                    &p.txt,
                    &format!(
                        "Resets          {}",
                        resets_at
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M %:z")
                    ),
                );
                push_meter(&mut rows, plots, d, w, p);
            }
        }
    }
    if let Some(spend) = &d.spend {
        push_spend(&mut rows, plots, spend, w, p);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config_from, palette};
    use serde_json::json;

    fn config() -> Config {
        config_from(
            &json!({"vercel_api_key":"fixture", "vercel_api_key_env":"PATH"}),
            false,
        )
    }

    fn credits() -> serde_json::Value {
        json!({
            "balance":"-0.001", "total_used":"135.6",
            "token_pass":{"granted":"15","remaining":"21.04","resets_at":"2099-12-01T00:00:00.000Z"}
        })
    }

    #[test]
    fn spend_uses_every_page_and_only_billed_cost() {
        let now = Utc::now();
        let start = now - chrono::Duration::days(7);
        let end = now + chrono::Duration::days(23);
        let period = json!({"period":{"from":start.to_rfc3339(),"to":end.to_rfc3339()}});
        let row = |id: &str, model: &str, cost: f64| {
            json!({
                "generationId":id,"timestamp":start.to_rfc3339(), "aiModel":model,
                "cost":999, "billedCost":cost, "keyId":"private-key-id"
            })
        };
        let mut calls = 0;
        let reading = collect_spend("demo", |args| {
            calls += 1;
            assert!(args.windows(2).any(|w| w == ["--scope","demo"]));
            assert!(args.contains(&"--json"));
            if calls == 1 {
                assert!(args.starts_with(&["vercel","billing","usage"]));
                return Ok(period.to_string());
            }
            assert!(args.starts_with(&["vercel","ai-gateway","requests","list"]));
            if calls == 2 {
                assert!(args.contains(&"--since") && args.contains(&"--until"));
                return Ok(json!({"requests":[row("req1","provider/a",12.0),row("req2","provider/b",18.0)],
                                  "pagination":{"next":"cursor_1"}}).to_string());
            }
            assert!(args.ends_with(&["--next","cursor_1"]));
            assert!(!args.contains(&"--since"));
            Ok(json!({"requests":[row("req3","provider/a",18.0),row("req4","provider/c",12.0),row("req5","free",0.0)],
                       "pagination":{"next":null}}).to_string())
        }).unwrap();
        assert_eq!(calls, 3);
        for private in ["req1", "private-key-id", "cursor_1"] {
            assert!(!reading.to_string().contains(private));
        }
        let mut body = credits();
        body["token_pass"]["resets_at"] = json!(end.to_rfc3339());
        let c = parse_vercel_credits(&body.to_string()).unwrap();
        let spend = spend_from_reading(&reading, "demo", &c).unwrap();
        assert_eq!(spend.total, 60.0);
        assert_eq!(
            spend.models,
            [
                ("provider/a".into(), 30.0),
                ("provider/b".into(), 18.0),
                ("provider/c".into(), 12.0)
            ]
        );
        let data = Data {
            credits: Some(c),
            spend: Some(Ok(spend)),
            why: String::new(),
            ..Data::default()
        };
        for width in 12..=110 {
            let mut plots = vec![];
            let rows = tab_with_plots(&data, width, &palette(), &mut plots);
            assert!(rows.iter().all(|row| tc::display_width(row) < width));
            let text = rows.join(" ");
            assert!(text.contains("$60.00") && text.contains("$30.00"));
            if width >= 30 {
                assert_eq!(plots.len(), 3);
                for (plot, share) in plots.iter().zip(["50%", "30%", "20%"]) {
                    assert!(rows[plot.y].contains(share));
                }
            }
        }
    }

    #[test]
    fn an_incomplete_log_never_becomes_a_total() {
        let now = Utc::now();
        let period = json!({"period":{"from":(now - chrono::Duration::days(1)).to_rfc3339(),
            "to":(now + chrono::Duration::days(1)).to_rfc3339()}});
        let request = json!({"timestamp":now.to_rfc3339(),"generationId":"first","aiModel":"provider/a","billedCost":1.0});
        let page = json!({"requests":[request],"pagination":{"next":"cursor"}});
        let mut repeated_cursor = page.clone();
        repeated_cursor["requests"][0]["generationId"] = json!("second");
        for last in [
            Err("CLI failed"),
            Ok(page.to_string()),
            Ok(repeated_cursor.to_string()),
            Ok(json!({"requests":[]}).to_string()),
            Ok(json!({"requests":[{"cost":2}],"pagination":{"next":null}}).to_string()),
        ] {
            let mut responses = [Ok(period.to_string()), Ok(page.to_string()), last].into_iter();
            let result = collect_spend("demo", |_| responses.next().unwrap());
            assert!(result.is_err());
        }
        let data = Data {
            spend: Some(Err(INCOMPLETE.into())),
            ..Data::default()
        };
        let text = tab(&data, 90, &palette()).join(" ");
        assert!(text.contains(INCOMPLETE) && !text.contains("Total spend"));
    }

    #[test]
    fn zero_and_unknown_cycle_spend_are_distinct() {
        let now = Utc::now().timestamp_millis();
        let value = json!({"start":now-1000,"end":now+60000,"through":now,"models":{}});
        let mut credits = parse_vercel_credits(&credits().to_string()).unwrap();
        assert!(spend_from_reading(&value, "demo", &credits).is_err());
        credits.pass = TokenPass::Inactive;
        let spend = spend_from_reading(&value, "demo", &credits).unwrap();
        let mut data = Data {
            spend: Some(Ok(spend)),
            ..Data::default()
        };
        let text = tab(&data, 80, &palette()).join(" ");
        assert!(text.contains("$0.00") && !text.contains("SHARE OF SPEND"));
        data.spend.as_mut().unwrap().as_mut().unwrap().end = Utc::now();
        let text = tab(&data, 80, &palette()).join(" ");
        assert!(!text.contains("$0.00") && text.contains("awaiting refresh"));
        assert_eq!(billed(0.00001), "<$0.01");
        assert!(parse_vercel_period(
            r#"{"period":{"from":"2026-01-01T00:00:00Z","to":"2026-12-01T00:00:00Z"}}"#,
            1768000000000
        )
        .is_none());
    }

    #[test]
    fn keys_are_opt_in_and_never_cross_cache_slots() {
        let mut cfg = config();
        let mut caches = Caches::default();
        read_with(&mut caches, &cfg, false, |_| panic!("excluded"));
        assert!(caches.touched.is_empty());
        let first = read_with(&mut caches, &cfg, true, |key| {
            assert_eq!(key, "fixture");
            Ok(credits().to_string())
        });
        assert!(first.credits.is_some());
        let held = read_with(&mut caches, &cfg, true, |_| panic!("already held"));
        assert_eq!(summary(&held), summary(&first));
        assert!(caches.touched.iter().all(|slot| !slot.contains("fixture")));
        cfg.vercel_api_key = "second".into();
        let failed = read_with(&mut caches, &cfg, true, |_| Err("error: 403 second".into()));
        assert!(failed.credits.is_none());
        assert!(failed.why.contains("refused"));
        assert!(!failed.why.contains("second"));
        cfg.vercel_api_key = "bad\nheader".into();
        read_with(&mut caches, &cfg, true, |_| panic!("unsafe header"));
        cfg.vercel_api_key.clear();
        cfg.vercel_api_key_env = "OPSCOPE_TEST_UNSET_GATEWAY_KEY".into();
        let missing = read_with(&mut caches, &cfg, true, |_| panic!("missing key"));
        assert!(missing.why.contains("vercel_api_key"));
    }

    #[test]
    fn the_selected_team_reaches_both_the_overview_and_the_vercel_tab() {
        let mut cfg = config();
        let found = crate::detect_agents(&cfg);
        assert!(crate::chosen_agents(&found, &cfg)
            .iter()
            .any(|n| n == "vercel"));
        cfg.agents = vec!["vercel".into()];
        let tabs = crate::visible_agents(&found, &cfg);
        assert_eq!(tabs, ["+", "vercel"]);
        let mut state = crate::vendors::State::default();
        state.vercel = read_with(&mut Caches::default(), &cfg, true, |_| {
            Ok(credits().to_string())
        });
        for name in &tabs {
            let rows = crate::vendors::tab_body(name, &state, 60, 12, &cfg, &palette(), &tabs);
            let text = rows.join(" ");
            assert!(
                text.contains("VERCEL") && text.contains("$21.04") && text.contains("-$0.001"),
                "{text}"
            );
        }
        cfg.exclude_agents = vec!["vercel".into()];
        assert!(crate::chosen_agents(&found, &cfg).is_empty());
    }

    #[test]
    fn pass_meter_shows_credit_left_in_both_views() {
        let mut cfg = config();
        cfg.agents = vec!["vercel".into()];
        let tabs = crate::visible_agents(&crate::detect_agents(&cfg), &cfg);
        let mut state = crate::vendors::State::default();
        let mut body = credits();
        body["token_pass"]["remaining"] = json!("3.75");
        state.vercel = read_with(&mut Caches::default(), &cfg, true, |_| Ok(body.to_string()));
        for name in &tabs {
            for width in 12..=100 {
                let mut plots = Vec::new();
                let rows = crate::vendors::tab_body_with_plots(
                    name,
                    &state,
                    width,
                    12,
                    &cfg,
                    &palette(),
                    &tabs,
                    &mut plots,
                );
                assert!(rows.iter().all(|row| tc::display_width(row) < width));
                if width >= 20 {
                    assert_eq!(plots.len(), 1);
                    assert!(rows[plots[0].y].contains("25% left"));
                }
            }
        }
    }

    #[test]
    fn pass_meter_distinguishes_empty_full_and_unknown() {
        let mut body = credits();
        for (grant, left, label) in [
            (json!("15"), json!("0"), Some("0% left")),
            (json!("15"), json!("0.01"), Some("<1% left")),
            (json!("15"), json!("14.99"), Some(">99% left")),
            (json!("15"), json!("15"), Some("100% left")),
            (json!("15"), json!("21"), None),
            (json!("0"), json!("0"), None),
            (json!(null), json!("1"), None),
            (json!("15"), json!(null), None),
        ] {
            body["token_pass"]["granted"] = grant;
            body["token_pass"]["remaining"] = left;
            let d = read_with(&mut Caches::default(), &config(), true, |_| {
                Ok(body.to_string())
            });
            let mut plots = Vec::new();
            let text = tab_with_plots(&d, 80, &palette(), &mut plots).join(" ");
            assert_eq!(plots.len(), usize::from(label.is_some()));
            if let Some(label) = label {
                assert!(text.contains(label), "{text}");
            }
        }
    }

    #[test]
    fn team_and_pass_are_independent_and_all_rows_fit() {
        let mut caches = Caches::default();
        let d = read_with(&mut caches, &config(), true, |_| Ok(credits().to_string()));
        let p = palette();
        let wide = tab(&d, 80, &p).join("\n");
        for reading in ["-$0.001", "$135.60", "$21.04", "$15.00", "Resets", "2099"] {
            assert!(wide.contains(reading), "{wide}");
        }
        assert!(!wide.contains('%'));
        let (note, warn) = summary(&d);
        assert!(!warn);
        assert!(note.starts_with("Team balance -$0.001 · Token Pass left $21.04 · resets 2099-"));
        for width in 12..=120 {
            let rows = tab(&d, width, &p);
            assert!(rows.iter().all(|row| tc::display_width(row) < width));
            assert!(rows.join(" ").contains("$21.04"));
        }
    }

    #[test]
    fn missing_credit_is_not_zero_and_last_cycles_credit_is_never_current() {
        let mut body = credits();
        body["token_pass"]["granted"] = json!(null);
        body["token_pass"]["remaining"] = json!("0");
        let draw = |body: &serde_json::Value| {
            read_with(&mut Caches::default(), &config(), true, |_| {
                Ok(body.to_string())
            })
        };
        let d = draw(&body);
        assert!(summary(&d).0.contains("Token Pass left $0.00"));
        assert!(tab(&d, 80, &palette()).join(" ").contains("unavailable"));
        body["token_pass"]["remaining"] = json!(null);
        assert!(summary(&draw(&body)).0.contains("left unavailable"));
        body["token_pass"]["remaining"] = json!("5");
        body["token_pass"]["resets_at"] = json!("2001-01-01T00:00:00Z");
        let d = draw(&body);
        assert!(summary(&d).0.contains("awaiting refresh"));
        assert!(!tab(&d, 80, &palette()).join(" ").contains("$5.00"));
    }

    #[test]
    fn failures_keep_only_recent_transient_readings_and_hide_raw_diagnostics() {
        let mut caches = Caches::default();
        let cfg = config();
        read_with(&mut caches, &cfg, true, |_| Ok(credits().to_string()));
        caches.readings.live.clear();
        let stale = read_with(
            &mut caches,
            &cfg,
            true,
            |_| Err("error: 503 private".into()),
        );
        let (note, warn) = summary(&stale);
        assert!(
            warn && note.contains("Cached") && note.contains("503") && !note.contains("private")
        );
        caches.readings.live.clear();
        let invalid = read_with(&mut caches, &cfg, true, |_| Ok("private".into()));
        assert_eq!(invalid.why, UNREADABLE);
        assert!(invalid.credits.is_none());
        assert!(!failure("private").contains("private"));
    }
}
