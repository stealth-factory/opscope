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

use crate::parse::{parse_vercel_credits, TokenPass, VercelCredits};
use crate::shared::{
    account_tag, cached, kept, remember_refusal, secret, taken_at, Caches, LIVE_TTL,
};
use crate::{ago, Config, Palette};
use opscope_core as tc;

pub const KEY_ENV: &str = "AI_GATEWAY_API_KEY";
const URL: &str = "https://ai-gateway.vercel.sh/v1/credits";
const UNREADABLE: &str = "Could not read Vercel's credit response";

#[derive(Clone)]
pub struct Data {
    credits: Option<VercelCredits>,
    at: f64,
    why: String,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            credits: None,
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
    read_with(caches, cfg, shown, |key| {
        let auth = format!("Bearer {key}");
        tc::get_without_redirects(
            URL,
            &[("Authorization", &auth), ("Accept", "application/json")],
            15,
        )
    })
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
    Data { credits, at, why }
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
    let percent = match fraction {
        n if n > 0.0 && n < 0.01 => "<1".to_owned(),
        n if n > 0.99 && n < 1.0 => ">99".to_owned(),
        n => format!("{:.0}", n * 100.0),
    };
    let label = format!("   {percent}% left ");
    let room = w.saturating_sub(label.len() + 1);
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

#[cfg(test)]
fn tab(d: &Data, w: usize, p: &Palette) -> Vec<String> {
    tab_with_plots(d, w, p, &mut Vec::new())
}

pub fn tab_with_plots(d: &Data, w: usize, p: &Palette, plots: &mut Vec<tc::Plot>) -> Vec<String> {
    let mut rows = Vec::new();
    let mut line = |colour: &str, text: &str| {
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
    };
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
