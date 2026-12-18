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

//! Parsers for bodies the vendors send. Always compiled, whatever the host.

use crate::iso_epoch;

pub fn parse_vercel_period(text: &str, now_ms: i64) -> Option<(i64, i64)> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let bound = |field: &str| {
        chrono::DateTime::parse_from_rfc3339(body["period"][field].as_str()?)
            .ok().map(|t| t.timestamp_millis())
    };
    let (start, end) = (bound("from")?, bound("to")?);
    // A rolling lookback (e.g. Hobby) ends at query time. It is not a cycle.
    (start < now_ms && now_ms < end && end - start <= 32 * 86_400_000).then_some((start, end))
}

#[derive(Default)]
pub struct VercelRequests {
    seen: std::collections::HashSet<String>,
    pub models: std::collections::BTreeMap<String, f64>,
}

/// Only a complete traversal can publish these sums. Drop the accumulator on
/// any bad page, including a missing pagination field or repeated generation.
pub fn parse_vercel_page(
    text: &str,
    start: i64,
    through: i64,
    requests: &mut VercelRequests,
) -> Result<Option<String>, ()> {
    let page: serde_json::Value = serde_json::from_str(text).map_err(|_| ())?;
    if page.get("error").is_some() || page.get("warnings").is_some() {
        return Err(());
    }
    let rows = page["requests"].as_array().ok_or(())?;
    for row in rows {
        let at = chrono::DateTime::parse_from_rfc3339(row["timestamp"].as_str().ok_or(())?)
            .map_err(|_| ())?.timestamp_millis();
        let id = row["generationId"].as_str().ok_or(())?;
        if !(start..=through).contains(&at) || id.is_empty() || !requests.seen.insert(id.into()) {
            return Err(());
        }
        let cost = row["billedCost"].as_f64().ok_or(())?;
        if cost < 0.0 || !cost.is_finite() {
            return Err(());
        }
        if cost > 0.0 {
            let model = row["aiModel"].as_str().ok_or(())?;
            if model.trim().is_empty() || model.chars().any(char::is_control) {
                return Err(());
            }
            *requests.models.entry(model.to_owned()).or_default() += cost;
        }
    }
    match page["pagination"].get("next") {
        Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(token)) if !rows.is_empty() && !token.is_empty()
            && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
            Ok(Some(token.clone())),
        _ => Err(()),
    }
}

#[derive(Clone, Debug)]
pub struct VercelCredits {
    pub balance: String,
    pub total_used: String,
    pub pass: TokenPass,
}

#[derive(Clone, Debug)]
pub enum TokenPass {
    Inactive,
    Unreported,
    Active {
        granted: Option<String>,
        remaining: Option<String>,
        resets_at: chrono::DateTime<chrono::FixedOffset>,
    },
}

/// Keep Vercel's decimal precision, including balances smaller than a cent.
pub fn parse_vercel_credits(text: &str) -> Option<VercelCredits> {
    fn amount(value: &serde_json::Value, signed: bool) -> Option<String> {
        let raw = value.as_str()?;
        let unsigned = if signed { raw.strip_prefix('-').unwrap_or(raw) } else { raw };
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let valid = match unsigned.split_once('.') {
            Some((units, fraction)) => digits(units) && digits(fraction),
            None => digits(unsigned),
        };
        valid.then(|| raw.to_owned())
    }
    fn nullable(value: &serde_json::Value) -> Option<Option<String>> {
        if value.is_null() { Some(None) } else { amount(value, false).map(Some) }
    }

    let data: serde_json::Value = serde_json::from_str(text).ok()?;
    let pass = match data.get("token_pass") {
        None => TokenPass::Unreported,
        Some(serde_json::Value::Null) => TokenPass::Inactive,
        Some(pass) => TokenPass::Active {
            granted: nullable(pass.get("granted")?)?,
            remaining: nullable(pass.get("remaining")?)?,
            resets_at: chrono::DateTime::parse_from_rfc3339(pass.get("resets_at")?.as_str()?).ok()?,
        },
    };
    Some(VercelCredits {
        balance: amount(&data["balance"], true)?,
        total_used: amount(&data["total_used"], false)?,
        pass,
    })
}

/// Derive the dashboard cookie from the same Cursor token used for quota.
/// Decoding only selects the subject; Cursor validates the token on receipt.
pub fn parse_cursor_cookie(token: &str, now: f64) -> Option<String> {
    use base64::Engine;
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    let parts: Vec<_> = token.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|s| s.is_empty()) {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .ok()?;
    let payload: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if payload["exp"].as_f64()? <= now + 60.0 {
        return None;
    }
    let user = payload["sub"]
        .as_str()?
        .split('|')
        .rfind(|s| !s.is_empty())?;
    if !user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    Some(format!("WorkosCursorSessionToken={user}%3A%3A{token}"))
}

/// The most resets one inventory is believed to hold.
///
/// Every reset is drawn as its own row, and Claude states a grant's resets
/// as a count, so a count is turned into that many rows. A count past this
/// is not an inventory any account holds; it makes the body unusable
/// rather than a pane of a million rows or an allocation sized by the JSON.
pub const MOST_RESETS: u64 = 1000;

/// Claude's optional `cedar_ember` usage block, as one entry per reset.
///
/// A grant holds `resets_left` resets and its `ends_at` applies to every
/// one of them, so a grant of two is two entries with the same expiry:
/// nothing is merged. Each entry is named by `claude_reset_kind`: known
/// types in this widget's words, any other type as Claude sent it. The grant's `label` is a
/// sentence of marketing copy rather than a kind and is not kept, nor are
/// grant identifiers.
///
/// Wire fields verified against Claude Code 2.1.296's grant schema.
/// Unknown/ineligible blocks are absent, not a guessed empty inventory.
/// Recheck dates at render time so cached offers cannot outlive their expiry.
pub fn parse_claude_resets(text: &str, now: f64) -> Option<ResetBank> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let block = body.get("cedar_ember")?.as_object()?;
    if !block.get("eligible")?.as_bool()? {
        return None;
    }
    let grants = block.get("grants")?.as_array()?;
    let mut listed = Vec::new();
    let mut left = 0u64;
    for grant in grants {
        let grant = grant.as_object()?;
        if grant.get("usable_now").and_then(|v| v.as_bool()) != Some(true)
            || grant.get("paused").and_then(|v| v.as_bool()) == Some(true)
        {
            continue;
        }
        let count = whole_count(grant.get("resets_left")?)?;
        if count == 0 {
            continue;
        }
        let expiry = grant.get("ends_at").and_then(|v| v.as_str()).and_then(iso_epoch);
        let start = grant.get("starts_at").and_then(|v| v.as_str()).and_then(iso_epoch);
        if expiry.is_some_and(|at| at <= now) || start.is_some_and(|at| at > now) {
            continue;
        }
        left = left.checked_add(count).filter(|n| *n <= MOST_RESETS)?;
        let title = claude_reset_kind(grant);
        for _ in 0..count {
            listed.push(ResetCredit { title: title.clone(), expiry });
        }
    }
    soonest_first(&mut listed);
    Some(ResetBank { left, credits: listed })
}

/// What a Claude reset grant gives back: the server's own `type`, reworded
/// only where this widget knows what the type means.
///
/// `gives_back_weekly` comes first: a Fable reset is sent as `type: "full"`
/// and returns only what Fable used of the weekly limit, so reading `type`
/// alone named it a full reset. Claude Code 2.1.321 checks that flag before
/// the type, and so does this. `full` keeps Codex's wording. Any other type
/// is shown exactly as Claude sent it, controls stripped, so a kind Claude
/// adds later is visible on the day it arrives rather than an unnamed row.
/// No type at all is no name; nothing is derived from `clears`.
pub fn claude_reset_kind(grant: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    if grant.get("gives_back_weekly").and_then(|v| v.as_bool()) == Some(true) {
        return Some("Fable reset".into());
    }
    match grant.get("type").and_then(|v| v.as_str())? {
        "full" => Some("Full reset".into()),
        "session" => Some("5-hour reset".into()),
        "weekly" => Some("Weekly reset".into()),
        other => readable(other),
    }
}

/// The name to show for a Claude plan, or `None` when these ids are not in
/// the table.
///
/// Checked 31 Oct 2026, the day after the rename. Claude Code 2.1.314 still
/// has no id named ultra. The $200 plan is `max` plus a tier ending
/// `_max_20x` (today `default_claude_max_20x`), and the $100 plan is `max`
/// plus a tier ending `_max_5x`. `pro` is Pro. A value that names ultra —
/// the plan or the tier equal to `ultra`, or a tier containing `_ultra` —
/// is Ultra too, so a later id still reads as that plan. `ultra_effort` is
/// an effort mode, not a plan, and does not match.
///
/// Anything else returns `None`. The caller shows the server's string
/// unchanged. A tier of `max` alone is not enough: the 5x and 20x plans
/// share that plan id, and guessing one of them would name the wrong one.
pub fn parse_claude_plan(plan: &str, tier: &str) -> Option<&'static str> {
    if plan == "ultra" || tier == "ultra" || tier.contains("_ultra") {
        return Some("Ultra");
    }
    match plan {
        "pro" => Some("Pro"),
        "max" if tier.ends_with("_max_20x") => Some("Ultra"),
        "max" if tier.ends_with("_max_5x") => Some("Max"),
        _ => None,
    }
}

/// Soonest expiry first, and a reset with no readable expiry after every
/// dated one. The sort is stable, so equal instants keep the order the
/// inventory gave them.
fn soonest_first(credits: &mut [ResetCredit]) {
    credits.sort_by(|a, b| match (a.expiry, b.expiry) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

/// One reset still usable on an account, Codex or Claude.
///
/// `title` is the credit's own `title`. Absent, blank, or not a string is
/// no title, and nothing is put in its place. `expiry` is `expires_at`.
/// `None` means that date could not be read.
#[derive(Clone, Debug, PartialEq)]
pub struct ResetCredit {
    pub title: Option<String>,
    pub expiry: Option<f64>,
}

/// Reset credits still usable on an account, Codex or Claude.
///
/// `left` is a count the body supports, and `credits` is one entry per
/// reset in it, soonest first with undated entries last, so `left` is
/// always `credits.len()`. A count the server stated without listing the
/// resets is that many entries with no expiry: each is still a reset, and
/// none of them is given a date.
#[derive(Clone, Debug, PartialEq)]
pub struct ResetBank {
    pub left: u64,
    pub credits: Vec<ResetCredit>,
}

/// Codex `GET /wham/rate-limit-reset-credits`.
///
/// The body is a `credits` list plus `available_count`, or a count with no
/// list. A count that arrived on some other payload is not this body.
///
/// A credit is still in the bank when its status is `available` and its
/// expiry is either unreadable or still ahead of `now`. A spent credit, an
/// unknown status, or a credit already past its expiry is not part of
/// `left`. `now` is an argument so the same body parses the same way in a
/// test as on the pane.
///
/// An `expires_at` that is missing, null, or not a time stays in the bank
/// with no date. A credit that is not an object cannot be classified, so
/// the server's `available_count` is used on its own, with no dates, and
/// only when it is a non-negative whole number. A negative count makes the
/// body unusable.
pub fn parse_codex_reset_credits(text: &str, now: f64) -> Option<ResetBank> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = body.as_object()?;
    // Missing or null is not a count, so a readable list can supply one.
    // A number that is negative or not whole rejects the body: that count
    // cannot sit beside the list, and it is not replaced with one.
    let reported = match obj.get("available_count") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(whole_count(value)?),
    };
    // Null is a count with no list, same as the key being absent. An
    // unreadable list falls through to the count alone below.
    let Some(credits) = obj.get("credits").filter(|value| !value.is_null()) else {
        return count_only(reported);
    };
    let Some(credits) = credits.as_array() else {
        return count_only(reported);
    };
    // An empty list published a count and no credits to classify. The
    // count is the bank. Zero, when that is the count, is a real empty bank.
    if credits.is_empty() {
        return count_only(Some(reported.unwrap_or(0)));
    }
    let mut listed = Vec::new();
    for credit in credits {
        let Some(credit) = credit.as_object() else {
            return count_only(reported);
        };
        if credit.get("status").and_then(|v| v.as_str()) != Some("available") {
            continue;
        }
        // Missing, null, a non-string, or a string that is not a time is
        // still this credit. The date is unknown. It is not dropped, and
        // it is not given an invented expiry.
        let expiry = match credit.get("expires_at") {
            Some(serde_json::Value::String(raw)) => iso_epoch(raw),
            _ => None,
        };
        if expiry.is_some_and(|at| at <= now) {
            continue;
        }
        listed.push(ResetCredit {
            title: credit_title(credit),
            expiry,
        });
    }
    soonest_first(&mut listed);
    // The list was readable, so the bank is the credits still in it. A
    // reported count that disagrees is not drawn beside them: the lines
    // under the number have to be that number.
    Some(ResetBank {
        left: listed.len() as u64,
        credits: listed,
    })
}

/// The credit's own title, or nothing. A blank or a non-string is not a title.
///
/// Control characters and terminal sequences are removed before the title
/// is kept. What remains is the readable text. A title that was only a
/// sequence is not a title.
fn credit_title(credit: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    readable(credit.get("title")?.as_str()?)
}

/// A server's string as readable text, or nothing when no text is left.
fn readable(raw: &str) -> Option<String> {
    let clean = strip_controls(raw);
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() { None } else { Some(clean) }
}

/// Drop terminal sequences and other controls, and keep the readable text.
///
/// A newline or tab is a space, so words on either side stay words. An
/// escape sequence is removed whole, parameters included, so `Full` plus a
/// colour sequence plus `reset` stays `Full reset`.
pub(crate) fn strip_controls(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\u{1b}' {
            i = skip_escape(&chars, i);
            continue;
        }
        if c == '\u{9b}' {
            i = skip_csi(&chars, i + 1);
            continue;
        }
        // C1 string introducers: DCS, SOS, OSC, PM, APC. Dropping only the
        // introducer would leave the payload in the title.
        if matches!(c, '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}') {
            i = skip_string_sequence(&chars, i + 1);
            continue;
        }
        if matches!(c, '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}') {
            out.push(' ');
            i += 1;
            continue;
        }
        if c.is_control() {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// `ESC` and the sequence it introduces. The index returned is the first
/// character that is not part of that sequence.
fn skip_escape(chars: &[char], i: usize) -> usize {
    let Some(next) = chars.get(i + 1).copied() else {
        return chars.len();
    };
    match next {
        '[' => skip_csi(chars, i + 2),
        ']' | 'P' | 'X' | '^' | '_' => skip_string_sequence(chars, i + 2),
        _ => i + 2,
    }
}

fn skip_csi(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() {
        let u = chars[i] as u32;
        if (0x20..=0x3F).contains(&u) {
            i += 1;
            continue;
        }
        if (0x40..=0x7E).contains(&u) {
            return i + 1;
        }
        return i;
    }
    chars.len()
}

/// OSC, DCS, and the other string sequences, through BEL or ST.
///
/// An `ESC` that starts a new sequence ends this one and is left for the
/// caller. An unclosed sequence runs to the end of the title.
fn skip_string_sequence(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() {
        if chars[i] == '\u{7}' || chars[i] == '\u{9c}' {
            return i + 1;
        }
        if chars[i] == '\u{1b}' {
            if chars.get(i + 1) == Some(&'\\') {
                return i + 2;
            }
            return i;
        }
        i += 1;
    }
    chars.len()
}

/// The count alone, once the list can no longer be trusted credit by credit
/// or was never sent: that many resets, none of them with a date.
fn count_only(reported: Option<u64>) -> Option<ResetBank> {
    let left = reported.filter(|n| *n <= MOST_RESETS)?;
    let undated = ResetCredit { title: None, expiry: None };
    Some(ResetBank {
        left,
        credits: vec![undated; left as usize],
    })
}

fn whole_count(value: &serde_json::Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    value.as_i64().filter(|n| *n >= 0).map(|n| n as u64)
}


/// One Notion AI allowance window, from `getCreditRateLimitStatus`.
///
/// Both numbers come from Notion; neither is assumed. `limit` has been 100
/// in every answer seen, which makes `used` look like a percentage, but a
/// window is kept only as a fraction of the limit it came with, so a
/// different limit keeps working.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotionWindow {
    pub used: f64,
    pub limit: f64,
    /// The rolling window's length in Notion's own form, `6h`. Empty on the
    /// billing-period window, which states an end instead.
    pub span: String,
    /// When the billing period ends, as epoch seconds.
    pub ends: Option<f64>,
}

impl NotionWindow {
    pub fn pct(&self) -> f64 {
        self.used / self.limit * 100.0
    }
}

/// `getCreditRateLimitStatus`: the Notion AI usage allowance for one member
/// of one workspace - a rolling window and the billing period.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotionAllowance {
    /// `within_limit`, `not_applicable`, or whatever Notion says next.
    pub status: String,
    pub rolling: Option<NotionWindow>,
    /// Seconds from when this was read until the rolling window resets.
    pub resets_in: Option<f64>,
    pub period: Option<NotionWindow>,
    /// `preview` before Notion began enforcing the allowance.
    pub enforcement: String,
}

impl NotionAllowance {
    /// A plan with no allowance: Free, Plus and personal workspaces.
    pub fn not_applicable(&self) -> bool {
        self.status.eq_ignore_ascii_case("not_applicable")
    }
}

/// `POST /api/v3/getCreditRateLimitStatus`.
///
/// None for a body with no window in it that is not a `not_applicable`.
/// Every field is optional, so an error envelope or a changed shape would
/// otherwise come through as an allowance with nothing used, which reads as
/// plenty of room on a workspace that may be at its cap.
pub fn parse_notion_allowance(text: &str) -> Option<NotionAllowance> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let window = |v: &serde_json::Value| -> Option<NotionWindow> {
        let (used, limit) = (v["used"].as_f64()?, v["limit"].as_f64()?);
        (limit > 0.0).then(|| NotionWindow {
            used,
            limit,
            // Drawn as the lane's label, so it may carry nothing the
            // terminal would act on.
            span: strip_controls(v["window"].as_str().unwrap_or_default()),
            ends: v["periodEndMs"].as_f64().filter(|ms| *ms > 0.0).map(|ms| ms / 1000.0),
        })
    };
    let out = NotionAllowance {
        status: strip_controls(body["status"].as_str().unwrap_or_default()),
        rolling: window(&body["window"]),
        // Zero is a real answer, the window resetting now.
        resets_in: body["resetsInSeconds"].as_f64().filter(|s| *s >= 0.0),
        period: window(&body["billingPeriodWindow"]),
        enforcement: strip_controls(body["enforcement"].as_str().unwrap_or_default()),
    };
    (out.not_applicable() || out.rolling.is_some() || out.period.is_some()).then_some(out)
}

/// `6h` as seconds. Notion states the rolling window as a number and a unit.
pub fn notion_span_secs(span: &str) -> Option<f64> {
    let span = span.trim().to_lowercase();
    let unit = span.chars().last()?;
    let n: f64 = span[..span.len() - unit.len_utf8()].parse().ok()?;
    if n <= 0.0 {
        return None;
    }
    Some(
        n * match unit {
            'm' => 60.0,
            'h' => 3600.0,
            'd' => 86400.0,
            'w' => 7.0 * 86400.0,
            _ => return None,
        },
    )
}

/// One workspace the signed-in account can see.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotionSpace {
    pub id: String,
    pub name: String,
    /// `free`, `plus`, `business`, `enterprise`.
    pub tier: String,
}

impl NotionSpace {
    /// Only Business and Enterprise carry a Notion AI allowance.
    pub fn has_allowance(&self) -> bool {
        matches!(self.tier.to_lowercase().as_str(), "business" | "enterprise")
    }
}

/// `POST /api/v3/getSpaces`: the account's email, and its workspaces.
///
/// The answer is a record map keyed by user id. The key used is the one
/// whose own `notion_user` record names it, rather than the first key: a
/// token that sees more than one user would otherwise report another
/// account's allowance under this one's name. An answer naming none is
/// still read when it has only one key, which is how older ones looked.
pub fn parse_notion_spaces(text: &str) -> Option<(String, Vec<NotionSpace>)> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let root = body.as_object()?;
    // Records arrive as `{"value": {..}}`, and on newer answers nested once more.
    let record = |v: &serde_json::Value| -> serde_json::Value {
        let inner = &v["value"];
        if inner["value"].is_object() {
            inner["value"].clone()
        } else if inner.is_object() {
            inner.clone()
        } else {
            v.clone()
        }
    };
    let named: Vec<&String> = root
        .iter()
        .filter(|(id, v)| record(&v["notion_user"][id.as_str()])["id"].as_str() == Some(id.as_str()))
        .map(|(id, _)| id)
        .collect();
    let user = match named.as_slice() {
        [one] => *one,
        [] if root.len() == 1 => root.keys().next()?,
        _ => return None,
    };
    let held = &root[user];
    // Everything drawn from this answer reaches the terminal, so none of it
    // may carry a sequence the terminal would act on.
    let email = strip_controls(
        record(&held["notion_user"][user.as_str()])["email"]
            .as_str()
            .unwrap_or_default(),
    );
    let mut spaces: Vec<NotionSpace> = held["space"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, v)| {
            let r = record(v);
            NotionSpace {
                id: strip_controls(r["id"].as_str().unwrap_or(key)),
                name: strip_controls(r["name"].as_str().unwrap_or_default()),
                tier: strip_controls(r["subscription_tier"].as_str().unwrap_or_default()),
            }
        })
        .collect();
    // Map order is not an order anyone chose; the id is at least stable.
    spaces.sort_by(|a, b| a.id.cmp(&b.id));
    Some((email, spaces))
}

/// The workspace to ask about: the one named, when the account can see it;
/// otherwise the first that has an allowance; otherwise the first.
///
/// A named id the account cannot see is almost always a typo, and asking
/// about it gets only an opaque refusal - the caller says it was not found.
/// Ids match with or without their dashes, in either case.
pub fn pick_notion_space<'a>(spaces: &'a [NotionSpace], wanted: &str) -> Option<&'a NotionSpace> {
    let bare = |s: &str| s.replace('-', "").to_lowercase();
    let wanted = bare(wanted.trim());
    if !wanted.is_empty() {
        if let Some(hit) = spaces.iter().find(|s| bare(&s.id) == wanted) {
            return Some(hit);
        }
    }
    spaces.iter().find(|s| s.has_allowance()).or_else(|| spaces.first())
}

/// One Perplexity credit pool, in the cents the answer counts in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerplexityPool {
    pub total: f64,
    pub used: f64,
}

impl PerplexityPool {
    /// Share used, 0–100. Only asked of a pool with something in it.
    pub fn pct(&self) -> f64 {
        if self.total > 0.0 {
            (self.used / self.total * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    }
}

/// Perplexity `GET /rest/billing/credits`: the account's credit pools.
///
/// The answer gives one usage figure for the period and a list of grants,
/// not a figure per pool. The split is Perplexity's own spending order, the
/// one CodexBar reads it in: the plan's recurring credits first, then
/// purchased ones, then promotional. A promotional grant past its expiry is
/// gone, so it is not counted at all.
/// Auto top-up, kept apart from an answer that did not say: reading a
/// missing setting as off would misstate something that buys credits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PerplexityTopup {
    Off,
    /// What it adds, and below what balance. Either can be missing from an
    /// answer that still says it is on, and it stays on.
    On { adds: Option<f64>, under: Option<f64> },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerplexityCredits {
    pub recurring: PerplexityPool,
    pub purchased: PerplexityPool,
    pub bonus: PerplexityPool,
    /// The soonest expiry among the live promotional grants.
    pub bonus_expires: Option<f64>,
    /// When the recurring credits renew, as epoch seconds.
    pub renews: Option<f64>,
    /// Usage the three pools did not cover. Nothing should land here; when
    /// something does, the tab says so rather than losing it.
    pub uncovered: f64,
    /// Grants of a type this widget does not know, left out of every pool.
    pub unknown_grants: usize,
    /// The account's whole balance, as Perplexity states it.
    pub balance: Option<f64>,
    /// `total_usage_cents`: this period's usage alone.
    pub period_usage: f64,
    /// Each live grant, in the order Perplexity listed them.
    pub grants: Vec<PerplexityGrant>,
    /// Auto top-up as the answer states it; `None` when it does not say.
    pub auto_topup: Option<PerplexityTopup>,
    /// `spending_limit_cents`, when the account has one.
    pub spending_limit: Option<f64>,
}

/// One credit grant, as the answer lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerplexityGrant {
    pub kind: String,
    pub amount: f64,
    pub remaining: Option<f64>,
    /// What of it was spent in periods before this one.
    pub prior_periods: Option<f64>,
    pub effective: Option<f64>,
    pub expires: Option<f64>,
}

impl PerplexityGrant {
    /// Perplexity marks a grant that never lapses with a date in the year
    /// 9999 rather than leaving it out; anything past 2200 is read as that.
    /// An expiry left out is unstated, not never.
    pub fn never_expires(&self) -> bool {
        self.expires.is_some_and(never_expires)
    }
}

impl PerplexityCredits {
    /// No credits in any pool. Grants of a type this widget does not know
    /// are not nothing, and neither is a balance off zero, so an answer
    /// holding only those is not empty.
    pub fn is_empty(&self) -> bool {
        self.recurring.total <= 0.0
            && self.purchased.total <= 0.0
            && self.bonus.total <= 0.0
            && self.unknown_grants == 0
            && !self.balance.is_some_and(|b| b != 0.0)
    }
}

/// `now` decides which promotional grants are still live. Anything that is
/// not the shape Perplexity's usage page reads is `None`, so a changed
/// endpoint is reported as one rather than drawn as an empty account.
/// Perplexity's year-9999-style marker for a grant that does not lapse.
fn never_expires(t: f64) -> bool {
    t > 7_258_118_400.0
}

pub fn parse_perplexity_credits(text: &str, now: f64) -> Option<PerplexityCredits> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let v = v.as_object()?;
    let field = |snake: &str, camel: &str| v.get(snake).or_else(|| v.get(camel));
    // Every amount and date here is at least zero; a negative one is a
    // changed answer, not a figure to bend to zero. The balance alone may
    // go below, so it is read on its own. Past 2^53 a figure can be neither
    // held exactly nor drawn, so it is a changed answer too.
    const LARGEST: f64 = 9_007_199_254_740_992.0;
    let finite = |x: &serde_json::Value| x.as_f64().filter(|n| n.is_finite() && *n >= 0.0 && *n < LARGEST);
    let mut left = finite(field("total_usage_cents", "totalUsageCents")?)?;
    let bought_field = match field("current_period_purchased_cents", "currentPeriodPurchasedCents") {
        None | Some(serde_json::Value::Null) => 0.0,
        Some(x) => finite(x)?,
    };
    let renews = match field("renewal_date_ts", "renewalDateTs") {
        None | Some(serde_json::Value::Null) => None,
        // A date past any that can be drawn is a changed answer, not a
        // renewal with no day and a countdown of millennia.
        Some(x) => Some(finite(x).filter(|t| chrono::DateTime::from_timestamp(*t as i64, 0).is_some())?)
            .filter(|t| *t > 0.0),
    };
    let optional = |snake: &str, camel: &str| -> Option<Option<f64>> {
        match field(snake, camel) {
            None | Some(serde_json::Value::Null) => Some(None),
            Some(x) => Some(Some(finite(x)?)),
        }
    };
    let balance = match field("balance_cents", "balanceCents") {
        None | Some(serde_json::Value::Null) => None,
        Some(x) => Some(x.as_f64().filter(|n| n.is_finite() && n.abs() < LARGEST)?),
    };
    let spending_limit = optional("spending_limit_cents", "spendingLimitCents")?;
    let topup_on = match field("auto_topup_enabled", "autoTopupEnabled") {
        None | Some(serde_json::Value::Null) => None,
        Some(x) => Some(x.as_bool()?),
    };
    let auto_topup = match topup_on {
        Some(true) => Some(PerplexityTopup::On {
            adds: optional("auto_topup_amount_cents", "autoTopupAmountCents")?,
            under: optional("auto_topup_threshold_cents", "autoTopupThresholdCents")?,
        }),
        Some(false) => Some(PerplexityTopup::Off),
        None => None,
    };
    let mut out = PerplexityCredits {
        renews,
        balance,
        spending_limit,
        auto_topup,
        period_usage: left,
        ..PerplexityCredits::default()
    };
    // Per pool: every grant's amount, then the amount and what is left of
    // the grants that say, so the rest is what has to be spread.
    // The fourth is what grants that do not say what is left say they spent
    // before this period, which is used and not this period's to spread.
    let (mut recurring, mut bought, mut bonus) = ([0.0; 4], [0.0; 4], [0.0; 4]);
    let (mut said_this_period, mut unsaid) = (0.0, 0);
    // This period's spend from grants that also state their earlier spend,
    // so it is a figure the answer itself gives rather than an estimate.
    let mut stated_this_period = 0.0;
    // A grant that says what is left but not what went before: its share of
    // this period is unknown, so the period's total cannot be split by it.
    let mut share_unknown = false;
    // A lapsed bonus still listed may have spent some of this period before
    // it lapsed, and it is in no pool, so that spend is not a live pool's.
    let mut lapsed_spent = false;
    for grant in field("credit_grants", "creditGrants")?.as_array()? {
        let grant = grant.as_object()?;
        let kind = grant.get("type")?.as_str()?;
        let amount = finite(grant.get("amount_cents").or_else(|| grant.get("amountCents"))?)?;
        let expires = match grant.get("expires_at_ts").or_else(|| grant.get("expiresAtTs")) {
            None | Some(serde_json::Value::Null) => None,
            // The never-expires marker is a date; one past any date is a changed answer.
            Some(x) => Some(finite(x).filter(|t| chrono::DateTime::from_timestamp(*t as i64, 0).is_some())?),
        };
        let remaining = match grant.get("remaining_cents").or_else(|| grant.get("remainingCents")) {
            None | Some(serde_json::Value::Null) => None,
            // Outside 0..=amount is a changed answer, not a figure to bend into range.
            Some(x) => Some(Some(finite(x)?).filter(|r| (0.0..=amount.max(0.0)).contains(r))?),
        };
        let pool = match kind {
            "recurring" => &mut recurring,
            "purchased" => &mut bought,
            "promotional" if expires.is_none_or(|t| t > now) => {
                // The never-expires marker is not a date anything lapses on.
                if let Some(t) = expires.filter(|t| !never_expires(*t)) {
                    out.bonus_expires = Some(out.bonus_expires.map_or(t, |e: f64| e.min(t)));
                }
                &mut bonus
            }
            "promotional" => {
                lapsed_spent |= remaining.is_none_or(|r| r < amount);
                continue;
            }
            _ => {
                out.unknown_grants += 1;
                continue;
            }
        };
        // Absent or null is unsaid; present and not a number is a changed answer.
        let num = |snake: &str, camel: &str| -> Option<Option<f64>> {
            match grant.get(snake).or_else(|| grant.get(camel)) {
                None | Some(serde_json::Value::Null) => Some(None),
                Some(x) => Some(Some(finite(x)?)),
            }
        };
        let prior_periods = num("amount_applied_prior_period_cents", "amountAppliedPriorPeriodCents")?;
        out.grants.push(PerplexityGrant {
            kind: kind.to_string(),
            amount,
            remaining,
            prior_periods,
            // A date that cannot be drawn is a changed answer, not "added" with no day.
            effective: num("effective_at_ts", "effectiveAtTs")?
                .map(|t| chrono::DateTime::from_timestamp(t as i64, 0).map(|_| t))
                .map_or(Some(None), |t| t.map(Some))?,
            expires,
        });
        pool[0] += amount;
        if let Some(r) = remaining {
            pool[1] += amount;
            pool[2] += r;
            // What this grant took this period, so it is not spread again
            // over the grants that do not say.
            let spent = (amount - r).max(0.0);
            // Spent before this period cannot be more than spent at all.
            if prior_periods.is_some_and(|before| before > spent + 0.5) {
                return None;
            }
            let this_period = (spent - prior_periods.unwrap_or(0.0)).max(0.0);
            said_this_period += this_period;
            if prior_periods.is_some() {
                stated_this_period += this_period;
            } else {
                share_unknown = true;
            }
        } else {
            // Spent before this period cannot be more than the grant held.
            if prior_periods.is_some_and(|before| before > amount + 0.5) {
                return None;
            }
            pool[3] += prior_periods.unwrap_or(0.0);
            unsaid += 1;
        }
    }
    // A grant that says what is left of it is exact, across every period it
    // has been drawn on. `total_usage_cents` counts this period alone, so
    // spreading it over the pools reads a grant bought last month and part
    // spent then as untouched. It is only the fallback, for the grants that
    // do not say, and only for what the ones that do say did not take.
    // What the grants that say do not account for is kept, never dropped:
    // with every grant exact it is usage no grant explains.
    // Grants that state this period's spend in full and add up to more than
    // the period's total disagree with it, and neither figure can be drawn.
    if stated_this_period > left + 0.5 {
        return None;
    }
    // Beside grants that do not say, or a grant of a type this widget does
    // not know, a grant whose share of this period is unknown leaves nothing
    // safe to spread: what the stated grants did not take is said as not
    // drawn on a pool rather than put on one.
    let split_unknown = share_unknown && (unsaid > 0 || out.unknown_grants > 0 || lapsed_spent);
    left = (left - if split_unknown { stated_this_period } else { said_this_period }).max(0.0);
    // A grant of a type this widget does not know may have taken any of it,
    // so nothing is spread and the rest is said as not drawn on a pool.
    let spreadable = out.unknown_grants == 0 && !split_unknown && !lapsed_spent;
    let mut spend = |[total, said, said_left, before]: [f64; 4], floor: f64| {
        let to_spread = (total - said - before).max(floor - said - before).max(0.0);
        let used = if spreadable { left.min(to_spread) } else { 0.0 };
        left -= used;
        PerplexityPool {
            total: total.max(floor).max(0.0),
            used: (said - said_left).max(0.0) + before + used,
        }
    };
    // The bought total the answer states counts only while no bought grant
    // says what is left of it. Other grants saying theirs does not touch it:
    // they are not the bought credits it counts.
    let bought_floor = if bought[1] > 0.0 { 0.0 } else { bought_field };
    out.recurring = spend(recurring, 0.0);
    out.purchased = spend(bought, bought_floor);
    out.bonus = spend(bonus, 0.0);
    out.uncovered = left;
    Some(out)
}

/// Perplexity's plan, from the sign-in's own `GET /api/auth/session`:
/// `user.subscription_tier` (`pro`, `max`, ...) and its status. `None` when
/// the answer names no tier, so nothing is guessed from the credit amounts.
pub fn parse_perplexity_plan(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let user = v.get("user")?;
    let tier = user.get("subscription_tier")?.as_str()?.trim();
    if tier.is_empty() {
        return None;
    }
    let mut chars = tier.chars();
    let mut plan: String = chars.next()?.to_uppercase().chain(chars).collect();
    // A status that is there and not text is a changed answer, not an active plan.
    let status = match user.get("subscription_status") {
        None | Some(serde_json::Value::Null) => None,
        Some(s) => Some(s.as_str()?.trim()),
    };
    match status {
        None | Some("") | Some("active") => {}
        Some(status) => plan.push_str(&format!(" ({status})")),
    }
    Some(plan)
}

/// Perplexity `GET /rest/stripe/subscription-billing-info`: how the plan is
/// billed. Only what the account is on; the retention offer the answer also
/// carries is a price on offer, not one being paid, and is not read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerplexitySubscription {
    /// `monthly`, `yearly`, as sent.
    pub interval: Option<String>,
    pub next_bill: Option<f64>,
    /// When a cancelled plan ends.
    pub cancels: Option<f64>,
}

pub fn parse_perplexity_subscription(text: &str) -> Option<PerplexitySubscription> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let v = v.as_object()?;
    // A known field that is there but not the type it was is a changed
    // answer, so it is unreadable rather than a reading with a date gone.
    let ts = |k: &str| -> Option<Option<f64>> {
        match v.get(k) {
            None | Some(serde_json::Value::Null) => Some(None),
            // Zero is a date left unset; below zero, or past any date that
            // can be drawn, is a changed answer.
            Some(x) => Some(
                x.as_f64()
                    .filter(|t| t.is_finite() && *t >= 0.0 && *t < 1e15)
                    .filter(|t| chrono::DateTime::from_timestamp(*t as i64, 0).is_some())?,
            )
            .map(|t| (t > 0.0).then_some(t)),
        }
    };
    let interval = match v.get("billing_interval") {
        None | Some(serde_json::Value::Null) => None,
        Some(x) => Some(x.as_str()?.trim()).filter(|s| !s.is_empty()).map(str::to_string),
    };
    let sub = PerplexitySubscription {
        interval,
        next_bill: ts("next_billing_date_ts")?,
        cancels: ts("cancel_at_ts")?,
    };
    (sub != PerplexitySubscription::default()).then_some(sub)
}

/// Perplexity `GET /rest/billing/quota`: the weekly limit a plan includes,
/// the bar the usage page draws above the credits. It says only a share
/// used and when it resets; the size of the allowance is not given.
#[derive(Clone, Debug, PartialEq)]
pub struct PerplexityQuota {
    /// Share used, 0–100, as sent.
    pub pct: f64,
    /// When it resets, as epoch seconds.
    pub resets: Option<f64>,
}

/// Anything without a numeric `percent_used` is `None`, so a changed
/// endpoint is reported rather than drawn as an untouched allowance.
pub fn parse_perplexity_quota(text: &str) -> Option<PerplexityQuota> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let v = v.as_object()?;
    let field = |snake: &str, camel: &str| v.get(snake).or_else(|| v.get(camel));
    // Over 100 is what the server said and is drawn as said; under 0 is no
    // reading, and so is a share past 9999%, which no pane draws whole.
    let pct = field("percent_used", "percentUsed")?.as_f64().filter(|n| n.is_finite() && (0.0..10_000.0).contains(n))?;
    let resets = match field("reset_date", "resetDate") {
        None | Some(serde_json::Value::Null) => None,
        Some(x) => Some(chrono::DateTime::parse_from_rfc3339(x.as_str()?).ok()?.timestamp() as f64),
    };
    Some(PerplexityQuota { pct, resets })
}

/// One Devin quota window. `pct` is the number the body sent, on a 0–100
/// scale. `reset` is an absolute instant, when one was sent.
#[derive(Clone, Debug, PartialEq)]
pub struct DevinWindow {
    pub pct: f64,
    pub reset: Option<f64>,
}

/// Devin `GET /api/<org>/billing/quota/usage`.
///
/// `daily` is absent both when the body had no daily window and when
/// `hide_daily_quota` is boolean true. Those two are told apart by
/// `daily_hidden`: a hidden window is not a 0%.
#[derive(Clone, Debug, PartialEq)]
pub struct DevinQuota {
    pub daily: Option<DevinWindow>,
    pub weekly: Option<DevinWindow>,
    pub daily_hidden: bool,
    /// Present only when `overage_balance` or `overage_balance_cents` was in
    /// the body. A missing key is not a balance of zero.
    pub balance: Option<f64>,
    pub plan: Option<String>,
}

/// The flat quota object, or `quota_usage.daily_quota` / `weekly_quota`
/// when the matching top-level percentage is absent.
///
/// None when both windows are missing, including when daily is hidden and
/// weekly was not sent. Percentages are kept as sent: a value below 1 is
/// not multiplied by 100, because 0.4% and 40% are different readings.
pub fn parse_devin_quota(text: &str) -> Option<DevinQuota> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = body.as_object()?;
    let daily_hidden = obj.get("hide_daily_quota").and_then(|v| v.as_bool()) == Some(true);
    let nested = obj.get("quota_usage");
    let mut daily = devin_window(
        obj,
        nested,
        "daily_percentage",
        "daily_reset_at",
        "daily_quota",
    );
    let weekly = devin_window(
        obj,
        nested,
        "weekly_percentage",
        "weekly_reset_at",
        "weekly_quota",
    );
    if daily_hidden {
        daily = None;
    }
    if daily.is_none() && weekly.is_none() {
        return None;
    }
    Some(DevinQuota {
        daily,
        weekly,
        daily_hidden,
        balance: devin_balance(obj),
        plan: devin_plan(obj),
    })
}

fn devin_window(
    body: &serde_json::Map<String, serde_json::Value>,
    nested: Option<&serde_json::Value>,
    pct_key: &str,
    reset_key: &str,
    nested_key: &str,
) -> Option<DevinWindow> {
    let top = match body.get(pct_key) {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => v.as_f64().filter(|n| n.is_finite() && *n >= 0.0),
    };
    let nested_window = nested
        .and_then(|v| v.get(nested_key))
        .and_then(devin_nested_window);
    let pct = top.or_else(|| nested_window.as_ref().map(|w| w.pct))?;
    let reset = body
        .get(reset_key)
        .and_then(|v| epoch_from(v, 10_000_000_000.0))
        .or_else(|| nested_window.and_then(|w| w.reset));
    Some(DevinWindow { pct, reset })
}

/// Percent, then an inverted remaining percent, then used-over-limit, then
/// remaining-against-limit. Only the keys named here, and only on this
/// object: a walk that matches "day" inside some other key binds the wrong
/// window.
fn devin_nested_window(v: &serde_json::Value) -> Option<DevinWindow> {
    if let Some(n) = v.as_f64().filter(|n| n.is_finite() && *n >= 0.0) {
        return Some(DevinWindow {
            pct: n,
            reset: None,
        });
    }
    let obj = v.as_object()?;
    let pct = named_percent(obj, DEVIN_PERCENT_KEYS)
        .or_else(|| {
            named_percent(obj, DEVIN_REMAINING_PERCENT_KEYS)
                .filter(|n| (0.0..=100.0).contains(n))
                .map(|n| 100.0 - n)
        })
        .or_else(|| ratio_percent(obj, DEVIN_USED_KEYS, DEVIN_LIMIT_KEYS))
        .or_else(|| remaining_percent(obj))?;
    let reset = obj.iter().find_map(|(key, value)| {
        key.to_ascii_lowercase()
            .contains("reset")
            .then(|| epoch_from(value, 10_000_000_000.0))
            .flatten()
    });
    Some(DevinWindow { pct, reset })
}

const DEVIN_PERCENT_KEYS: &[&str] = &[
    "used_percent",
    "usedPercent",
    "usage_percent",
    "usagePercent",
    "percent_used",
    "percentUsed",
    "percent",
];
const DEVIN_REMAINING_PERCENT_KEYS: &[&str] = &[
    "remaining_percent",
    "remainingPercent",
    "percent_remaining",
    "percentRemaining",
];
const DEVIN_USED_KEYS: &[&str] = &["used", "usage", "used_count", "usedCount", "consumed"];
const DEVIN_LIMIT_KEYS: &[&str] = &["limit", "quota", "total", "max", "available"];
const DEVIN_LEFT_KEYS: &[&str] = &["remaining", "left", "available"];
const DEVIN_PLAN_KEYS: &[&str] = &[
    "plan_name",
    "planName",
    "plan",
    "tier",
    "subscription_tier",
    "subscriptionTier",
];

fn named_percent(obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        obj.get(*key)
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite() && *n >= 0.0)
    })
}

/// Two counts on this object. The keys have to differ: `available` is on
/// both lists, and one number read as both sides is a 0% nobody sent.
fn ratio_percent(
    obj: &serde_json::Map<String, serde_json::Value>,
    used_keys: &[&str],
    limit_keys: &[&str],
) -> Option<f64> {
    let (used_key, used) = first_keyed(obj, used_keys)?;
    let (limit_key, limit) = first_keyed(obj, limit_keys)?;
    (used_key != limit_key && limit > 0.0 && used >= 0.0).then_some(used / limit * 100.0)
}

fn remaining_percent(obj: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
    let (left_key, left) = first_keyed(obj, DEVIN_LEFT_KEYS)?;
    let (limit_key, limit) = first_keyed(obj, DEVIN_LIMIT_KEYS)?;
    (left_key != limit_key && limit > 0.0 && left >= 0.0 && left <= limit)
        .then_some((limit - left) / limit * 100.0)
}

fn first_keyed<'a>(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &'a [&'a str],
) -> Option<(&'a str, f64)> {
    keys.iter().find_map(|key| {
        let n = obj.get(*key)?.as_f64().filter(|n| n.is_finite())?;
        Some((*key, n))
    })
}

/// `overage_balance` when that key was sent, otherwise cents divided by 100.
/// Either key missing is not filled in with zero.
fn devin_balance(obj: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
    if let Some(value) = obj.get("overage_balance") {
        return value.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
    }
    obj.get("overage_balance_cents")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|cents| cents / 100.0)
}

/// A plan string from the top level only. A nested copy, and the unread
/// flags beside the quota, are not a plan.
fn devin_plan(obj: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    DEVIN_PLAN_KEYS
        .iter()
        .find_map(|key| non_empty(obj.get(*key)?))
}

/// The bearer a signed-in Devin CLI leaves on this machine:
/// `windsurf_api_key` in its `credentials.toml`. The file is a flat
/// `key = "value"` list, so a line scan is all it needs and a TOML crate
/// is not. `[section]` headers and `#` comments are skipped, and a quoted
/// value keeps a `#` it happens to carry.
pub fn parse_devin_cli_token(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim_start();
        if line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "windsurf_api_key" {
            continue;
        }
        let value = rest.trim();
        let unquoted = if let Some(inner) = value.strip_prefix('"') {
            inner.split('"').next().unwrap_or("")
        } else if let Some(inner) = value.strip_prefix('\'') {
            inner.split('\'').next().unwrap_or("")
        } else {
            value.split('#').next().unwrap_or("").trim()
        };
        if !unquoted.is_empty() {
            return Some(unquoted.to_string());
        }
    }
    None
}

/// The organization a signed-in Devin CLI named, `devin.org_id` in its
/// `config.json`. An id anywhere else in the file is not the one.
pub fn parse_devin_cli_org(text: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    non_empty(body.get("devin")?.get("org_id")?)
}

/// One Factory rate-limit window. `seconds_remaining` is set only when the
/// body sent a positive count. `window_end` is the instant even when it is
/// already past: a closed window and the percent that was sent are different
/// facts, and the percent is not replaced with 0 here.
#[derive(Clone, Debug, PartialEq)]
pub struct FactoryWindow {
    pub pct: f64,
    pub seconds_remaining: Option<f64>,
    pub window_end: Option<f64>,
}

/// Standard is the three named windows. Core is the same shape, and each of
/// its windows can be absent without the others becoming 0%.
#[derive(Clone, Debug, PartialEq)]
pub struct FactoryPool {
    pub five_hour: Option<FactoryWindow>,
    pub weekly: Option<FactoryWindow>,
    pub monthly: Option<FactoryWindow>,
}

/// Factory `GET /api/billing/limits` when the account is on token rate limits.
#[derive(Clone, Debug, PartialEq)]
pub struct FactoryBilling {
    pub standard: FactoryPool,
    pub core: Option<FactoryPool>,
    /// `extraUsageBalanceCents / 100`, and only when that key was sent.
    pub balance: Option<f64>,
    pub overage_preference: Option<String>,
}

/// None unless `usesTokenRateLimitsBilling` is boolean true and at least
/// one standard window has `usedPercent`. A window the server left out is
/// not a 0% bar. When no standard window can be drawn, this is not the
/// rate-limit body, and the older usage endpoint can still be read.
pub fn parse_factory_billing_limits(text: &str) -> Option<FactoryBilling> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    if body
        .get("usesTokenRateLimitsBilling")
        .and_then(|v| v.as_bool())
        != Some(true)
    {
        return None;
    }
    let standard_obj = body.get("limits")?.get("standard")?.as_object()?;
    let standard = FactoryPool {
        five_hour: standard_obj.get("fiveHour").and_then(factory_window),
        weekly: standard_obj.get("weekly").and_then(factory_window),
        monthly: standard_obj.get("monthly").and_then(factory_window),
    };
    if standard.five_hour.is_none() && standard.weekly.is_none() && standard.monthly.is_none() {
        return None;
    }
    let core = body
        .get("limits")
        .and_then(|v| v.get("core"))
        .and_then(factory_core);
    let balance = match body.get("extraUsageBalanceCents") {
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(|cents| cents / 100.0),
        None => None,
    };
    Some(FactoryBilling {
        standard,
        core,
        balance,
        overage_preference: body.get("overagePreference").and_then(non_empty),
    })
}

fn factory_window(v: &serde_json::Value) -> Option<FactoryWindow> {
    let obj = v.as_object()?;
    let pct = obj
        .get("usedPercent")?
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)?;
    let seconds_remaining = obj
        .get("secondsRemaining")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n > 0.0);
    Some(FactoryWindow {
        pct,
        seconds_remaining,
        window_end: obj.get("windowEnd").and_then(|v| epoch_from(v, 1e12)),
    })
}

/// Core is drawn only when some window has a percent above zero, a
/// `windowEnd`, or a `secondsRemaining` above zero. A window that fails
/// that test is left out even when a neighbour qualifies. A 0% that passes
/// it is kept. Three explicit zeros and no dates are an empty pool, not
/// three bars.
fn factory_core(v: &serde_json::Value) -> Option<FactoryPool> {
    let obj = v.as_object()?;
    let keep = |key: &str| {
        obj.get(key)
            .filter(|window| core_window_has_data(window))
            .and_then(factory_window)
    };
    let pool = FactoryPool {
        five_hour: keep("fiveHour"),
        weekly: keep("weekly"),
        monthly: keep("monthly"),
    };
    (pool.five_hour.is_some() || pool.weekly.is_some() || pool.monthly.is_some()).then_some(pool)
}

fn core_window_has_data(v: &serde_json::Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    if obj
        .get("usedPercent")
        .and_then(|v| v.as_f64())
        .is_some_and(|n| n.is_finite() && n > 0.0)
    {
        return true;
    }
    if obj
        .get("windowEnd")
        .is_some_and(|v| !v.is_null() && epoch_from(v, 1e12).is_some())
    {
        return true;
    }
    // Zero and negative are not a countdown. `factory_window` drops them,
    // and a 0% kept only by that field would be a bar with no reset.
    obj.get("secondsRemaining")
        .and_then(|v| v.as_f64())
        .is_some_and(|n| n.is_finite() && n > 0.0)
}

/// One legacy Standard or Premium pool. `pct` is absent when the body had
/// no `usedRatio` on a 0–1 scale and no positive allowance to divide by.
/// `unlimited` is an allowance above one trillion: there is no denominator,
/// and no bar is filled in for it.
#[derive(Clone, Debug, PartialEq)]
pub struct FactoryTokens {
    pub pct: Option<f64>,
    pub unlimited: bool,
    /// `orgTotalTokensUsed`, only when that key was sent. It is a different
    /// population from the user percent and is not added into it.
    pub org_tokens: Option<f64>,
}

/// Factory `GET /api/organization/subscription/usage`.
#[derive(Clone, Debug, PartialEq)]
pub struct FactoryUsage {
    /// `usage.endDate`, as epoch seconds. Shared by standard and premium.
    pub end: Option<f64>,
    pub standard: FactoryTokens,
    pub premium: FactoryTokens,
}

/// None when the body has no `usage` object. A pool with no ratio and no
/// positive allowance keeps `pct: None` rather than becoming 0%.
pub fn parse_factory_usage(text: &str) -> Option<FactoryUsage> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let usage = body.get("usage")?.as_object()?;
    Some(FactoryUsage {
        end: usage.get("endDate").and_then(|v| epoch_from(v, 1e12)),
        standard: factory_tokens(usage.get("standard")),
        premium: factory_tokens(usage.get("premium")),
    })
}

fn factory_tokens(v: Option<&serde_json::Value>) -> FactoryTokens {
    let Some(obj) = v.and_then(|v| v.as_object()) else {
        return FactoryTokens {
            pct: None,
            unlimited: false,
            org_tokens: None,
        };
    };
    let allowance = obj
        .get("totalAllowance")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite());
    let tokens = obj
        .get("userTokens")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite());
    let ratio = obj
        .get("usedRatio")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite());
    let org_tokens = match obj.get("orgTotalTokensUsed") {
        Some(v) => v.as_f64().filter(|n| n.is_finite() && *n >= 0.0),
        None => None,
    };
    // Above one trillion the allowance is not a ceiling anyone can draw a
    // bar against. A stand-in denominator would be a percent the body did
    // not have.
    if allowance.is_some_and(|n| n > 1e12) {
        return FactoryTokens {
            pct: None,
            unlimited: true,
            org_tokens,
        };
    }
    let pct = match ratio {
        Some(r) if (0.0..=1.0).contains(&r) => {
            let zero_but_spent =
                r == 0.0 && tokens.is_some_and(|n| n > 0.0) && allowance.is_some_and(|n| n >= 1.0);
            if zero_but_spent {
                Some(tokens.unwrap_or(0.0) / allowance.unwrap_or(1.0) * 100.0)
            } else {
                Some(r * 100.0)
            }
        }
        // A ratio outside 0–1 is not treated as an already-percent. That
        // second scale is unconfirmed, and a guess would draw a different
        // number from the one that was sent.
        _ => match (tokens, allowance) {
            (Some(t), Some(a)) if t >= 0.0 && a > 0.0 => Some(t / a * 100.0),
            _ => None,
        },
    };
    FactoryTokens {
        pct,
        unlimited: false,
        org_tokens,
    }
}

/// What `GET /api/app/auth/me` contributes to the subscription line.
///
/// `user_id` is `userProfile.id` and is used only to build the legacy usage
/// query. Email, organization id, status, and feature flags are not taken.
#[derive(Clone, Debug, PartialEq)]
pub struct FactoryAuth {
    pub org: Option<String>,
    pub tier: Option<String>,
    pub plan: Option<String>,
    pub user_id: Option<String>,
}

pub fn parse_factory_auth(text: &str) -> Option<FactoryAuth> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let org_obj = &body["organization"];
    let auth = FactoryAuth {
        org: non_empty(&org_obj["name"]),
        tier: non_empty(&org_obj["subscription"]["factoryTier"]),
        plan: non_empty(&org_obj["subscription"]["orbSubscription"]["plan"]["name"]),
        user_id: non_empty(&body["userProfile"]["id"]),
    };
    (auth.org.is_some() || auth.tier.is_some() || auth.plan.is_some() || auth.user_id.is_some())
        .then_some(auth)
}

/// The `FACTORY_API_KEY` line in `~/.factory/.env`.
///
/// Blank lines and `#` comments are skipped. `export` is optional. The
/// first key line wins; an empty value is not a key.
pub fn parse_factory_dotenv(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some(value) = line.strip_prefix("FACTORY_API_KEY=") else {
            continue;
        };
        let value = value.trim();
        let value = value
            .split_once(" #")
            .map(|(head, _)| head.trim())
            .unwrap_or(value);
        let value = quoted(value).unwrap_or(value);
        let value = value.trim();
        return (!value.is_empty()).then(|| value.to_string());
    }
    None
}

/// Whether a body is Antigravity's language server refusing a caller for
/// want of its CSRF token.
///
/// `agy` builds from October 2026 on answer every outside request with
/// `{"code":"unauthenticated","message":"unauthenticated: missing CSRF
/// token"}`, and hand the token only to processes they start themselves.
/// Told apart from any other refusal because it is the one that explains a
/// running app with no local quota - without it the probe reads exactly
/// like an app that is shut.
pub fn parse_antigravity_csrf_refusal(text: &str) -> bool {
    let Ok(body) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    body["code"].as_str() == Some("unauthenticated")
        && body["message"]
            .as_str()
            .is_some_and(|m| m.to_ascii_lowercase().contains("csrf"))
}

/// The quota groups in `agy -p /usage --output-format json`, in the shape the
/// language server uses.
///
/// This is `agy`'s own `/usage` command, run in print mode: it answers from
/// the CLI's authenticated session without starting a turn - zero tokens,
/// `num_turns` 0 - and it is the one place left that still publishes the
/// grouped Gemini limit, since the local server wants a CSRF token. The
/// report names its fields in snake_case; they are renamed to the camelCase
/// the rest of the tab reads, so every source draws through one path.
///
/// `None` for anything that is not a successful `usage` report with at
/// least one group, so a failed print is never mistaken for an account with
/// no limits.
pub fn parse_antigravity_usage_report(text: &str) -> Option<Vec<serde_json::Value>> {
    let body: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    if body["status"].as_str() != Some("SUCCESS") || body["command"]["name"].as_str() != Some("usage") {
        return None;
    }
    let mut out = Vec::new();
    for group in body["command"]["data"]["groups"].as_array()? {
        let Some(name) = non_empty(&group["name"]) else {
            continue;
        };
        let buckets: Vec<serde_json::Value> = group["buckets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| {
                let left = b["remaining_fraction"].as_f64()?;
                Some(serde_json::json!({
                    "bucketId": non_empty(&b["id"]).unwrap_or_default(),
                    "displayName": non_empty(&b["name"]).unwrap_or_default(),
                    "window": non_empty(&b["window"]).unwrap_or_default(),
                    "remainingFraction": left.clamp(0.0, 1.0),
                    "resetTime": non_empty(&b["reset_time"]).unwrap_or_default(),
                }))
            })
            .collect();
        if buckets.is_empty() {
            continue;
        }
        out.push(serde_json::json!({
            "displayName": name,
            "description": non_empty(&group["description"]).unwrap_or_default(),
            "buckets": buckets,
        }));
    }
    (!out.is_empty()).then_some(out)
}

/// `agy --version` as (major, minor, patch). Anything but a bare
/// `major.minor.patch` is unknown.
pub fn parse_agy_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

fn quoted(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[0] == bytes[bytes.len() - 1]
    {
        Some(&value[1..value.len() - 1])
    } else {
        None
    }
}

fn non_empty(v: &serde_json::Value) -> Option<String> {
    let text = strip_controls(v.as_str()?.trim());
    (!text.is_empty()).then_some(text)
}

/// An ISO-8601 string, a numeric string, or a number. Above `millis_above`
/// the number is milliseconds.
fn epoch_from(v: &serde_json::Value, millis_above: f64) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64().and_then(|n| epoch_number(n, millis_above)),
        serde_json::Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return None;
            }
            if let Ok(n) = s.parse::<f64>() {
                epoch_number(n, millis_above)
            } else {
                iso_epoch(s)
            }
        }
        _ => None,
    }
}

fn epoch_number(n: f64, millis_above: f64) -> Option<f64> {
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    Some(if n > millis_above { n / 1000.0 } else { n })
}

/// A balance drawn as digits. No currency symbol: the body does not name one.
pub fn format_balance(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let cents = (n * 100.0).round() / 100.0;
    if (cents - cents.trunc()).abs() < 1e-9 {
        format!("{}", cents as i64)
    } else {
        let text = format!("{cents:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Codex's reset-credit inventory as the history keeps it: every credit the
/// server listed, spent and expired ones included, and the server's own
/// count - nothing filtered by this machine's clock, unlike
/// [`parse_codex_reset_credits`], because the history diffs banks by credit
/// and judges expiry against the credit's own date (spec §5.6).
///
/// `left` is `available_count` where sent, else the credits listed as
/// `available`. A body with neither is not a bank.
pub fn parse_codex_bank_raw(text: &str, at: f64) -> Option<crate::history::BankReading> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = body.as_object()?;
    let reported = match obj.get("available_count") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(whole_count(value)?),
    };
    let credits: Option<Vec<crate::history::RawCredit>> = obj.get("credits").and_then(|c| c.as_array()).map(|list| {
        list.iter()
            .filter_map(|c| c.as_object())
            .map(|c| crate::history::RawCredit {
                id: c.get("id").and_then(|v| v.as_str()).map(str::to_string),
                status: c.get("status").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                expires_at: c.get("expires_at").and_then(|v| v.as_str()).and_then(iso_epoch),
            })
            .collect()
    });
    let listed = credits.as_ref().map(|l| l.iter().filter(|c| c.status == "available").count() as u64);
    let left = reported.or(listed)?;
    Some(crate::history::BankReading { at, left, credits })
}

/// Claude's `cedar_ember` block as the history keeps it: one credit per
/// reset in each grant, `available` when the grant is usable now and not
/// paused, else `unavailable`, with the grant's id and expiry. The count is
/// the usable resets the server stated, not filtered by this machine's
/// clock. `None` when the block is absent or the account is not eligible.
pub fn parse_claude_bank_raw(text: &str, at: f64) -> Option<crate::history::BankReading> {
    let body: serde_json::Value = serde_json::from_str(text).ok()?;
    let block = body.get("cedar_ember")?.as_object()?;
    if !block.get("eligible")?.as_bool()? {
        return None;
    }
    let mut credits = Vec::new();
    let mut left = 0u64;
    for grant in block.get("grants")?.as_array()? {
        let Some(grant) = grant.as_object() else {
            continue;
        };
        let usable = grant.get("usable_now").and_then(|v| v.as_bool()) == Some(true)
            && grant.get("paused").and_then(|v| v.as_bool()) != Some(true);
        // A count that is there and unreadable makes the bank unread, as it
        // does on the tab: recorded as zero, it was a measured empty bank
        // standing over a known inventory in the history. A usable grant
        // with no count at all is unread the same way; an unusable one
        // without one holds nothing the bank could count.
        let count = match grant.get("resets_left") {
            Some(value) => whole_count(value)?,
            None if usable => return None,
            None => 0,
        }
        .min(MOST_RESETS);
        let id = grant.get("id").and_then(|v| v.as_str()).map(str::to_string);
        let expires_at = grant.get("ends_at").and_then(|v| v.as_str()).and_then(iso_epoch);
        for n in 0..count {
            credits.push(crate::history::RawCredit {
                id: id.as_ref().map(|g| format!("{g}#{n}")),
                status: if usable { "available" } else { "unavailable" }.into(),
                expires_at,
            });
        }
        if usable {
            left = left.saturating_add(count).min(MOST_RESETS);
        }
    }
    Some(crate::history::BankReading { at, left, credits: Some(credits) })
}

/// Why a pane's readings stopped, from the reason it already shows (spec
/// §5.2): `ok` for none, then `logged_out`, `auth`, `refused`, `network`,
/// and `error` for anything else. Read from the words because each
/// provider says it its own way; `error` is the honest fallback.
pub fn parse_watch_state(why: &str) -> &'static str {
    let w = why.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|x| w.contains(x));
    if w.trim().is_empty() {
        "ok"
    } else if any(&["not signed in", "no token", "sign in", "signed out", "logged out", "not logged", "no cookie", "no api key", "no key"]) {
        "logged_out"
    } else if any(&["401", "403", "unauthor", "expired", "rejected", "forbidden", "invalid", "lapsed"]) {
        "auth"
    } else if any(&["429", "too many", "rate limit", "rate-limit", "refused", "backing off"]) {
        "refused"
    } else if any(&["did not answer", "timed out", "timeout", "resolve", "connect", "network", "unreachable", "offline"]) {
        "network"
    } else {
        "error"
    }
}

/// The `sub` claim of a JWT, without checking its signature: the account a
/// token names, which outlives the token. `None` for anything that is not a
/// readable JWT. Only the claim is returned; the token is never kept.
pub fn parse_jwt_subject(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64url(payload)?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims.get("sub")?.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// Unpadded base64url, as a JWT segment is written. Padding is tolerated.
fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod history_parse_tests {
    use super::*;

    #[test]
    fn the_codex_bank_keeps_spent_and_expired_credits_and_the_servers_count() {
        let body = r#"{"available_count":1,"credits":[
            {"id":"a","status":"available","expires_at":"2020-01-01T00:00:00Z"},
            {"id":"b","status":"spent","expires_at":"2099-01-01T00:00:00Z"}]}"#;
        let b = parse_codex_bank_raw(body, 10.0).unwrap();
        // The first credit has expired by any clock today, and is still kept.
        assert_eq!(b.left, 1);
        let c = b.credits.unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].id.as_deref(), Some("a"));
        assert_eq!(c[1].status, "spent");
        // A count with no list.
        let b = parse_codex_bank_raw(r#"{"available_count":3}"#, 10.0).unwrap();
        assert_eq!((b.left, b.credits), (3, None));
        // A list with no count counts what is available.
        let b = parse_codex_bank_raw(r#"{"credits":[{"status":"available"},{"status":"spent"}]}"#, 10.0).unwrap();
        assert_eq!(b.left, 1);
        assert!(parse_codex_bank_raw("{}", 10.0).is_none());
        assert!(parse_codex_bank_raw("not json", 10.0).is_none());
    }

    #[test]
    fn the_claude_bank_is_one_credit_per_reset_with_the_grants_id() {
        let body = r#"{"cedar_ember":{"eligible":true,"grants":[
            {"id":"g1","resets_left":2,"usable_now":true,"ends_at":"2099-01-01T00:00:00Z"},
            {"id":"g2","resets_left":1,"usable_now":false}]}}"#;
        let b = parse_claude_bank_raw(body, 5.0).unwrap();
        assert_eq!(b.left, 2);
        let c = b.credits.unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!(c[1].id.as_deref(), Some("g1#1"));
        assert_eq!(c[2].status, "unavailable");
        assert!(parse_claude_bank_raw(r#"{"cedar_ember":{"eligible":false}}"#, 5.0).is_none());
        assert!(parse_claude_bank_raw(r#"{"limits":[]}"#, 5.0).is_none());
    }

    #[test]
    fn an_unreadable_reset_count_is_an_unread_bank_not_an_empty_one() {
        // The tab already reads this grant as unreadable; the history read
        // it as a measured zero and stored an empty bank.
        let text = r#"{"cedar_ember":{"eligible":true,"grants":[{"resets_left":"2","usable_now":true}]}}"#;
        assert!(parse_claude_bank_raw(text, 5.0).is_none());
        let text = r#"{"cedar_ember":{"eligible":true,"grants":[{"usable_now":true}]}}"#;
        assert!(parse_claude_bank_raw(text, 5.0).is_none());
        // A stated zero is a reading, and still the empty bank it says.
        let text = r#"{"cedar_ember":{"eligible":true,"grants":[{"resets_left":0,"usable_now":true}]}}"#;
        let b = parse_claude_bank_raw(text, 5.0).unwrap();
        assert_eq!((b.left, b.credits.map(|c| c.len())), (0, Some(0)));
    }

    #[test]
    fn a_watch_state_is_read_from_the_panes_own_reason() {
        assert_eq!(parse_watch_state(""), "ok");
        assert_eq!(parse_watch_state("no token - Claude Code has not signed in here"), "logged_out");
        assert_eq!(parse_watch_state("HTTP 401 Unauthorized"), "auth");
        assert_eq!(parse_watch_state("too many requests"), "refused");
        assert_eq!(parse_watch_state("ChatGPT's usage endpoint did not answer"), "network");
        assert_eq!(parse_watch_state("the server said something odd"), "error");
    }

    #[test]
    fn a_jwt_names_its_subject() {
        // {"alg":"none"} . {"sub":"auth0|user_1","exp":1} . signature
        let token = "eyJhbGciOiJub25lIn0.eyJzdWIiOiJhdXRoMHx1c2VyXzEiLCJleHAiOjF9.c2ln";
        assert_eq!(parse_jwt_subject(token).as_deref(), Some("auth0|user_1"));
        assert_eq!(parse_jwt_subject("not-a-jwt"), None);
        assert_eq!(parse_jwt_subject("a.@@@.c"), None);
        assert_eq!(parse_jwt_subject(""), None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn antigravity_csrf_refusal_is_told_apart_from_other_answers() {
        // The body the October 2026 `agy` sends to an outside caller.
        assert!(super::parse_antigravity_csrf_refusal(
            r#"{"code":"unauthenticated","message":"unauthenticated: missing CSRF token"}"#
        ));
        // Unauthenticated for some other reason is not this one.
        assert!(!super::parse_antigravity_csrf_refusal(
            r#"{"code":"unauthenticated","message":"token expired"}"#
        ));
        // Nor is a real answer, or something that is not JSON at all.
        assert!(!super::parse_antigravity_csrf_refusal(r#"{"groups":[]}"#));
        assert!(!super::parse_antigravity_csrf_refusal("Client sent an HTTP request to an HTTPS server."));
    }

    #[test]
    fn antigravity_usage_report_becomes_the_summary_shape() {
        // Shaped like a real `agy -p /usage --output-format json` answer.
        let body = r#"{"conversation_id":"","status":"SUCCESS","response":"Gemini Models\tWeekly",
            "num_turns":0,"usage":{"total_tokens":0},
            "command":{"name":"usage","data":{"description":"Within each group...","groups":[
              {"name":"Gemini Models","description":"Models within this group: Gemini Flash, Gemini Pro",
               "buckets":[
                {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.4,"reset_time":"2026-11-02T03:35:07Z"},
                {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"2026-10-26T08:35:07Z"}]},
              {"name":"Claude and GPT models","description":"Models within this group: Claude Opus, Claude Sonnet, GPT-OSS",
               "buckets":[
                {"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1.2,"reset_time":"2026-11-02T03:35:07Z"},
                {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h"}]},
              {"name":"Empty","buckets":[]}]}}}"#;
        let got = super::parse_antigravity_usage_report(body).unwrap();
        assert_eq!(got.len(), 2, "a group with no readable bucket is dropped");
        assert_eq!(got[0]["displayName"], "Gemini Models");
        assert_eq!(got[0]["description"], "Models within this group: Gemini Flash, Gemini Pro");
        assert_eq!(got[0]["buckets"][0]["window"], "weekly");
        assert_eq!(got[0]["buckets"][0]["remainingFraction"], 0.4);
        assert_eq!(got[0]["buckets"][0]["resetTime"], "2026-11-02T03:35:07Z");
        assert_eq!(got[0]["buckets"][1]["window"], "5h");
        // Clamped, and a bucket with no fraction is not a reading.
        assert_eq!(got[1]["buckets"][0]["remainingFraction"], 1.0);
        assert_eq!(got[1]["buckets"].as_array().unwrap().len(), 1);
        // A failed print, another command, or no groups is no answer.
        assert_eq!(super::parse_antigravity_usage_report(&body.replace("SUCCESS", "ERROR")), None);
        assert_eq!(super::parse_antigravity_usage_report(&body.replace(r#""name":"usage""#, r#""name":"credits""#)), None);
        assert_eq!(
            super::parse_antigravity_usage_report(
                r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[]}}}"#
            ),
            None
        );
        assert_eq!(super::parse_antigravity_usage_report("Error: not signed in"), None);
    }

    #[test]
    fn agy_version_is_three_numbers_or_nothing() {
        assert_eq!(super::parse_agy_version("1.4.7\n"), Some((1, 4, 7)));
        assert_eq!(super::parse_agy_version("1.1.11"), Some((1, 1, 11)));
        assert_eq!(super::parse_agy_version("1.4"), None);
        assert_eq!(super::parse_agy_version("1.4.7-beta"), None);
        assert_eq!(super::parse_agy_version("agy 1.4.7"), None);
        assert_eq!(super::parse_agy_version(""), None);
    }

    #[test]
    fn cursor_cookie_reuses_the_token_subject_without_exposing_another_session() {
        use base64::Engine;
        let token = |sub: &str, exp: f64| {
            format!(
                "header.{}.signature",
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode(serde_json::json!({"sub": sub, "exp": exp}).to_string())
            )
        };
        let valid = token("auth0|user_fixture", 1000.0);
        assert_eq!(
            super::parse_cursor_cookie(&valid, 100.0),
            Some(format!(
                "WorkosCursorSessionToken=user_fixture%3A%3A{valid}"
            ))
        );
        assert!(super::parse_cursor_cookie(&valid, 940.0).is_none());
        assert!(super::parse_cursor_cookie(&token("bad;injection", 1000.0), 100.0).is_none());
        assert!(super::parse_cursor_cookie(&token("", 1000.0), 100.0).is_none());
        assert!(super::parse_cursor_cookie("bad", 100.0).is_none());
        assert!(super::parse_cursor_cookie(&format!("{valid}\r\nheader"), 100.0).is_none());
    }

    fn grant_of(title: Option<&str>, expiry: Option<f64>) -> ResetCredit {
        ResetCredit { title: title.map(str::to_string), expiry }
    }

    #[test]
    fn claude_resets_list_every_usable_reset_and_expire_cached_offers() {
        let now = iso_epoch("2026-10-10T00:00:00Z").unwrap();
        let body = serde_json::json!({"cedar_ember": {"eligible": true, "grants": [
            {"resets_left": 2, "usable_now": true, "type": "full", "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "type": "full", "ends_at": "2026-10-11T00:00:00Z"},
            {"resets_left": 9, "usable_now": true, "ends_at": "2026-10-10T00:00:00Z"},
            {"resets_left": 9, "usable_now": true, "starts_at": "2026-10-13T00:00:00Z"},
            {"resets_left": 9, "usable_now": true, "paused": true},
            {"resets_left": 9, "usable_now": false},
            {"resets_left": 9},
            {"resets_left": 0, "usable_now": true}
        ]}}).to_string();
        let full = Some("Full reset");
        let (d11, d12) = (iso_epoch("2026-10-11T00:00:00Z"), iso_epoch("2026-10-12T00:00:00Z"));
        // A grant of two is two entries with the same expiry, soonest first.
        assert_eq!(parse_claude_resets(&body, now), Some(ResetBank {
            left: 3,
            credits: vec![grant_of(full, d11), grant_of(full, d12), grant_of(full, d12)],
        }));
        assert_eq!(parse_claude_resets(&body, now + 86400.0), Some(ResetBank {
            left: 2,
            credits: vec![grant_of(full, d12), grant_of(full, d12)],
        }));
    }

    #[test]
    fn known_reset_kinds_are_reworded_and_unknown_ones_shown_as_sent() {
        let now = iso_epoch("2026-10-10T00:00:00Z").unwrap();
        let d12 = iso_epoch("2026-10-12T00:00:00Z");
        // As sent: a Fable grant carries `type: "full"` beside the flag.
        let body = serde_json::json!({"cedar_ember": {"eligible": true, "grants": [
            {"resets_left": 1, "usable_now": true, "type": "full", "gives_back_weekly": true,
             "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "type": "full", "gives_back_weekly": false,
             "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "type": "session", "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "type": "weekly", "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "type": "mystery", "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "type": "\u{1b}[31m", "ends_at": "2026-10-12T00:00:00Z"},
            {"resets_left": 1, "usable_now": true, "ends_at": "2026-10-12T00:00:00Z"}
        ]}}).to_string();
        let mut titles: Vec<_> = parse_claude_resets(&body, now).unwrap().credits.into_iter()
            .map(|c| { assert_eq!(c.expiry, d12); c.title }).collect();
        titles.sort();
        // An unknown type is shown as sent; one that is only a control
        // sequence, or no type at all, has no name.
        assert_eq!(titles, vec![
            None,
            None,
            Some("5-hour reset".to_string()),
            Some("Fable reset".to_string()),
            Some("Full reset".to_string()),
            Some("Weekly reset".to_string()),
            Some("mystery".to_string()),
        ]);
    }

    #[test]
    fn claude_resets_keep_unknown_separate_from_zero_and_dates_optional() {
        let now = iso_epoch("2026-10-10T00:00:00Z").unwrap();
        for body in ["not json", "{}", r#"{"cedar_ember":null}"#,
            r#"{"cedar_ember":{"eligible":false}}"#,
            r#"{"cedar_ember":{"eligible":true}}"#,
            r#"{"cedar_ember":{"eligible":true,"grants":{}}}"#] {
            assert_eq!(parse_claude_resets(body, now), None, "{body}");
        }
        let mut body = serde_json::json!({"cedar_ember":{"eligible":true,"grants":[]}});
        assert_eq!(parse_claude_resets(&body.to_string(), now), Some(ResetBank {left:0, credits: Vec::new()}));
        for count in [serde_json::json!(-1), serde_json::json!(1.5), serde_json::json!("2"), serde_json::Value::Null,
                      serde_json::json!(MOST_RESETS + 1)] {
            body["cedar_ember"]["grants"] = serde_json::json!([{"resets_left":count,"usable_now":true}]);
            assert_eq!(parse_claude_resets(&body.to_string(), now), None);
        }
        // An undated grant is kept, after every dated one, and an unknown
        // type is shown as Claude sent it.
        for date in [serde_json::Value::Null, serde_json::json!("bad date")] {
            body["cedar_ember"]["grants"] = serde_json::json!([
                {"resets_left":1,"usable_now":true,"type":"mystery","ends_at":date},
                {"resets_left":1,"usable_now":true,"type":"full","ends_at":"2026-10-12T00:00:00Z"}
            ]);
            assert_eq!(parse_claude_resets(&body.to_string(), now), Some(ResetBank {
                left: 2,
                credits: vec![grant_of(Some("Full reset"), iso_epoch("2026-10-12T00:00:00Z")), grant_of(Some("mystery"), None)],
            }));
        }
    }

    use super::*;

    fn at(iso: &str) -> f64 {
        iso_epoch(iso).expect(iso)
    }

    #[test]
    fn still_usable_credits_are_counted_soonest_first() {
        let now = at("2026-07-01T00:00:00Z");
        let body = r#"{
            "available_count": 9,
            "credits": [
                {"status":"available","reset_type":"codex_rate_limits",
                 "expires_at":"2026-06-17T00:39:53Z"},
                {"status":"available","reset_type":"codex_rate_limits",
                 "title":"  ",
                 "expires_at":"2026-07-18T00:39:53.731630Z"},
                {"status":"available","reset_type":"codex_rate_limits",
                 "title":"Full reset",
                 "expires_at":"2026-07-12T04:03:43.263391Z"},
                {"status":"redeemed","expires_at":"2026-08-01T00:00:00Z"},
                {"status":"available","expires_at":null},
                {"status":"future_status","expires_at":"2026-07-10T04:03:43Z"}
            ]
        }"#;
        let bank = parse_codex_reset_credits(body, now).expect("a readable inventory");
        // The reported 9 is not the bank: one credit has already expired,
        // one is redeemed, and one has a status this pane does not know.
        // The two that remain, plus the one whose date could not be read,
        // are what is left.
        assert_eq!(bank.left, 3);
        assert_eq!(bank.credits, vec![
            ResetCredit {
                title: Some("Full reset".into()),
                expiry: Some(at("2026-07-12T04:03:43.263391Z")),
            },
            ResetCredit {
                title: None,
                expiry: Some(at("2026-07-18T00:39:53.731630Z")),
            },
            ResetCredit {
                title: None,
                expiry: None,
            },
        ]);
    }

    #[test]
    fn a_title_keeps_its_words_and_drops_control_sequences() {
        let now = at("2026-07-01T00:00:00Z");
        let coloured = parse_codex_reset_credits(
            "{\"available_count\":1,\"credits\":[{\"status\":\"available\",\
             \"title\":\"Full\\u001b[31m reset\",\"expires_at\":\"2026-07-12T00:00:00Z\"}]}",
            now,
        )
        .expect("the coloured title");
        assert_eq!(coloured.credits[0].title.as_deref(), Some("Full reset"));

        let only = parse_codex_reset_credits(
            "{\"available_count\":1,\"credits\":[{\"status\":\"available\",\
             \"title\":\"\\u001b[31m\",\"expires_at\":\"2026-07-12T00:00:00Z\"}]}",
            now,
        )
        .expect("a sequence is not a title");
        assert_eq!(only.credits[0].title, None);

        let osc = parse_codex_reset_credits(
            "{\"available_count\":1,\"credits\":[{\"status\":\"available\",\
             \"title\":\"Full\\u001b]0;x\\u0007 reset\",\"expires_at\":\"2026-07-12T00:00:00Z\"}]}",
            now,
        )
        .expect("the osc title");
        assert_eq!(osc.credits[0].title.as_deref(), Some("Full reset"));

        let broken = parse_codex_reset_credits(
            "{\"available_count\":1,\"credits\":[{\"status\":\"available\",\
             \"title\":\"Full\\nreset\",\"expires_at\":\"2026-07-12T00:00:00Z\"}]}",
            now,
        )
        .expect("the broken title");
        assert_eq!(broken.credits[0].title.as_deref(), Some("Full reset"));
        assert!(
            !broken.credits[0]
                .title
                .as_deref()
                .unwrap()
                .chars()
                .any(char::is_control),
            "a control reached the title"
        );

        let c1 = parse_codex_reset_credits(
            "{\"available_count\":1,\"credits\":[{\"status\":\"available\",\
             \"title\":\"Full\\u009b31m reset\",\"expires_at\":\"2026-07-12T00:00:00Z\"}]}",
            now,
        )
        .expect("the c1 title");
        assert_eq!(c1.credits[0].title.as_deref(), Some("Full reset"));

        let c1_osc = parse_codex_reset_credits(
            "{\"available_count\":1,\"credits\":[{\"status\":\"available\",\
             \"title\":\"Full\\u009d0;x\\u0007 reset\",\"expires_at\":\"2026-07-12T00:00:00Z\"}]}",
            now,
        )
        .expect("the c1 osc title");
        assert_eq!(c1_osc.credits[0].title.as_deref(), Some("Full reset"));
    }

    #[test]
    fn a_credit_expiring_at_this_instant_is_no_longer_in_the_bank() {
        let now = at("2026-07-01T00:00:00Z");
        let body = r#"{
            "available_count": 1,
            "credits": [{"status":"available","expires_at":"2026-07-01T00:00:00Z"}]
        }"#;
        let bank = parse_codex_reset_credits(body, now).expect("the list was readable");
        assert_eq!(bank.left, 0);
        assert!(bank.credits.is_empty());
    }

    #[test]
    fn a_null_credit_list_keeps_the_count_and_invents_no_expiry() {
        let bank = parse_codex_reset_credits(r#"{"available_count":2,"credits":null}"#, 0.0)
            .expect("the count");
        assert_eq!(bank.left, 2);
        assert_eq!(bank.credits, vec![undated(); 2], "null is not a list of credits");
        assert!(parse_codex_reset_credits(r#"{"credits":null}"#, 0.0).is_none());
    }

    #[test]
    fn a_null_count_lets_the_readable_list_supply_the_number() {
        let now = at("2026-07-01T00:00:00Z");
        let bank = parse_codex_reset_credits(
            r#"{"available_count":null,"credits":[
                {"status":"available","expires_at":"2026-07-12T00:00:00Z"},
                {"status":"redeemed","expires_at":"2026-08-01T00:00:00Z"}
            ]}"#,
            now,
        )
        .expect("the list is the count");
        assert_eq!(bank.left, 1);
        assert_eq!(bank.credits, vec![ResetCredit {
            title: None,
            expiry: Some(at("2026-07-12T00:00:00Z")),
        }]);
        assert!(
            parse_codex_reset_credits(
                r#"{"available_count":2.5,"credits":[
                    {"status":"available","expires_at":"2026-07-12T00:00:00Z"}
                ]}"#,
                now,
            )
            .is_none(),
            "a fractional count is not replaced by the list"
        );
    }

    #[test]
    fn an_empty_list_keeps_the_count_the_server_stated() {
        let now = at("2026-07-01T00:00:00Z");
        let none = parse_codex_reset_credits(r#"{"credits":[],"available_count":0}"#, now)
            .expect("a real zero");
        assert_eq!(none.left, 0);
        assert!(none.credits.is_empty());
        let stated = parse_codex_reset_credits(r#"{"credits":[],"available_count":2}"#, now)
            .expect("a count without the credits listed");
        assert_eq!(stated.left, 2);
        assert_eq!(
            stated.credits,
            vec![undated(); 2],
            "two resets, and no expiry was sent for either"
        );
    }

    #[test]
    fn a_summary_with_only_a_count_is_a_bank_without_expiries() {
        let bank = parse_codex_reset_credits(r#"{"available_count":4}"#, 0.0).expect("a summary");
        assert_eq!(bank.left, 4);
        assert_eq!(bank.credits, vec![undated(); 4]);
        // A count no inventory holds is not turned into that many rows.
        let most = format!(r#"{{"available_count":{}}}"#, MOST_RESETS);
        assert_eq!(parse_codex_reset_credits(&most, 0.0).map(|b| b.credits.len() as u64), Some(MOST_RESETS));
        let past = format!(r#"{{"available_count":{}}}"#, MOST_RESETS + 1);
        assert_eq!(parse_codex_reset_credits(&past, 0.0), None);
    }

    fn undated() -> ResetCredit {
        ResetCredit { title: None, expiry: None }
    }

    #[test]
    fn two_codex_credits_ending_together_stay_two_entries() {
        let now = at("2026-07-01T00:00:00Z");
        let bank = parse_codex_reset_credits(
            r#"{"available_count":2,"credits":[
                {"status":"available","title":"Full reset","expires_at":"2026-07-12T00:00:00Z"},
                {"status":"available","title":"Full reset","expires_at":"2026-07-12T00:00:00Z"}
            ]}"#,
            now,
        )
        .expect("a list");
        let one = ResetCredit { title: Some("Full reset".into()), expiry: Some(at("2026-07-12T00:00:00Z")) };
        assert_eq!(bank, ResetBank { left: 2, credits: vec![one.clone(), one] });
    }

    #[test]
    fn a_negative_count_is_not_a_bank() {
        assert!(
            parse_codex_reset_credits(
                r#"{"credits":[{"status":"available","expires_at":null}],"available_count":-1}"#,
                0.0
            )
            .is_none()
        );
        assert!(parse_codex_reset_credits(r#"{"available_count":2.5}"#, 0.0).is_none());
        assert!(parse_codex_reset_credits("not json", 0.0).is_none());
        assert!(parse_codex_reset_credits("{}", 0.0).is_none());
    }

    #[test]
    fn an_expiry_that_cannot_be_read_still_counts_and_keeps_the_other_dates() {
        let now = at("2026-07-01T00:00:00Z");
        let bank = parse_codex_reset_credits(
            r#"{"available_count":2,"credits":[
                {"status":"available","expires_at":"2026-07-12T00:00:00Z"},
                {"status":"available","expires_at":"not-a-time"}
            ]}"#,
            now,
        )
        .expect("both credits stay in the bank");
        assert_eq!(bank.left, 2);
        assert_eq!(bank.credits, vec![
            ResetCredit {
                title: None,
                expiry: Some(at("2026-07-12T00:00:00Z")),
            },
            ResetCredit {
                title: None,
                expiry: None,
            },
        ]);
        let only = parse_codex_reset_credits(
            r#"{"credits":[{"status":"available","expires_at":"not-a-time"}]}"#,
            now,
        )
        .expect("one credit with an unreadable date still counts");
        assert_eq!(only.left, 1);
        assert_eq!(only.credits, vec![ResetCredit {
            title: None,
            expiry: None,
        }]);
        // A number is not the string the inventory sends. It is not turned
        // into a datetime.
        let numbered = parse_codex_reset_credits(
            r#"{"available_count":1,"credits":[{"status":"available","expires_at":1780000000}]}"#,
            now,
        )
        .expect("the credit still counts");
        assert_eq!(numbered.left, 1);
        assert_eq!(numbered.credits, vec![ResetCredit {
            title: None,
            expiry: None,
        }]);
    }


    const PERPLEXITY: &str = r#"{
        "balance_cents": 7250,
        "renewal_date_ts": 1790000000,
        "current_period_purchased_cents": 0,
        "credit_grants": [
            { "type": "recurring", "amount_cents": 10000, "expires_at_ts": 1790000000 },
            { "type": "promotional", "amount_cents": 20000, "expires_at_ts": 1795000000 }
        ],
        "total_usage_cents": 2750
    }"#;

    #[test]
    fn vercel_distinguishes_an_inactive_pass_from_an_older_response() {
        let old = parse_vercel_credits(r#"{"balance":"-0.005","total_used":"19.1"}"#).unwrap();
        assert_eq!(old.balance, "-0.005");
        assert!(matches!(old.pass, TokenPass::Unreported));
        let none = parse_vercel_credits(r#"{"balance":"0","total_used":"0","token_pass":null}"#).unwrap();
        assert!(matches!(none.pass, TokenPass::Inactive));
    }

    #[test]
    fn vercel_rejects_invalid_money_and_broken_passes() {
        let good = serde_json::json!({
            "balance": "8.30", "total_used": "99",
            "token_pass": {"granted": "30", "remaining": "0", "resets_at": "2027-01-05T15:20:00Z"}
        });
        assert!(parse_vercel_credits(&good.to_string()).is_some());
        for (path, invalid) in [
            ("/balance", serde_json::json!(null)),
            ("/balance", serde_json::json!("NaN")),
            ("/balance", serde_json::json!("1e4")),
            ("/total_used", serde_json::json!("-10")),
            ("/total_used", serde_json::json!("12.")),
            ("/token_pass/remaining", serde_json::json!(0)),
            ("/token_pass/granted", serde_json::json!("-2")),
            ("/token_pass/resets_at", serde_json::json!("tomorrow")),
        ] {
            let mut data = good.clone();
            *data.pointer_mut(path).unwrap() = invalid;
            assert!(parse_vercel_credits(&data.to_string()).is_none(), "{path}");
        }
        assert!(parse_vercel_credits(r#"{"balance":"2"}"#).is_none());
    }

    #[test]
    fn perplexity_plan_is_the_session_tier_and_any_status_not_active() {
        let plan = |raw: &str| parse_perplexity_plan(raw);
        assert_eq!(
            plan(r#"{"user":{"subscription_tier":"pro","subscription_status":"active"}}"#).as_deref(),
            Some("Pro")
        );
        assert_eq!(
            plan(r#"{"user":{"subscription_tier":"max","subscription_status":"past_due"}}"#).as_deref(),
            Some("Max (past_due)")
        );
        assert_eq!(plan(r#"{"user":{"subscription_tier":null}}"#), None);
        assert_eq!(plan(r#"{}"#), None);
        // A status that changed type is a changed answer, not an active plan.
        assert_eq!(plan(r#"{"user":{"subscription_tier":"pro","subscription_status":1}}"#), None);
        assert_eq!(
            plan(r#"{"user":{"subscription_tier":"pro","subscription_status":null}}"#).as_deref(),
            Some("Pro")
        );
    }

    #[test]
    fn perplexity_subscription_is_its_interval_and_dates_not_the_offer() {
        let raw = r#"{"billing_interval":"monthly","cancel_at_ts":null,
            "next_billing_date_ts":1794544385,
            "retention_offer":{"discounted_price":{"price_minor_units":1000}}}"#;
        let sub = parse_perplexity_subscription(raw).unwrap();
        assert_eq!(sub.interval.as_deref(), Some("monthly"));
        assert_eq!((sub.next_bill, sub.cancels), (Some(1_794_544_385.0), None));
        assert!(parse_perplexity_subscription(r#"{"retention_offer":{}}"#).is_none());
        // A known field gone to another type is a changed answer, not a
        // reading with its date quietly missing.
        let changed = r#"{"billing_interval":"monthly","next_billing_date_ts":"2026-11-13T00:00:00Z"}"#;
        assert!(parse_perplexity_subscription(changed).is_none());
        // A negative date is a changed answer too, not one left unset.
        let negative = r#"{"billing_interval":"monthly","next_billing_date_ts":-5}"#;
        assert!(parse_perplexity_subscription(negative).is_none());
        // So is a date too far off to draw, which read as a bill with no date.
        let far = r#"{"billing_interval":"monthly","next_billing_date_ts":1e300}"#;
        assert!(parse_perplexity_subscription(far).is_none());
    }

    #[test]
    fn perplexity_quota_is_a_share_used_and_a_reset() {
        let q = parse_perplexity_quota(
            r#"{"percent_used":3,"reset_date":"2026-10-21T04:59:31.996000Z","platform":null}"#,
        )
        .unwrap();
        assert_eq!(q.pct, 3.0);
        assert_eq!(q.resets, Some(1_792_558_771.0));
        let none = parse_perplexity_quota(r#"{"percentUsed":40,"resetDate":null}"#).unwrap();
        assert_eq!((none.pct, none.resets), (40.0, None));
        assert!(parse_perplexity_quota(r#"{"reset_date":"2026-10-21T04:59:31Z"}"#).is_none());
        assert!(parse_perplexity_quota(r#"{"percent_used":3,"reset_date":"Wed"}"#).is_none());
        // Over the limit is kept as sent; a negative share is no reading.
        assert_eq!(parse_perplexity_quota(r#"{"percent_used":120}"#).unwrap().pct, 120.0);
        assert!(parse_perplexity_quota(r#"{"percent_used":-5}"#).is_none());
        // A share too large to draw whole was clipped to a different one.
        assert!(parse_perplexity_quota(r#"{"percent_used":1e300}"#).is_none());
        assert_eq!(parse_perplexity_quota(r#"{"percent_used":9999}"#).unwrap().pct, 9999.0);
    }

    #[test]
    fn perplexity_usage_is_spent_from_the_recurring_pool_first() {
        let c = parse_perplexity_credits(PERPLEXITY, 1_780_000_000.0).unwrap();
        assert_eq!(c.recurring, PerplexityPool { total: 10000.0, used: 2750.0 });
        assert_eq!(c.bonus, PerplexityPool { total: 20000.0, used: 0.0 });
        assert_eq!(c.purchased.total, 0.0);
        assert_eq!(c.renews, Some(1_790_000_000.0));
        assert_eq!(c.bonus_expires, Some(1_795_000_000.0));
        assert!((c.recurring.pct() - 27.5).abs() < 1e-9);
    }

    #[test]
    fn perplexity_spends_recurring_then_purchased_then_bonus() {
        // 9000 used: 5000 recurring, all 3000 purchased, 1000 of the bonus.
        let raw = r#"{"renewal_date_ts":1790000000,"current_period_purchased_cents":3000,
            "credit_grants":[{"type":"recurring","amount_cents":5000},
                             {"type":"promotional","amount_cents":4000}],
            "total_usage_cents":9000}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.recurring.used, 5000.0);
        assert_eq!(c.purchased, PerplexityPool { total: 3000.0, used: 3000.0 });
        assert_eq!(c.bonus, PerplexityPool { total: 4000.0, used: 1000.0 });
        assert_eq!(c.uncovered, 0.0);
    }

    #[test]
    fn a_perplexity_grant_that_says_what_is_left_is_believed_beside_one_that_does_not() {
        // One grant with no remaining_cents threw away every other grant's,
        // and a bought grant 686 spent last month read as untouched.
        let raw = r#"{"total_usage_cents":300,"credit_grants":[
            {"type":"purchased","amount_cents":2000,"remaining_cents":1314,
             "amount_applied_prior_period_cents":686},
            {"type":"recurring","amount_cents":1000}]}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.purchased, PerplexityPool { total: 2000.0, used: 686.0 });
        // This period's 300 took nothing from the bought grant, so it is
        // spread over the one that did not say.
        assert_eq!(c.recurring, PerplexityPool { total: 1000.0, used: 300.0 });
        assert_eq!(c.uncovered, 0.0);
        // A prior-period figure that changed type is a changed answer, not
        // a grant that spent everything this period.
        let changed = raw.replace(r#""amount_applied_prior_period_cents":686"#,
            r#""amount_applied_prior_period_cents":"686""#);
        assert!(parse_perplexity_credits(&changed, 1_780_000_000.0).is_none());
        // Beside a grant of an unknown type, the period's usage could be its,
        // so it is not put on the recurring pool.
        let raw = r#"{"total_usage_cents":50,"credit_grants":[
            {"type":"recurring","amount_cents":1000},
            {"type":"mystery","amount_cents":500}]}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.recurring, PerplexityPool { total: 1000.0, used: 0.0 });
        assert_eq!(c.uncovered, 50.0);
        // Also when every known grant says what is left of it.
        let raw = r#"{"total_usage_cents":50,"credit_grants":[
            {"type":"recurring","amount_cents":1000,"remaining_cents":1000},
            {"type":"mystery","amount_cents":500}]}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.recurring, PerplexityPool { total: 1000.0, used: 0.0 });
        assert_eq!(c.uncovered, 50.0);
        // Usage that grants which all say what is left do not explain is kept.
        let raw = r#"{"total_usage_cents":50,"credit_grants":[
            {"type":"recurring","amount_cents":100,"remaining_cents":100}]}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.recurring, PerplexityPool { total: 100.0, used: 0.0 });
        assert_eq!(c.uncovered, 50.0);
        // An expiry left out is not one that never comes.
        assert!(!c.grants[0].never_expires());
        // A grant that does not say what went before, beside one that does
        // not say what is left, leaves the period's usage unsplit.
        let raw = r#"{"total_usage_cents":300,"credit_grants":[
            {"type":"purchased","amount_cents":2000,"remaining_cents":1314},
            {"type":"recurring","amount_cents":1000}]}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.purchased, PerplexityPool { total: 2000.0, used: 686.0 });
        assert_eq!(c.recurring, PerplexityPool { total: 1000.0, used: 0.0 });
        assert_eq!(c.uncovered, 300.0);
        // A grant that says only what it spent before this period has that
        // spent, and this period's usage goes on top of it.
        let raw = r#"{"total_usage_cents":5,"credit_grants":[
            {"type":"recurring","amount_cents":100,"amount_applied_prior_period_cents":90}]}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.recurring, PerplexityPool { total: 100.0, used: 95.0 });
        let raw = r#"{"total_usage_cents":0,"credit_grants":[
            {"type":"recurring","amount_cents":100,"amount_applied_prior_period_cents":150}]}"#;
        assert!(parse_perplexity_credits(raw, 1_780_000_000.0).is_none());
        // Spent before this period beyond all a grant has spent is a changed answer.
        let raw = r#"{"total_usage_cents":0,"credit_grants":[
            {"type":"recurring","amount_cents":100,"remaining_cents":80,
             "amount_applied_prior_period_cents":50}]}"#;
        assert!(parse_perplexity_credits(raw, 1_780_000_000.0).is_none());
        // Grants that state more spent this period than its total disagree with it.
        let raw = r#"{"total_usage_cents":20,"credit_grants":[
            {"type":"recurring","amount_cents":100,"remaining_cents":50,
             "amount_applied_prior_period_cents":0}]}"#;
        assert!(parse_perplexity_credits(raw, 1_780_000_000.0).is_none());
        // A negative amount or usage is a changed answer, not zero.
        for raw in [
            r#"{"total_usage_cents":-5,"credit_grants":[]}"#,
            r#"{"total_usage_cents":0,"credit_grants":[{"type":"recurring","amount_cents":-100}]}"#,
        ] {
            assert!(parse_perplexity_credits(raw, 1_780_000_000.0).is_none(), "{raw}");
        }
        // A remainder below nothing or above the grant is a changed answer.
        for r in ["-1", "1001"] {
            let raw = format!(r#"{{"total_usage_cents":0,"credit_grants":[
                {{"type":"recurring","amount_cents":1000,"remaining_cents":{r}}}]}}"#);
            assert!(parse_perplexity_credits(&raw, 1_780_000_000.0).is_none(), "{r}");
        }
    }

    #[test]
    fn an_expired_perplexity_promotion_is_not_counted() {
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":10000},
            {"type":"promotional","amount_cents":5000,"expires_at_ts":1700000000}],
            "total_usage_cents":1000}"#;
        let c = parse_perplexity_credits(raw, 1_780_000_000.0).unwrap();
        assert_eq!(c.bonus.total, 0.0);
        assert_eq!(c.bonus_expires, None);
    }

    #[test]
    fn perplexity_purchases_take_the_larger_of_the_grants_and_the_period_figure() {
        let raw = |field: u32| format!(
            r#"{{"current_period_purchased_cents":{field},
                "credit_grants":[{{"type":"purchased","amount_cents":2000}}],
                "total_usage_cents":0}}"#
        );
        assert_eq!(parse_perplexity_credits(&raw(500), 0.0).unwrap().purchased.total, 2000.0);
        assert_eq!(parse_perplexity_credits(&raw(6000), 0.0).unwrap().purchased.total, 6000.0);
    }

    #[test]
    fn perplexity_usage_beyond_every_pool_is_kept_and_unknown_grants_are_counted() {
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":100},
            {"type":"mystery","amount_cents":900}],"total_usage_cents":400}"#;
        let c = parse_perplexity_credits(raw, 0.0).unwrap();
        // The unknown grant could have taken any of it, so none is spread.
        assert_eq!(c.recurring.used, 0.0);
        assert_eq!(c.uncovered, 400.0);
        assert_eq!(c.unknown_grants, 1);
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":100}],
            "total_usage_cents":400}"#;
        let c = parse_perplexity_credits(raw, 0.0).unwrap();
        assert_eq!(c.recurring.used, 100.0);
        assert_eq!(c.uncovered, 300.0);
        // A known grant that says what is left but not what went before:
        // its 50 spent may be from any period, so beside an unknown grant
        // none of this period's 50 is taken as its.
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":100,"remaining_cents":50},
            {"type":"mystery","amount_cents":900}],"total_usage_cents":50}"#;
        let c = parse_perplexity_credits(raw, 0.0).unwrap();
        assert_eq!(c.recurring.used, 50.0);
        assert_eq!(c.uncovered, 50.0);
    }

    #[test]
    fn usage_a_lapsed_bonus_may_have_spent_is_not_put_on_a_live_pool() {
        // A bonus that lapsed this period, still listed, could have spent
        // the period's 100; it read as 100 monthly credits used.
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":1000},
            {"type":"promotional","amount_cents":100,"remaining_cents":0,"expires_at_ts":5}],
            "total_usage_cents":100}"#;
        let c = parse_perplexity_credits(raw, 10.0).unwrap();
        assert_eq!(c.recurring.used, 0.0);
        assert_eq!(c.uncovered, 100.0);
        // Untouched when it lapsed, it spent nothing, and the usage is spread.
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":1000},
            {"type":"promotional","amount_cents":100,"remaining_cents":100,"expires_at_ts":5}],
            "total_usage_cents":100}"#;
        assert_eq!(parse_perplexity_credits(raw, 10.0).unwrap().recurring.used, 100.0);
        // A grant date past what can be drawn is a changed answer.
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":1000,"effective_at_ts":1e14}],
            "total_usage_cents":0}"#;
        assert!(parse_perplexity_credits(raw, 10.0).is_none());
        let raw = r#"{"credit_grants":[{"type":"promotional","amount_cents":10,"expires_at_ts":1e14}],
            "total_usage_cents":0}"#;
        assert!(parse_perplexity_credits(raw, 10.0).is_none());
        // The never-expires marker is not the bonus pool's next expiry.
        let raw = r#"{"credit_grants":[{"type":"promotional","amount_cents":10,"expires_at_ts":253402300799}],
            "total_usage_cents":0}"#;
        assert_eq!(parse_perplexity_credits(raw, 10.0).unwrap().bonus_expires, None);
    }

    #[test]
    fn a_stated_bought_total_stands_beside_grants_of_another_type_that_say_what_is_left() {
        // An exact recurring grant made every grant exact, and that alone
        // dropped the 500 bought credits the answer named.
        let raw = r#"{"credit_grants":[{"type":"recurring","amount_cents":100,"remaining_cents":100}],
            "current_period_purchased_cents":500,"total_usage_cents":0}"#;
        let c = parse_perplexity_credits(raw, 0.0).unwrap();
        assert_eq!(c.purchased.total, 500.0);
        assert_eq!(c.recurring.used, 0.0);
        // A bought grant that says what is left still takes the place of the field.
        let raw = r#"{"credit_grants":[{"type":"purchased","amount_cents":200,"remaining_cents":150}],
            "current_period_purchased_cents":500,"total_usage_cents":0}"#;
        assert_eq!(parse_perplexity_credits(raw, 0.0).unwrap().purchased.total, 200.0);
    }

    #[test]
    fn an_account_with_no_perplexity_credits_is_empty_not_unreadable() {
        let c = parse_perplexity_credits(r#"{"credit_grants":[],"total_usage_cents":0}"#, 0.0).unwrap();
        assert!(c.is_empty());
    }

    #[test]
    fn a_perplexity_answer_in_another_shape_is_not_a_reading() {
        for bad in [
            "<html>",
            "[]",
            r#"{"credit_grants":[]}"#,
            r#"{"total_usage_cents":1}"#,
            r#"{"total_usage_cents":"1","credit_grants":[]}"#,
            r#"{"total_usage_cents":1,"credit_grants":[{"amount_cents":1}]}"#,
            r#"{"total_usage_cents":1,"credit_grants":[{"type":"recurring"}]}"#,
            r#"{"total_usage_cents":1,"credit_grants":[{"type":"recurring","amount_cents":1,"expires_at_ts":"x"}]}"#,
            r#"{"total_usage_cents":1,"renewal_date_ts":"soon","credit_grants":[]}"#,
            // Past what can be held exactly or drawn as a date.
            r#"{"total_usage_cents":1,"renewal_date_ts":1e300,"credit_grants":[]}"#,
            r#"{"total_usage_cents":1,"balance_cents":1e300,"credit_grants":[]}"#,
            r#"{"total_usage_cents":1,"credit_grants":[{"type":"recurring","amount_cents":1e300}]}"#,
        ] {
            assert!(parse_perplexity_credits(bad, 0.0).is_none(), "{bad}");
        }
        // camelCase is the same answer.
        let camel = r#"{"totalUsageCents":5,"creditGrants":[{"type":"recurring","amountCents":10}]}"#;
        assert_eq!(parse_perplexity_credits(camel, 0.0).unwrap().recurring.used, 5.0);
    }

    const NOTION_STATUS: &str = r#"{
      "status": "within_limit",
      "window": { "creditType": "basic_ai_credits", "scope": "per_user", "window": "6h", "used": 42.5, "limit": 100 },
      "resetsInSeconds": 12600,
      "billingPeriodWindow": { "creditType": "basic_ai_credits", "scope": "per_user",
        "cadence": "billing_period", "used": 18.0, "limit": 100, "periodEndMs": 1788000000000 },
      "enforcement": "preview"
    }"#;

    #[test]
    fn a_notion_allowance_gives_both_windows_against_their_own_limits() {
        let a = parse_notion_allowance(NOTION_STATUS).unwrap();
        let rolling = a.rolling.as_ref().unwrap();
        assert_eq!((rolling.used, rolling.limit, rolling.span.as_str()), (42.5, 100.0, "6h"));
        assert_eq!(a.resets_in, Some(12600.0));
        let period = a.period.as_ref().unwrap();
        assert_eq!(period.ends, Some(1_788_000_000.0));
        assert_eq!(a.enforcement, "preview");
        // A limit that is not 100 is still a fraction of that limit.
        let other = NOTION_STATUS.replace("\"used\": 42.5, \"limit\": 100", "\"used\": 50, \"limit\": 200");
        assert_eq!(parse_notion_allowance(&other).unwrap().rolling.unwrap().pct(), 25.0);
    }

    #[test]
    fn a_notion_answer_with_no_window_is_not_an_allowance() {
        // An error envelope must not read as nothing used.
        assert!(parse_notion_allowance(r#"{"errorId":"x","name":"UnauthorizedError"}"#).is_none());
        assert!(parse_notion_allowance("<html>").is_none());
        // A zero limit has no fraction to draw.
        assert!(parse_notion_allowance(r#"{"window":{"used":1,"limit":0}}"#).is_none());
        // A plan with no allowance says so, and that is an answer.
        let none = parse_notion_allowance(r#"{"status":"not_applicable"}"#).unwrap();
        assert!(none.not_applicable() && none.rolling.is_none());
    }

    #[test]
    fn a_notion_window_length_is_read_from_its_own_token() {
        assert_eq!(notion_span_secs("6h"), Some(21600.0));
        assert_eq!(notion_span_secs("30m"), Some(1800.0));
        assert_eq!(notion_span_secs("1d"), Some(86400.0));
        for bad in ["", "h", "6", "0h", "6y"] {
            assert_eq!(notion_span_secs(bad), None, "{bad}");
        }
    }

    const NOTION_SPACES: &str = r#"{
      "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee": {
        "notion_user": { "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee":
          { "value": { "value": { "id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "email": "person@example.com" } } } },
        "space": {
          "66666666-7777-8888-9999-aaaaaaaaaaaa": { "value": { "value":
            { "id": "66666666-7777-8888-9999-aaaaaaaaaaaa", "name": "Personal", "subscription_tier": "free" } } },
          "11111111-2222-3333-4444-555555555555": { "value":
            { "id": "11111111-2222-3333-4444-555555555555", "name": "Acme", "subscription_tier": "business" } }
        }
      }
    }"#;

    #[test]
    fn notion_spaces_are_read_for_the_user_the_answer_names() {
        let (email, spaces) = parse_notion_spaces(NOTION_SPACES).unwrap();
        assert_eq!(email, "person@example.com");
        let names: Vec<&str> = spaces.iter().map(|s| s.name.as_str()).collect();
        // Both record shapes, the nested and the flat one.
        assert_eq!(names, ["Acme", "Personal"]);
        // Two users and neither naming itself is ambiguous, so it is refused
        // rather than guessed at.
        let two = r#"{"u1":{"space":{}},"u2":{"space":{}}}"#;
        assert!(parse_notion_spaces(two).is_none());
        // One key naming nobody is how older answers looked.
        assert_eq!(parse_notion_spaces(r#"{"u1":{"space":{}}}"#).unwrap().1.len(), 0);
    }

    #[test]
    fn a_notion_window_label_cannot_drive_the_terminal() {
        // The rolling window's length is drawn as its lane's label.
        let raw = r#"{"status":"within_limit",
            "window":{"window":"6\u001b]0;pwned\u0007h\n","used":1,"limit":10}}"#;
        let a = parse_notion_allowance(raw).unwrap();
        let span = a.rolling.unwrap().span;
        assert!(!span.chars().any(char::is_control), "{span:?}");
        assert!(span.starts_with("6h"), "{span:?}");
    }

    #[test]
    fn a_notion_workspace_name_cannot_drive_the_terminal() {
        // The name is drawn on the tab, and a JSON escape can carry an OSC or
        // a newline straight to the terminal.
        let raw = r#"{"u1":{"notion_user":{"u1":{"value":{"id":"u1","email":"a\u001b[2J@b.c"}}},
            "space":{"s1":{"value":{"id":"s1","name":"Ac\u001b]0;pwned\u0007me\nCo",
            "subscription_tier":"busi\u009bness"}}}}}"#;
        let (email, spaces) = parse_notion_spaces(raw).unwrap();
        assert_eq!(email, "a@b.c");
        assert_eq!(spaces[0].name, "Acme Co");
        assert!(!spaces[0].tier.chars().any(char::is_control), "{:?}", spaces[0].tier);
    }

    #[test]
    fn the_notion_workspace_asked_about_is_the_named_one_else_one_with_an_allowance() {
        let (_, spaces) = parse_notion_spaces(NOTION_SPACES).unwrap();
        assert_eq!(pick_notion_space(&spaces, "").unwrap().name, "Acme");
        // Named, with or without dashes, in any case.
        assert_eq!(
            pick_notion_space(&spaces, "66666666777788889999AAAAAAAAAAAA").unwrap().name,
            "Personal"
        );
        assert_eq!(
            pick_notion_space(&spaces, "66666666-7777-8888-9999-aaaaaaaaaaaa").unwrap().name,
            "Personal"
        );
        // A name the account cannot see falls back to the automatic choice.
        assert_eq!(pick_notion_space(&spaces, "nope").unwrap().name, "Acme");
        assert!(pick_notion_space(&[], "").is_none());
    }
    #[test]
    fn a_devin_quota_keeps_the_percents_it_was_sent() {
        let q = parse_devin_quota(
            r#"{"daily_percentage":0.4,"weekly_percentage":42,"daily_reset_at":"2026-09-30T00:00:00Z",
                "weekly_reset_at":1700000000000,"hide_daily_quota":false,"overage_balance":12.5,
                "is_quota_plan":true,"plan":"pro_plus"}"#,
        )
        .unwrap();
        // 0.4 stays 0.4. Multiplying a sub-one percent by 100 would draw 40%.
        assert_eq!(q.daily.as_ref().map(|w| w.pct), Some(0.4));
        assert_eq!(q.weekly.as_ref().map(|w| w.pct), Some(42.0));
        assert!(q.daily.as_ref().unwrap().reset.is_some());
        // Above 10_000_000_000 the reset is milliseconds.
        assert_eq!(q.weekly.as_ref().unwrap().reset, Some(1_700_000_000.0));
        assert!(!q.daily_hidden);
        assert_eq!(q.balance, Some(12.5));
        assert_eq!(q.plan.as_deref(), Some("pro_plus"));
    }

    #[test]
    fn a_hidden_devin_daily_is_omitted_and_a_missing_balance_is_not_zero() {
        let hidden = parse_devin_quota(
            r#"{"daily_percentage":40,"weekly_percentage":0,"hide_daily_quota":true}"#,
        )
        .unwrap();
        assert!(hidden.daily.is_none());
        assert!(hidden.daily_hidden);
        // The zero was sent. It is not the stand-in for a window that was left out.
        assert_eq!(hidden.weekly.as_ref().map(|w| w.pct), Some(0.0));
        assert_eq!(hidden.balance, None);
        // Only a JSON boolean true hides the daily window.
        let kept = parse_devin_quota(
            r#"{"daily_percentage":40,"weekly_percentage":1,"hide_daily_quota":"true"}"#,
        )
        .unwrap();
        assert_eq!(kept.daily.as_ref().map(|w| w.pct), Some(40.0));
        let cents =
            parse_devin_quota(r#"{"weekly_percentage":1,"overage_balance_cents":250}"#).unwrap();
        assert!(cents.daily.is_none() && !cents.daily_hidden);
        assert_eq!(cents.balance, Some(2.5));
        assert!(parse_devin_quota(r#"{"hide_daily_quota":true,"daily_percentage":40}"#).is_none());
    }

    #[test]
    fn a_devin_nested_window_is_used_only_when_the_top_level_percent_is_absent() {
        let q = parse_devin_quota(
            r#"{"quota_usage":{"daily_quota":{"used":3,"limit":10,"daily_reset_at":1700000000},
                "weekly_quota":{"remaining_percent":25},"plan_name":"nested"}}"#,
        )
        .unwrap();
        assert_eq!(q.daily.as_ref().map(|w| w.pct), Some(30.0));
        assert_eq!(q.daily.as_ref().unwrap().reset, Some(1_700_000_000.0));
        assert_eq!(q.weekly.as_ref().map(|w| w.pct), Some(75.0));
        // The plan key has to be at the top. A nested one is a different object.
        assert!(q.plan.is_none());
        let top = parse_devin_quota(
            r#"{"daily_percentage":8,"quota_usage":{"daily_quota":{"used_percent":90}}}"#,
        )
        .unwrap();
        assert_eq!(top.daily.as_ref().map(|w| w.pct), Some(8.0));
        assert!(top.weekly.is_none());
    }

    #[test]
    fn a_devin_cli_credentials_file_gives_up_only_its_api_key() {
        assert_eq!(
            parse_devin_cli_token(
                "windsurf_api_key = \"tok_1\"\napi_server_url = \"https://x\"\n",
            )
            .as_deref(),
            Some("tok_1")
        );
        // Single quotes, no spaces around `=`, a trailing comment, and a
        // lookalike key that must not match.
        assert_eq!(
            parse_devin_cli_token("other_api_key=\"nope\"\nwindsurf_api_key='tok_2' # c")
                .as_deref(),
            Some("tok_2")
        );
        // A `#` inside the quotes is part of the token, not a comment.
        assert_eq!(
            parse_devin_cli_token("windsurf_api_key = \"tok#3\"").as_deref(),
            Some("tok#3")
        );
        assert!(parse_devin_cli_token("api_server_url = \"https://x\"").is_none());
        assert!(parse_devin_cli_token("[devin]\n# windsurf_api_key = \"x\"").is_none());
        assert!(parse_devin_cli_token("windsurf_api_key = \"\"").is_none());
    }

    #[test]
    fn a_devin_cli_config_names_its_organization_and_nothing_else() {
        assert_eq!(
            parse_devin_cli_org(r#"{"devin":{"org_id":"org-abc"},"version":1}"#).as_deref(),
            Some("org-abc")
        );
        assert!(parse_devin_cli_org(r#"{"devin":{}}"#).is_none());
        // The same key at the top level is not the organization.
        assert!(parse_devin_cli_org(r#"{"org_id":"org-abc"}"#).is_none());
        assert!(parse_devin_cli_org(r#"{"devin":{"org_id":"  "}}"#).is_none());
        assert!(parse_devin_cli_org("not json").is_none());
    }

    #[test]
    fn factory_rate_limits_keep_each_standard_window_and_skip_an_empty_core() {
        let body = r#"{"usesTokenRateLimitsBilling":true,"extraUsageBalanceCents":0,
            "overagePreference":"on_demand",
            "limits":{"standard":{
                "fiveHour":{"usedPercent":10,"secondsRemaining":1000},
                "weekly":{"usedPercent":20,"windowEnd":1700000000000},
                "monthly":{"usedPercent":0,"windowEnd":1600000000}}}}"#;
        let b = parse_factory_billing_limits(body).unwrap();
        assert_eq!(b.standard.five_hour.as_ref().map(|w| w.pct), Some(10.0));
        assert_eq!(
            b.standard.five_hour.as_ref().unwrap().seconds_remaining,
            Some(1000.0)
        );
        assert_eq!(
            b.standard.weekly.as_ref().unwrap().window_end,
            Some(1_700_000_000.0)
        );
        // A past windowEnd is kept. The percent sent beside it stays 0, which was sent.
        assert_eq!(
            b.standard.monthly.as_ref().map(|w| (w.pct, w.window_end)),
            Some((0.0, Some(1_600_000_000.0)))
        );
        assert!(b.core.is_none());
        assert_eq!(b.balance, Some(0.0));
        assert_eq!(b.overage_preference.as_deref(), Some("on_demand"));
        let empty_core = r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{
            "fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}},
            "core":{"fiveHour":{"usedPercent":0},"weekly":{"usedPercent":0},"monthly":{"usedPercent":0}}}}"#;
        assert!(parse_factory_billing_limits(empty_core)
            .unwrap()
            .core
            .is_none());
        let partial_core = r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{
            "fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}},
            "core":{"weekly":{"usedPercent":4,"secondsRemaining":50}}}}"#;
        let core = parse_factory_billing_limits(partial_core)
            .unwrap()
            .core
            .unwrap();
        assert!(core.five_hour.is_none() && core.monthly.is_none());
        assert_eq!(core.weekly.as_ref().map(|w| w.pct), Some(4.0));
        // A bare 0% has none of the fields the empty-pool rule treats as
        // data, so a neighbouring window does not turn it into a bar.
        let bare_zero = r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{
            "fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}},
            "core":{"fiveHour":{"usedPercent":0},"weekly":{"usedPercent":4,"secondsRemaining":50}}}}"#;
        let beside = parse_factory_billing_limits(bare_zero)
            .unwrap()
            .core
            .unwrap();
        assert!(beside.five_hour.is_none());
        assert_eq!(beside.weekly.as_ref().map(|w| w.pct), Some(4.0));
        // A 0% sent with a windowEnd is a real reading. The date is what
        // makes the window data, and the percent stays 0.
        let dated_zero = r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{
            "fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}},
            "core":{"fiveHour":{"usedPercent":0,"windowEnd":4102444800000},"weekly":{"usedPercent":4}}}}"#;
        let dated = parse_factory_billing_limits(dated_zero)
            .unwrap()
            .core
            .unwrap();
        assert_eq!(dated.five_hour.as_ref().map(|w| w.pct), Some(0.0));
        assert_eq!(dated.weekly.as_ref().map(|w| w.pct), Some(4.0));
        // A 0% whose only extra field is a non-positive secondsRemaining
        // has no reset once that field is dropped, so it is not a bar.
        for seconds in ["0", "-5"] {
            let dead = format!(
                r#"{{"usesTokenRateLimitsBilling":true,"limits":{{"standard":{{
                "fiveHour":{{"usedPercent":1}},"weekly":{{"usedPercent":1}},"monthly":{{"usedPercent":1}}}},
                "core":{{"fiveHour":{{"usedPercent":0,"secondsRemaining":{seconds}}},"weekly":{{"usedPercent":4}}}}}}}}"#
            );
            let core = parse_factory_billing_limits(&dead).unwrap().core.unwrap();
            assert!(core.five_hour.is_none(), "secondsRemaining {seconds}");
            assert_eq!(core.weekly.as_ref().map(|w| w.pct), Some(4.0));
        }
        let counting = r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{
            "fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}},
            "core":{"fiveHour":{"usedPercent":0,"secondsRemaining":50}}}}"#;
        let live = parse_factory_billing_limits(counting)
            .unwrap()
            .core
            .unwrap();
        assert_eq!(
            live.five_hour
                .as_ref()
                .map(|w| (w.pct, w.seconds_remaining)),
            Some((0.0, Some(50.0)))
        );
        let partial = parse_factory_billing_limits(
            r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{"fiveHour":{"usedPercent":1},"weekly":{"usedPercent":2}}}}"#,
        )
        .unwrap();
        assert_eq!(
            partial.standard.five_hour.as_ref().map(|w| w.pct),
            Some(1.0)
        );
        assert_eq!(partial.standard.weekly.as_ref().map(|w| w.pct), Some(2.0));
        assert!(partial.standard.monthly.is_none());
        assert!(parse_factory_billing_limits(
            r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{"fiveHour":{},"weekly":{"secondsRemaining":1}}}}"#
        )
        .is_none());
        assert!(parse_factory_billing_limits(
            r#"{"usesTokenRateLimitsBilling":false,"limits":{"standard":{"fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}}}}"#
        )
        .is_none());
        let no_cents = r#"{"usesTokenRateLimitsBilling":true,"limits":{"standard":{
            "fiveHour":{"usedPercent":1},"weekly":{"usedPercent":1},"monthly":{"usedPercent":1}}}}"#;
        assert_eq!(
            parse_factory_billing_limits(no_cents).unwrap().balance,
            None
        );
    }

    #[test]
    fn a_legacy_factory_percent_comes_from_the_ratio_or_not_at_all() {
        let usage = parse_factory_usage(
            r#"{"usage":{"endDate":1700000000000,
                "standard":{"userTokens":10,"totalAllowance":100,"usedRatio":0.10,"orgTotalTokensUsed":40},
                "premium":{"userTokens":5,"totalAllowance":100,"usedRatio":0}}}"#,
        )
        .unwrap();
        assert_eq!(usage.end, Some(1_700_000_000.0));
        assert_eq!(usage.standard.pct, Some(10.0));
        assert_eq!(usage.standard.org_tokens, Some(40.0));
        // A zero ratio with tokens already spent falls through to the counts.
        let spent = parse_factory_usage(
            r#"{"usage":{"standard":{"userTokens":25,"totalAllowance":100,"usedRatio":0}}}"#,
        )
        .unwrap();
        assert_eq!(spent.standard.pct, Some(25.0));
        assert!(spent.premium.pct.is_none());
        assert_eq!(spent.premium.org_tokens, None);
        let missing = parse_factory_usage(r#"{"usage":{"standard":{"userTokens":25}}}"#).unwrap();
        assert!(missing.standard.pct.is_none());
        assert!(!missing.standard.unlimited);
        let huge = parse_factory_usage(
            r#"{"usage":{"standard":{"userTokens":10,"totalAllowance":1000000000001,"usedRatio":0.5}}}"#,
        )
        .unwrap();
        assert!(huge.standard.pct.is_none() && huge.standard.unlimited);
        // Outside 0–1 the ratio is not read as an already-percent.
        let odd = parse_factory_usage(r#"{"usage":{"premium":{"usedRatio":40}}}"#).unwrap();
        assert!(odd.premium.pct.is_none());
        assert!(parse_factory_usage(r#"{"limits":{}}"#).is_none());
    }

    #[test]
    fn factory_auth_keeps_the_labels_and_the_user_id_and_drops_the_rest() {
        let auth = parse_factory_auth(
            r#"{"organization":{"id":"org_1","name":"Acme","subscription":{"factoryTier":"pro",
                "orbSubscription":{"status":"active","plan":{"id":"plan_1","name":"Factory Pro"}}}},
                "userProfile":{"id":"user-1","email":"a@b.c"},"featureFlags":{"x":true}}"#,
        )
        .unwrap();
        assert_eq!(auth.org.as_deref(), Some("Acme"));
        assert_eq!(auth.tier.as_deref(), Some("pro"));
        assert_eq!(auth.plan.as_deref(), Some("Factory Pro"));
        assert_eq!(auth.user_id.as_deref(), Some("user-1"));
        assert!(parse_factory_auth(r#"{"featureFlags":{}}"#).is_none());
    }

    #[test]
    fn a_factory_dotenv_line_is_the_key_and_nothing_else_in_the_file() {
        assert_eq!(
            parse_factory_dotenv("# comment\n\nexport FACTORY_API_KEY=\"abc\"\nOTHER=1\n")
                .as_deref(),
            Some("abc")
        );
        assert_eq!(
            parse_factory_dotenv("FACTORY_API_KEY='xyz' # trailing\n").as_deref(),
            Some("xyz")
        );
        assert_eq!(parse_factory_dotenv("FACTORY_API_KEY=\n").as_deref(), None);
        assert_eq!(
            parse_factory_dotenv("# FACTORY_API_KEY=nope\n").as_deref(),
            None
        );
        assert_eq!(format_balance(2.5), "2.5");
        assert_eq!(format_balance(0.0), "0");
        assert!(!format_balance(12.5).contains('$'));
    }

    #[test]
    fn claude_plan_names_follow_the_ids_shipped_on_31_oct_2026() {
        assert_eq!(
            parse_claude_plan("max", "default_claude_max_20x"),
            Some("Ultra")
        );
        assert_eq!(
            parse_claude_plan("max", "default_claude_max_5x"),
            Some("Max")
        );
        assert_eq!(parse_claude_plan("pro", ""), Some("Pro"));
        assert_eq!(parse_claude_plan("pro", "default_claude_max_20x"), Some("Pro"));
        // A later tier with the same suffix, still not a guess at a new name.
        assert_eq!(parse_claude_plan("max", "other_max_20x"), Some("Ultra"));
        assert_eq!(parse_claude_plan("max", "other_max_5x"), Some("Max"));
        // The server naming the plan, whenever that id arrives.
        assert_eq!(parse_claude_plan("ultra", ""), Some("Ultra"));
        assert_eq!(parse_claude_plan("max", "default_claude_ultra"), Some("Ultra"));
        assert_eq!(parse_claude_plan("max", "ultra"), Some("Ultra"));
    }

    #[test]
    fn an_unrecognised_claude_plan_is_not_given_a_name() {
        assert_eq!(parse_claude_plan("team", "default_claude_team"), None);
        assert_eq!(parse_claude_plan("max", ""), None);
        assert_eq!(parse_claude_plan("max", "default_claude_max"), None);
        assert_eq!(parse_claude_plan("Max", "default_claude_max_20x"), None);
        assert_eq!(parse_claude_plan("MAX", "default_claude_max_5x"), None);
        // An effort mode, not a plan. Matching it would invent Ultra.
        assert_eq!(parse_claude_plan("max", "ultra_effort"), None);
        assert_eq!(parse_claude_plan("ultra_effort", ""), None);
        assert_eq!(parse_claude_plan("free", ""), None);
        assert_eq!(parse_claude_plan("", "default_claude_max_20x"), None);
    }
}
