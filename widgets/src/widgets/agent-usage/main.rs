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

//! How much the coding agents on this machine have been used.
//!
//! A port of usage.py. One tab per agent, because they do not agree on what
//! usage even means: one counts tokens, another counts lines it wrote, and
//! several publish nothing at all outside their own session. An agent that
//! exposes nothing says so rather than showing a plausible zero.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use chrono::{Datelike, Duration as Days, Local, NaiveDate, TimeZone, Utc};
use opscope_core as tc;

const SETTINGS: tc::SettingsSpec = tc::SettingsSpec {
    widget: "agent-usage",
    section: "agent_usage",
    legacy_section: Some("usage"),
    schema: include_str!("settings.json"),
    catalogues: &[("rates", LIST_RATES)],
    discover: &[],
};
use opscope_core::now;

/// The priced kinds, in the order every rate card lists them.
const RATE_KINDS: &[&str] = &[
    "input",
    "output",
    "cache_read",
    "cache_write",
    "cache_write_1h",
];

const LIST_RATES_AS_OF: &str = "14 Oct 2026";
/// Models known to have no published price: prefix matching would otherwise
/// hand gpt-5.3-codex-spark its family's rate, and Spark is explicitly not
/// on the API. Naming them makes them report as unpriced rather than as a
/// number nobody published.
///
/// Retired and shut-down models are here too. They mostly match nothing in
/// the table anyway, but saying so is the difference between "we checked and
/// there is no price" and "we forgot" - and the next person to widen a key
/// would otherwise have no way to tell those apart.
const NO_PUBLISHED_PRICE: &[&str] = &[
    "gpt-5.3-codex-spark",
    "codex-auto-review",
    "gpt-5.4-cyber",
    "gpt-oss-120b",
    "gpt-oss-20b",
    "claude-mythos-preview",
    "grok-4",
    "grok-3",
    "grok-2",
    "grok-4-0709",
    "gemini-2.0-flash",
    "gemini-2.0-flash-lite",
    "gemini-3-pro-preview",
    // Never published — 3.8 ships as one model — but gemini-3.8-flash is a
    // substring of this id, so without a name here the new row would meter
    // an unpublished variant at flash rates.
    "gemini-3.8-flash-lite",
    "gemma-4",
];

/// Published list prices, US$ per million tokens, from the vendors' own
/// pricing pages on the date above. They are shipped because they are
/// published facts with a citable source, not a guess - but they go stale
/// silently, so the date is carried onto the screen with them and config
/// overrides any line.
///
/// Cache writes come in two durations at different prices, and the
/// transcripts record which was taken per iteration, so both are carried
/// and neither is assumed. An absent kind means the vendor does not charge
/// for it or does not publish it; a zero would mean they publish it as free,
/// and those are the same number for opposite reasons.
///
/// OpenAI charged nothing for cache writes until the 5.6 family, which
/// publishes one - so 5.6 carries cache_write and the older families still
/// do not. Reading "OpenAI does not charge for cache writes" as a standing
/// fact is what left the four 5.6 rows short after the price moved.
///
/// gpt-5.6-sol's row is a promotional price: OpenAI cut it from 5 / 30 /
/// 0.50 on 21 Aug 2026 and says the promotion runs at least through 21 Nov
/// 2026. It is carried because it is the only price the page shows and the
/// one the meter actually bills at; the pre-promotion figures are in
/// wiki/model-prices.md so the row can be put back when it lapses, and
/// nothing here should be "corrected" back to them before then.
///
/// What this shape cannot express: long context is a different rate rather
/// than a surcharge, and above the threshold - 272k for most OpenAI models,
/// 200k for 5.6, Grok and the Gemini Pros - the *whole* request bills at
/// roughly double. One rate per kind therefore understates a long
/// conversation. The full tables are in wiki/model-prices.md.
const LIST_RATES: tc::Catalogue = &[
    (
        // Short-context standard rates. Astra prices long context as its own
        // tier rather than a surcharge - 20 / 75 / 2 / 25 above 272K input
        // tokens, against 10 / 50 / 1 / 12.50 below it - which is the shape
        // the note above says this table cannot express. The long column is
        // in wiki/model-prices.md; carrying the short one understates a long
        // conversation and never overstates a short one, which is the same
        // trade every other OpenAI row here already makes.
        "gpt-6-astra",
        "OpenAI",
        &[("input", 10.0), ("output", 50.0), ("cache_read", 1.0), ("cache_write", 12.50)],
    ),
    (
        // Short-context standard rates. Above 272K the whole request is
        // 4 / 15 / 0.20 / 5 — output 1.5x, the rest double — which this
        // table cannot express; that column is in wiki/model-prices.md.
        // gpt-6-sol is not a substring of this id, so that row cannot price
        // it, and the cache-read rate is $0.10 against gpt-6-sol's $0.20,
        // so inheriting would be wrong even if the match worked. A missing
        // line costs the tokens zero.
        "gpt-6.1-sol",
        "OpenAI",
        &[("input", 2.0), ("output", 10.0), ("cache_read", 0.10), ("cache_write", 2.50)],
    ),
    (
        // Short-context standard rates. Above 272K the whole request is
        // 4 / 15 / 0.40 / 5 — output 1.5x, the rest double — which this
        // table cannot express; that column is in wiki/model-prices.md.
        // gpt-5.6-sol is not a substring of this id, so the 5.6 row cannot
        // price it, and a missing line costs the tokens zero.
        "gpt-6-sol",
        "OpenAI",
        &[("input", 2.0), ("output", 10.0), ("cache_read", 0.20), ("cache_write", 2.50)],
    ),
    (
        // Same shape as sol: short context only, long context (0.20 / 0.75 /
        // 0.02 / 0.25 above 272K) in the wiki. gpt-5.6-luna is not a
        // substring of this id, so the 5.6 row cannot price it.
        "gpt-6-luna",
        "OpenAI",
        &[("input", 0.10), ("output", 0.50), ("cache_read", 0.01), ("cache_write", 0.125)],
    ),
    (
        "gpt-5.6-sol",
        "OpenAI",
        &[("input", 4.0), ("output", 20.0), ("cache_read", 0.40), ("cache_write", 5.0)],
    ),
    (
        "gpt-5.6-terra",
        "OpenAI",
        &[("input", 2.0), ("output", 12.0), ("cache_read", 0.20), ("cache_write", 2.50)],
    ),
    (
        "gpt-5.6-luna",
        "OpenAI",
        &[("input", 0.20), ("output", 1.20), ("cache_read", 0.02), ("cache_write", 0.25)],
    ),
    (
        "gpt-5.6-cyber",
        "OpenAI",
        &[("input", 12.50), ("output", 75.0), ("cache_read", 1.25), ("cache_write", 15.625)],
    ),
    ("gpt-5.5-pro", "OpenAI", &[("input", 30.0), ("output", 180.0)]),
    ("gpt-5.5-cyber", "OpenAI", &[("input", 12.50), ("output", 75.0), ("cache_read", 1.25)]),
    ("gpt-5.5", "OpenAI", &[("input", 5.0), ("output", 30.0), ("cache_read", 0.50)]),
    ("gpt-5.4-mini", "OpenAI", &[("input", 0.75), ("output", 4.50), ("cache_read", 0.075)]),
    ("gpt-5.4-nano", "OpenAI", &[("input", 0.20), ("output", 1.25), ("cache_read", 0.02)]),
    ("gpt-5.4-pro", "OpenAI", &[("input", 30.0), ("output", 180.0)]),
    ("gpt-5.4", "OpenAI", &[("input", 2.50), ("output", 15.0), ("cache_read", 0.25)]),
    ("gpt-5.3-codex", "OpenAI", &[("input", 1.75), ("output", 14.0), ("cache_read", 0.175)]),
    ("gpt-5.2-pro", "OpenAI", &[("input", 21.0), ("output", 168.0)]),
    ("gpt-5.2-codex", "OpenAI", &[("input", 1.75), ("output", 14.0), ("cache_read", 0.175)]),
    ("gpt-5.2", "OpenAI", &[("input", 1.75), ("output", 14.0), ("cache_read", 0.175)]),
    ("gpt-5.1-codex-max", "OpenAI", &[("input", 1.25), ("output", 10.0), ("cache_read", 0.125)]),
    ("gpt-5.1-codex-mini", "OpenAI", &[("input", 0.25), ("output", 2.0), ("cache_read", 0.025)]),
    ("gpt-5.1-codex", "OpenAI", &[("input", 1.25), ("output", 10.0), ("cache_read", 0.125)]),
    ("gpt-5.1", "OpenAI", &[("input", 1.25), ("output", 10.0), ("cache_read", 0.125)]),
    ("gpt-5-codex", "OpenAI", &[("input", 1.25), ("output", 10.0), ("cache_read", 0.125)]),
    ("gpt-5-mini", "OpenAI", &[("input", 0.25), ("output", 2.0), ("cache_read", 0.025)]),
    ("gpt-5-nano", "OpenAI", &[("input", 0.05), ("output", 0.40), ("cache_read", 0.005)]),
    ("gpt-5-pro", "OpenAI", &[("input", 15.0), ("output", 120.0)]),
    ("gpt-5", "OpenAI", &[("input", 1.25), ("output", 10.0), ("cache_read", 0.125)]),
    ("codex-mini-latest", "OpenAI", &[("input", 1.50), ("output", 6.0), ("cache_read", 0.375)]),
    // Older families, carried because a client that lets you pick a model -
    // Cursor and Copilot both do - can still be pointed at one of these, and
    // an unpriced row would read as "nobody used it" rather than "we did not
    // look it up". o1 and o3 are the shortest keys in the table; an exact
    // match is tried before any substring, so they cannot shadow o1-pro or
    // o3-mini, and no vendor ships a model whose name contains either.
    ("gpt-4.1-mini", "OpenAI", &[("input", 0.40), ("output", 1.60), ("cache_read", 0.10)]),
    ("gpt-4.1-nano", "OpenAI", &[("input", 0.10), ("output", 0.40), ("cache_read", 0.025)]),
    ("gpt-4.1", "OpenAI", &[("input", 2.0), ("output", 8.0), ("cache_read", 0.50)]),
    ("gpt-4o-mini", "OpenAI", &[("input", 0.15), ("output", 0.60), ("cache_read", 0.075)]),
    ("gpt-4o", "OpenAI", &[("input", 2.50), ("output", 10.0), ("cache_read", 1.25)]),
    ("o1-pro", "OpenAI", &[("input", 150.0), ("output", 600.0)]),
    ("o1", "OpenAI", &[("input", 15.0), ("output", 60.0), ("cache_read", 7.50)]),
    ("o3-pro", "OpenAI", &[("input", 20.0), ("output", 80.0)]),
    ("o3-mini", "OpenAI", &[("input", 1.10), ("output", 4.40), ("cache_read", 0.55)]),
    ("o3", "OpenAI", &[("input", 2.0), ("output", 8.0), ("cache_read", 0.50)]),
    ("o4-mini", "OpenAI", &[("input", 1.10), ("output", 4.40), ("cache_read", 0.275)]),
    // Fable 5.1 and Mythos 5.1 read cache at 0.025x input - $0.25, against
    // the 0.1x every other Anthropic row follows - and the vendor says so
    // in a footnote of its own. It is not a typo for 1.00. Both keys must
    // sit in the table: claude-fable-5 is a prefix of claude-fable-5-1, so
    // without its own row 5.1 would inherit Fable 5's reads at four times
    // the price, with every other kind looking right.
    (
        "claude-fable-5-1",
        "Anthropic",
        &[("input", 10.0), ("output", 50.0), ("cache_write", 12.50), ("cache_read", 0.25), ("cache_write_1h", 20.0)],
    ),
    (
        "claude-mythos-5-1",
        "Anthropic",
        &[("input", 10.0), ("output", 50.0), ("cache_write", 12.50), ("cache_read", 0.25), ("cache_write_1h", 20.0)],
    ),
    (
        "claude-fable-5",
        "Anthropic",
        &[("input", 10.0), ("output", 50.0), ("cache_write", 12.50), ("cache_read", 1.0), ("cache_write_1h", 20.0)],
    ),
    (
        "claude-mythos-5",
        "Anthropic",
        &[("input", 10.0), ("output", 50.0), ("cache_write", 12.50), ("cache_read", 1.0), ("cache_write_1h", 20.0)],
    ),
    (
        // claude-opus-5 is a prefix of this id. Without the row, 5.5 inherits
        // Opus 5 and every kind is high — cache reads most of all, $0.50
        // against the published $0.20, which is 0.05x input rather than the
        // 0.1x every earlier Opus follows. Fast mode ($8/$40) is not carried.
        "claude-opus-5-5",
        "Anthropic",
        &[("input", 4.0), ("output", 20.0), ("cache_write", 5.0), ("cache_read", 0.20), ("cache_write_1h", 8.0)],
    ),
    (
        "claude-opus-5",
        "Anthropic",
        &[("input", 5.0), ("output", 25.0), ("cache_write", 6.25), ("cache_read", 0.50), ("cache_write_1h", 10.0)],
    ),
    (
        "claude-opus-4-8",
        "Anthropic",
        &[("input", 5.0), ("output", 25.0), ("cache_write", 6.25), ("cache_read", 0.50), ("cache_write_1h", 10.0)],
    ),
    (
        "claude-opus-4-7",
        "Anthropic",
        &[("input", 5.0), ("output", 25.0), ("cache_write", 6.25), ("cache_read", 0.50), ("cache_write_1h", 10.0)],
    ),
    (
        "claude-opus-4-6",
        "Anthropic",
        &[("input", 5.0), ("output", 25.0), ("cache_write", 6.25), ("cache_read", 0.50), ("cache_write_1h", 10.0)],
    ),
    (
        "claude-opus-4-5",
        "Anthropic",
        &[("input", 5.0), ("output", 25.0), ("cache_write", 6.25), ("cache_read", 0.50), ("cache_write_1h", 10.0)],
    ),
    (
        "claude-opus-4-1",
        "Anthropic",
        &[("input", 15.0), ("output", 75.0), ("cache_write", 18.75), ("cache_read", 1.50), ("cache_write_1h", 30.0)],
    ),
    (
        "claude-opus-4",
        "Anthropic",
        &[("input", 15.0), ("output", 75.0), ("cache_write", 18.75), ("cache_read", 1.50), ("cache_write_1h", 30.0)],
    ),
    (
        // claude-sonnet-5 is a prefix of this id. Four of the five match
        // Sonnet 5; cache reads are 0.05x input, $0.10 against Sonnet 5's
        // $0.20, the footnote Opus 5.5 shares. Inheriting would double every
        // cache read. Fast mode is not offered. The full 1M window bills at
        // these rates; there is no long-context column.
        "claude-sonnet-5-5",
        "Anthropic",
        &[("input", 2.0), ("output", 10.0), ("cache_write", 2.50), ("cache_read", 0.10), ("cache_write_1h", 4.0)],
    ),
    (
        "claude-sonnet-5",
        "Anthropic",
        &[("input", 2.0), ("output", 10.0), ("cache_write", 2.50), ("cache_read", 0.20), ("cache_write_1h", 4.0)],
    ),
    (
        "claude-sonnet-4-6",
        "Anthropic",
        &[("input", 3.0), ("output", 15.0), ("cache_write", 3.75), ("cache_read", 0.30), ("cache_write_1h", 6.0)],
    ),
    (
        "claude-sonnet-4-5",
        "Anthropic",
        &[("input", 3.0), ("output", 15.0), ("cache_write", 3.75), ("cache_read", 0.30), ("cache_write_1h", 6.0)],
    ),
    (
        "claude-sonnet-4",
        "Anthropic",
        &[("input", 3.0), ("output", 15.0), ("cache_write", 3.75), ("cache_read", 0.30), ("cache_write_1h", 6.0)],
    ),
    (
        "claude-haiku-4-5",
        "Anthropic",
        &[("input", 1.0), ("output", 5.0), ("cache_write", 1.25), ("cache_read", 0.10), ("cache_write_1h", 2.0)],
    ),
    // Anthropic's own id for this one puts the version before the name, and
    // the table said claude-haiku-3-5 until 29 Aug 2026 - which matches no
    // model string any agent writes, so the entry priced nothing at all for
    // as long as it sat here. The 4-5 and later ids do read name-first.
    (
        "claude-3-5-haiku",
        "Anthropic",
        &[("input", 0.80), ("output", 4.0), ("cache_write", 1.0), ("cache_read", 0.08), ("cache_write_1h", 1.6)],
    ),
    // xAI publishes no cache-write price for any model, so those are absent
    // rather than zero. grok-code-fast-1 and grok-code-fast are priced only
    // under grok-build-0.1 now; both old names reach it by substring.
    //
    // grok-4.7's below-200k rates are the same three numbers as grok-4.6.
    // It still needs its own row: rate_for matches by substring, and
    // grok-4.6 is not a substring of grok-4.7, so without this line the
    // model is unpriced and its tokens cost zero. Above 200k prompt tokens
    // the whole request doubles; that second tier is in wiki/model-prices.md,
    // the same limit this table already cannot express for grok-4.6.
    ("grok-4.7", "xAI", &[("input", 2.0), ("output", 6.0), ("cache_read", 0.50)]),
    ("grok-4.6", "xAI", &[("input", 2.0), ("output", 6.0), ("cache_read", 0.50)]),
    ("grok-4.5", "xAI", &[("input", 2.0), ("output", 6.0), ("cache_read", 0.30)]),
    ("grok-4.3", "xAI", &[("input", 1.25), ("output", 2.50), ("cache_read", 0.20)]),
    ("grok-4.20-0309-reasoning", "xAI", &[("input", 1.25), ("output", 2.50), ("cache_read", 0.20)]),
    ("grok-4.20-0309-non-reasoning", "xAI", &[("input", 1.25), ("output", 2.50), ("cache_read", 0.20)]),
    ("grok-4.20-multi-agent-0309", "xAI", &[("input", 1.25), ("output", 2.50), ("cache_read", 0.20)]),
    ("grok-build-0.1", "xAI", &[("input", 1.0), ("output", 2.0), ("cache_read", 0.20)]),
    // Google bills explicit context caching by storage - dollars per million
    // tokens per *hour* - which is not a per-request cache write and is
    // deliberately not carried here. Pricing it as one would invent a number.
    //
    // gemini-4-argon's row is an INTRODUCTORY price through 30 November 2026:
    // 2.0 / 10.0 / 0.10, doubling to 4.0 / 20.0 / 0.20 on 1 December 2026.
    // Explicit caching (and therefore hourly storage) is not supported on
    // this model; implicit caching is on by default and discounts cached
    // input to 0.05x input ($0.10 today, $0.20 from 1 December 2026). The
    // full 1M context window bills at these rates with no long-context tier.
    // As with gemini-3.8-flash below, no existing key is a substring of
    // "gemini-4-argon", so without this row its tokens resolve to None and
    // cost zero.
    ("gemini-4-argon", "Google", &[("input", 2.0), ("output", 10.0), ("cache_read", 0.10)]),
    //
    // gemini-3.8-flash's row is an INTRODUCTORY price and the page dates its
    // own end: 0.75 / 3.75 / 0.075 through 31 December 2026, doubling to
    // 1.50 / 7.50 / 0.15 on 1 January 2027. The introductory figures are
    // carried because they are what the meter bills today - the same call as
    // gpt-5.6-sol above - and the successor figures are in
    // wiki/model-prices.md so the row can be moved on the day rather than
    // rediscovered. Nothing here should be "corrected" to them before then.
    //
    // It needs its own row despite matching 3.7's numbers exactly: rate_for
    // matches by substring, and no existing key is a substring of
    // "gemini-3.8-flash", so without this line the model is unpriced and its
    // tokens cost zero - the mirror of the fable-5-1 fault, understating the
    // bill instead of overstating it.
    ("gemini-3.8-flash", "Google", &[("input", 0.75), ("output", 3.75), ("cache_read", 0.075)]),
    ("gemini-3.7-flash", "Google", &[("input", 0.75), ("output", 3.75), ("cache_read", 0.075)]),
    ("gemini-3.6-flash", "Google", &[("input", 0.75), ("output", 3.75), ("cache_read", 0.075)]),
    ("gemini-3.5-flash-lite", "Google", &[("input", 0.30), ("output", 2.50), ("cache_read", 0.03)]),
    ("gemini-3.5-flash", "Google", &[("input", 1.50), ("output", 9.0), ("cache_read", 0.15)]),
    ("gemini-3.1-pro-preview", "Google", &[("input", 2.0), ("output", 12.0), ("cache_read", 0.20)]),
    ("gemini-3.1-flash-lite", "Google", &[("input", 0.25), ("output", 1.50), ("cache_read", 0.025)]),
    ("gemini-3-flash-preview", "Google", &[("input", 0.50), ("output", 3.0), ("cache_read", 0.05)]),
    ("gemini-2.5-pro", "Google", &[("input", 1.25), ("output", 10.0), ("cache_read", 0.125)]),
    ("gemini-2.5-flash-lite", "Google", &[("input", 0.10), ("output", 0.40), ("cache_read", 0.01)]),
    ("gemini-2.5-flash", "Google", &[("input", 0.30), ("output", 2.50), ("cache_read", 0.03)]),
];

/// Four steps from the pane's background up to `role`, in the theme in
/// force: the shape every calendar ramp here takes.
fn steps_toward(role: tc::Role) -> [(u8, u8, u8); 4] {
    let ground = tc::theme::colour(tc::Role::Bg);
    let top = tc::theme::colour(role);
    [0.28, 0.56, 0.8, 1.0].map(|t| tc::theme::mix(ground, top, t))
}

/// A hue the sixteen roles do not name, part-way between two of them and
/// nudged, like the roles themselves, to read on the background and bars.
fn hue_between(a: tc::Role, b: tc::Role, t: f64) -> (u8, u8, u8) {
    let theme = tc::theme::current();
    tc::theme::nudge(
        tc::theme::mix(theme.colour(a), theme.colour(b), t),
        &[theme.colour(tc::Role::Bg), theme.colour(tc::Role::Dark)],
        theme.light,
    )
}

/// One hue, four steps, the way /stats and the contribution calendar do it.
/// heat() runs green to amber to red, which reads as a change of *kind*
/// rather than of amount - wrong for "more of the same thing". Claude's
/// orange.
fn heat_steps() -> [(u8, u8, u8); 4] {
    steps_toward(tc::Role::Orange)
}
// Codex and Grok draw these four-step ramps. They are defined here so a
// vendor file does not carry a second copy. Cursor has no day calendar,
// so its copy is unused.
#[allow(dead_code)]
fn codex_steps() -> [(u8, u8, u8); 4] {
    steps_toward(tc::Role::Fg)
}
#[allow(dead_code)]
fn grok_steps() -> [(u8, u8, u8); 4] {
    steps_toward(tc::Role::Blue)
}
/// SpaceXSI's activity calendar, in the plan's greyscale: the theme's
/// text colour, which is as near neutral as a theme gets.
fn spacexsi_steps() -> [(u8, u8, u8); 4] {
    steps_toward(tc::Role::Fg)
}
#[allow(dead_code)]
fn cursor_steps() -> [(u8, u8, u8); 4] {
    steps_toward(tc::Role::Green)
}

/// One hue per provider. Each is the colour that agent's own tab already
/// uses, so the same agent looks the same wherever you meet it. Copilot and
/// Antigravity have no calendar to borrow from and get their own, chosen to
/// sit clear of the amber and red this widget reserves for trouble.
fn agent_family(name: &str) -> &str {
    name.split_once(':').map(|(head, _)| head).unwrap_or(name)
}

/// Perplexity's hue: the theme's cyan. Named, because its bars are drawn
/// between their own two teals rather than on the shared ramp - see
/// `bar_stops`.
fn perplexity_hue() -> (u8, u8, u8) {
    tc::theme::colour(tc::Role::Cyan)
}

/// Bar stops for a hue the shared ramp washes out. The ramp mixes every hue
/// 15% to 60% toward white, which took Perplexity's dark teal to a pale
/// mint at the full end; its bars instead run from the hue to a brighter
/// teal of the same family. Every other hue keeps the shared ramp.
fn bar_stops(hue: (u8, u8, u8)) -> Option<([u8; 3], [u8; 3])> {
    (hue == perplexity_hue()).then(|| {
        let (r, g, b) = hue;
        let (er, eg, eb) = hue_between(tc::Role::Cyan, tc::Role::Fg, 0.3);
        ([r, g, b], [er, eg, eb])
    })
}

fn agent_hue(name: &str) -> Option<(u8, u8, u8)> {
    Some(match agent_family(name) {
        // Each a theme role, so a vendor keeps its place in every theme;
        // the three no role names are mixed from the two nearest and nudged
        // to read. Red and yellow stay out: they are this widget's trouble.
        "claude" => tc::theme::colour(tc::Role::Orange),
        "codex" => tc::theme::colour(tc::Role::Fg),
        "cursor" => tc::theme::colour(tc::Role::Green),
        "grok" => tc::theme::colour(tc::Role::Blue),
        "copilot" => tc::theme::colour(tc::Role::Magenta),
        // Pink: between the theme's magenta and red.
        "antigravity" => hue_between(tc::Role::Magenta, tc::Role::Red, 0.5),
        // Notion's warm white: the theme's text, a little toward yellow.
        "notion" => hue_between(tc::Role::Fg, tc::Role::Yellow, 0.2),
        // Perplexity's teal, its brand #20808D: the theme's cyan, which
        // every theme keeps readable on the selected-row tint.
        "perplexity" => perplexity_hue(),
        "vercel" => tc::theme::colour(tc::Role::Fg),
        "devin" => tc::theme::colour(tc::Role::Accent),
        // Droid's olive: between the theme's green and yellow.
        "droid" => hue_between(tc::Role::Green, tc::Role::Yellow, 0.5),
        // The unified Cursor and Grok plan, in greyscale: the brand is
        // monochrome, and its black is unreadable on a dark pane (1.0 to
        // 1.75 against the backgrounds here). A mid grey rather than white,
        // because bars ramp this hue toward white - from white there is
        // nothing left to ramp and the bar draws flat. The theme's
        // secondary text, readable on the selected-row tint.
        "spacexsi" => tc::theme::colour(tc::Role::Muted),
        _ => return None,
    })
}

/// What the tab strip prints. Extra Claude profiles drop CLAUDE and show
/// only the directory's basename, uppercased like every other tab.
fn tab_title(name: &str) -> String {
    // Two unified accounts each get a tab, named for the product that
    // reported it - the internal `spacexsi:cursor` is for dispatch only.
    if let Some(product) = name.strip_prefix("spacexsi:") {
        return format!("SPACEXSI·{}", product.to_uppercase());
    }
    match name.strip_prefix("claude:") {
        Some(label) => label.to_uppercase(),
        None => name.to_uppercase(),
    }
}

#[allow(dead_code)]
fn agent_steps(name: &str) -> [(u8, u8, u8); 4] {
    match name {
        "codex" => codex_steps(),
        "grok" => grok_steps(),
        "cursor" => cursor_steps(),
        _ => heat_steps(),
    }
}

const SUMMARY_TAB: &str = "+";
const ORDER: &[&str] = &[
    "claude", "codex", "cursor", "grok", "copilot", "antigravity", "notion", "perplexity",
    "devin", "droid", "vercel",
];
const MONTHS: &[&str] = &[
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Below this much of a window, a pace figure is noise.
const PACE_FLOOR: f64 = 3.0;
/// The five-hour session and the seven-day total, which the response names
/// in its own top-level keys rather than in limits[].
const CLAUDE_WINDOW_SECS: &[(&str, f64)] = &[("session", 5.0 * 3600.0), ("weekly", 7.0 * 86400.0)];

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn under_home(rest: &str) -> String {
    format!("{}/{}", home(), rest)
}

fn text(value: &serde_json::Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").to_string()
}

fn num(value: &serde_json::Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or(0.0)
}

/// A duration in milliseconds as days, hours and minutes.
fn span_ms(ms: f64) -> String {
    let s = (ms / 1000.0) as i64;
    let (d, rest) = (s / 86400, s % 86400);
    let (h, rest) = (rest / 3600, rest % 3600);
    let m = rest / 60;
    if d > 0 {
        format!("{}d {}h {}m", d, h, m)
    } else if h > 0 {
        format!("{}h {}m", h, m)
    } else if m > 0 {
        // A couple of seconds of generation is not "0m".
        format!("{}m", m)
    } else {
        format!("{:.1}s", ms / 1000.0)
    }
}

/// Token counts run to billions; nobody reads eleven digits.
fn big_num(n: f64) -> String {
    for (unit, size) in [("B", 1e9), ("M", 1e6), ("k", 1e3)] {
        if n.abs() >= size {
            return format!("{:.1}{}", n / size, unit);
        }
    }
    format!("{}", n as i64)
}

fn ago(when: f64) -> String {
    if when <= 0.0 {
        return "never".into();
    }
    let s = now() - when;
    if s < 60.0 {
        format!("{}s", s as i64)
    } else if s < 3600.0 {
        format!("{}m", (s / 60.0) as i64)
    } else if s < 86400.0 {
        format!("{}h", (s / 3600.0) as i64)
    } else if s < 365.0 * 86400.0 {
        format!("{}d", (s / 86400.0) as i64)
    } else {
        // A subscription can be years old, and "890d" is not a span anyone
        // reads.
        format!("{:.1}y", s / (365.0 * 86400.0))
    }
}

/// ISO-8601 to epoch seconds.
///
/// These APIs mix a trailing Z with +00:00 in the same response, and Go
/// writes nanoseconds where the parsers take three or six digits.
pub(crate) fn iso_epoch(s: &str) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    // Z and +00:00 are the same zone and these APIs mix them inside one
    // response. Spelling it one way means every zoned stamp is parsed by
    // the same branch - the two branches did not agree about whether a
    // fraction of a second survives.
    let s: String = match s.strip_suffix('Z') {
        Some(head) => format!("{}+00:00", head),
        None => s.to_string(),
    };
    let s = s.as_str();
    // Trim any sub-second field to microseconds, whatever it arrived as.
    let cleaned = match s.find('.') {
        Some(dot) => {
            let tail = &s[dot + 1..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            let rest = &tail[digits.len()..];
            format!("{}.{}{}", &s[..dot], &digits[..digits.len().min(6)], rest)
        }
        None => s.to_string(),
    };
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%:z",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(at) = chrono::DateTime::parse_from_str(&cleaned, fmt) {
            return Some(at.timestamp() as f64 + at.timestamp_subsec_micros() as f64 / 1e6);
        }
        if let Ok(at) = chrono::NaiveDateTime::parse_from_str(&cleaned, fmt) {
            // Unzoned, so read as UTC. usage.py reads these as local, but
            // its own docstring says the callers all pass zoned strings -
            // and every caller here does.
            let at = Utc.from_utc_datetime(&at);
            return Some(at.timestamp() as f64 + at.timestamp_subsec_micros() as f64 / 1e6);
        }
    }
    None
}

/// A date, kept in the zone it arrived in.
///
/// assigned_date carries the account's own offset. Converting it to this
/// machine's zone can move it a day - 3 Jun at 12:10 -07:00 is 4 Jun in UTC -
/// and then the pane disagrees with what the vendor shows for the same seat.
fn iso_day(s: &str) -> String {
    let s = s.trim_end_matches('Z');
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M:%S%:z"] {
        if let Ok(at) = chrono::DateTime::parse_from_str(s, fmt) {
            return format!("{} {} {}", at.day(), MONTHS[at.month0() as usize], at.year());
        }
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d"] {
        if let Ok(at) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return format!("{} {} {}", at.day(), MONTHS[at.month0() as usize], at.year());
        }
        if let Ok(at) = NaiveDate::parse_from_str(s, fmt) {
            return format!("{} {} {}", at.day(), MONTHS[at.month0() as usize], at.year());
        }
    }
    String::new()
}

fn left_span(secs: f64) -> String {
    let s = secs as i64;
    let (d, rest) = (s / 86400, s % 86400);
    let (h, rest) = (rest / 3600, rest % 3600);
    if d > 0 {
        format!("{}d {}h", d, h)
    } else if h > 0 {
        format!("{}h {}m", h, rest / 60)
    } else {
        format!("{}m", rest / 60)
    }
}

/// How far ahead of the clock a quota is, as a signed percentage.
///
/// The share of the window already gone minus the share of the allowance
/// already spent. Positive is headroom; negative means this runs out before
/// the window does. Below PACE_FLOOR of a window it is not shown at all,
/// because ten minutes into a week every number looks like a catastrophe or
/// a triumph.
fn lead(pct_used: f64, window_secs: Option<f64>, reset_ts: Option<f64>) -> Option<f64> {
    let (window, reset) = (window_secs?, reset_ts?);
    if window <= 0.0 {
        return None;
    }
    let elapsed = 100.0 * progress_at(window, reset, now(), work_days())?;
    if elapsed < PACE_FLOOR {
        return None;
    }
    Some(elapsed - pct_used)
}

/// Leave a cell for the meter and keep the whole reading, even when a
/// lowered cap makes the percentage unusually wide. Emit a wrapped label
/// before the caller records the meter's plot row.
fn quota_prefix(
    rows: &mut Vec<String>, label: &str, label_w: usize, indent: usize,
    suffix_w: usize, w: usize, p: &Palette,
) -> String {
    let room = w.saturating_sub(1 + suffix_w + 1);
    if room < label_w + 1 {
        rows.push(tc::seg(&[(&p.dim, format!("{}{label}", " ".repeat(indent)))], w - 1));
        return " ".repeat(indent.min(room));
    }
    let pad = indent.min(room - label_w - 1);
    format!("{}{} ", " ".repeat(pad), tc::pad(label, label_w))
}

/// A percentage with enough precision to prove it is not a placeholder.
///
/// Every Antigravity lane rounded to "0%" - which is what an empty section
/// looks like - while one was genuinely 0.4% spent and another 0.03%. A real
/// small number and no number at all have to be tellable apart.
fn pct_text(pct: f64) -> String {
    if pct <= 0.0 {
        "    0%".into()
    } else if pct < 1.0 {
        format!("{:5.2}%", pct)
    } else if pct < 10.0 {
        format!("{:5.1}%", pct)
    } else {
        format!("{:5.0}%", pct)
    }
}

/// How much of a window has gone, from its length and its reset.
fn elapsed_of(secs: Option<f64>, reset: Option<f64>) -> Option<f64> {
    let (secs, reset) = (secs?, reset?);
    if secs <= 0.0 {
        return None;
    }
    progress_at(secs, reset, now(), work_days())
}

/// Days a week that count towards a window's progress, from Monday.
///
/// Set once from `work_days_per_week` before anything draws, and read by
/// `lead` and `elapsed_of` rather than handed down to them: they are called
/// from every agent's renderer, none of which holds the config. Seven is
/// the wall clock, which is what the pace was before the setting existed.
static WORK_DAYS: AtomicU8 = AtomicU8::new(7);

fn work_days() -> u8 {
    WORK_DAYS.load(Ordering::Relaxed)
}

/// How far through a window `at` is, from 0 to 1, counting only work days.
///
/// The pace compares spend against this, so for someone who works five days
/// a week a weekly window that has run Monday to Friday is all but gone,
/// not five sevenths gone - the weekend ahead spends nothing. A window
/// of a day or less stays on the wall clock: it is being used now, on
/// whatever day now is, and has no weekend in it to skip. A rolling 24
/// hours from Friday evening counted only Friday's last hours and read as
/// spent all of Saturday. So does a window with no work time in it at all,
/// rather than losing its pace. Monthly and billing-cycle windows need no
/// setting of their own: their real start and reset are known, so the work
/// days inside that cycle are counted off the calendar.
fn progress_at(window: f64, reset: f64, at: f64, days: u8) -> Option<f64> {
    let gone = window - (reset - at);
    if window <= 0.0 || gone <= 0.0 || gone > window {
        return None;
    }
    let wall = gone / window;
    if days >= 7 || window <= 86400.0 {
        return Some(wall);
    }
    let start = reset - window;
    match (
        work_days_between(&Local, start, reset, days),
        work_days_between(&Local, start, at, days),
    ) {
        (Some(total), Some(done)) if total > 0.0 => Some(done / total),
        _ => Some(wall),
    }
}

/// Work days between two instants, by this machine's own calendar. The
/// first `days` days from Monday are the work days.
///
/// Counted in days, not seconds: every work day weighs one, and a day the
/// window only partly covers counts the share of that day's own length it
/// covers. Summing seconds gave the 23- and 25-hour days of a daylight-
/// saving change a different weight from every other work day. Midnight is
/// asked of the local zone each day for the same reason. `None` when a
/// midnight cannot be named, and the caller falls back to the wall clock.
fn work_days_between<Tz: TimeZone>(tz: &Tz, from: f64, to: f64, days: u8) -> Option<f64> {
    if to <= from {
        return Some(0.0);
    }
    // Where a zone springs forward at midnight - Cairo did on 24 April
    // 2026 - 00:00 never happens that day, and the day starts at the first
    // minute that does. Refusing such a day dropped the whole window back
    // onto the wall clock.
    let midnight = |d: NaiveDate| -> Option<f64> {
        let start = d.and_hms_opt(0, 0, 0)?;
        (0..=180).find_map(|minute| {
            tz.from_local_datetime(&(start + Days::minutes(minute)))
                .earliest()
                .map(|t| t.timestamp() as f64)
        })
    };
    let mut day = tz.timestamp_opt(from as i64, 0).earliest()?.date_naive();
    let mut total = 0.0;
    // A window is at most a billing cycle; the cap only stops a nonsense
    // reset from walking the calendar for ever.
    for _ in 0..400 {
        let (start, next) = (midnight(day)?, day.succ_opt()?);
        if start >= to {
            break;
        }
        let end = midnight(next)?;
        if day.weekday().num_days_from_monday() < days as u32 {
            let length = end - start;
            if length > 0.0 {
                total += (end.min(to) - start.max(from)).max(0.0) / length;
            }
        }
        day = next;
    }
    Some(total)
}

/// Keep Cursor's quota categories as distinct tints of its provider hue.
/// This chooses category colours; core owns the gradient within each bar.
/// The floor is the pane's background a little toward the theme's dim.
fn bar_floor() -> (u8, u8, u8) {
    tc::theme::mix(tc::theme::colour(tc::Role::Bg), tc::theme::colour(tc::Role::Dim), 0.4)
}

fn blend(hue: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let floor = bar_floor();
    let step = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
    (step(floor.0, hue.0), step(floor.1, hue.1), step(floor.2, hue.2))
}

/// Which of the four steps a day falls in.
fn shade(frac: f64, steps: [(u8, u8, u8); 4]) -> String {
    let at = ((frac * 3.999) as usize).min(3);
    let (r, g, b) = steps[at];
    tc::rgb(r, g, b)
}

struct Palette {
    ok: String,
    warn: String,
    bad: String,
    dim: String,
    grid: String,
    txt: String,
    lbl: String,
    accent: String,
    agent: String,
    empty_cell: String,
    /// The notch is the text colour on its own dark cell rather than a bare
    /// foreground colour: plain white manages 1.2:1 against a full bar, so
    /// it disappears exactly where it matters.
    pace_mark: String,
}

fn palette() -> Palette {
    Palette {
        ok: tc::ink(tc::Role::Green),
        warn: tc::ink(tc::Role::Yellow),
        bad: tc::ink(tc::Role::Red),
        dim: tc::ink(tc::Role::Muted),
        grid: tc::ink(tc::Role::Dim),
        txt: tc::ink(tc::Role::Fg),
        lbl: tc::ink(tc::Role::Muted),
        accent: tc::ink(tc::Role::Accent),
        agent: tc::ink(tc::Role::Magenta),
        empty_cell: tc::ink(tc::Role::Dim),
        pace_mark: format!("{}{}", tc::tint(tc::Role::Dark), tc::ink(tc::Role::Fg)),
    }
}

/// What colour a quota's percentage is written in.
///
/// The agent's own colour, so the number matches the bar it sits beside.
/// Red is the one exception, at 90% spent, because nearly empty is trouble
/// whatever the pace. Behind-the-clock deliberately does not colour this:
/// the pace cell beside it is already amber for exactly that, and a number
/// and its own explanation both turning yellow reads as two problems.
fn pct_colour(pct: f64, hue: Option<(u8, u8, u8)>, p: &Palette) -> String {
    if pct >= 90.0 {
        p.bad.clone()
    } else {
        match hue {
            Some((r, g, b)) => tc::rgb(r, g, b),
            None => tc::heat(pct / 100.0),
        }
    }
}

/// Whether a pace is an estimate rather than a live reading.
///
/// The same three the summary already uses. A stale cache, a reset this
/// widget rolled forward, or a window that has already closed. A negative
/// cushion on any of those wears `~` and stays dim rather than taking the
/// amber of a live pace falling behind the clock.
fn pace_guessed(stale: bool, projected: bool, reset: Option<f64>) -> bool {
    let closed = reset.is_some_and(|at| at <= now());
    stale || projected || closed
}

/// The pace figure, with `~` when `guessed` says it rests on a cached
/// percentage rather than one fetched just now.
///
/// The tilde is doing real work here and it is worth being clear what it
/// covers. Where the cached window is still open the figure is a few
/// minutes stale and the mark is honest. Where that window has closed, the
/// percentage is the *previous* window's final one and the counter has since
/// reset - so the figure is carried forward rather than extrapolated, and
/// the `~` is the only thing saying so. The star beside the bar says the
/// reading is cached; the agent's own tab says how old.
///
/// `guessed` is the caller's freshness, so a cached reading cannot take
/// the warning colour of a live pace falling behind the clock.
fn pace_cell(value: Option<f64>, guessed: bool, p: &Palette) -> (String, String) {
    match value {
        None => (p.dim.clone(), String::new()),
        Some(v) => {
            let fg = if guessed {
                p.dim.clone()
            } else if v >= 0.0 {
                p.ok.clone()
            } else {
                p.warn.clone()
            };
            (
                fg,
                format!("  {}{:+.0}%", if guessed { "~" } else { "" }, v),
            )
        }
    }
}

/// A quota bar with a mark where an even burn would have reached by now.
///
/// The percentage alone cannot separate a lane 71% spent with three weeks
/// left from one 71% spent with three days left, and colour alone cannot
/// either - both are the same red. The mark is the window's own progress,
/// so a fill short of it is spending slower than the clock.
fn paced_bar_with_plot(
    plots: &mut Vec<tc::Plot>,
    row: usize,
    prefix: &[(String, String)],
    used: f64,
    elapsed: Option<f64>,
    room: usize,
    hue: Option<(u8, u8, u8)>,
    p: &Palette,
) -> Vec<(String, String)> {
    let x = prefix.iter().map(|(_, text)| tc::display_width(text)).sum();
    let plot = match hue.and_then(bar_stops) {
        Some((start, end)) => {
            tc::Plot::gradient_meter_between(x, row, room, used, elapsed, start, end, &p.grid, &p.pace_mark)
        }
        None => {
            let colour = hue.map(|h| tc::rgb(h.0, h.1, h.2)).unwrap_or_else(|| tc::heat(used));
            tc::Plot::gradient_meter(x, row, room, used, elapsed, &colour, &p.grid, &p.pace_mark)
        }
    };
    let parts = plot.text_row(0).to_vec();
    plots.push(plot);
    parts
}

/// Plain text flowed to a width, splitting a word that is wider than the row.
///
/// Width is display cells, the same measure `seg` clips by. Counting
/// characters keeps a fullwidth name on one line, and `seg` then cuts it.
fn flow_cells(text: &str, budget: usize) -> Vec<String> {
    tc::wrap_words(text, budget.max(1))
}

/// Plain text flowed to a width. Clipping a sentence loses its end.
fn wrap_text(t: &str, budget: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in t.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > budget {
            lines.push(std::mem::take(&mut line));
            line.push_str(word);
        } else if line.is_empty() {
            line.push_str(word);
        } else {
            line.push(' ');
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

/// A labelled value flowed onto as many lines as it needs.
///
/// Only text can be wrapped. A bar chart broken across two lines is not a
/// bar chart, which is why those adapt to the width instead. The
/// continuation lines sit under the value rather than under the label.
fn wrap_pair(key: &str, value: &str, label_w: usize, w: usize) -> Vec<(String, String)> {
    let budget = (w.saturating_sub(label_w + 5)).max(8);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in value.split_whitespace() {
        let mut word = word.to_string();
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > budget {
            lines.push(std::mem::take(&mut line));
        }
        // A single word longer than the column is split rather than allowed
        // to run off; an enterprise sku is one word and still has to fit.
        while word.chars().count() > budget {
            lines.push(word.chars().take(budget).collect());
            word = word.chars().skip(budget).collect();
        }
        if line.is_empty() {
            line = word;
        } else {
            line.push(' ');
            line.push_str(&word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
        .into_iter()
        .enumerate()
        .map(|(i, part)| (if i == 0 { key.to_string() } else { String::new() }, part))
        .collect()
}

/// What to run to make each agent start recording. An empty tab that only
/// says "nothing here" leaves the reader to guess whether it is broken.
fn run_hint(name: &str) -> &'static str {
    match name {
        "claude" => "claude",
        "codex" => "codex",
        "cursor" => "cursor-agent",
        "grok" => "grok",
        "copilot" => "copilot",
        _ => "",
    }
}

/// The empty state: what is missing, and the one command that fixes it.
fn no_local(what: &str, run: &str, w: usize, p: &Palette) -> Vec<String> {
    let mut rows: Vec<String> = wrap_text(what, w.saturating_sub(4).max(20))
        .into_iter()
        .map(|line| tc::seg(&[(p.dim.as_str(), format!("  {}", line))], w - 1))
        .collect();
    if !run.is_empty() {
        rows.push(tc::seg(
            &[
                (p.dim.as_str(), "  run ".into()),
                (p.accent.as_str(), run.to_string()),
                (p.dim.as_str(), " here and this fills in".into()),
            ],
            w - 1,
        ));
    }
    rows
}

/// How current the figures read from local logs are, said where they are
/// drawn.
///
/// Two states and only two. While a first read is still catching up the
/// figures are what has been read so far, and they say so in the warning
/// colour with how many logs are left - a partial count presented as a
/// total is exactly what this repo will not draw. Otherwise they are as of
/// the last time the logs were checked against the disk, which a slower
/// history cadence makes worth stating. Nothing at all before the first
/// pass, when the loading rows are on screen instead.
fn history_rows(h: &shared::History, what: &str, w: usize, p: &Palette) -> Vec<String> {
    // Wrapped to the pane, never clipped by it: a sentence that says the
    // figures are partial is no use with its end cut off.
    let width = w.saturating_sub(4).max(8);
    let (colour, text) = if h.behind > 0 {
        (
            p.warn.as_str(),
            format!(
                "Still reading local {what}: {} of {} left. The figures from them below are so far, not totals.",
                h.behind, h.of
            ),
        )
    } else if !h.listed_all {
        (
            p.warn.as_str(),
            format!(
                "Only the first {} local {what} were listed; the figures from them below are not totals.",
                h.of
            ),
        )
    } else if h.as_of > 0.0 {
        (p.dim.as_str(), format!("Local {what} as of {} ago.", ago(h.as_of)))
    } else {
        return Vec::new();
    };
    wrap_text(&text, width)
        .into_iter()
        .map(|line| tc::seg(&[(colour, format!("  {}", line))], w - 1))
        .collect()
}

/// The badge a QUOTA heading carries: `live`, or how old a kept reading is.
fn live_badge(kept: Option<&shared::Kept>, p: &Palette) -> (String, String) {
    match kept {
        None => (p.ok.clone(), "live".into()),
        Some(k) => (p.warn.clone(), format!("kept {}", ago(k.at))),
    }
}

/// The row under a QUOTA heading that says why the bars below are a kept
/// reading and not a new one. The reason has to reach a row: a bar that is
/// simply older than it looks is the failure this repo keeps paying for.
fn kept_rows(kept: Option<&shared::Kept>, w: usize, p: &Palette) -> Vec<String> {
    let Some(k) = kept else {
        return Vec::new();
    };
    let text = format!(
        "Not current: the last good reading, taken {} ago. This pass: {}.",
        ago(k.at),
        k.why.trim_end_matches('.')
    );
    wrap_text(&text, w.saturating_sub(4).max(8))
        .into_iter()
        .map(|line| tc::seg(&[(p.warn.as_str(), format!("  {}", line))], w - 1))
        .collect()
}

/// A rate card: US$ per million tokens, by priced kind.
type Rate = HashMap<String, f64>;

/// The rate for a model, and where it came from.
///
/// Keyed by model rather than by agent, because a model has one list price
/// wherever it ran. Longest matching name wins, so claude-opus-4 does not
/// shadow claude-opus-4-8, and a "*" entry catches anything left over.
///
/// **Config wins per kind, not per model.** It used to replace the whole
/// rate, which meant setting one number deleted the other four: an override
/// of `input` alone left output, both cache writes and cache reads with no
/// rate, and `cost_of` reads a missing kind as zero. The screen showed a
/// cost that was quietly a fraction of the real one, which is the same
/// wrong-by-omission shape as a key that matches nothing. Overriding one
/// number now means exactly that, and the rest keep tracking the list.
///
/// It also means the published prices stay the *default* rather than being
/// copied into config. Anyone who pins today's numbers into their own file
/// stops getting corrections when a vendor moves a price - which is the
/// failure this table has already had once.
fn rate_for(model: &str, configured: &HashMap<String, Rate>) -> (Option<Rate>, &'static str) {
    // Longest match wins on each side independently, so a specific config
    // key can refine a model the list only knows by its family, and a "*"
    // catch-all still loses to anything that named the model.
    let longest = |source: &mut dyn Iterator<Item = (&str, Rate)>| -> Option<Rate> {
        let mut best: Option<(usize, Rate)> = None;
        for (key, rate) in source {
            if key == model {
                return Some(rate);
            }
            if model.contains(key) {
                let len = key.chars().count();
                if best.as_ref().is_none_or(|(had, _)| len > *had) {
                    best = Some((len, rate));
                }
            }
        }
        best.map(|(_, rate)| rate)
    };

    // An entry holding no numbers is membership, not a price: the settings
    // screen writes `"model": {}` when a model is ticked so its kinds can
    // show as unset. Skipping it here is what makes that claim true - left
    // in, it would answer "config" for a row of published prices, and hand
    // a model nobody has priced an empty rate, which costs zero.
    let mut named = configured
        .iter()
        .filter(|(k, rate)| *k != "*" && !rate.is_empty())
        .map(|(k, v)| (k.as_str(), v.clone()));
    let from_config = longest(&mut named)
        .or_else(|| configured.get("*").filter(|r| !r.is_empty()).cloned());

    // A model with no published price never inherits its family's. Naming it
    // in config used to be enough to let one in: the guard let the lookup
    // proceed and the substring match found `gpt-5.3-codex` behind
    // `gpt-5.3-codex-spark`, so setting one price silently priced the other
    // four at a rate nobody published - which is the whole reason this list
    // exists. Config still prices it; the card never does.
    let from_list = if NO_PUBLISHED_PRICE.contains(&model) {
        None
    } else {
        let to_rate = |entries: &[(&str, f64)]| -> Rate {
            entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
        };
        let mut listed = LIST_RATES.iter().map(|(k, _, e)| (*k, to_rate(e)));
        longest(&mut listed)
    };

    match (from_config, from_list) {
        (Some(mine), Some(mut merged)) => {
            // Only the kinds actually named are taken; the rest stay listed.
            for (kind, value) in mine {
                merged.insert(kind, value);
            }
            (Some(merged), "config")
        }
        (Some(mine), None) => (Some(mine), "config"),
        (None, Some(listed)) => (Some(listed), "list"),
        (None, None) => (None, ""),
    }
}

/// Suffix Codex appends when a rollout's `service_tier` is Fast.
///
/// The row has to say so: a Fast total on the bare model id reads as Standard.
pub(crate) const CODEX_TIER_FAST: &str = " · Fast";
/// Suffix Codex appends when a rollout's `service_tier` is Ultrafast.
///
/// Only attached for a model in `SPEED_TIERS` with an Ultrafast price. A 6×
/// total on the bare id reads as Standard.
pub(crate) const CODEX_TIER_ULTRAFAST: &str = " · Ultrafast";

/// Fast multiplier for a model the table below does not name.
const FAST_MULTIPLIER: f64 = 2.0;

/// OpenAI's published speed tiers, as multiples of the standard
/// short-context row: `(LIST_RATES key, Fast, Ultrafast)`.
///
/// Fast is 2× for most models and needs no line. These are the rows the
/// Fast table prices at another ratio, and the only models with an
/// Ultrafast price at all — every kind on a published row moves by the same
/// factor, so one number per tier is the whole row. Each is the published
/// Fast input over the standard input; the fractions are written out where
/// the decimal does not terminate. A key matches its exact id or a dated
/// snapshot of it, never a longer name: `o3-mini` is not `o3`.
const SPEED_TIERS: &[(&str, f64, Option<f64>)] = &[
    ("gpt-6-astra", 2.0, Some(6.0)),
    ("gpt-6.1-sol", 2.0, Some(6.0)),
    ("gpt-5.5", 2.5, None),
    ("gpt-5-mini", 1.8, None),
    ("gpt-4.1-mini", 1.75, None),
    ("gpt-4.1", 1.75, None),
    ("gpt-4o-mini", 0.25 / 0.15, None),
    ("gpt-4o", 1.7, None),
    ("o4-mini", 2.0 / 1.1, None),
    ("o3", 1.75, None),
];

/// The `SPEED_TIERS` line for a model: its key exactly, or the key followed
/// by `-` and a digit, which is how a dated snapshot is named.
fn speed_tier(model: &str) -> Option<&'static (&'static str, f64, Option<f64>)> {
    SPEED_TIERS.iter().find(|(key, _, _)| {
        model == *key
            || model
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// The published Fast multiplier for a bare model id.
fn fast_multiplier(model: &str) -> f64 {
    speed_tier(model).map_or(FAST_MULTIPLIER, |(_, fast, _)| *fast)
}

/// The published Ultrafast multiplier, or `None` where OpenAI publishes no
/// Ultrafast price and the meter must not invent one.
pub(crate) fn ultrafast_multiplier(model: &str) -> Option<f64> {
    speed_tier(model).and_then(|(_, _, ultra)| *ultra)
}

/// The model id without a Codex speed suffix, and the published API
/// multiplier that suffix names for that model.
///
/// The suffix is only present when a published multiplier applies, so
/// stripping it and scaling is the whole bill. An id with neither suffix is
/// the standard row.
fn split_codex_tier(model: &str) -> (&str, f64) {
    if let Some(base) = model.strip_suffix(CODEX_TIER_ULTRAFAST) {
        (base, ultrafast_multiplier(base).unwrap_or(1.0))
    } else if let Some(base) = model.strip_suffix(CODEX_TIER_FAST) {
        (base, fast_multiplier(base))
    } else {
        (model, 1.0)
    }
}

/// The rate a session model bills at.
///
/// The suffix is stripped before the lookup, so `gpt-6-astra · Ultrafast`
/// still finds the Astra row — and still hits `NO_PUBLISHED_PRICE` for an
/// id that has no published rate. The list (and any config on that bare id)
/// is then scaled. A config entry keyed by the full suffixed id overlays
/// only the kinds it names, unscaled: those are the reader's price for this
/// tier, and the kinds they left out stay on the multiplied row. Looking
/// the suffixed id up directly would fill those leftovers from the standard
/// row and would also let a Fast suffix sneak a named-unpriced model past
/// the exact-id guard.
fn session_rate(model: &str, configured: &HashMap<String, Rate>) -> (Option<Rate>, &'static str) {
    let (base, multiplier) = split_codex_tier(model);
    let (rate, mut origin) = rate_for(base, configured);
    let mut rate = match rate {
        Some(rate) if multiplier != 1.0 => {
            let scaled: Rate = rate
                .into_iter()
                .map(|(kind, value)| (kind, value * multiplier))
                .collect();
            Some(scaled)
        }
        other => other,
    };
    // The bare id's own config was already merged above. Only a key for the
    // suffixed row is an overlay, and only the kinds it actually names.
    if model != base {
        if let Some(mine) = configured.get(model).filter(|rate| !rate.is_empty()) {
            let mut merged = rate.unwrap_or_default();
            for (kind, value) in mine {
                merged.insert(kind.clone(), *value);
            }
            rate = Some(merged);
            origin = "config";
        }
    }
    (rate, origin)
}

/// Token counts by priced kind.
type Tokens = HashMap<String, f64>;

/// The longest window of token history any tab shows: the METERED rows'
/// `30 days`. Logs not written to within it (and a day's margin, for the
/// local midnight it is counted from and a clock that is slightly off) can
/// hold nothing those rows show, so the readers that feed only those rows
/// skip them. Change the window here and the label and the skip follow.
pub const METERED_DAYS: i64 = 30;

/// `METERED_DAYS` as the age, in seconds, past which a log is not read.
pub fn metered_window() -> f64 {
    (METERED_DAYS + 1) as f64 * 86_400.0
}

/// The label for the METERED window, from the same number.
pub fn metered_label() -> String {
    format!("{METERED_DAYS} days")
}

fn cost_of(tokens: &Tokens, rate: &Rate) -> f64 {
    RATE_KINDS
        .iter()
        .map(|kind| {
            tokens.get(*kind).copied().unwrap_or(0.0) / 1e6
                * rate.get(*kind).copied().unwrap_or(0.0)
        })
        .sum()
}

/// Every kind that actually ran has a rate. A missing kind is not free, so
/// a rate that only names some of them cannot cover the tokens beside it.
fn rate_covers(tokens: &Tokens, rate: &Rate) -> bool {
    RATE_KINDS.iter().all(|kind| {
        tokens.get(*kind).copied().unwrap_or(0.0) <= 0.0 || rate.contains_key(*kind)
    })
}

fn empty_tokens() -> Tokens {
    RATE_KINDS.iter().map(|k| (k.to_string(), 0.0)).collect()
}

fn total_tokens(t: &Tokens) -> f64 {
    RATE_KINDS
        .iter()
        .map(|k| t.get(*k).copied().unwrap_or(0.0))
        .sum()
}

/// One model inside a window: its name, what it cost where a rate exists,
/// and how many tokens it ran.
///
/// The cost is optional because an absent rate and a zero rate are opposite
/// facts: `None` is "nobody has published a price for this", which is not
/// free. `Some((amount, complete))` is a number; `complete` is whether every
/// kind that ran is inside that number. A partial custom rate is still a
/// number — and a floor.
type Metered = (String, Option<(f64, bool)>, f64);

/// One costed window: its label, what the models with a rate cost, how many
/// tokens ran in total, and the models under it.
///
/// The models arrive priced first, highest cost down, then the unpriced ones
/// by tokens. The window's cost covers only the priced half while its token
/// count covers both, so a window holding unpriced tokens says `at least`
/// where the dollars go.
type Window = (String, f64, f64, Vec<Metered>);

/// How many models each half of a window lists before saying how many it
/// cut.
const TOP_MODELS: usize = 5;

/// Right-align inside `n` cells, for a column of figures where a bare `—`
/// has to sit under the dollars it stands in for.
fn rpad(s: &str, n: usize) -> String {
    format!("{}{}", " ".repeat(n.saturating_sub(s.chars().count())), s)
}

/// The cost cell for a window: a total, a floor, or nothing at all.
///
/// `priced` is whether any model had a rate — a configured zero is a rate,
/// so `$0.00` is a figure and not a dash. `floor` is whether any tokens sit
/// outside those rates: an unpriced model, or a rate that only names some
/// of the kinds that ran. A window whose tokens are not all priced cannot
/// show its dollars as the cost of those tokens, so it says `at least` -
/// the same word `linear` and `github-prs` use for a count that stopped
/// counting. Where nothing at all priced, `at least $0.00` would be a
/// figure pretending to be one, so the cell takes the same dash an
/// unpriced model row takes.
fn window_cost(cost: f64, priced: bool, floor: bool) -> String {
    match (priced, floor) {
        (false, true) => "—".to_string(),
        (_, floor) => dollars(cost, floor),
    }
}

/// Whether this window's dollars cover every token under it.
///
/// Empty is not a floor: nothing ran, so the cost of nothing is `$0.00`.
/// A model with no rate, or a rate that missed a kind that ran, is.
fn window_is_floor(models: &[Metered]) -> bool {
    models.iter().any(|m| !matches!(m.1, Some((_, true))))
}

fn window_is_priced(models: &[Metered]) -> bool {
    models.iter().any(|m| m.1.is_some())
}

fn model_amount(cost: &Option<(f64, bool)>) -> f64 {
    cost.map(|(amount, _)| amount).unwrap_or(0.0)
}

/// A dollar figure, said as a floor where it covers only part of what the
/// row it sits on describes.
fn dollars(value: f64, floor: bool) -> String {
    if floor {
        format!("at least ${:.2}", value)
    } else {
        format!("${:.2}", value)
    }
}

/// The metered section: one row per window, each with its models under it.
///
/// Two windows - today and thirty days - because a month's total says what
/// an agent costs and today says whether that is still true. A single
/// all-time figure answered neither question.
#[allow(clippy::too_many_arguments)]
fn metered_block(
    where_: &str,
    windows: &[Window],
    w: usize,
    // A summary figure below the windows, already rendered - a floor
    // carries `at least` in the figure rather than in its label, which
    // would otherwise widen the label column for every window row.
    extras: &[(String, Option<String>, String)],
    note: &str,
    scope: &str,
    caveat: &str,
    p: &Palette,
) -> Vec<String> {
    // Windows are kept even when empty, as long as something is. A zero
    // today against a busy month is the answer to "have I used this today".
    if !windows.iter().any(|x| x.1 > 0.0 || x.2 > 0.0) {
        return Vec::new();
    }
    // Scope first, because it is the thing most easily got wrong: this
    // section sits under a QUOTA labelled "account-wide", and a local figure
    // beside it reads as the same scope unless it says otherwise.
    let mut rows = vec![tc::seg(
        &[
            (p.lbl.as_str(), " ── METERED ── ".into()),
            (
                p.txt.as_str(),
                if scope.is_empty() { String::new() } else { format!("{} · ", scope) },
            ),
            (p.dim.as_str(), format!("at {}", where_)),
            (
                p.dim.as_str(),
                if note.is_empty() { String::new() } else { format!("   {}", note) },
            ),
        ],
        w - 1,
    )];
    if !caveat.is_empty() {
        for line in wrap_text(caveat, w.saturating_sub(4).max(20)) {
            rows.push(tc::seg(&[(p.dim.as_str(), format!("  {}", line))], w - 1));
        }
    }
    let extras: Vec<&(String, Option<String>, String)> =
        extras.iter().filter(|x| x.1.is_some()).collect();
    let label_w = windows
        .iter()
        .map(|x| x.0.chars().count())
        .chain(extras.iter().map(|x| x.0.chars().count()))
        .max()
        .unwrap_or(6);
    let cost_w = windows
        .iter()
        .map(|(_, cost, _, models)| {
            window_cost(*cost, window_is_priced(models), window_is_floor(models)).chars().count()
        })
        .max()
        .unwrap_or(0)
        .max(9)
        + 2;
    // The token column is content rather than decoration, so a pane too
    // narrow drops it whole: `1.` is a wrong number, where a missing column
    // is only a narrower pane. The rows are built and then measured, not
    // predicted - a second copy of this arithmetic would drift from the one
    // that draws.
    let build = |show_tokens: bool| -> Vec<Vec<(&str, String)>> {
        let mut out: Vec<Vec<(&str, String)>> = Vec::new();
        for (label, cost, tokens, models) in windows {
            let priced: Vec<&Metered> = models.iter().filter(|m| m.1.is_some()).collect();
            let unpriced: Vec<&Metered> = models.iter().filter(|m| m.1.is_none()).collect();
            let mut row = vec![
                (p.txt.as_str(), format!("  {}  ", tc::pad(label, label_w))),
                (
                    p.agent.as_str(),
                    tc::pad(
                        &window_cost(*cost, window_is_priced(models), window_is_floor(models)),
                        cost_w,
                    ),
                ),
            ];
            if show_tokens {
                row.push((p.dim.as_str(), format!("{} tokens", big_num(*tokens))));
            }
            out.push(row);
            // Each half gets its own five. An unpriced model competing with
            // priced ones for the same five would vanish behind them, and a
            // window whose unpriced list is not drawn reads as a window with
            // nothing unpriced in it - which is the opposite fact.
            let top: Vec<&Metered> = priced.iter().take(TOP_MODELS).copied().collect();
            let rest: Vec<&Metered> = unpriced.iter().take(TOP_MODELS).copied().collect();
            let indent = format!("  {}   ", " ".repeat(label_w));
            let name_w = top
                .iter()
                .chain(rest.iter())
                .map(|(m, _, _)| m.chars().count())
                .max()
                .unwrap_or(0);
            let cell = |cost: &Option<(f64, bool)>| match cost {
                Some((c, true)) => format!("${:.2}", c),
                Some((c, false)) => dollars(*c, true),
                None => "—".to_string(),
            };
            let figure_w = top
                .iter()
                .chain(rest.iter())
                .map(|(_, cost, _)| cell(cost).chars().count())
                .max()
                .unwrap_or(0);
            let model_row = |model: &str, cost: &Option<(f64, bool)>, tokens: f64| {
                let mut row = vec![
                    (p.dim.as_str(), indent.clone()),
                    (p.dim.as_str(), format!("{}  ", tc::pad(model, name_w))),
                    (p.txt.as_str(), rpad(&cell(cost), figure_w)),
                ];
                if show_tokens {
                    row.push((p.dim.as_str(), format!("   {} tokens", big_num(tokens))));
                }
                row
            };
            for (model, model_cost, model_tokens) in &top {
                out.push(model_row(model, model_cost, *model_tokens));
            }
            if priced.len() > top.len() {
                out.push(vec![
                    (p.dim.as_str(), indent.clone()),
                    (p.dim.as_str(), format!("+{} more", priced.len() - top.len())),
                ]);
            }
            if !rest.is_empty() {
                out.push(vec![
                    (p.dim.as_str(), indent.clone()),
                    (p.warn.as_str(), "unpriced".to_string()),
                ]);
                for (model, model_cost, model_tokens) in &rest {
                    out.push(model_row(model, model_cost, *model_tokens));
                }
                if unpriced.len() > rest.len() {
                    out.push(vec![
                        (p.dim.as_str(), indent.clone()),
                        (p.dim.as_str(), format!("+{} more unpriced", unpriced.len() - rest.len())),
                    ]);
                }
            }
        }
        out
    };
    let budget = w - 1;
    let mut parts = build(true);
    if parts.iter().any(|row| {
        row.iter().map(|(_, text)| text.chars().count()).sum::<usize>() > budget
    }) {
        parts = build(false);
    }
    rows.extend(parts.iter().map(|row| tc::seg(row, budget)));
    // Summary rows below the windows rather than in the header, which had
    // grown long enough to clip the moment a scope word joined it.
    for (label, value, colour) in extras {
        rows.push(tc::seg(
            &[
                (p.dim.as_str(), format!("  {}  ", tc::pad(label, label_w))),
                (colour.as_str(), value.clone().unwrap_or_default()),
            ],
            w - 1,
        ));
    }
    rows.push(String::new());
    rows
}

/// Cost a set of windows against the rate card.
///
/// Only models with a rate are costed. The ones with none keep their tokens
/// and get a row of their own under the window that ran them, so a
/// half-filled card cannot read as a total.
#[allow(clippy::too_many_arguments)]
fn metered_rows(
    windows: &[(String, Vec<(String, Tokens)>)],
    w: usize,
    note: &str,
    agent: &str,
    scope: &str,
    caveat: &str,
    cfg: &Config,
    p: &Palette,
) -> Vec<String> {
    let mut origins: Vec<&'static str> = Vec::new();
    let mut built: Vec<Window> = Vec::new();
    for (label, entries) in windows {
        let (mut cost, mut tokens) = (0.0, 0.0);
        let mut models: Vec<Metered> = Vec::new();
        let mut unpriced: Vec<Metered> = Vec::new();
        for (model, counts) in entries {
            let ran = total_tokens(counts);
            if ran <= 0.0 {
                continue;
            }
            let (rate, origin) = session_rate(model, &cfg.rates);
            tokens += ran;
            let Some(rate) = rate else {
                // The tokens were already counted into the window above, so
                // they carry their own row rather than vanishing at this
                // `continue` and leaving the window's total unexplained.
                unpriced.push((model.clone(), None, ran));
                continue;
            };
            let this = cost_of(counts, &rate);
            cost += this;
            if !origins.contains(&origin) {
                origins.push(origin);
            }
            // A rate that only names some of the kinds that ran is still a
            // number — the kinds it knows — and a floor, because the rest
            // are not free. Storing Some(this) alone would have marked it
            // fully priced and shown an exact cost beside every token.
            models.push((model.clone(), Some((this, rate_covers(counts, &rate))), ran));
        }
        models.sort_by(|a, b| model_amount(&b.1).total_cmp(&model_amount(&a.1)));
        unpriced.sort_by(|a, b| b.2.total_cmp(&a.2));
        models.extend(unpriced);
        built.push((label.clone(), cost, tokens, models));
    }
    let unpriced_anywhere = built.iter().any(|x| x.3.iter().any(|m| m.1.is_none()));
    let priced_anywhere = built.iter().any(|x| window_is_priced(&x.3));
    // No positive token counts reached either list. That says nothing
    // about prices: changing the rate card cannot create usage records.
    if !priced_anywhere && !unpriced_anywhere {
        let mut rows = vec![tc::seg(
            &[(p.lbl.as_str(), " ── METERED ── ".into()), (p.dim.as_str(), scope.into())],
            w - 1,
        )];
        rows.extend(no_local("No recorded token usage in these windows.", "", w, p));
        if !caveat.is_empty() {
            rows.extend(no_local(caveat, "", w, p));
        }
        return rows;
    }
    // Where the prices came from belongs on screen: a list price is a dated
    // fact that goes stale in silence, and a configured one is the reader's
    // own assertion. Neither should be mistaken for the other.
    let where_ = if origins.is_empty() {
        // Nothing priced, so no price came from anywhere. The card was still
        // the one consulted, and every row below says it had no entry.
        format!("list prices · {}, which name none of these", LIST_RATES_AS_OF)
    } else if origins == ["config"] {
        "your configured rates".to_string()
    } else if origins == ["list"] {
        format!("list prices · {}", LIST_RATES_AS_OF)
    } else {
        format!("list prices · {}, some configured", LIST_RATES_AS_OF)
    };
    // A month's list cost against what the month actually cost you. Shown
    // only when the plan price is configured, because it is the one figure
    // in this section that no machine here knows.
    let month = built.iter().find(|x| x.0 == metered_label());
    // What the plan saves is the month's cost minus the plan price, so
    // where that cost is a floor this is one too: fixing the window row and
    // leaving the arithmetic under it unmarked would be half a fix.
    let floor = month.is_some_and(|m| window_is_floor(&m.3));
    let saves = match (cfg.plan_cost.get(agent), month) {
        (Some(paid), Some(month)) => Some(dollars(month.1 - paid, floor)),
        _ => None,
    };
    // The unpriced models used to arrive here as one footnote deduped
    // across every window, which is why it could carry no number: the
    // tokens differ per window. They are rows under their own window now.
    let mut rows = metered_block(
        &where_,
        &built,
        w,
        &[("the plan saves".to_string(), saves, p.ok.clone())],
        note,
        scope,
        caveat,
        p,
    );
    // Nothing priced and no rates of the reader's own: the advice goes under
    // the rows it is advice about, so the tokens it would price are on
    // screen beside it rather than in place of it.
    if !priced_anywhere && cfg.rates.is_empty() && !rows.is_empty() {
        let at = rows.len() - 1;
        let advice = no_local(
            &tc::missing_config("Set agent_usage.rates - US$ per million tokens, keyed by model."),
            "",
            w,
            p,
        );
        rows.splice(at..at, advice);
    }
    rows
}

/// A subscription block: what the plan is, then the facts about it.
///
/// Shared by four tabs so the same question is answered in the same shape
/// wherever you are on the wall - a percentage means little without the
/// subscription it is a percentage of.
fn plan_rows(
    headline: &str,
    pairs: &[(String, String)],
    w: usize,
    note: &str,
    wrapped: Option<(&str, &[String])>,
    caveat: &str,
    p: &Palette,
) -> Vec<String> {
    let name = if headline.is_empty() { "unknown".to_string() } else { headline.to_string() };
    let label = " ── SUBSCRIPTION ── ";
    let note_bit = if note.is_empty() { String::new() } else { format!("   {note}") };
    let room = w.saturating_sub(1).max(1);
    // The name is the point of the row. A pane too narrow for it beside the
    // label used to clip the name (`Ultra` became `Ult`), which is a
    // different plan. The label stays on the first line and the name moves
    // under it, whole. A name wider than that line is split across rows:
    // one word longer than the pane is still the whole id, and clipping it
    // is how `enterprise-australia-2026` lost its year.
    let mut rows = Vec::new();
    let together = format!("{label}{name}{note_bit}");
    // Cells, not characters. A fullwidth letter is one character and two
    // cells, and a count that ignores that keeps the name on a line seg
    // then cuts.
    if tc::display_width(&together) <= room {
        rows.push(tc::seg(
            &[
                (p.lbl.as_str(), label.into()),
                (p.txt.as_str(), name),
                (p.dim.as_str(), note_bit),
            ],
            room,
        ));
    } else if tc::display_width(label) + tc::display_width(&name) <= room {
        rows.push(tc::seg(
            &[
                (p.lbl.as_str(), label.into()),
                (p.txt.as_str(), name.clone()),
            ],
            room,
        ));
        if !note_bit.is_empty() {
            rows.push(tc::seg(&[(p.dim.as_str(), format!(" {note}"))], room));
        }
    } else {
        rows.push(tc::seg(&[(p.lbl.as_str(), label.into())], room));
        let named = format!(" {name}{note_bit}");
        if tc::display_width(&named) <= room {
            rows.push(tc::seg(
                &[
                    (p.txt.as_str(), format!(" {name}")),
                    (p.dim.as_str(), note_bit),
                ],
                room,
            ));
        } else {
            let budget = room.saturating_sub(1).max(1);
            for part in flow_cells(&name, budget) {
                rows.push(tc::seg(&[(p.txt.as_str(), format!(" {part}"))], room));
            }
            if !note.is_empty() {
                rows.push(tc::seg(&[(p.dim.as_str(), format!(" {note}"))], room));
            }
        }
    }
    if !caveat.is_empty() {
        for line in wrap_text(caveat, w.saturating_sub(4).max(20)) {
            rows.push(tc::seg(&[(p.dim.as_str(), format!("  {}", line))], w - 1));
        }
    }
    let label_w = pairs
        .iter()
        .map(|(k, _)| k.chars().count())
        .chain(wrapped.iter().map(|(k, _)| k.chars().count()))
        .max()
        .unwrap_or(0);
    for (key, value) in pairs {
        for (lab, part) in wrap_pair(key, value, label_w, w) {
            rows.push(tc::seg(
                &[
                    (p.dim.as_str(), format!("  {}  ", tc::pad(&lab, label_w))),
                    (p.txt.as_str(), part),
                ],
                w - 1,
            ));
        }
    }
    if let Some((label, names)) = wrapped {
        if !names.is_empty() {
            // Wrapped rather than clipped: a truncated list reads as a
            // shorter one, and only the first line takes the label.
            let budget = w.saturating_sub(label_w + 6).max(10);
            let mut lines: Vec<Vec<String>> = Vec::new();
            let mut line: Vec<String> = Vec::new();
            for name in names {
                let mut trial = line.clone();
                trial.push(name.clone());
                if !line.is_empty() && trial.join(" · ").chars().count() > budget {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(name.clone());
            }
            if !line.is_empty() {
                lines.push(line);
            }
            for (i, part) in lines.iter().enumerate() {
                rows.push(tc::seg(
                    &[
                        (
                            p.dim.as_str(),
                            format!("  {}  ", tc::pad(if i == 0 { label } else { "" }, label_w)),
                        ),
                        (p.ok.as_str(), part.join(" · ")),
                    ],
                    w - 1,
                ));
            }
        }
    }
    rows
}

/// Append a section with exactly one blank line before it.
///
/// The separator is owned here rather than by callers who each end
/// differently - some finish on a blank line and would otherwise leave two,
/// and plain concatenation leaves none at all.
fn add_section(mut rows: Vec<String>, block: Vec<String>) -> Vec<String> {
    if block.is_empty() {
        return rows;
    }
    while rows.last().is_some_and(|x| x.is_empty()) {
        rows.pop();
    }
    rows.push(String::new());
    rows.extend(block);
    rows
}

/// Tokens per day, drawn the way Claude Code's own /stats draws it.
///
/// Weekday rows with only Mon, Wed and Fri labelled; one cell per day;
/// months named across the top; solid blocks in four steps of a single hue,
/// and a dim dot for a day the file has no entry for.
struct Calendar {
    plot: tc::Plot,
    rows: Vec<Vec<(String, String)>>,
    best: Option<NaiveDate>,
    active: usize,
    span: usize,
    longest: usize,
    current: usize,
}

fn day_calendar(
    totals: &HashMap<NaiveDate, f64>,
    w: usize,
    steps: [(u8, u8, u8); 4],
    weeks: Option<usize>,
    p: &Palette,
) -> Option<Calendar> {
    if totals.is_empty() {
        return None;
    }
    let peak = totals.values().cloned().fold(0.0f64, f64::max).max(1.0);
    let best = totals
        .iter()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(d, _)| *d);
    let last = *totals.keys().max()?;
    let first = *totals.keys().min()?;
    // A caller with a bounded window says so, rather than having its month
    // of data stretched across a year of empty dots.
    let fit = weeks.unwrap_or(w.saturating_sub(7)).clamp(4, w.saturating_sub(7).max(4));
    let end_week = last - Days::days(last.weekday().num_days_from_monday() as i64);
    let starts: Vec<NaiveDate> = (0..fit)
        .rev()
        .map(|i| end_week - Days::days(7 * i as i64))
        .collect();

    // Month names sit over the week their month starts in, three characters
    // wide like /stats - a single initial is not a label, it is a hint. A
    // month label needs three clear cells; without checking where the last
    // one ended, a short month writes over its neighbour.
    let mut strip = vec![' '; starts.len()];
    let (mut seen, mut wrote_to): (Option<u32>, i64) = (None, -1);
    for (x, wk) in starts.iter().enumerate() {
        if Some(wk.month()) != seen && x as i64 > wrote_to && x + 3 <= strip.len() {
            seen = Some(wk.month());
            for (k, ch) in MONTHS[wk.month0() as usize].chars().enumerate() {
                strip[x + k] = ch;
            }
            wrote_to = x as i64 + 3;
        }
    }
    let mut rows: Vec<Vec<(String, String)>> = vec![vec![(
        p.dim.clone(),
        format!("     {}", strip.iter().collect::<String>()),
    )]];
    let mut cells = Vec::new();
    for i in 0..7 {
        let mut cell_row = Vec::new();
        let label = match i {
            0 => "Mon",
            2 => "Wed",
            4 => "Fri",
            _ => "",
        };
        let mut line = vec![(p.dim.clone(), format!(" {:<4}", label))];
        for wk in &starts {
            let day = *wk + Days::days(i);
            cell_row.push(totals.get(&day).map(|n| {
                let fraction = (n / peak).sqrt();
                let level = if *n <= 0.0 { 0 } else { 1 + ((fraction * 3.999) as u8).min(3) };
                let colour = if level == 0 { p.empty_cell.clone() } else { shade(fraction, steps) };
                (colour, level)
            }));
            match totals.get(&day) {
                None => line.push((p.empty_cell.clone(), "·".into())),
                Some(n) => line.push((shade((n / peak).sqrt(), steps), "█".into())),
            }
        }
        rows.push(line);
        cells.push(cell_row);
    }

    // Active out of days in the range, not out of days the file happens to
    // list - otherwise every day is active by construction.
    let span = (last - first).num_days() as usize + 1;
    let active = totals.values().filter(|v| **v > 0.0).count();
    let (mut run, mut longest) = (0usize, 0usize);
    for i in 0..span {
        let day = first + Days::days(i as i64);
        run = if totals.get(&day).is_some_and(|v| *v > 0.0) { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let mut current = 0usize;
    for i in 0..span {
        let day = last - Days::days(i as i64);
        if !totals.get(&day).is_some_and(|v| *v > 0.0) {
            break;
        }
        current += 1;
    }
    Some(Calendar {
        plot: tc::Plot::heatmap_levels(5, 1, &cells, &p.empty_cell),
        rows,
        best,
        active,
        span,
        longest,
        current,
    })
}

/// Settings the pane is drawing from.
///
/// Replaced when a reread of the saved file succeeds. A reread that fails
/// leaves the previous value in place, so a bad file cannot turn the agent
/// list into the empty one an unread section would discover.
#[derive(Default, Clone)]
struct Config {
    agents: Vec<String>,
    exclude_agents: Vec<String>,
    /// Whether to show whatever agents this machine turns out to have.
    ///
    /// On, which is what the widget has always done when nothing named a
    /// set - it was just spelt "the list is empty", which is a mode nothing
    /// on screen could name and nothing in the file admitted to. A reader
    /// unticking their last agent changed what the widget does and was told
    /// only that a list had become empty.
    ///
    /// `None` when the key is absent, and then the old rule decides: a named
    /// list wins, an empty one discovers. Set it either way and it is the
    /// answer, so an existing config keeps behaving exactly as it did.
    ///
    /// It chooses the set and nothing else. `exclude_agents` is applied to
    /// whatever comes out of either branch, so dropping one agent never
    /// means having to name the other five.
    auto_detect_agent: Option<bool>,
    rates: HashMap<String, Rate>,
    plan_cost: HashMap<String, f64>,
    refresh: f64,
    /// Grok is the only agent with no live quota unless it is asked for one.
    /// On by default, as of 0.14: the request goes to the endpoint the Grok
    /// CLI itself bills through, carrying the token that CLI left on disk.
    /// It was off for a release on the principle that a widget
    /// which reads should not start talking to a vendor because it was
    /// launched - and the figure it showed instead was a log line that
    /// moves only when Grok is used on this machine, drawn with a `cached`
    /// mark that read as a fault. A quota nobody can act on is not the
    /// safer default. Off is still one key away, and the tab says so.
    ///
    /// Turning it on also permits running the Grok CLI once after a session
    /// goes quiet, because that is what refreshes the token the request
    /// needs. The two were separate settings for one release and should not
    /// have been: asking without refreshing works until the token lapses and
    /// then stops, silently, which is the failure the refresh exists to
    /// prevent. Nobody wants the first without the second.
    grok_ping: bool,
    /// Whether the widget may start the `agy` CLI to read the quota it
    /// serves, when nothing else has one.
    ///
    /// On by default, and the only thing here that runs somebody else's
    /// program. Three things make that defensible where Grok's equivalent
    /// is off: it is the reader's own CLI, already installed and signed in;
    /// it is started under a pseudo-terminal of ours, killed by pid the
    /// moment the reading is taken, and reaped, so nothing outlives the
    /// fetch; and a CLI the reader started themselves is found by the
    /// ordinary local probe long before this runs, so this can never shut
    /// one down. It is also the only source left once the app's own
    /// server refuses outside readers. Turn it off and the tab has a quota
    /// only while a language server it can read is running.
    antigravity_start: bool,
    /// Days a week that count towards a window's pace, from Monday: 5 is
    /// Monday to Friday. Seven, the default, is the wall clock. Clamped to
    /// 1..=7, because no week has more and a pace over no days is nothing.
    work_days_per_week: u8,
    /// Minutes between those requests. Fifteen, and the ceiling is
    /// `GROK_PING_MAX` rather than taste. The window it reports moves
    /// over days, but the spend inside it moves while they work, and an
    /// hour-old reading of a live session is exactly the stale number
    /// this asks the server to avoid. A reading older than
    /// `GROK_FRESH_FOR` is drawn with the cached mark, so the ceiling
    /// sits a minute under that window and the freshest answer the
    /// widget can hold is always inside it. A larger number in a
    /// hand-edited file is clamped, and the tab says the interval
    /// actually used. Fifteen leaves the mark for a reading that is
    /// genuinely late.
    grok_ping_minutes: f64,
    /// Whether quota readings are shared with the other panes on this
    /// machine, so one asks each service and the rest read its answer.
    share_readings: bool,
    /// The utilisation history's reset thresholds (spec §5.2, §5.3): two
    /// readings this many minutes apart or closer are "watching"; a figure
    /// at or under `history_near_zero` points is "about zero"; after a
    /// longer gap a fall of `history_offline_fall` points or
    /// `history_offline_fall_pct` percent of the earlier figure, whichever
    /// is larger, counts. `history_reset_effect` names, per provider, the
    /// effect of a reset with no instant to read one from. Read by reset
    /// detection (OPS-305).
    history: crate::history::Thresholds,
    /// Notion's `token_v2` session cookie. Empty reads `notion_token_env`.
    notion_token: String,
    /// The environment variable holding that cookie when `notion_token` is
    /// empty. Empty means `NOTION_TOKEN_V2`.
    notion_token_env: String,
    /// The workspace to report, by id. Empty picks the first on a plan
    /// that has an allowance.
    notion_workspace: String,
    /// Perplexity's web session cookie. Empty reads `perplexity_token_env`.
    perplexity_token: String,
    /// The environment variable holding that cookie when `perplexity_token`
    /// is empty. Empty means `PERPLEXITY_SESSION_TOKEN`.
    perplexity_token_env: String,
    /// Devin's bearer token. Empty reads `devin_token_env`.
    devin_token: String,
    /// The environment variable holding that token when `devin_token` is
    /// empty. Empty means `DEVIN_BEARER_TOKEN`.
    devin_token_env: String,
    /// The Devin organization: an internal id, or a slug.
    devin_org: String,
    /// Whether a signed-in Devin CLI's files may supply the token and
    /// organization. On at runtime; `Config::default()` leaves it off so a
    /// test never reads real credential files by accident.
    devin_cli_credentials: bool,
    /// Factory's API key for Droid. Empty reads `factory_api_key_env`, then
    /// `~/.factory/.env`.
    factory_api_key: String,
    /// The environment variable holding that key when `factory_api_key` is
    /// empty. Empty means `FACTORY_API_KEY`.
    factory_api_key_env: String,
    vercel_api_key: String,
    vercel_api_key_env: String,
    vercel_usage_team: String,
    /// Set when the settings came from a leftover `usage` section rather
    /// than `agent_usage`. The pane says so, because a silent fallback is
    /// how a rename looks like nothing changed.
    legacy_section: bool,
    /// Claude Code config directories, already expanded. Empty on a
    /// `Default` used by a test, which then means the single `~/.claude`.
    claude_dirs: Vec<crate::claude::ClaudeDir>,
}

/// The settings a section holds, with the widget's defaults filling in
/// whatever it does not. Split from the file read so a default can be
/// pinned by a test rather than by a comment.
fn config_from(raw: &serde_json::Value, legacy_section: bool) -> Config {
    let table = |key: &str| -> HashMap<String, Rate> {
        raw[key]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(model, entry)| {
                let rate: Rate = entry
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, v)| v.as_f64().map(|v| (k.clone(), v)))
                    .collect();
                (model.clone(), rate)
            })
            .collect()
    };
    Config {
        agents: tc::cfg_strings(&raw, "agents", &[]),
        exclude_agents: tc::cfg_strings(&raw, "exclude_agents", &[]),
        auto_detect_agent: raw.get("auto_detect_agent").and_then(|v| v.as_bool()),
        rates: table("rates"),
        plan_cost: raw["plan_cost"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| v.as_f64().map(|v| (k.clone(), v)))
            .collect(),
        refresh: tc::poll_secs(tc::cfg_f64(&raw, "refresh", 30.0), 30.0),
        grok_ping: raw
            .get("grok_ping")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        grok_ping_minutes: tc::cfg_f64(&raw, "grok_ping_minutes", 15.0),
        share_readings: raw
            .get("share_readings")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        history: crate::history::Thresholds {
            watch_gap_secs: tc::cfg_f64(&raw, "history_watch_gap", 15.0).max(1.0) * 60.0,
            near_zero_pct: tc::cfg_f64(&raw, "history_near_zero", 1.0).clamp(0.0, 100.0),
            offline_fall_pts: tc::cfg_f64(&raw, "history_offline_fall", 3.0).clamp(0.0, 100.0),
            offline_fall_share: tc::cfg_f64(&raw, "history_offline_fall_pct", 5.0).clamp(0.0, 100.0),
            // Per provider, `{"droid": "restarted"}`; absent or unknown is
            // no override, so an event with no instant stays `unknown`.
            reset_effect: crate::history::resets::ResetEffects::from_config(&raw["history_reset_effect"]),
        },
        notion_token: tc::cfg_str(&raw, "notion_token", ""),
        notion_token_env: tc::cfg_str(&raw, "notion_token_env", crate::notion::TOKEN_ENV),
        notion_workspace: tc::cfg_str(&raw, "notion_workspace", ""),
        perplexity_token: tc::cfg_str(&raw, "perplexity_token", ""),
        perplexity_token_env: tc::cfg_str(&raw, "perplexity_token_env", crate::perplexity::TOKEN_ENV),
        devin_token: tc::cfg_str(&raw, "devin_token", ""),
        devin_token_env: tc::cfg_str(&raw, "devin_token_env", crate::devin::TOKEN_ENV),
        devin_org: tc::cfg_str(&raw, "devin_org", ""),
        devin_cli_credentials: raw
            .get("devin_cli_credentials")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        factory_api_key: tc::cfg_str(&raw, "factory_api_key", ""),
        factory_api_key_env: tc::cfg_str(&raw, "factory_api_key_env", crate::droid::API_KEY_ENV),
        vercel_api_key: tc::cfg_str(&raw, "vercel_api_key", ""),
        vercel_api_key_env: tc::cfg_str(&raw, "vercel_api_key_env", crate::vercel::KEY_ENV),
        vercel_usage_team: tc::cfg_str(&raw, "vercel_usage_team", ""),
        antigravity_start: raw
            .get("antigravity_start")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        work_days_per_week: tc::cfg_f64(&raw, "work_days_per_week", 7.0).round().clamp(1.0, 7.0) as u8,
        legacy_section,
        // Not `tc::cfg_strings`, which keeps only the `as_str` entries: a
        // labelled entry is an object, and dropping it in silence would
        // draw a profile nobody configured.
        claude_dirs: crate::claude::resolve_claude_dirs(
            &crate::claude::configured_dirs(&raw),
            &home(),
        ),
    }
}

/// `agent_usage` if that section is present, otherwise a leftover `usage`.
///
/// `load_config` returns `{}` for a missing section, so emptiness alone
/// cannot tell "not set" from "set under the old name". Presence is what
/// decides, and a leftover section is reported so the pane does not look
/// like nothing changed.
fn load_agent_usage_config() -> (serde_json::Value, bool) {
    let parsed = first_readable_config().unwrap_or_else(|| serde_json::json!({}));
    let (section, legacy) = pick_config_section(&parsed);
    // Both names stay as string literals so check.rs sees the primary
    // section and the fallback, not a variable it cannot read.
    let raw = if section == "usage" {
        tc::load_config("usage")
    } else {
        tc::load_config("agent_usage")
    };
    (raw, legacy)
}

fn first_readable_config() -> Option<serde_json::Value> {
    for path in tc::config_paths() {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        match serde_json::from_str(&text) {
            Ok(v) => return Some(v),
            Err(_) => continue,
        }
    }
    None
}

/// The config the pane is drawing, and the section it was read from.
///
/// `section` is what a refresh compares. The same value means the saved
/// file has not changed, so the agent list stays put. `err` is set only
/// when a later read fails; `cfg` is then still the last one that parsed.
struct LiveConfig {
    cfg: Config,
    section: serde_json::Value,
    legacy: bool,
    err: String,
}

/// The saved section, or why this read cannot be trusted.
///
/// A missing file is an empty section: nothing has been saved, and the
/// defaults are the answer a restart would use. A file that is there and
/// cannot be read, or that does not parse, is skipped, and the next one
/// that loads is the section — the same fall-through a restart uses. The
/// read fails only when nothing loads and at least one file was skipped
/// for that reason. Treating that as an empty section is how the failure
/// draws no agents. The reason is the error itself — never the path, and
/// never the bytes that failed, which are where a token would be.
fn read_saved_section(paths: &[std::path::PathBuf]) -> Result<(serde_json::Value, bool), String> {
    let mut failure: Option<String> = None;
    for path in paths {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                if failure.is_none() {
                    failure = Some(e.to_string());
                }
                continue;
            }
        };
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(parsed) => {
                let (name, legacy) = pick_config_section(&parsed);
                let raw = parsed
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                return Ok((raw, legacy));
            }
            Err(e) => {
                if failure.is_none() {
                    failure = Some(e.to_string());
                }
            }
        }
    }
    match failure {
        Some(why) => Err(why),
        None => Ok((serde_json::json!({}), false)),
    }
}

/// Apply one reread. A changed section replaces `cfg`. A failure does not,
/// and says why, so the agent list already on screen stays the one drawn.
///
/// True when the saved section changed and was applied.
fn apply_reread(live: &mut LiveConfig, loaded: Result<(serde_json::Value, bool), String>) -> bool {
    match loaded {
        Err(why) => {
            live.err = format!("could not reread settings ({why}); showing the previous agents");
            false
        }
        Ok((raw, legacy)) => {
            if raw == live.section && legacy == live.legacy {
                live.err.clear();
                return false;
            }
            live.cfg = config_from(&raw, legacy);
            live.section = raw;
            live.legacy = legacy;
            live.err.clear();
            true
        }
    }
}

/// Reread the saved settings into `live`. The caller wakes the poller when
/// this reports a change, so a newly enabled agent is fetched as well as
/// listed. A failure leaves the previous config locked in place.
fn reread_agents(live: &Mutex<LiveConfig>) -> bool {
    let loaded = read_saved_section(&tc::config_paths());
    match live.lock() {
        Ok(mut held) => {
            let changed = apply_reread(&mut held, loaded);
            if changed {
                WORK_DAYS.store(held.cfg.work_days_per_week, Ordering::Relaxed);
            }
            changed
        }
        Err(_) => false,
    }
}

/// Drop Claude caches for directories the config no longer names.
///
/// A directory left in `transcripts` with a part-read queue is never
/// visited again, and `catching_up` would keep the poller on the short
/// interval for as long as the pane stays up. `claude_built` is the same
/// set: a figure for a directory the config dropped is not a reading
/// anyone can still see.
fn keep_configured_claude(caches: &mut shared::Caches, cfg: &Config) {
    let wanted: std::collections::HashSet<String> = claude::dirs_of(cfg)
        .iter()
        .map(|d| claude::projects_path(&d.path))
        .collect();
    caches.transcripts.retain(|dir, _| wanted.contains(dir));
    caches.claude_built.retain(|dir, _| wanted.contains(dir));
}

fn request_pass(wake: &(Mutex<bool>, Condvar)) {
    let (lock, cond) = wake;
    if let Ok(mut asked) = lock.lock() {
        *asked = true;
        cond.notify_all();
    }
}

/// Which section to read, and whether it is the pre-rename name.
fn pick_config_section(parsed: &serde_json::Value) -> (&'static str, bool) {
    if parsed.get("agent_usage").is_some() {
        ("agent_usage", false)
    } else if parsed.get("usage").is_some() {
        ("usage", true)
    } else {
        ("agent_usage", false)
    }
}

/// What we know how to read, and how to tell it is here.
///
/// An agent counts as present if its CLI is on PATH *or* it has left state
/// behind: an uninstalled agent whose history is still on disk is worth
/// showing, and a CLI installed under a different name would otherwise
/// vanish.
fn agent_spec(name: &str) -> (&'static str, Vec<&'static str>, Vec<String>) {
    match name {
        "claude" => (
            "Claude Code",
            vec!["claude"],
            vec![under_home(".claude/stats-cache.json")],
        ),
        "codex" => ("OpenAI Codex", vec!["codex"], vec![under_home(".codex/sessions")]),
        "cursor" => (
            "Cursor",
            vec!["cursor-agent", "cursor"],
            vec![under_home(".cursor/ai-tracking/ai-code-tracking.db")],
        ),
        "grok" => ("Grok", vec!["grok"], vec![under_home(".grok")]),
        "copilot" => (
            "GitHub Copilot",
            vec!["copilot"],
            vec![under_home(".copilot/session-store.db"), under_home(".copilot/config.json")],
        ),
        // No binary on PATH to look for: the CLI is launched by the IDE and
        // its server is fetched per run, so the state directory is the only
        // proof it is here - which is why detection takes paths as well.
        "antigravity" => (
            "Antigravity",
            vec!["antigravity"],
            vec![under_home(".gemini/antigravity-cli")],
        ),
        // Nothing on this machine to find: Notion AI is a web service, and
        // it is here when a token for it is. `detect_agents` checks that.
        "notion" => ("Notion AI", vec![], vec![]),
        "perplexity" => ("Perplexity", vec![], vec![]),
        // Same shape: a credential the reader pasted or the CLI stored,
        // not a binary and not a browser. `detect_agents` resolves both.
        "devin" => ("Devin", vec![], vec![]),
        "droid" => ("Droid", vec![], vec![]),
        "vercel" => ("Vercel AI Gateway", vec![], vec![]),
        other => (Box::leak(other.to_string().into_boxed_str()), vec![], vec![]),
    }
}

#[derive(Clone, Default, Debug)]
struct Presence {
    present: bool,
}

fn detect_agents(cfg: &Config) -> HashMap<String, Presence> {
    let mut found: HashMap<String, Presence> = ORDER
        .iter()
        .map(|name| {
            let (_, bins, mut paths) = agent_spec(name);
            if *name == "claude" {
                // The family key is what `visible_agents` looks at. A
                // custom profile can exist with only `.credentials.json`,
                // so a scan that names only `stats-cache.json` leaves
                // `claude` false and hides every Claude tab the moment
                // another agent is present.
                paths = crate::claude::dirs_of(cfg)
                    .iter()
                    .flat_map(|d| {
                        [
                            format!("{}/stats-cache.json", d.path),
                            format!("{}/.credentials.json", d.path),
                        ]
                    })
                    .collect();
            }
            let has_bin = bins.iter().any(|b| tc::missing(&[b]).is_empty());
            let has_data = paths.iter().any(|p| std::path::Path::new(p).exists());
            (
                name.to_string(),
                Presence {
                    present: has_bin || has_data,
                },
            )
        })
        .collect();
    let dirs = crate::claude::dirs_of(cfg);
    if !crate::claude::single_claude_profile(&dirs) {
        for dir in &dirs {
            let present = std::path::Path::new(&format!("{}/stats-cache.json", dir.path)).exists()
                || std::path::Path::new(&format!("{}/.credentials.json", dir.path)).exists();
            let id = crate::claude::tab_id(dir, true);
            // The default profile's id is `claude`, which is the base
            // entry: a directory with no files of its own must not
            // unsay the binary on PATH — or a sibling directory that
            // already proved the family is here — and take every
            // Claude tab with it.
            let held = found.get(&id).is_some_and(|x| x.present);
            found.insert(id, Presence { present: present || held });
            // Per-profile ids are `claude:{label}`. The family key stays
            // the one `visible_agents` filters on, so a credential-only
            // extra account must still mark `claude` present.
            if present {
                found.insert("claude".into(), Presence { present: true });
            }
        }
    }
    // A web service leaves nothing on disk; a token for it is the sign.
    found.insert(
        "notion".into(),
        Presence {
            present: !crate::notion::token(cfg).0.is_empty(),
        },
    );
    found.insert(
        "perplexity".into(),
        Presence {
            present: !crate::perplexity::token(cfg).0.is_empty(),
        },
    );
    let (devin_token, _) = crate::devin::token(cfg);
    found.insert(
        "devin".into(),
        Presence {
            present: !devin_token.is_empty() && !crate::devin::org(cfg).is_empty(),
        },
    );
    found.insert(
        "droid".into(),
        Presence {
            present: !crate::droid::api_key(cfg).0.is_empty(),
        },
    );
    found.insert(
        "vercel".into(),
        Presence { present: !crate::vercel::api_key(cfg).is_empty() },
    );
    found
}

/// Whether the pane is choosing agents by what this machine has.
///
/// The key decides when it is set. When it is not, the rule that shipped
/// before it decides, so a config written against the old behaviour keeps
/// the behaviour it was written for: a named list wins, an empty one
/// discovers.
fn discovers(cfg: &Config) -> bool {
    cfg.auto_detect_agent
        .unwrap_or_else(|| !cfg.agents.iter().any(|n| ORDER.contains(&n.as_str())))
}

/// The tabs to draw.
///
/// Empty `agents` discovers every agent this machine actually has. Naming
/// them instead fixes both the set and the order, whether or not they are
/// installed - if you listed it, you want the tab. An explicit list that
/// filters down to nothing falls back to everything known, because a widget
/// with no tabs teaches nothing and the likeliest cause is a typo.
///
/// Discovery does not take that fallback. An empty result there means
/// detection has not said yes yet, or it has said no. A tab is how an
/// installed agent looks, so an agent that was not detected does not get
/// one. The summary stays either way: it is not an agent.
fn visible_agents(found: &HashMap<String, Presence>, cfg: &Config) -> Vec<String> {
    let shown = chosen_agents(found, cfg);
    // The summary leads and is never discovered or excluded: it is not an
    // agent, it is the view across whichever agents there turn out to be.
    let mut out = vec![SUMMARY_TAB.to_string()];
    let chosen = if shown.is_empty() && !discovers(cfg) {
        ORDER.iter().map(|n| n.to_string()).collect()
    } else {
        shown
    };
    for name in chosen {
        if name == "claude" {
            out.extend(claude_tab_ids(cfg));
        } else {
            out.push(name);
        }
    }
    out
}

/// The agents the reader's settings pick, before `visible_agents` falls
/// back to everything known. A tab the fallback adds was not chosen.
fn chosen_agents(found: &HashMap<String, Presence>, cfg: &Config) -> Vec<String> {
    let known: Vec<&str> = ORDER.to_vec();
    let named: Vec<String> = cfg
        .agents
        .iter()
        .filter(|n| known.contains(&n.as_str()))
        .cloned()
        .collect();
    let chosen: Vec<String> = if discovers(cfg) {
        ORDER
            .iter()
            .filter(|n| found.get(**n).is_some_and(|x| x.present))
            .map(|n| n.to_string())
            .collect()
    } else {
        named
    };
    chosen
        .into_iter()
        .filter(|n| !cfg.exclude_agents.contains(n))
        .collect()
}

fn claude_tab_ids(cfg: &Config) -> Vec<String> {
    let dirs = crate::claude::dirs_of(cfg);
    let multi = !crate::claude::single_claude_profile(&dirs);
    dirs.iter()
        .map(|d| crate::claude::tab_id(d, multi))
        .collect()
}

/// Names in the config that match no agent we know how to read.
fn config_complaints(cfg: &Config) -> String {
    let mut parts: Vec<String> = Vec::new();
    if cfg.legacy_section {
        parts.push(LEGACY_SECTION_NOTE.to_string());
    }
    let mut bad: Vec<String> = cfg
        .agents
        .iter()
        .chain(cfg.exclude_agents.iter())
        .filter(|n| !ORDER.contains(&n.as_str()))
        .cloned()
        .collect();
    if !bad.is_empty() {
        bad.sort();
        bad.dedup();
        parts.push(format!(
            "unknown agent in config: {} (known: {})",
            bad.join(", "),
            ORDER.join(", ")
        ));
    }
    parts.join(" · ")
}

/// Shown when the settings came from a leftover `usage` section.
const LEGACY_SECTION_NOTE: &str =
    "config section is still called usage; rename it to agent_usage";

/// The gripe as rows, wrapped so a narrow pane keeps the words that matter.
///
/// `seg` clips. The 65-character rename note ends at `rename it to age` in
/// a 58-column pane, which is the documented width these are dragged to,
/// and hides the section name the reader has to type. Continuation lines
/// sit under the `!` rather than under the first word.
fn gripe_lines(gripe: &str, w: usize) -> Vec<String> {
    let budget = w.saturating_sub(4).max(8);
    wrap_text(gripe, budget)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                format!(" ! {}", part)
            } else {
                format!("   {}", part)
            }
        })
        .collect()
}

/// The tab strip, and which column each tab occupies.
///
/// The placements come back with the row because this is where the widths
/// are known - a tab is its name plus the two brackets, and the separator
/// after it is one column either way. Working that out again at the click
/// would be a second copy of the layout, and the two would drift the first
/// time a tab changed shape.
///
/// One entry per column rather than a range, which is the same idiom the
/// row placements use along the other axis: an exact match then says a
/// click landed on a tab rather than in the gap beside it.
fn tab_bar(
    active: &str,
    installed: &HashMap<String, Presence>,
    tabs: &[String],
    w: usize,
    p: &Palette,
) -> (Vec<String>, Vec<(usize, usize, usize)>) {
    let room = w.saturating_sub(1);
    let mut lines: Vec<String> = Vec::new();
    let mut placed: Vec<(usize, usize, usize)> = Vec::new();
    // Brackets as well as the tint: which tab is open must not depend on a
    // background colour surviving. A dot marks an agent that is installed.
    let mut parts: Vec<(String, String)> = vec![(tc::RST.to_string(), " ".into())];
    // The leading space above, so the first tab starts one column in.
    let mut at = 1usize;
    let flush = |parts: &mut Vec<(String, String)>, lines: &mut Vec<String>| {
        let refs: Vec<(&str, String)> = parts.iter().map(|(c, t)| (c.as_str(), t.clone())).collect();
        lines.push(tc::seg(&refs, w - 1));
        *parts = vec![(tc::RST.to_string(), " ".into())];
    };
    for (i, name) in tabs.iter().enumerate() {
        let here = name == active;
        let present = |n: &str| installed.get(n).is_some_and(|x| x.present);
        // A SpaceXSI tab is detected when a product behind it is.
        let have = match name.strip_prefix("spacexsi") {
            Some("") => present("cursor") || present("grok"),
            Some(rest) => present(rest.trim_start_matches(':')),
            None => present(name),
        };
        // Both forms are the name plus two columns - `[NAME]` and ` NAME `
        // - which is what lets the brackets mark the open tab without the
        // strip shifting under them.
        let wide = tc::display_width(&tab_title(name)) + 2;
        // A tab is never split across lines, for the reason `pack_hints`
        // never splits a key hint: half a name teaches an agent that does
        // not exist. It goes to the next line whole, or - where a single
        // tab is wider than the pane - it stays on a line of its own and
        // `seg` clips it, which is the safe end of it.
        // The +1 is the detection marker that every non-summary tab
        // appends: leaving it out of the fit check let `seg` clip a `·`
        // and a present profile read as absent.
        if at > 1 && at + wide + 1 > room {
            flush(&mut parts, &mut lines);
            at = 1;
        }
        parts.push((
            if here {
                format!("{}{}", tc::tint(tc::Role::Slot), tc::ink_on(tc::Role::Accent, true))
            } else {
                p.dim.clone()
            },
            if here {
                format!("[{}]", tab_title(name))
            } else {
                format!(" {} ", tab_title(name))
            },
        ));
        // The line as well as the column now: the strip is as many rows as
        // it needs, and a click is answered against the one it landed on.
        placed.extend((at..at + wide).map(|col| (lines.len(), col, i)));
        at += wide + 1; // every branch below adds exactly one column
        if name == SUMMARY_TAB {
            parts.push((p.grid.clone(), " ".into()));
            continue;
        }
        parts.push((
            if have { p.ok.clone() } else { p.grid.clone() },
            if have { "·".into() } else { " ".to_string() },
        ));
    }
    flush(&mut parts, &mut lines);
    (lines, placed)
}

/// Where a tab cursor lands after moving `by` tabs among `count`.
///
/// rem_euclid rather than %, because the left key drives this negative
/// and Rust's % keeps the sign where Python's does not. Named rather than
/// inlined so a test can reach the arithmetic the loop actually runs.
fn step_tab(at: i64, by: i64, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    (at + by).rem_euclid(count as i64) as usize
}

/// How long a store that could not be opened is left before it is tried
/// again: a permission or a full disk does not fix itself in thirty
/// seconds, and trying costs a few system calls and a line of noise.
const SHARE_RETRY: f64 = 600.0;

/// Open, keep or drop the store shared with the other panes, as the
/// setting asks, and note at the start of a pass whether any of them has
/// written since the last one.
fn share_readings(caches: &mut shared::Caches, on: bool, tried: &mut f64, at: f64) {
    if !on {
        caches.readings.store = None;
        caches.readings.sharing_off = "share_readings is off".into();
        return;
    }
    // A store's notice is said for one pass, as core's `share` does.
    if caches.readings.notice_drawn.swap(false, Ordering::Relaxed) {
        if let Some(store) = caches.readings.store.as_mut() {
            store.notice.clear();
        }
    }
    if caches.readings.store.is_none() && at - *tried >= SHARE_RETRY {
        *tried = at;
        // The path agent-usage has always used, not `store::path`, so a pane
        // on a build from before the store moved to core opens the same file.
        let path = format!("{}/opscope/agent-usage.sqlite", claude::snapshot_state_home());
        match tc::readings::Store::open(&path) {
            Ok(s) => {
                caches.readings.store = Some(s);
                caches.readings.sharing_off.clear();
            }
            Err(why) => caches.readings.sharing_off = why,
        }
    }
    if let Some(store) = caches.readings.store.as_mut() {
        if let Err(why) = store.begin_pass() {
            shared::stop_sharing(caches, &why);
        }
    }
}

fn check_status(fetched: f64) -> String {
    if fetched <= 0.0 {
        " Not checked yet".into()
    } else {
        format!(" Checked {} ago", ago(fetched))
    }
}

/// What to show before the first poll lands.
///
/// Every tab's empty state is a statement of fact - no stats cache, no
/// rollouts, no agent publishing a quota - and each of them is false while
/// the first read is still running. The first read is also the slow one,
/// which is more than long enough for a wrong answer to be read and
/// believed.
fn loading_rows(w: usize, tick: usize, p: &Palette) -> Vec<String> {
    let mut rows = vec![
        tc::seg(
            &[
                (p.txt.as_str(), " reading usage".into()),
                (p.accent.as_str(), format!(" {}", tc::SPINNER[tick % tc::SPINNER.len()])),
            ],
            w - 1,
        ),
        String::new(),
    ];
    for part in wrap_text(
        "The first pass is the slow one: Cursor's usage events are paged a \
         thousand at a time, and local logs are read in slices after it. \
         Both are cached afterwards.",
        w.saturating_sub(4).max(20),
    ) {
        rows.push(tc::seg(&[(p.dim.as_str(), format!("  {}", part))], w - 1));
    }
    rows
}

fn main() {
    tc::maybe_widget_help(include_str!("help.txt"), include_str!("CONFIGURE.md"), true);
    tc::register_settings(SETTINGS);
    if !tc::dependencies_available(
        "agent-usage",
        include_str!("dependencies.json"),
        Some(SETTINGS),
    ) {
        return;
    }
    let (raw, legacy) = load_agent_usage_config();
    let cfg = config_from(&raw, legacy);
    WORK_DAYS.store(cfg.work_days_per_week, Ordering::Relaxed);
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A flag pins the wait for this process. A later reread may change the
    // saved interval; it must not override the one the command asked for.
    let refresh_override = if args.len() >= 2 && (args[0] == "-n" || args[0] == "--refresh") {
        Some(tc::poll_secs(
            args[1].parse().unwrap_or(cfg.refresh),
            cfg.refresh,
        ))
    } else {
        None
    };
    let live = Arc::new(Mutex::new(LiveConfig {
        cfg,
        section: raw,
        legacy,
        err: String::new(),
    }));

    let p = palette();
    let state = Arc::new(Mutex::new(vendors::State::default()));
    let activity = tc::Refresh::default();
    let wake = Arc::new((Mutex::new(false), Condvar::new()));
    let poller = Arc::clone(&state);
    let poller_wake = Arc::clone(&wake);
    let poller_live = Arc::clone(&live);
    let poller_activity = activity.clone();
    std::thread::spawn(move || {
        tc::record_panics();
        let mut caches = shared::Caches::default();
        // Resume where the last run left off, rather than reading every
        // log on disk again from its first byte.
        let saved_at = store::path();
        store::restore(&mut caches, &saved_at);
        let mut saver = store::Saver::new(now());
        // The history file, opened on the first pass and kept open.
        let mut recorder = history::Recorder::new(history::store::path());
        let mut asked = false;
        // When the shared store was last tried and could not be opened, so
        // a store that cannot be made is not tried again on every pass.
        let mut share_tried = f64::NEG_INFINITY;
        loop {
            let cfg = match poller_live.lock() {
                Ok(g) => g.cfg.clone(),
                Err(_) => return,
            };
            share_readings(&mut caches, cfg.share_readings, &mut share_tried, now());
            // A directory dropped from the config is never read again.
            // Pruned on every pass, not only the first: settings can
            // remove one while its queue is still unfinished, and that
            // queue would keep the short catch-up interval forever.
            keep_configured_claude(&mut caches, &cfg);
            let refresh = refresh_override.unwrap_or(cfg.refresh);
            let work = poller_activity.start();
            if asked {
                caches.readings.asked_at = now();
            }
            // One budget for the whole pass, every agent's logs drawing on
            // it, so a pass is bounded however much history is on disk.
            caches.budget = shared::Budget::new(shared::PASS_BYTES, shared::PASS_TIME);
            // A poller that dies takes its explanation with it, and an empty
            // board looks exactly like a machine with no agents on it.
            //
            // One presence check per poll, and the read uses that same map.
            // It is published before the reads only on the first pass, so
            // auto-detect can open a tab while the body is still the loading
            // rows. A later poll still checks — an agent that appears while
            // the widget is running has to gain a tab — but the map waits
            // for the read to land. Swapping it in early would open that tab
            // onto the previous snapshot, which has no reading for an agent
            // that was not there last time.
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let installed = detect_agents(&cfg);
                if let Ok(mut g) = poller.lock() {
                    if g.fetched <= 0.0 {
                        g.installed = installed.clone();
                    }
                }
                let found = vendors::read_all(&mut caches, &cfg, installed);
                let at = now();
                let obs = vendors::observations(&found, at);
                (found, obs, at)
            }));
            // The press is spent on the pass it asked for. Left standing, a
            // reading kept for being under the floor would be asked again
            // by a later timed pass the moment it crossed it.
            caches.readings.asked_at = 0.0;
            match read {
                Ok((mut found, obs, at)) => {
                    // The readings are published before the history is
                    // written. A new detector or a changed threshold refolds
                    // every pool, and the local-log budget does not bound
                    // that, so publishing after it left the first pass on
                    // the loading rows and a later one on old readings until
                    // it was done. The history drawn meanwhile is the last
                    // pass's, which is what it was a moment before.
                    let mut stamp = None;
                    if let Ok(mut g) = poller.lock() {
                        found.history = std::mem::take(&mut g.history);
                        *g = found;
                        g.fetched = now();
                        g.sharing = shared::sharing_line(&caches);
                        stamp = Some(g.fetched);
                    }
                    // The utilisation history is a by-product of the pass:
                    // what it read, written where it changed (OPS-304). The
                    // recorder catches its own panics and says why on its
                    // status line, so one there never discards the readings
                    // this pass fetched. Attached only to the pass it was
                    // written from.
                    let history = recorder.pass(&obs, &cfg.history, at);
                    if let Ok(mut g) = poller.lock() {
                        if stamp == Some(g.fetched) {
                            g.history = history;
                        }
                    }
                    // A save that fails costs the next start a slower first
                    // read and nothing else; there is nothing on screen it
                    // could make wrong, so it is not a reason to stop.
                    if saver.due(&mut caches, now()) {
                        let _ = store::save(&caches, &saved_at);
                    }
                }
                Err(_) => {
                    if let Ok(mut g) = poller.lock() {
                        g.err = tc::take_panic_reason()
                            .map(|why| format!("poller stopped: {why}"))
                            .unwrap_or_else(|| {
                                "poller stopped - see the pane it was started from".into()
                            });
                    }
                    return;
                }
            }
            drop(work);
            let (lock, cond) = &*poller_wake;
            let mut pressed = match lock.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            // A first read still catching up comes back for its next slice
            // in a couple of seconds rather than a whole refresh later.
            let wait = if caches.catching_up() {
                refresh.min(shared::CATCH_UP_EVERY)
            } else {
                refresh
            };
            if !*pressed {
                pressed = match cond.wait_timeout(pressed, Duration::from_secs_f64(wait)) {
                    Ok((g, _)) => g,
                    Err(_) => return,
                };
            }
            // `r` rather than the clock: this pass asks the endpoints too.
            asked = *pressed;
            *pressed = false;
        }
    });

    tc::setup();
    let mut keyboard = tc::Keyboard::new();
    // Signed, because the left key has to be able to go below zero and
    // wrap; rem_euclid then brings it back into range the way Python's
    // % does for a negative index.
    let mut active = 0i64;
    // The strip the selection was made on. When the unified plan folds or
    // unfolds tabs between frames, the selection is carried by name rather
    // than position, or a read landing could move it to another agent.
    let mut last_tabs: Vec<String> = Vec::new();
    // The tab strip on the frame now on screen: which row it is on, and
    // which tab each of its columns belongs to.
    let (mut tab_row, mut tabs_at): (usize, Vec<(usize, usize, usize)>) = (0, Vec::new());
    // Switching tabs lands at the top of the new one.
    //
    // This used to be one offset per tab, kept so that switching away and
    // back returned you to where you were reading. In use that is the wrong
    // trade: the tabs are different lengths and different shapes, so a
    // remembered offset from a forty-row tab opens the next one part-way
    // down with its heading scrolled off, and the first thing a reader does
    // on arriving somewhere new is look at the top of it. Only one offset is
    // needed now, carried across frames of the same tab and dropped the
    // moment the tab changes.
    let (mut carried, mut shown) = (0usize, String::new());

    loop {
        let tick = tc::animation_tick();
        // Scrolling is applied after the frame is built, not here: a page is
        // however many body rows this pane turned out to have, and that is
        // not known until the tab has been rendered and the footer packed.
        let mut moves: Vec<i64> = Vec::new();
        let (mut to_top, mut to_bottom) = (false, false);
        let mut pages: Vec<i64> = Vec::new();
        for key in keyboard.poll() {
            if key == "," {
                tc::run_settings(&mut keyboard, SETTINGS);
                // Leaving settings is the save. The process is still this
                // one when exec did not replace it, so the list has to be
                // read again here — a restart is the thing this must not
                // need. A failed read keeps the agents already on screen.
                if reread_agents(&live) {
                    request_pass(&wake);
                }
                continue;
            }
            match key.as_str() {
                "q" | "Q" => {
                    keyboard.restore();
                    tc::restore_screen();
                    return;
                }
                "right" | "tab" | "l" => active += 1,
                "left" | "h" => active -= 1,
                "up" | "k" | "ctrl-y" | "wheel-up" => moves.push(-1),
                "down" | "j" | "ctrl-e" | "wheel-down" => moves.push(1),
                "pgup" => pages.push(-1),
                "pgdn" => pages.push(1),
                "home" => to_top = true,
                "end" => to_bottom = true,
                "r" | "R" => {
                    // The same reread as a save, and only when the saved
                    // file changed does the agent list move. The pass
                    // still runs: refresh was already a request for new
                    // readings, and a failed reread must not swallow it.
                    reread_agents(&live);
                    request_pass(&wake);
                }
                // A click on a tab opens it, which is what stepping to it
                // with the arrows does - the same rule as everywhere else,
                // that the mouse is a second route to something a key
                // already reaches. The strip is one row of labelled
                // columns, so it is hit-tested along the other axis from a
                // list: the column decides, and the row has to match.
                other => {
                    if let Some((x, y)) = tc::click_at(other) {
                        // The strip is as many rows as it needs, so a
                        // click is answered against the line it landed on
                        // as well as the column.
                        if y >= tab_row {
                            let line = y - tab_row;
                            if let Some(&(_, _, i)) = tabs_at
                                .iter()
                                .find(|(row, col, _)| *row == line && *col == x)
                            {
                                active = i as i64;
                            }
                        }
                    }
                }
            }
        }

        let (w, h) = tc::size();
        // Live first, then the snapshot, matching the poller: the other
        // order deadlocks when a pass is cloning config while this frame
        // holds the snapshot.
        let (cfg, reload_err) = match live.lock() {
            Ok(g) => (g.cfg.clone(), g.err.clone()),
            Err(_) => return,
        };
        let snapshot = match state.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        let mut rows = vec![tc::title_busy(
            "agent usage",
            w,
            &p.agent,
            activity.tick(tick),
        )];
        // What discovery and config chose, and the strip drawn from it with
        // the unified plan folded in. The summary and the hidden count read
        // the first: a Cursor folded into SPACEXSI is not hidden, and its
        // lanes still belong on [+].
        let listed = visible_agents(&snapshot.installed, &cfg);
        let tabs = vendors::spacexsi_tabs(&listed, &snapshot);
        if !last_tabs.is_empty() && last_tabs != tabs {
            let was = &last_tabs[step_tab(active, 0, last_tabs.len())];
            if let Some(i) = vendors::retarget_tab(was, &tabs) {
                active = i as i64;
            }
        }
        last_tabs = tabs.clone();
        let at = step_tab(active, 0, tabs.len());
        active = at as i64;
        let name = tabs[at].clone();
        let hidden = ORDER
            .iter()
            .filter(|n| {
                snapshot.installed.get(**n).is_some_and(|x| x.present)
                    && !listed.iter().any(|t| t == *n || t.starts_with(&format!("{n}:")))
            })
            .count();

        let status_at = rows.len();
        rows.push(String::new()); // filled in once the scroll is resolved
        // Why this pane is not sharing its readings, when it is not. Its
        // own row, wrapped rather than squeezed onto the status line:
        // there it was the first thing to stand down, and these panes are
        // narrow enough that it never showed at all. Who fetched what is
        // said by each tab, above its own readings.
        for said in &snapshot.sharing {
            for line in wrap_text(said, w.saturating_sub(2).max(8)) {
                rows.push(tc::seg(&[(p.dim.as_str(), format!(" {line}"))], w - 1));
            }
        }
        let gripe = if snapshot.err.is_empty() {
            config_complaints(&cfg)
        } else {
            snapshot.err.clone()
        };
        if !gripe.is_empty() {
            for line in gripe_lines(&gripe, w) {
                rows.push(tc::seg(&[(p.bad.as_str(), line)], w - 1));
            }
        }
        // Its own rows. Joining it onto the line above with `·` made a
        // working pane read as a failing one, and a failed reread must
        // not be dropped either: the list underneath is the previous
        // one, which is only obvious if the pane says why.
        if !reload_err.is_empty() {
            for line in gripe_lines(&reload_err, w) {
                rows.push(tc::seg(&[(p.bad.as_str(), line)], w - 1));
            }
        }
        // Which frame row the strip lands on, kept with its columns: a
        // click is answered against the frame that was on screen when it
        // happened, and what sits above the strip can change height.
        tab_row = rows.len();
        let (strip, strip_at) = tab_bar(&name, &snapshot.installed, &tabs, w, &p);
        tabs_at = strip_at;
        rows.extend(strip);
        rows.push(String::new());

        let mut plots = Vec::new();
        let body = if snapshot.fetched <= 0.0 {
            loading_rows(w, tick, &p)
        } else {
            // The body is the part that reads the data, so it is the part
            // that can be brought down by one bad value. Guarded on its
            // own rather than the whole frame: the title, the tab strip
            // and the footer are cheap and almost never the thing that
            // fails, and leaving them drawn leaves a pane the reader can
            // still steer - the other tabs still open, and `q` still
            // quits.
            tc::guard_rows(&name, w, || {
                let mut pending = Vec::new();
                let body = vendors::tab_body_with_plots(&name, &snapshot, w, h, &cfg, &p, &listed, &mut pending);
                plots = pending;
                body
            })
        };

        let mut hints: Vec<Vec<(&str, String)>> = vec![
            vec![(p.accent.as_str(), "←→".into()), (p.dim.as_str(), " agent".into())],
            vec![(p.accent.as_str(), "↑↓".into()), (p.dim.as_str(), " scroll".into())],
            vec![(p.dim.as_str(), "[r]efresh".into())],
        ];
        hints.extend([
            vec![(p.dim.as_str(), "[,] settings".into())],
            vec![(p.dim.as_str(), tc::PALETTE_HINT.into())],
            vec![(p.dim.as_str(), tc::THEME_HINT.into())],
            vec![(p.dim.as_str(), "[q]uit".into())],
        ]);
        // The footer is packed once, with the scroll hint always counted, so
        // the body's height does not change when scrolling becomes possible.
        let reserved = tc::pack_hints(&hints, w - 2, "  ").len();
        let avail = h.saturating_sub(rows.len() + reserved).max(1);
        let top = body.len().saturating_sub(avail);
        let mut off = if name == shown { carried.min(top) } else { 0 };
        if to_top {
            off = 0;
        }
        if to_bottom {
            off = top;
        }
        for page in &pages {
            let step = avail.saturating_sub(1).max(1) as i64;
            off = (off as i64 + page * step).clamp(0, top as i64) as usize;
        }
        for move_ in &moves {
            off = (off as i64 + move_).clamp(0, top as i64) as usize;
        }
        off = off.min(top);
        carried = off;
        shown = name.clone();

        let view: Vec<String> = body.iter().skip(off).take(avail).cloned().collect();
        let where_ = if top > 0 {
            // Never let a partial view read as the whole tab, and say which
            // way there is more: an arrow simply absent at the top of a long
            // tab looks the same as a tab that ends there.
            format!(
                "   {}-{} of {} {}{}",
                off + 1,
                off + view.len(),
                body.len(),
                if off > 0 { "▲" } else { " " },
                if off < top { "▼" } else { " " }
            )
        } else {
            hints.retain(|x| x[0].1 != "↑↓");
            String::new()
        };
        // The scroll position goes last on this line but matters most, so
        // the legend stands down to make room rather than being clipped.
        let base = check_status(snapshot.fetched);
        let hidden_txt = if hidden > 0 {
            format!("   {} hidden by config", hidden)
        } else {
            String::new()
        };
        let mut legend = "   · = detected".to_string();
        if base.len() + hidden_txt.len() + legend.len() + where_.len() > w - 1 {
            legend.clear();
        }
        rows[status_at] = tc::seg(
            &[
                (p.dim.as_str(), base),
                (p.dim.as_str(), legend),
                (p.dim.as_str(), hidden_txt),
                (p.accent.as_str(), where_),
            ],
            w - 1,
        );

        let packed = tc::pack_hints_placed(&hints, w - 2, "  ");
        let mut footer: Vec<String> =
            packed.lines.iter().map(|l| format!(" {}", l)).collect();
        // Padded back to the height already reserved, so dropping the scroll
        // hint does not lift the footer off the bottom of the pane.
        let mut blanks = 0usize;
        while footer.len() < reserved {
            footer.insert(0, String::new());
            blanks += 1;
        }
        let top = rows.len();
        let plots: Vec<_> = plots.into_iter().filter_map(|mut plot| {
            plot.y += top;
            plot.in_viewport(off, top, avail)
        }).collect();
        rows.extend(view);
        while rows.len() < h.saturating_sub(footer.len()) {
            rows.push(String::new());
        }
        // The blanks go in *above* the hints, so the first hint line is that
        // many rows further down than where the footer starts. Counting them
        // rather than measuring the footer is the difference between
        // registering the hints and registering the padding.
        let foot_top = rows.len() + blanks;
        rows.extend(footer);
        rows.truncate(h);
        tc::draw_plots(&rows, w, h, &plots);
        keyboard.footer_at(&packed, foot_top, 1);
        keyboard.wait(Duration::from_millis(300));
    }
}

// Kept in a directory of its own rather than beside this file: anything
// dropped straight into src/bin/ risks being taken for another binary. One
// module per agent, because they share only the shape the summary screen
// compares them in - and because five readers being written at once should
// not be five edits to the same file.
mod parse;
mod shared;
mod store;
mod antigravity;
mod claude;
mod notion;
mod perplexity;
mod devin;
mod droid;
mod vercel;
mod codex;
mod copilot;
mod cursor;
mod grok;
mod vendors;
mod history;

#[cfg(test)]
mod tests {

    #[test]
    fn check_status_distinguishes_first_load_from_a_completed_pass() {
        assert_eq!(check_status(0.0), " Not checked yet");
        assert_eq!(check_status(now() - 125.0), " Checked 2m ago");
    }

    fn paced_bar(
        used: f64,
        elapsed: Option<f64>,
        room: usize,
        hue: Option<(u8, u8, u8)>,
        p: &Palette,
    ) -> Vec<(String, String)> {
        paced_bar_with_plot(&mut Vec::new(), 0, &[], used, elapsed, room, hue, p)
    }

    /// Under a day, say the hours. The quota headings used to render this
    /// span three different ways - "~0.9 days", a truncated "0d", and
    /// "resets today" - and all three round away the part a reader is
    /// asking for when the reset is close.
    #[test]
    fn a_span_under_a_day_is_hours_and_minutes() {
        assert_eq!(left_span(22.0 * 3600.0 + 6.0 * 60.0), "22h 6m");
        assert_eq!(left_span(45.0 * 60.0), "45m");
        assert_eq!(left_span(3600.0), "1h 0m");
        // A day or more keeps days, which is what that range wants.
        assert_eq!(left_span(5.0 * 86400.0 + 12.0 * 3600.0), "5d 12h");
        assert_eq!(left_span(86400.0), "1d 0h");
        // The boundary the old code fell off: just under a day is not "0d".
        let almost = 86400.0 - 60.0;
        assert_eq!(left_span(almost), "23h 59m");
        assert!(!left_span(almost).starts_with('0'));
    }
    use super::*;

    /// A token count under one kind, which is all the metered rows read it
    /// through: `total_tokens` sums the kinds.
    fn counts(n: f64) -> Tokens {
        [("input".to_string(), n)].into_iter().collect()
    }

    /// One window holding a model the list card prices and one it names as
    /// having no published price - the shape the whole defect lives in.
    fn priced_and_unpriced() -> Vec<(String, Vec<(String, Tokens)>)> {
        vec![(
            "30 days".to_string(),
            vec![
                ("gpt-6-astra".to_string(), counts(1.4e9)),
                ("codex-auto-review".to_string(), counts(61.2e6)),
            ],
        )]
    }

    /// What a row says once its colours are taken off, which is the only
    /// half a reader sees and the only half a width can be measured in.
    /// The strip wraps rather than losing the tabs past the edge.
    ///
    /// Extra Claude profiles make this reachable on an ordinary pane: six
    /// profiles and five other agents do not fit a narrow one, and a tab
    /// nobody can see is an agent the reader thinks is missing.
    #[test]
    fn the_tab_strip_wraps_instead_of_running_off_the_pane() {
        let tabs: Vec<String> = ["+", "claude", "claude:alpha", "claude:bravo",
            "claude:charlie", "codex", "cursor", "grok", "copilot", "antigravity"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let installed = HashMap::new();
        for w in [40usize, 60, 80, 120] {
            let (lines, placed) = tab_bar("claude", &installed, &tabs, w, &palette());
            for line in &lines {
                assert!(
                    tc::display_width(&plain(line)) <= w - 1,
                    "width {w}: {line:?}"
                );
            }
            // Every tab is somewhere, and each is on exactly one line -
            // a name split across two would teach an agent that does not
            // exist, which is why hints are packed the same way.
            for (i, name) in tabs.iter().enumerate() {
                let rows: Vec<usize> = placed
                    .iter()
                    .filter(|(_, _, at)| *at == i)
                    .map(|(row, _, _)| *row)
                    .collect();
                assert!(!rows.is_empty(), "width {w} lost {name}");
                assert!(rows.iter().all(|r| *r == rows[0]), "width {w} split {name}");
                // And the columns it claims spell the whole title.
                let cols = placed.iter().filter(|(_, _, at)| *at == i).count();
                assert_eq!(
                    cols,
                    tc::display_width(&tab_title(name)) + 2,
                    "width {w}, {name}"
                );
                // Claiming the columns is not the same as being drawn in
                // them: a tab that starts inside the pane and runs past it
                // is clipped by `seg`, which keeps the line short enough
                // while cutting the name in half. The title has to be on
                // the line whole.
                assert!(
                    plain(&lines[rows[0]]).contains(&tab_title(name)),
                    "width {w}: {name} was cut from {:?}",
                    plain(&lines[rows[0]])
                );
            }
            // Wide enough for everything is still one line.
            if w == 120 {
                assert_eq!(lines.len(), 1, "{lines:?}");
            }
        }
        // Narrow enough, it takes more than one.
        let (lines, _) = tab_bar("claude", &installed, &tabs, 40, &palette());
        assert!(lines.len() > 1, "{lines:?}");
    }

    /// A click is answered against the line it landed on as well as the
    /// column, or every tab on the second row would open the one above it.
    #[test]
    fn a_click_on_a_wrapped_tab_finds_that_tab() {
        let tabs: Vec<String> = ["+", "claude", "codex", "cursor", "grok", "copilot"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (lines, placed) = tab_bar("claude", &HashMap::new(), &tabs, 34, &palette());
        assert!(lines.len() > 1, "the fixture did not wrap: {lines:?}");
        // Two placements on different lines never share an index, and the
        // same column on two lines points at two different tabs.
        let second: Vec<(usize, usize)> = placed
            .iter()
            .filter(|(row, _, _)| *row == 1)
            .map(|(_, col, at)| (*col, *at))
            .collect();
        assert!(!second.is_empty(), "nothing on the second line: {placed:?}");
        for (col, at) in second {
            let above = placed
                .iter()
                .find(|(row, c, _)| *row == 0 && *c == col)
                .map(|(_, _, at)| *at);
            if let Some(above) = above {
                assert_ne!(above, at, "column {col} means the same tab on both lines");
            }
        }
    }

    /// `seg` clips by cell width. Counting scalars for wrap and hitboxes
    /// lets a CJK label sit on a line it does not fit, which then eats
    /// the tabs after it and maps clicks to the wrong columns.
    #[test]
    fn a_wide_glyph_tab_wraps_instead_of_clipping_the_next_one() {
        let tabs: Vec<String> = ["+", "claude", "claude:工作", "codex"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // After `+` and `CLAUDE`, a 19-column pane has 4 cells left —
        // enough for two scalars plus brackets, not enough for 工作.
        let w = 19;
        let (lines, placed) = tab_bar("claude", &HashMap::new(), &tabs, w, &palette());
        assert!(lines.len() > 1, "the CJK tab stayed on a line it does not fit: {lines:?}");
        for line in &lines {
            assert!(
                tc::display_width(&plain(line)) <= w - 1,
                "overflowed: {line:?}"
            );
        }
        for (i, name) in tabs.iter().enumerate() {
            let rows: Vec<usize> = placed
                .iter()
                .filter(|(_, _, at)| *at == i)
                .map(|(row, _, _)| *row)
                .collect();
            assert!(!rows.is_empty(), "lost {name}");
            assert_eq!(
                placed.iter().filter(|(_, _, at)| *at == i).count(),
                tc::display_width(&tab_title(name)) + 2,
                "{name} hitbox used scalar count"
            );
            assert!(
                plain(&lines[rows[0]]).contains(&tab_title(name)),
                "{name} was cut from {:?}",
                plain(&lines[rows[0]])
            );
        }
    }

    /// The fit check has to count the `·` a detected tab appends.
    /// After `+`, `CLAUDE` plus its marker sits exactly on a 14-column
    /// pane's last cell; wrapping one column late lets `seg` clip the
    /// dot and the profile reads as undetected.
    #[test]
    fn a_detected_tabs_dot_wraps_instead_of_being_clipped() {
        let tabs: Vec<String> = ["+", "claude", "codex"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let installed = HashMap::from([("claude".into(), Presence { present: true })]);
        let w = 14;
        let (lines, _) = tab_bar("codex", &installed, &tabs, w, &palette());
        let text: Vec<String> = lines.iter().map(|l| plain(l)).collect();
        assert!(
            lines.len() > 1,
            "CLAUDE stayed on a line that has no room for its marker: {text:?}"
        );
        let claude = text
            .iter()
            .find(|l| l.contains("CLAUDE"))
            .expect("lost CLAUDE");
        assert!(
            claude.contains('·'),
            "the detection marker was clipped: {text:?}"
        );
        for line in &lines {
            assert!(
                tc::display_width(&plain(line)) <= w - 1,
                "overflowed: {line:?}"
            );
        }
    }

    #[test]
    fn loading_rows_fit_and_spinner_follows_text() {
        let p = palette();
        for w in [20usize, 21, 24, 30, 40, 80, 120] {
            let rows = loading_rows(w, 3, &p);
            for row in &rows {
                assert!(
                    tc::display_width(&plain(row)) <= w - 1,
                    "overflowed at {w}: {row:?}"
                );
            }
            let first = plain(&rows[0]);
            let text = first.find("reading usage").expect("text present");
            let glyph = first.find(tc::SPINNER[3]).expect("spinner present");
            assert!(text < glyph, "spinner must follow the text: {first:?}");
        }
    }

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s.chars();
        while let Some(c) = rest.next() {
            if c == '\u{1b}' {
                for c in rest.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn metered(width: usize, paid: Option<f64>) -> Vec<String> {
        let mut cfg = Config::default();
        if let Some(paid) = paid {
            cfg.plan_cost.insert("codex".to_string(), paid);
        }
        metered_rows(&priced_and_unpriced(), width, "", "codex", "", "", &cfg, &palette())
            .iter()
            .map(|r| plain(r))
            .collect()
    }

    #[test]
    fn empty_metering_is_usage_absence_regardless_of_rate_overrides() {
        for agent in ["claude", "codex"] {
            for configured in [false, true] {
                let mut cfg = Config::default();
                if configured {
                    cfg.rates.insert("*".into(), HashMap::from([("input".into(), 1.0)]));
                }
                for entries in [vec![], vec![("unknown-model".into(), empty_tokens())]] {
                    let windows = vec![("today".into(), entries.clone()), ("30 days".into(), entries)];
                    for width in [30, 60, 120] {
                        let rows = metered_rows(&windows, width, "", agent, "this machine", "Local records only.", &cfg, &palette());
                        let text = rows.iter().map(|r| plain(r)).collect::<Vec<_>>().join(" ");
                        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        assert!(words.contains("No recorded token usage in these windows."), "{words}");
                        assert!(words.contains("Local records only."), "{words}");
                        assert!(!words.contains("rates") && !words.contains('$'), "{words}");
                        assert!(rows.iter().all(|r| tc::display_width(&plain(r)) < width));
                    }
                }
            }
        }
    }

    /// One priced and one unpriced model in the same window. The priced row
    /// carries its tokens beside its dollars; the unpriced one carries its
    /// tokens and a dash where the dollars would be; and the window figure
    /// stops reading as the cost of the tokens beside it, because it is the
    /// cost of only one of those two models.
    #[test]
    fn a_window_with_unpriced_tokens_says_at_least_and_lists_them() {
        let rows = metered(120, None);
        let window = rows.iter().find(|r| r.contains("30 days")).expect("a window row");
        // 1.4B tokens of input at $10 per million, and the window's tokens
        // are both models' - which is exactly why the dollars are a floor.
        assert!(window.contains("at least $14000.00"), "{:?}", window);
        assert!(window.contains("1.5B tokens"), "{:?}", window);
        let astra = rows.iter().find(|r| r.contains("gpt-6-astra")).expect("the priced row");
        assert!(astra.contains("$14000.00"), "{:?}", astra);
        assert!(astra.contains("1.4B tokens"), "{:?}", astra);
        assert!(rows.iter().any(|r| r.trim() == "unpriced"), "{:#?}", rows);
        let review =
            rows.iter().find(|r| r.contains("codex-auto-review")).expect("the unpriced row");
        assert!(review.contains("61.2M tokens"), "{:?}", review);
        assert!(review.contains('—'), "{:?}", review);
        // No dollar figure at all, because nobody published one. A $0.00
        // would say the vendor gives it away.
        assert!(!review.contains('$'), "{:?}", review);
        // And the deduped footnote that could carry no number is gone.
        assert!(!rows.iter().any(|r| r.contains("unpriced: ")), "{:#?}", rows);
    }

    /// A configured zero is a rate, not the absence of one. Treating
    /// `cost > 0` as "priced" hid every model on a tab whose rates were all
    /// zero and drew the empty-rates advice over the spend it was about.
    #[test]
    fn a_zero_rate_is_still_a_price() {
        let mut cfg = Config::default();
        cfg.rates.insert(
            "gpt-6-astra".into(),
            RATE_KINDS.iter().map(|k| (k.to_string(), 0.0)).collect(),
        );
        let windows = vec![(
            "30 days".to_string(),
            vec![("gpt-6-astra".to_string(), counts(1.4e9))],
        )];
        let rows: Vec<String> =
            metered_rows(&windows, 120, "", "codex", "", "", &cfg, &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        let window = rows.iter().find(|r| r.contains("30 days")).expect("a window row");
        assert!(window.contains("$0.00"), "{:?}", window);
        assert!(!window.contains("at least"), "{:?}", window);
        assert!(!window.contains('—'), "{:?}", window);
        assert!(
            rows.iter().any(|r| r.contains("gpt-6-astra") && r.contains("$0.00")),
            "{:#?}",
            rows
        );
        assert!(!rows.iter().any(|r| r.contains("agent_usage.rates")), "{:#?}", rows);
    }

    /// Zero-cost priced usage beside unpriced tokens is a floor of nothing,
    /// not a dash. A dash would say nobody priced anything in the window.
    #[test]
    fn a_zero_rate_beside_unpriced_tokens_is_a_floor() {
        let mut cfg = Config::default();
        cfg.rates.insert(
            "gpt-6-astra".into(),
            RATE_KINDS.iter().map(|k| (k.to_string(), 0.0)).collect(),
        );
        let rows: Vec<String> =
            metered_rows(&priced_and_unpriced(), 120, "", "codex", "", "", &cfg, &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        let window = rows.iter().find(|r| r.contains("30 days")).expect("a window row");
        assert!(window.contains("at least $0.00"), "{:?}", window);
        assert!(rows.iter().any(|r| r.trim() == "unpriced"), "{:#?}", rows);
    }

    /// Config that names only some kinds cannot cover tokens of the others.
    /// The known dollars stay on the row; the window and the row both say
    /// they are a floor, because the rest of the tokens are not free.
    #[test]
    fn a_partial_custom_rate_keeps_the_figures_a_floor() {
        let mut cfg = Config::default();
        cfg.rates.insert(
            "codex-auto-review".into(),
            [("input".to_string(), 2.0)].into_iter().collect(),
        );
        let tokens: Tokens =
            [("input".to_string(), 1e6), ("output".to_string(), 1e6)].into_iter().collect();
        let windows = vec![("30 days".to_string(), vec![("codex-auto-review".to_string(), tokens)])];
        let rows: Vec<String> =
            metered_rows(&windows, 120, "", "codex", "", "", &cfg, &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        let window = rows.iter().find(|r| r.contains("30 days")).expect("a window row");
        assert!(window.contains("at least $2.00"), "{:?}", window);
        let review =
            rows.iter().find(|r| r.contains("codex-auto-review")).expect("the partial row");
        assert!(review.contains("at least $2.00"), "{:?}", review);
        // It had a rate, so it is not the unpriced heading — that heading
        // is for models with no rate at all.
        assert!(!rows.iter().any(|r| r.trim() == "unpriced"), "{:#?}", rows);
    }

    /// A tab where nothing has a price still accounts for its tokens.
    ///
    /// It used to draw the advice alone, which said nothing about the spend
    /// it was advice about - a section reading as an agent nobody had used.
    #[test]
    fn a_tab_with_no_priced_model_still_shows_what_it_ran() {
        let windows = vec![(
            "30 days".to_string(),
            vec![("codex-auto-review".to_string(), counts(61.2e6))],
        )];
        let rows: Vec<String> =
            metered_rows(&windows, 120, "", "codex", "", "", &Config::default(), &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        let window = rows.iter().find(|r| r.contains("30 days")).expect("a window row");
        // No dollars at all, because none of it priced - and not $0.00,
        // which would say the tokens were free.
        assert!(window.contains('—') && !window.contains('$'), "{:?}", window);
        assert!(window.contains("61.2M tokens"), "{:?}", window);
        assert!(
            rows.iter().any(|r| r.contains("codex-auto-review") && r.contains("61.2M tokens")),
            "{:#?}",
            rows
        );
        // And the advice on how to price them is still there.
        assert!(rows.iter().any(|r| r.contains("agent_usage.rates")), "{:#?}", rows);
    }

    /// What the plan saves is the month's cost minus the plan price, so it
    /// inherits the floor rather than stating a total of its own.
    #[test]
    fn the_plan_saving_is_a_floor_when_the_month_holds_unpriced_tokens() {
        let rows = metered(120, Some(200.0));
        assert!(
            rows.iter().any(|r| r.contains("the plan saves") && r.contains("at least $13800.00")),
            "{:#?}",
            rows
        );
        // With every token priced it is a figure again, not a floor.
        let cfg = Config { plan_cost: [("codex".to_string(), 200.0)].into(), ..Config::default() };
        let only_priced = vec![(
            "30 days".to_string(),
            vec![("gpt-6-astra".to_string(), counts(1.4e9))],
        )];
        let rows: Vec<String> =
            metered_rows(&only_priced, 120, "", "codex", "", "", &cfg, &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        assert!(rows.iter().any(|r| r.contains("the plan saves  ")), "{:#?}", rows);
        assert!(!rows.iter().any(|r| r.contains("at least")), "{:#?}", rows);
    }

    /// The token column stands down whole on a pane too narrow for it.
    ///
    /// `1.` is a wrong number where a missing column is only a narrower
    /// pane, so every row that mentions tokens at all carries the entire
    /// figure and the words after it.
    #[test]
    fn the_token_column_stands_down_rather_than_being_cut() {
        let whole = ["1.5B tokens", "1.4B tokens", "61.2M tokens"];
        let (mut seen_with, mut seen_without) = (false, false);
        for w in 20..=140 {
            let rows = metered(w, Some(200.0));
            let mut tokens_here = false;
            for row in &rows {
                assert!(row.chars().count() <= w - 1, "{} wide: {:?}", w, row);
                if row.contains("token") {
                    tokens_here = true;
                    assert!(
                        whole.iter().any(|t| row.contains(t)) && row.ends_with(" tokens"),
                        "{} wide: {:?}",
                        w,
                        row
                    );
                }
            }
            seen_with |= tokens_here;
            seen_without |= !tokens_here;
            // The floor is the truth of the row, so it never stands down
            // with the column that prompted it. Below about forty columns
            // the dollar figure itself is what `seg` is clipping - a pane
            // that narrow has always cut this block's money column, and it
            // is not what this test is about.
            if w >= 40 {
                assert!(rows.iter().any(|r| r.contains("at least $")), "{} wide: {:#?}", w, rows);
            }
        }
        // Both sides of the decision are actually exercised by that sweep.
        assert!(seen_with && seen_without);
        assert!(metered(140, None).iter().any(|r| r.contains("1.4B tokens")));
        assert!(!metered(40, None).iter().any(|r| r.contains("token")));
    }

    /// Each half of a window lists five and says how many it cut. The halves
    /// are capped apart because an unpriced model losing five places to
    /// costlier priced ones would leave the window reading as one with
    /// nothing unpriced in it - the opposite fact.
    #[test]
    fn each_half_of_a_window_lists_five_and_says_what_it_cut() {
        let mut entries: Vec<(String, Tokens)> = Vec::new();
        for model in ["gpt-6-astra", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5-pro", "gpt-5.4", "gpt-5.2"] {
            entries.push((model.to_string(), counts(1e8)));
        }
        for model in NO_PUBLISHED_PRICE.iter().take(7) {
            entries.push((model.to_string(), counts(1e7)));
        }
        let windows = vec![("30 days".to_string(), entries)];
        let rows: Vec<String> =
            metered_rows(&windows, 120, "", "codex", "", "", &Config::default(), &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        assert_eq!(rows.iter().filter(|r| r.contains("+2 more")).count(), 2, "{:#?}", rows);
        assert!(rows.iter().any(|r| r.trim() == "+2 more"), "{:#?}", rows);
        assert!(rows.iter().any(|r| r.trim() == "+2 more unpriced"), "{:#?}", rows);
    }

    #[test]
    fn a_model_takes_the_longest_matching_rate() {
        let none: HashMap<String, Rate> = HashMap::new();
        // claude-opus-4 must not shadow claude-opus-4-8.
        let (rate, origin) = rate_for("claude-opus-4-8", &none);
        assert_eq!(origin, "list");
        assert_eq!(rate.unwrap().get("input"), Some(&5.0));
        // A model name with a suffix still matches its family.
        let (rate, _) = rate_for("claude-sonnet-5-20260101", &none);
        assert_eq!(rate.unwrap().get("output"), Some(&10.0));
        // Config wins outright over the list.
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(
            "claude-opus-5".into(),
            [("input".to_string(), 99.0)].into_iter().collect(),
        );
        let (rate, origin) = rate_for("claude-opus-5", &mine);
        assert_eq!(origin, "config");
        assert_eq!(rate.unwrap().get("input"), Some(&99.0));
    }

    #[test]
    fn a_model_with_no_published_price_reports_as_unpriced() {
        // Spark is explicitly not on the API, so prefix matching must not
        // hand it its family's rate - that would be a number nobody
        // published, which is the one thing this widget must never show.
        let none: HashMap<String, Rate> = HashMap::new();
        assert!(rate_for("gpt-5.3-codex-spark", &none).0.is_none());
        // Unless the reader asserts one themselves.
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(
            "gpt-5.3-codex-spark".into(),
            [("input".to_string(), 1.0)].into_iter().collect(),
        );
        assert!(rate_for("gpt-5.3-codex-spark", &mine).0.is_some());
    }

    /// Naming an unpriced model in config must not let its family in.
    ///
    /// The merge nearly undid the list this table keeps: the guard let the
    /// lookup run once config named the model, and `gpt-5.3-codex-spark`
    /// contains `gpt-5.3-codex`, so setting `input` yourself would have
    /// priced output at the family's 14 - a number nobody published, on a
    /// model explicitly not on the API. That is the one thing this widget
    /// must never show.
    #[test]
    fn an_unpriced_model_named_in_config_still_inherits_nothing() {
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(
            "gpt-5.3-codex-spark".into(),
            [("input".to_string(), 2.0)].into_iter().collect(),
        );
        let (rate, origin) = rate_for("gpt-5.3-codex-spark", &mine);
        let rate = rate.expect("config priced it");
        assert_eq!(origin, "config");
        assert_eq!(rate.get("input"), Some(&2.0));
        assert_eq!(rate.get("output"), None, "the family rate must not reach it");
        // And what is not priced costs nothing rather than something invented.
        let tokens: Tokens = [("output".to_string(), 1_000_000.0)].into_iter().collect();
        assert_eq!(cost_of(&tokens, &rate), 0.0);
    }

    /// Ticking a model in the settings screen writes `"model": {}`. That is
    /// membership so its kinds can show as unset - it is not a price, and
    /// must not be read as one.
    #[test]
    fn an_entry_with_no_numbers_prices_nothing_and_claims_nothing() {
        // A known model keeps its published rate, and says so.
        let mut ticked: HashMap<String, Rate> = HashMap::new();
        ticked.insert("gpt-5.6-sol".into(), HashMap::new());
        let (rate, origin) = rate_for("gpt-5.6-sol", &ticked);
        assert_eq!(origin, "list", "nothing was configured, so nothing is");
        assert_eq!(rate.unwrap().get("input"), Some(&4.0));

        // A model the card has never heard of is unpriced, not free. An
        // empty rate would have metered every token at zero and called it
        // configured, which reads as "this cost nothing" rather than "we do
        // not know what this cost".
        let mut unknown: HashMap<String, Rate> = HashMap::new();
        unknown.insert("some-local-model".into(), HashMap::new());
        let (rate, origin) = rate_for("some-local-model", &unknown);
        assert!(rate.is_none(), "an empty entry is not a rate");
        assert_eq!(origin, "");
    }

    /// Overriding one number must not delete the other four.
    ///
    /// cost_of reads a missing kind as zero, so a whole-rate replacement
    /// turned "I know what input costs me" into "output is free" - and the
    /// pane showed a smaller number with nothing to say it was wrong. This
    /// is the config half of the rule the table itself follows: an absent
    /// rate and a zero rate are the same number for opposite reasons.
    #[test]
    fn a_configured_kind_does_not_delete_the_rest_of_the_rate() {
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(
            "gpt-5.6-sol".into(),
            [("input".to_string(), 3.0)].into_iter().collect(),
        );
        let (rate, origin) = rate_for("gpt-5.6-sol", &mine);
        let rate = rate.expect("a configured model still has a rate");
        assert_eq!(origin, "config");
        // The kind that was named is the reader's.
        assert_eq!(rate.get("input"), Some(&3.0));
        // Everything else still tracks the published list.
        assert_eq!(rate.get("output"), Some(&20.0));
        assert_eq!(rate.get("cache_read"), Some(&0.40));
        assert_eq!(rate.get("cache_write"), Some(&5.0));
        // And the cost reflects it: output must not meter as free.
        let tokens: Tokens = [("output".to_string(), 1_000_000.0)].into_iter().collect();
        assert_eq!(cost_of(&tokens, &rate), 20.0);
    }

    /// A model the list has never heard of is still priced entirely by config.
    #[test]
    fn a_model_only_config_knows_is_priced_from_config_alone() {
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(
            "some-local-model".into(),
            [("input".to_string(), 1.0), ("output".to_string(), 2.0)]
                .into_iter()
                .collect(),
        );
        let (rate, origin) = rate_for("some-local-model", &mine);
        assert_eq!(origin, "config");
        let rate = rate.unwrap();
        assert_eq!(rate.get("output"), Some(&2.0));
        assert_eq!(rate.len(), 2, "nothing invented for the kinds not named");
    }

    /// The model strings the agents on this machine actually write down.
    ///
    /// This is the check the table went without, and it cost a real entry:
    /// the Haiku 3.5 rate was keyed `claude-haiku-3-5` for as long as it had
    /// existed, while Anthropic's id is `claude-3-5-haiku-20241022`. It
    /// matched nothing, so it priced nothing - and an unpriced model looks
    /// exactly like a model nobody used. A key can be wrong in a way that
    /// only a real name can expose, so real names are what this asserts.
    #[test]
    fn gpt_6_astra_is_priced_and_does_not_disturb_the_5_6_family() {
        let none: HashMap<String, Rate> = HashMap::new();

        // Short-context standard rates, which is what the table carries.
        let (rate, origin) = rate_for("gpt-6-astra", &none);
        let rate = rate.expect("gpt-6-astra must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&10.0));
        assert_eq!(rate.get("output"), Some(&50.0));
        assert_eq!(rate.get("cache_read"), Some(&1.0));
        // OpenAI publishes a cache write for this family, so it is carried -
        // absent would say "they publish it as free", which is a different
        // claim from "they do not publish one".
        assert_eq!(rate.get("cache_write"), Some(&12.50));

        // A new major must not swallow, or be swallowed by, the family below
        // it. Matching is by substring in both directions, and "gpt-6-astra"
        // shares no substring key with the 5.6 rows - pinned so a future
        // widening to a bare "gpt-6" cannot quietly reprice them.
        let (sol, _) = rate_for("gpt-5.6-sol", &none);
        assert_eq!(sol.unwrap().get("output"), Some(&20.0));
        let (cyber, _) = rate_for("gpt-5.6-cyber", &none);
        assert_eq!(cyber.unwrap().get("input"), Some(&12.50));

        // A gpt-6 id sharing no substring with any key stays unpriced, which
        // is right: an unpublished model must not inherit a neighbour's rate.
        assert!(rate_for("gpt-6-nova", &none).0.is_none());

        /*
         * THE TRAP THIS ROW SETS, pinned as it actually behaves rather than as
         * it should.
         *
         * "gpt-6-astra" is a substring of "gpt-6-astra-mini", so a mini id
         * silently inherits Astra's rate - and a mini is always cheaper, so
         * every one of its records would price several times high. That is
         * exactly the claude-fable-5-1 fault, which sat unnoticed over a
         * thousand records because only one kind was wrong.
         *
         * Dated snapshots (`gpt-6-astra-2026-09-05`) need that same substring
         * match, so unknown suffixes cannot be left unpriced without
         * unpricing snapshots too. NO_PUBLISHED_PRICE is for ids that exist
         * and have no published rate, not for a hypothetical.
         *
         * This assertion is a catalogue canary, not a launch detector: an
         * external ship does not change LIST_RATES. It fails when a mini row
         * (or an unpriced-list entry) is added, which is the moment someone
         * has to put a real variant ABOVE this one. All four kinds are
         * pinned so a mini that shares only input cannot slip through.
         */
        let (mini, _) = rate_for("gpt-6-astra-mini", &none);
        let mini = mini.expect("today a mini inherits Astra's row - see above");
        assert_eq!(mini.get("input"), Some(&10.0), "if this changed, gpt-6-astra-mini now has its own row and this note can go");
        assert_eq!(mini.get("output"), Some(&50.0));
        assert_eq!(mini.get("cache_read"), Some(&1.0));
        assert_eq!(mini.get("cache_write"), Some(&12.50));
    }

    #[test]
    fn a_new_gemini_row_is_priced_rather_than_silently_free() {
        let none: HashMap<String, Rate> = HashMap::new();

        // The fault this row exists to prevent is the mirror of fable-5-1's.
        // `rate_for` matches by SUBSTRING, and no key is a substring of
        // "gemini-3.8-flash" - not 3.7, not `gemini-3-flash-preview` - so
        // without its own line the model resolves to nothing, its tokens cost
        // zero, and the total understates the bill while every row on screen
        // looks ordinary. Overstating gets noticed; understating does not.
        let (rate, origin) = rate_for("gemini-3.8-flash", &none);
        let rate = rate.expect("gemini-3.8-flash must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&0.75));
        assert_eq!(rate.get("output"), Some(&3.75));
        assert_eq!(rate.get("cache_read"), Some(&0.075));

        // Introductory pricing: these figures stand through 31 Dec 2026 and
        // double on 1 Jan 2027. The successors are recorded in
        // wiki/model-prices.md rather than here, so this assertion is a
        // statement about today's meter and is meant to be changed on the day.

        // 3.7 keeps its own row and is untouched by the addition.
        let (older, _) = rate_for("gemini-3.7-flash", &none);
        let older = older.expect("gemini-3.7-flash was already priced");
        assert_eq!(older.get("input"), Some(&0.75));

        // And a Gemini id nobody has published a price for stays unpriced
        // rather than inheriting a neighbour's. gemini-9.9-flash gets that
        // from the matcher for free; gemini-3.8-flash-lite does not — the
        // new flash key is a substring of it — so it is named in
        // NO_PUBLISHED_PRICE and pinned here.
        assert!(rate_for("gemini-9.9-flash", &none).0.is_none());
        assert!(rate_for("gemini-3.8-flash-lite", &none).0.is_none());
    }

    #[test]
    fn grok_4_7_is_priced_on_its_own_row_at_grok_4_6_rates() {
        let none: HashMap<String, Rate> = HashMap::new();

        // grok-4.6 is not a substring of grok-4.7, so without its own line
        // the model resolves to nothing and its tokens cost zero. The three
        // numbers are grok-4.6's published below-200k rates.
        let (rate, origin) = rate_for("grok-4.7", &none);
        let rate = rate.expect("grok-4.7 must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&2.0));
        assert_eq!(rate.get("output"), Some(&6.0));
        assert_eq!(rate.get("cache_read"), Some(&0.50));
        assert!(
            !rate.contains_key("cache_write"),
            "xAI publishes no cache-write price"
        );

        // A dated snapshot still reaches the row.
        let (dated, dated_origin) = rate_for("grok-4.7-20260921", &none);
        assert_eq!(dated_origin, "list");
        assert_eq!(dated.unwrap().get("output"), Some(&6.0));

        // 4.6 keeps its own row and is untouched by the addition.
        let (older, _) = rate_for("grok-4.6", &none);
        let older = older.expect("grok-4.6 was already priced");
        assert_eq!(older.get("input"), Some(&2.0));
        assert_eq!(older.get("output"), Some(&6.0));
        assert_eq!(older.get("cache_read"), Some(&0.50));
    }

    /// Short-context standard rates from the vendors' pages on 22 Sep 2026.
    ///
    /// Each id needs its own row. `gpt-5.6-sol` is not a substring of
    /// `gpt-6-sol`, and the same is true of the two Lunas, so a missing line
    /// prices those tokens at zero. `claude-opus-5` is a prefix of
    /// `claude-opus-5-5`, so a missing line prices 5.5 at Opus 5: high on
    /// every kind, and cache reads at $0.50 against the published $0.20.
    #[test]
    fn gpt_6_sol_luna_and_opus_5_5_are_priced_on_their_own_rows() {
        let none: HashMap<String, Rate> = HashMap::new();

        let (sol, origin) = rate_for("gpt-6-sol", &none);
        let sol = sol.expect("gpt-6-sol must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(sol.get("input"), Some(&2.0));
        assert_eq!(sol.get("output"), Some(&10.0));
        assert_eq!(sol.get("cache_read"), Some(&0.20));
        assert_eq!(sol.get("cache_write"), Some(&2.50));
        assert!(!sol.contains_key("cache_write_1h"), "OpenAI publishes no 1h cache write");

        let (luna, luna_origin) = rate_for("gpt-6-luna", &none);
        let luna = luna.expect("gpt-6-luna must be priced, not free");
        assert_eq!(luna_origin, "list");
        assert_eq!(luna.get("input"), Some(&0.10));
        assert_eq!(luna.get("output"), Some(&0.50));
        assert_eq!(luna.get("cache_read"), Some(&0.01));
        assert_eq!(luna.get("cache_write"), Some(&0.125));

        let (opus, opus_origin) = rate_for("claude-opus-5-5", &none);
        let opus = opus.expect("claude-opus-5-5 must be priced, not free");
        assert_eq!(opus_origin, "list");
        assert_eq!(opus.get("input"), Some(&4.0));
        assert_eq!(opus.get("output"), Some(&20.0));
        assert_eq!(opus.get("cache_read"), Some(&0.20));
        assert_eq!(opus.get("cache_write"), Some(&5.0));
        assert_eq!(opus.get("cache_write_1h"), Some(&8.0));

        // A dated snapshot still reaches its own row, not a neighbour's.
        let (dated_sol, _) = rate_for("gpt-6-sol-20260922", &none);
        assert_eq!(dated_sol.unwrap().get("output"), Some(&10.0));
        let (dated_opus, _) = rate_for("claude-opus-5-5-20260922", &none);
        assert_eq!(dated_opus.unwrap().get("cache_read"), Some(&0.20));

        // The families these names sit beside keep the rates they already had.
        let (older_sol, _) = rate_for("gpt-5.6-sol", &none);
        assert_eq!(older_sol.unwrap().get("output"), Some(&20.0));
        let (older_luna, _) = rate_for("gpt-5.6-luna", &none);
        let older_luna = older_luna.expect("gpt-5.6-luna was already priced");
        assert_eq!(older_luna.get("input"), Some(&0.20));
        assert_eq!(older_luna.get("output"), Some(&1.20));
        let (astra, _) = rate_for("gpt-6-astra", &none);
        assert_eq!(astra.unwrap().get("input"), Some(&10.0));
        let (opus5, _) = rate_for("claude-opus-5", &none);
        let opus5 = opus5.expect("claude-opus-5 was already priced");
        assert_eq!(opus5.get("input"), Some(&5.0));
        assert_eq!(opus5.get("output"), Some(&25.0));
        assert_eq!(opus5.get("cache_read"), Some(&0.50));
    }

    /// Short-context standard rates from OpenAI's pricing page.
    ///
    /// `gpt-6-sol` is not a substring of `gpt-6.1-sol`, so a missing line
    /// prices those tokens at zero. The cache-read rate is also different
    /// ($0.10 against $0.20), so inheriting the 6.0 row would be wrong even
    /// if the match worked.
    #[test]
    fn gpt_6_1_sol_is_priced_on_its_own_row_and_not_at_gpt_6_sol_cache_reads() {
        let none: HashMap<String, Rate> = HashMap::new();

        assert_eq!(
            LIST_RATES.iter().filter(|(k, _, _)| *k == "gpt-6.1-sol").count(),
            1,
            "gpt-6.1-sol needs its own row; gpt-6-sol is not a substring of it"
        );

        let (rate, origin) = rate_for("gpt-6.1-sol", &none);
        let rate = rate.expect("gpt-6.1-sol must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&2.0));
        assert_eq!(rate.get("output"), Some(&10.0));
        assert_eq!(rate.get("cache_read"), Some(&0.10));
        assert_eq!(rate.get("cache_write"), Some(&2.50));
        assert_ne!(
            rate.get("cache_read"),
            Some(&0.20),
            "cache reads are not the gpt-6-sol rate"
        );

        // A dated snapshot still reaches this row, not a neighbour's.
        let (dated, dated_origin) = rate_for("gpt-6.1-sol-20261001", &none);
        assert_eq!(dated_origin, "list");
        let dated = dated.expect("a dated gpt-6.1-sol id is still this model");
        assert_eq!(dated.get("input"), Some(&2.0));
        assert_eq!(dated.get("cache_read"), Some(&0.10));

        let longest = |model: &str| {
            LIST_RATES
                .iter()
                .filter(|(k, _, _)| model.contains(k))
                .max_by_key(|(k, _, _)| k.chars().count())
                .map(|(k, _, _)| *k)
        };
        assert_eq!(longest("gpt-6.1-sol"), Some("gpt-6.1-sol"));
        assert_eq!(longest("gpt-6.1-sol-20261001"), Some("gpt-6.1-sol"));
        assert_eq!(longest("gpt-6-sol"), Some("gpt-6-sol"));

        // The neighbour keeps the cache-read rate this row must not inherit.
        let (older, _) = rate_for("gpt-6-sol", &none);
        assert_eq!(older.unwrap().get("cache_read"), Some(&0.20));
    }

    /// Codex speed is a multiplier on the standard row, named on the id the
    /// rollout parser emits. Fast is 2× here. Ultrafast is 6× and the suffix
    /// is only attached where OpenAI publishes it, so any other ultrafast id
    /// never reaches this scale.
    #[test]
    fn codex_fast_and_ultrafast_scale_the_published_row_and_name_the_tier() {
        let none: HashMap<String, Rate> = HashMap::new();

        let fast = format!("gpt-6.1-sol{CODEX_TIER_FAST}");
        let (rate, origin) = session_rate(&fast, &none);
        let rate = rate.expect("fast gpt-6.1-sol is the standard row, doubled");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&4.0));
        assert_eq!(rate.get("output"), Some(&20.0));
        assert_eq!(rate.get("cache_read"), Some(&0.20));
        assert_eq!(rate.get("cache_write"), Some(&5.0));

        let ultra = format!("gpt-6-astra{CODEX_TIER_ULTRAFAST}");
        let (rate, origin) = session_rate(&ultra, &none);
        let rate = rate.expect("ultrafast astra is the standard row, times six");
        assert_eq!(origin, "list");
        // 6× of 10 / 50 / 1 / 12.50.
        assert_eq!(rate.get("input"), Some(&60.0));
        assert_eq!(rate.get("output"), Some(&300.0));
        assert_eq!(rate.get("cache_read"), Some(&6.0));
        assert_eq!(rate.get("cache_write"), Some(&75.0));

        // The bare ids stay on the standard row. A suffix is the only way
        // a speed tier enters the bill.
        let (standard, _) = session_rate("gpt-6.1-sol", &none);
        assert_eq!(standard.unwrap().get("cache_read"), Some(&0.10));
        let (astra, _) = session_rate("gpt-6-astra", &none);
        assert_eq!(astra.unwrap().get("input"), Some(&10.0));

        // The row the pane draws is the suffixed id, so a 6× total cannot
        // be read as Standard.
        let windows = vec![(
            "30 days".to_string(),
            vec![(ultra.clone(), counts(1_000_000.0))],
        )];
        let rows: Vec<String> =
            metered_rows(&windows, 120, "", "codex", "", "", &Config::default(), &palette())
                .iter()
                .map(|r| plain(r))
                .collect();
        let row = rows
            .iter()
            .find(|r| r.contains("Ultrafast"))
            .expect("the tier is on the row");
        assert!(row.contains("gpt-6-astra"), "{row:?}");
        assert!(row.contains("$60.00"), "{row:?}");
        assert!(!rows.iter().any(|r| r.contains("unpriced")), "{rows:#?}");
    }

    /// A config entry for the suffixed row names only the kinds the reader
    /// set. The rest stay on the multiplied list. Looking the suffixed id up
    /// as a model filled those leftovers from the standard row, so a Fast
    /// total understated every kind that was not overridden.
    #[test]
    fn a_partial_fast_override_scales_the_kinds_it_does_not_name() {
        let fast = format!("gpt-6.1-sol{CODEX_TIER_FAST}");
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(fast.clone(), [("input".to_string(), 3.0)].into_iter().collect());
        let (rate, origin) = session_rate(&fast, &mine);
        let rate = rate.expect("the unnamed kinds still have the Fast list rate");
        assert_eq!(origin, "config");
        // The named kind is the reader's number, not 2× of it.
        assert_eq!(rate.get("input"), Some(&3.0));
        // 2× of 10 / 0.10 / 2.50.
        assert_eq!(rate.get("output"), Some(&20.0));
        assert_eq!(rate.get("cache_read"), Some(&0.20));
        assert_eq!(rate.get("cache_write"), Some(&5.0));
    }

    /// `gpt-5.3-codex-spark · Fast` is still Spark. The suffix must not make
    /// `rate_for` miss the exact unpriced-id check and inherit `gpt-5.3-codex`.
    #[test]
    fn a_fast_suffix_does_not_publish_a_rate_for_an_unpriced_model() {
        let fast = format!("gpt-5.3-codex-spark{CODEX_TIER_FAST}");
        let none: HashMap<String, Rate> = HashMap::new();
        assert!(session_rate(&fast, &none).0.is_none());

        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(fast.clone(), [("input".to_string(), 1.0)].into_iter().collect());
        let (rate, origin) = session_rate(&fast, &mine);
        let rate = rate.expect("the named kind is the reader's");
        assert_eq!(origin, "config");
        assert_eq!(rate.get("input"), Some(&1.0));
        assert_eq!(rate.len(), 1, "the family rate must not fill the unnamed kinds");
        assert!(!rate.contains_key("output"));
    }

    /// OpenAI's Fast table on 14 Oct 2026, for the rows that are not 2×.
    /// Every one of these billed at 2× before, which overstated seven and
    /// understated `gpt-5.5`.
    #[test]
    fn fast_bills_the_published_ratio_where_it_is_not_double() {
        let none: HashMap<String, Rate> = HashMap::new();
        let published: &[(&str, f64, f64, f64)] = &[
            // (model, input, cache_read, output)
            ("gpt-5.5", 12.50, 1.25, 75.0),
            ("gpt-5-mini", 0.45, 0.045, 3.60),
            ("gpt-4.1", 3.50, 0.875, 14.0),
            ("gpt-4.1-mini", 0.70, 0.175, 2.80),
            ("gpt-4o", 4.25, 2.125, 17.0),
            ("gpt-4o-mini", 0.25, 0.125, 1.0),
            ("o3", 3.50, 0.875, 14.0),
            ("o4-mini", 2.0, 0.50, 8.0),
        ];
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        for (model, input, cache_read, output) in published {
            let fast = format!("{model}{CODEX_TIER_FAST}");
            let rate = session_rate(&fast, &none).0.expect(model);
            assert!(close(rate["input"], *input), "{model} {rate:?}");
            assert!(close(rate["cache_read"], *cache_read), "{model} {rate:?}");
            assert!(close(rate["output"], *output), "{model} {rate:?}");
        }

        // A dated snapshot is the same model; a longer name is not.
        let dated = session_rate(&format!("gpt-4.1-2025-04-14{CODEX_TIER_FAST}"), &none).0.unwrap();
        assert!(close(dated["input"], 3.50), "{dated:?}");
        let nano = session_rate(&format!("gpt-4.1-nano{CODEX_TIER_FAST}"), &none).0.unwrap();
        assert!(close(nano["input"], 0.20), "{nano:?}");
        let mini = session_rate(&format!("o3-mini{CODEX_TIER_FAST}"), &none).0.unwrap();
        assert!(close(mini["input"], 2.20), "{mini:?}");
        // A published 2× row needs no line of its own.
        let luna = session_rate(&format!("gpt-6-luna{CODEX_TIER_FAST}"), &none).0.unwrap();
        assert!(close(luna["output"], 1.0), "{luna:?}");
    }

    /// The multiplier comes from the bare model, and config keeps its two
    /// places: a bare-id price is scaled by the published ratio, and a key
    /// on the suffixed row is the reader's number for that tier, unscaled.
    #[test]
    fn a_published_speed_ratio_keeps_per_kind_config_precedence() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let fast = format!("gpt-5.5{CODEX_TIER_FAST}");
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert("gpt-5.5".into(), [("input".to_string(), 4.0)].into_iter().collect());
        mine.insert(fast.clone(), [("output".to_string(), 70.0)].into_iter().collect());
        let (rate, origin) = session_rate(&fast, &mine);
        let rate = rate.unwrap();
        assert_eq!(origin, "config");
        assert!(close(rate["input"], 10.0), "2.5× the bare-id price: {rate:?}");
        assert!(close(rate["output"], 70.0), "the suffixed key, unscaled: {rate:?}");
        assert!(close(rate["cache_read"], 1.25), "2.5× the list: {rate:?}");

        let ultra = format!("gpt-6.1-sol{CODEX_TIER_ULTRAFAST}");
        let mut mine: HashMap<String, Rate> = HashMap::new();
        mine.insert(ultra.clone(), [("input".to_string(), 11.0)].into_iter().collect());
        let rate = session_rate(&ultra, &mine).0.unwrap();
        assert!(close(rate["input"], 11.0), "{rate:?}");
        assert!(close(rate["output"], 60.0), "{rate:?}");
    }

    /// A speed-tier key that prices nothing is a multiplier on a model the
    /// list cannot find, and would sit there doing nothing.
    #[test]
    fn every_speed_tier_names_a_listed_model() {
        for (key, fast, ultra) in SPEED_TIERS {
            assert!(
                LIST_RATES.iter().any(|(k, vendor, _)| k == key && *vendor == "OpenAI"),
                "{key} is not an OpenAI row in LIST_RATES"
            );
            assert!(*fast > 1.0, "{key}");
            assert!(ultra.is_none_or(|u| u > *fast), "{key}");
            assert_eq!(speed_tier(key).map(|(k, _, _)| *k), Some(*key), "{key} is shadowed");
        }
    }

    /// Published rates from Anthropic's pricing page on 14 Oct 2026.
    ///
    /// `claude-sonnet-5` is a prefix of `claude-sonnet-5-5`, and four of the
    /// five numbers match, so a missing row would bill 5.5's cache reads at
    /// Sonnet 5's $0.20 — twice the published $0.10.
    #[test]
    fn sonnet_5_5_is_priced_on_its_own_row() {
        let none: HashMap<String, Rate> = HashMap::new();

        assert_eq!(
            LIST_RATES.iter().filter(|(k, _, _)| *k == "claude-sonnet-5-5").count(),
            1,
            "claude-sonnet-5-5 needs its own row; the Sonnet 5 prefix would otherwise own it"
        );

        let (rate, origin) = rate_for("claude-sonnet-5-5", &none);
        let rate = rate.expect("claude-sonnet-5-5 must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&2.0));
        assert_eq!(rate.get("output"), Some(&10.0));
        // 0.05x input, not Sonnet 5's 0.1x. The row as first shipped
        // carried $0.20 and doubled every Sonnet 5.5 cache read.
        assert_eq!(rate.get("cache_read"), Some(&0.10));
        assert_eq!(rate.get("cache_write"), Some(&2.50));
        assert_eq!(rate.get("cache_write_1h"), Some(&4.0));

        // Longest substring is what `rate_for` uses, and that is what has to
        // land on 5.5 for a 5.5 id and on Sonnet 5 for a Sonnet 5 id.
        let longest = |model: &str| {
            LIST_RATES
                .iter()
                .filter(|(k, _, _)| model.contains(k))
                .max_by_key(|(k, _, _)| k.chars().count())
                .map(|(k, _, _)| *k)
        };
        assert_eq!(longest("claude-sonnet-5-5"), Some("claude-sonnet-5-5"));
        assert_eq!(longest("claude-sonnet-5-5-20260928"), Some("claude-sonnet-5-5"));
        assert_eq!(longest("claude-sonnet-5"), Some("claude-sonnet-5"));
        assert_eq!(longest("claude-sonnet-5-20260101"), Some("claude-sonnet-5"));

        let (dated, dated_origin) = rate_for("claude-sonnet-5-5-20260928", &none);
        assert_eq!(dated_origin, "list");
        assert_eq!(dated.unwrap().get("cache_read"), Some(&0.10));

        let (older, _) = rate_for("claude-sonnet-5", &none);
        let older = older.expect("claude-sonnet-5 was already priced");
        assert_eq!(older.get("input"), Some(&2.0));
        assert_eq!(older.get("output"), Some(&10.0));
        assert_eq!(older.get("cache_read"), Some(&0.20));
        assert_eq!(older.get("cache_write"), Some(&2.50));
        assert_eq!(older.get("cache_write_1h"), Some(&4.0));
        let (dated_five, _) = rate_for("claude-sonnet-5-20260101", &none);
        assert_eq!(dated_five.unwrap().get("input"), Some(&2.0));
    }

    /// Introductory standard rates from Google's pricing page on 14 Oct 2026
    /// (through 30 Nov 2026; doubling to 4 / 20 / 0.20 on 1 Dec 2026).
    ///
    /// No existing key is a substring of `gemini-4-argon`, so without its own
    /// row the model resolves to None and its tokens cost zero. Explicit
    /// caching is not supported on this model; implicit caching discounts
    /// cached input to 0.05× input ($0.10) with no cache_write fee.
    #[test]
    fn gemini_4_argon_is_priced_on_its_own_row() {
        let none: HashMap<String, Rate> = HashMap::new();

        assert_eq!(
            LIST_RATES.iter().filter(|(k, _, _)| *k == "gemini-4-argon").count(),
            1,
            "gemini-4-argon needs its own row; no existing key is a substring of it"
        );

        let (rate, origin) = rate_for("gemini-4-argon", &none);
        let rate = rate.expect("gemini-4-argon must be priced, not free");
        assert_eq!(origin, "list");
        assert_eq!(rate.get("input"), Some(&2.0));
        assert_eq!(rate.get("output"), Some(&10.0));
        assert_eq!(rate.get("cache_read"), Some(&0.10));
        assert!(
            !rate.contains_key("cache_write"),
            "Google publishes no per-request cache-write price"
        );
        assert!(
            !rate.contains_key("cache_write_1h"),
            "Google publishes no 1h cache-write price"
        );

        // Dated or thinking-tier suffixed strings still reach this row.
        for variant in ["gemini-4-argon-20261014", "gemini-4-argon-medium", "gemini-4-argon-high"] {
            let (got, got_origin) = rate_for(variant, &none);
            assert_eq!(got_origin, "list", "{variant}");
            let got = got.unwrap_or_else(|| panic!("{variant} must resolve to gemini-4-argon"));
            assert_eq!(got.get("input"), Some(&2.0), "{variant}");
            assert_eq!(got.get("output"), Some(&10.0), "{variant}");
            assert_eq!(got.get("cache_read"), Some(&0.10), "{variant}");
        }

        // Earlier Gemini families keep their own rows untouched.
        let (flash_38, _) = rate_for("gemini-3.8-flash", &none);
        assert_eq!(flash_38.unwrap().get("input"), Some(&0.75));
        let (pro_31, _) = rate_for("gemini-3.1-pro-preview", &none);
        assert_eq!(pro_31.unwrap().get("output"), Some(&12.0));
        let (pro_25, _) = rate_for("gemini-2.5-pro", &none);
        assert_eq!(pro_25.unwrap().get("input"), Some(&1.25));
    }

    #[test]
    fn every_model_string_an_agent_writes_down_finds_a_price() {
        let none: HashMap<String, Rate> = HashMap::new();
        for model in [
            // Claude, from ~/.claude/projects transcripts.
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-sonnet-5",
            "claude-haiku-4-5-20251001",
            "claude-3-5-haiku-20241022",
            // Codex, from ~/.codex.
            "gpt-5.6-sol",
            "gpt-5.6-luna",
            // Copilot records the API id, not GitHub's marketing name.
            "claude-sonnet-5",
        ] {
            let (rate, origin) = rate_for(model, &none);
            let rate = rate.unwrap_or_else(|| panic!("{model} has no rate"));
            assert_eq!(origin, "list", "{model}");
            assert!(rate.contains_key("input"), "{model} priced without an input rate");
            assert!(rate.contains_key("output"), "{model} priced without an output rate");
        }
    }

    /// A dated id must reach its family, and a longer name must never be
    /// swallowed by a shorter one that is a substring of it.
    #[test]
    fn a_longer_name_is_not_swallowed_by_a_shorter_one() {
        let none: HashMap<String, Rate> = HashMap::new();
        // The lite variants cost a fraction of the flash ones; matching the
        // shorter key would overcharge them several times over.
        let (lite, _) = rate_for("gemini-2.5-flash-lite", &none);
        assert_eq!(lite.unwrap().get("input"), Some(&0.10));
        let (flash, _) = rate_for("gemini-2.5-flash", &none);
        assert_eq!(flash.unwrap().get("input"), Some(&0.30));
        // gpt-5 is a substring of every 5.x name in the table.
        let (sol, _) = rate_for("gpt-5.6-sol", &none);
        assert_eq!(sol.unwrap().get("output"), Some(&20.0));
        // And the base ids added alongside the dated ones stay distinct.
        let (four, _) = rate_for("claude-opus-4-20250514", &none);
        assert_eq!(four.unwrap().get("input"), Some(&15.0));
        let (eight, _) = rate_for("claude-opus-4-8", &none);
        assert_eq!(eight.unwrap().get("input"), Some(&5.0));
        // claude-fable-5 is a prefix of claude-fable-5-1, and the two differ
        // only on cache reads - 0.025x input against 0.1x - so the swallow
        // would leave every other kind right and the reads four times high.
        let (fable_51, _) = rate_for("claude-fable-5-1", &none);
        assert_eq!(fable_51.unwrap().get("cache_read"), Some(&0.25));
        let (fable_5, _) = rate_for("claude-fable-5", &none);
        assert_eq!(fable_5.unwrap().get("cache_read"), Some(&1.0));
        // Mythos 5.1 has the same footnote and the same prefix problem.
        let (mythos_51, _) = rate_for("claude-mythos-5-1", &none);
        assert_eq!(mythos_51.unwrap().get("cache_read"), Some(&0.25));
        let (mythos_5, _) = rate_for("claude-mythos-5", &none);
        assert_eq!(mythos_5.unwrap().get("cache_read"), Some(&1.0));
        // o1 and o3 are two characters long and matched as substrings. An
        // exact match runs first, so the bare ids get their own rate, and the
        // longer o-series names must not collapse onto them.
        assert_eq!(rate_for("o1", &none).0.unwrap().get("input"), Some(&15.0));
        assert_eq!(rate_for("o1-pro", &none).0.unwrap().get("input"), Some(&150.0));
        assert_eq!(rate_for("o3", &none).0.unwrap().get("input"), Some(&2.0));
        assert_eq!(rate_for("o3-mini", &none).0.unwrap().get("input"), Some(&1.10));
        assert_eq!(rate_for("o3-pro", &none).0.unwrap().get("input"), Some(&20.0));
        assert_eq!(rate_for("o4-mini", &none).0.unwrap().get("input"), Some(&1.10));
    }

    #[test]
    fn a_cost_is_the_sum_of_its_priced_kinds() {
        let rate: Rate = [
            ("input".to_string(), 5.0),
            ("output".to_string(), 25.0),
            ("cache_read".to_string(), 0.5),
        ]
        .into_iter()
        .collect();
        let mut tokens = empty_tokens();
        tokens.insert("input".into(), 1_000_000.0);
        tokens.insert("output".into(), 2_000_000.0);
        tokens.insert("cache_read".into(), 10_000_000.0);
        // 5 + 50 + 5
        assert!((cost_of(&tokens, &rate) - 60.0).abs() < 1e-9);
        // A kind the card does not price contributes nothing rather than
        // falling back to another kind's rate.
        tokens.insert("cache_write".into(), 9_999_999.0);
        assert!((cost_of(&tokens, &rate) - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_small_percentage_is_not_rounded_into_nothing() {
        // A real 0.03% and an empty section have to be tellable apart.
        assert_eq!(pct_text(0.0), "    0%");
        assert_eq!(pct_text(0.03), " 0.03%");
        assert_eq!(pct_text(0.4), " 0.40%");
        assert_eq!(pct_text(4.2), "  4.2%");
        assert_eq!(pct_text(71.0), "   71%");
        // Always six cells, whatever the value.
        for pct in [0.0, 0.03, 4.2, 71.0, 100.0] {
            assert_eq!(pct_text(pct).chars().count(), 6, "{}", pct);
        }
    }

    #[test]
    fn a_pace_figure_waits_until_the_window_means_something() {
        let window = Some(7.0 * 86400.0);
        // Ten minutes into a week, every number looks like a catastrophe.
        let just_started = Some(now() + 7.0 * 86400.0 - 600.0);
        assert_eq!(lead(1.0, window, just_started), None);
        // Half way through, spending a third is a real cushion.
        let half = Some(now() + 3.5 * 86400.0);
        let got = lead(33.0, window, half).expect("a pace");
        assert!((got - 17.0).abs() < 1.0, "got {}", got);
        // And spending two thirds is not.
        assert!(lead(67.0, window, half).expect("a pace") < 0.0);
        // Nothing to say without both halves.
        assert_eq!(lead(50.0, None, half), None);
        assert_eq!(lead(50.0, window, None), None);
    }

    #[test]
    fn a_cached_pace_stays_dim_and_estimated() {
        // The three the summary already treats as an estimate.
        let open = Some(now() + 3600.0);
        assert!(pace_guessed(true, false, open));
        assert!(pace_guessed(false, true, open));
        assert!(pace_guessed(false, false, Some(now() - 1.0)));
        assert!(!pace_guessed(false, false, open));
        assert!(!pace_guessed(false, false, None));

        let p = palette();
        let (live, live_txt) = pace_cell(Some(-12.0), false, &p);
        let (cached, cached_txt) = pace_cell(Some(-12.0), true, &p);
        assert_eq!(live_txt.trim(), "-12%");
        assert_eq!(cached_txt.trim(), "~-12%");
        assert_eq!(live, p.warn);
        assert_eq!(cached, p.dim);
        // A cushion is not a threshold. Only falling behind is.
        let (ahead, ahead_txt) = pace_cell(Some(12.0), false, &p);
        assert_eq!(ahead_txt.trim(), "+12%");
        assert_eq!(ahead, p.ok);
    }

    /// Local noon on a date, as the epoch seconds the pace works in.
    fn local_noon(y: i32, m: u32, d: u32) -> f64 {
        Local
            .from_local_datetime(&NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(12, 0, 0).unwrap())
            .earliest()
            .unwrap()
            .timestamp() as f64
    }

    #[test]
    fn seven_work_days_is_the_wall_clock_it_always_was() {
        // The default must not move a single existing pace figure.
        let week = 7.0 * 86400.0;
        let reset = local_noon(2026, 10, 12);
        let at = reset - 2.5 * 86400.0;
        assert_eq!(progress_at(week, reset, at, 7), Some(4.5 / 7.0));
        assert_eq!(config_from(&serde_json::json!({}), false).work_days_per_week, 7);
    }

    #[test]
    fn a_five_day_week_has_spent_its_week_by_friday_night() {
        // Monday noon to the next Monday noon holds five work days. By
        // Saturday noon four and a half have gone and only Monday morning is
        // left; the clock's five sevenths would show headroom that is not
        // there.
        let week = 7.0 * 86400.0;
        let reset = local_noon(2026, 10, 12);
        let saturday = local_noon(2026, 10, 10);
        let got = progress_at(week, reset, saturday, 5).unwrap();
        assert!((got - 0.9).abs() < 1e-9, "got {}", got);
        // And it does not move across the weekend.
        let sunday = local_noon(2026, 10, 11);
        assert_eq!(progress_at(week, reset, sunday, 5), Some(got));
        // Wednesday noon is two of five work days in, not two of seven.
        let wednesday = local_noon(2026, 10, 7);
        let got = progress_at(week, reset, wednesday, 5).unwrap();
        assert!((got - 0.4).abs() < 1e-9, "got {}", got);
    }

    #[test]
    fn a_monthly_cycle_counts_the_work_days_actually_in_it() {
        // No monthly setting: October 2026 has 22 weekdays, and by noon on the
        // 15th ten and a half have gone (the 1st is a Thursday).
        let start = local_noon(2026, 10, 1) - 12.0 * 3600.0;
        let reset = local_noon(2026, 11, 1) - 12.0 * 3600.0;
        let got = progress_at(reset - start, reset, local_noon(2026, 10, 15), 5).unwrap();
        assert!((got - 10.5 / 22.0).abs() < 1e-9, "got {}", got);
    }

    #[test]
    fn a_daylight_saving_day_weighs_the_same_as_any_other() {
        // Summing seconds gave a 23- or 25-hour day its own weight. Named
        // zones rather than Local, because CI runs in UTC and would never
        // see a clock change at all.
        use chrono_tz::{America::New_York, Europe::London};
        let noon = |tz: &chrono_tz::Tz, m: u32, d: u32| {
            tz.with_ymd_and_hms(2026, m, d, 12, 0, 0).unwrap().timestamp() as f64
        };
        // London goes forward on Sunday 29 March and back on 25 October;
        // New York forward on 8 March and back on 1 November. Each span is
        // four whole weeks from Monday noon. The changes all fall on a
        // Sunday, so only a seven-day count has the short or long day in it;
        // by seconds that came to 27.96 and 28.04 days rather than 28.
        for tz in [&London, &New_York] {
            for (from, to) in [((3, 2), (3, 30)), ((10, 5), (11, 2))] {
                let (from, to) = (noon(tz, from.0, from.1), noon(tz, to.0, to.1));
                assert_eq!(work_days_between(tz, from, to, 7), Some(28.0), "{tz}");
                assert_eq!(work_days_between(tz, from, to, 5), Some(20.0), "{tz}");
            }
        }
        // Cairo moves its clocks on a Thursday, a work day: back at midnight
        // ending 29 October 2026. That week holds five work days, not 4.96.
        let cairo = &chrono_tz::Africa::Cairo;
        let got = work_days_between(cairo, noon(cairo, 10, 26), noon(cairo, 11, 2), 5);
        assert_eq!(got, Some(5.0));
        // And forward at midnight on Friday 24 April, so that day has no
        // 00:00 at all. It starts at 01:00 and is still one work day.
        let got = work_days_between(cairo, noon(cairo, 4, 20), noon(cairo, 4, 27), 5);
        assert_eq!(got, Some(5.0));
    }

    #[test]
    fn a_window_under_a_day_stays_on_the_wall_clock() {
        // A five-hour session on a Saturday is being used now; a work-day
        // count would call it not started.
        let five_hours = 5.0 * 3600.0;
        let saturday = local_noon(2026, 10, 10);
        assert_eq!(progress_at(five_hours, saturday + 3600.0, saturday, 5), Some(0.8));
    }

    #[test]
    fn a_window_with_no_work_day_in_it_keeps_its_pace() {
        // A weekend-only window with a five-day week has no work time at
        // all, and falls back to the clock rather than dividing by zero.
        let midnight = |d: u32| local_noon(2026, 10, d) - 12.0 * 3600.0;
        let (saturday, monday) = (midnight(10), midnight(12));
        assert_eq!(progress_at(monday - saturday, monday, midnight(11), 5), Some(0.5));
    }

    #[test]
    fn a_rolling_day_stays_on_the_wall_clock_too() {
        // Friday 18:00 to Saturday 18:00 holds six work hours, so counting
        // work days put it at fully spent from midnight on, all of Saturday.
        let day = 86400.0;
        let friday_six = local_noon(2026, 10, 9) + 6.0 * 3600.0;
        let saturday_ten = friday_six + 16.0 * 3600.0;
        let got = progress_at(day, friday_six + day, saturday_ten, 5).unwrap();
        assert!((got - 16.0 / 24.0).abs() < 1e-9, "got {}", got);
    }

    #[test]
    fn work_days_per_week_is_held_to_a_week() {
        let read = |v: serde_json::Value| {
            config_from(&serde_json::json!({ "work_days_per_week": v }), false).work_days_per_week
        };
        assert_eq!(read(serde_json::json!(5)), 5);
        // The settings screen may write a number as a float.
        assert_eq!(read(serde_json::json!(6.0)), 6);
        assert_eq!(read(serde_json::json!(0)), 1);
        assert_eq!(read(serde_json::json!(9)), 7);
    }

    #[test]
    fn a_span_says_what_it_is_rather_than_zero() {
        assert_eq!(span_ms(90_000.0), "1m");
        assert_eq!(span_ms(3_600_000.0), "1h 0m");
        assert_eq!(span_ms(90_000_000.0), "1d 1h 0m");
        // A couple of seconds of generation is not "0m".
        assert_eq!(span_ms(2_400.0), "2.4s");
    }

    #[test]
    fn big_numbers_stay_readable() {
        assert_eq!(big_num(999.0), "999");
        assert_eq!(big_num(1_500.0), "1.5k");
        assert_eq!(big_num(2_400_000.0), "2.4M");
        assert_eq!(big_num(7_100_000_000.0), "7.1B");
    }

    #[test]
    fn a_timestamp_is_read_whichever_shape_it_arrives_in() {
        // These APIs mix Z with +00:00 in the same response, and Go writes
        // nanoseconds where the parser takes six digits.
        let want = iso_epoch("2026-08-23T04:15:00+00:00").expect("offset form");
        assert_eq!(iso_epoch("2026-08-23T04:15:00Z"), Some(want));
        // The two spellings of the same zone must give the same answer to
        // the same precision. This asserted that the nanosecond form
        // equalled the whole second - which is the fraction being thrown
        // away, and adjacent records then look 0 or 1 second apart when a
        // rate is computed by dividing tokens by that gap.
        let fine = iso_epoch("2026-08-23T04:15:00.123456789Z").expect("nanoseconds");
        assert!((fine - (want + 0.123456)).abs() < 1e-6, "got {}", fine - want);
        assert_eq!(iso_epoch("2026-08-23T04:15:00.123456+00:00"), Some(fine));
        assert!(iso_epoch("").is_none());
        assert!(iso_epoch("not a date").is_none());
    }

    #[test]
    fn the_left_key_wraps_to_the_last_tab_at_every_tab_count() {
        // How the loop moves between tabs: a signed cursor brought back
        // into range with rem_euclid. Checked across counts because the
        // fault this replaced was right for powers of two and wrong for
        // everything else - a test at one width would have been a coin
        // toss.
        for count in 2usize..10 {
            let n = count as i64;
            assert_eq!(step_tab(0, -1, count), count - 1, "left from the first of {}", count);
            assert_eq!(step_tab(n - 1, 1, count), 0, "right from the last of {}", count);
            for at in 0..n {
                let back = step_tab(at, -1, count) as i64;
                assert_eq!(step_tab(back, 1, count) as i64, at, "there and back from {}", at);
            }
        }
        // An empty tab list must not index anything.
        assert_eq!(step_tab(0, -1, 0), 0);
    }

    #[test]
    fn a_bar_marks_where_an_even_burn_would_be() {
        let p = palette();
        let plain = |parts: &[(String, String)]| -> String {
            parts.iter().map(|(_, t)| t.clone()).collect()
        };
        // Half spent, half the window gone: the mark sits at the boundary.
        let bar = paced_bar(0.5, Some(0.5), 10, Some((240, 132, 84)), &p);
        let drawn = plain(&bar);
        assert_eq!(drawn.chars().count(), 10);
        assert!(drawn.contains('┃'));
        // No window information means no mark, not a mark at zero.
        let bare = plain(&paced_bar(0.5, None, 10, None, &p));
        assert!(!bare.contains('┃'));
        assert_eq!(bare.chars().count(), 10);
    }

    #[test]
    fn the_pixel_fill_is_the_same_ramp_the_text_bar_draws() {
        let p = palette();
        for hue in [Some((240, 132, 84)), None] {
            let mut plots = Vec::new();
            let parts = paced_bar_with_plot(&mut plots, 3, &[(p.txt.clone(), "prefix ".into())],
                0.5, None, 10, hue, &p);
            assert_eq!(parts, plots[0].text_row(0));
            assert_eq!((plots[0].x, plots[0].y), (7, 3));
            let colours: std::collections::HashSet<_> = parts.iter()
                .filter(|(_, glyph)| glyph == "█").map(|(c, _)| c).collect();
            assert_eq!(colours.len(), 5, "solid or coarse gradient: {parts:?}");
        }
    }

    #[test]
    fn a_calendar_counts_streaks_over_the_range_not_the_entries() {
        let p = palette();
        let day = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let totals: HashMap<NaiveDate, f64> = [
            (day("2026-08-01"), 10.0),
            (day("2026-08-02"), 5.0),
            // 3 August is absent, which is a gap rather than a zero.
            (day("2026-08-04"), 7.0),
            (day("2026-08-05"), 3.0),
            (day("2026-08-06"), 1.0),
        ]
        .into_iter()
        .collect();
        let cal = day_calendar(&totals, 60, heat_steps(), None, &p).expect("a calendar");
        assert_eq!(cal.span, 6);
        assert_eq!(cal.active, 5);
        assert_eq!(cal.longest, 3);
        assert_eq!(cal.current, 3);
        assert_eq!(cal.best, Some(day("2026-08-01")));
        // Seven weekday rows plus the month strip.
        assert_eq!(cal.rows.len(), 8);
    }

    #[test]
    fn the_ping_interval_stays_inside_the_freshness_window() {
        // A reading older than GROK_FRESH_FOR is drawn with the cached
        // mark. An interval above that flags its own freshest possible
        // answer as doubtful for the back half of every cycle, which tells
        // the reader something no setting of theirs can fix. This is the
        // one relationship between the two numbers that has to hold.
        let cfg = config_from(&serde_json::json!({}), false);
        let interval = cfg.grok_ping_minutes * 60.0;
        assert!(
            interval < crate::grok::GROK_FRESH_FOR,
            "the default polls every {}s but a reading goes stale at {}s",
            interval,
            crate::grok::GROK_FRESH_FOR
        );
        assert_eq!(cfg.grok_ping_minutes, 15.0);
    }

    #[test]
    fn no_permitted_interval_outlives_the_freshness_window() {
        // The relationship, not the numbers: the longest wait the poll can
        // be set to has to be shorter than the age at which a reading is
        // called old. Otherwise the widget marks its own freshest possible
        // answer as doubtful for the back half of every cycle - a warning
        // about something no setting of the reader's could fix, which is
        // what an interval of sixty did before the ceiling existed.
        //
        // Against the ceiling rather than the default, so raising the
        // default is free and raising it past the ceiling is not.
        assert!(
            crate::grok::GROK_PING_MAX < crate::grok::GROK_FRESH_FOR,
            "the longest permitted poll is {}s but a reading goes stale at {}s",
            crate::grok::GROK_PING_MAX,
            crate::grok::GROK_FRESH_FOR
        );
        let cfg = config_from(&serde_json::json!({}), false);
        assert!(cfg.grok_ping_minutes * 60.0 <= crate::grok::GROK_PING_MAX);
    }

    #[test]
    fn an_interval_past_the_ceiling_is_clamped_rather_than_obeyed() {
        // Through the widget's own `ping_ttl`, not a copy of it: the
        // schema's maximum binds the settings screen and nothing else, and
        // a config file is hand-edited as often as it is set there. Sixty
        // is the value that exposed the collision on a real board.
        let ttl = crate::grok::ping_ttl;
        assert_eq!(ttl(60.0), crate::grok::GROK_PING_MAX, "sixty was obeyed");
        assert_eq!(ttl(15.0), 900.0, "the default is not clamped");
        assert_eq!(ttl(0.01), 60.0, "the floor still holds");
        assert!(
            ttl(f64::MAX) < crate::grok::GROK_FRESH_FOR,
            "no interval, however large, may outlive the window"
        );
    }

    #[test]
    fn the_tab_prints_the_interval_the_poll_uses() {
        // The settings comment promises the tab says the interval
        // actually used. Both Data construction sites used to multiply
        // the raw minutes, so sixty in the file printed "every 1h"
        // while the poll waited thirty. Through `quota_every_secs`,
        // not a copy of it, for the same reason `ping_ttl` is a
        // function.
        let shown = crate::grok::quota_every_secs;
        let clamped = config_from(&serde_json::json!({"grok_ping_minutes": 60.0}), false);
        assert_eq!(
            shown(&clamped),
            crate::grok::GROK_PING_MAX,
            "sixty printed as an hour"
        );
        let default = config_from(&serde_json::json!({}), false);
        assert_eq!(shown(&default), 900.0, "the default is not clamped");
        let off = config_from(
            &serde_json::json!({"grok_ping": false, "grok_ping_minutes": 60.0}),
            false,
        );
        assert_eq!(shown(&off), 0.0, "off still prints no interval");
    }

    #[test]
    fn grok_is_asked_for_its_quota_unless_told_not_to() {
        // On by default as of 0.14. Before that a fresh install showed a
        // `cached` figure that moved only when Grok was used here, and the
        // one key that fixed it sat in a file the widget had stopped
        // reading. Off remains one key away.
        let bare = config_from(&serde_json::json!({}), false);
        assert!(bare.grok_ping, "a section with nothing in it asks x.ai");
        let off = config_from(&serde_json::json!({"grok_ping": false}), false);
        assert!(!off.grok_ping, "an explicit false is still honoured");
    }

    #[test]
    fn the_new_config_section_wins_over_the_old_name() {
        let both = serde_json::json!({"agent_usage": {}, "usage": {"grok_ping": true}});
        assert_eq!(pick_config_section(&both), ("agent_usage", false));
        let leftover = serde_json::json!({"usage": {"grok_ping": true}});
        assert_eq!(pick_config_section(&leftover), ("usage", true));
        let empty = serde_json::json!({});
        assert_eq!(pick_config_section(&empty), ("agent_usage", false));
        // Present-but-empty is still a hit: they created the new section.
        let blank = serde_json::json!({"agent_usage": {}});
        assert_eq!(pick_config_section(&blank), ("agent_usage", false));
    }

    #[test]
    fn a_legacy_section_note_keeps_the_new_name_at_a_narrow_pane() {
        // 58 is the documented width a pane is dragged to. The note is 65
        // cells with its prefix; clipping there hid `agent_usage`.
        let lines = gripe_lines(LEGACY_SECTION_NOTE, 58);
        assert!(
            lines.iter().any(|l| l.contains("agent_usage")),
            "the section name was lost: {:?}",
            lines
        );
        assert!(
            lines.iter().all(|l| l.chars().count() <= 57),
            "a wrapped line still overflowed: {:?}",
            lines
        );
        let tight = gripe_lines(LEGACY_SECTION_NOTE, 30);
        assert!(
            tight.iter().any(|l| l.contains("agent_usage")),
            "the section name was lost at 30: {:?}",
            tight
        );
        assert!(tight.len() > 1, "should have wrapped: {:?}", tight);
    }

    #[test]
    fn a_leftover_section_is_named_on_screen() {
        let mut cfg = Config::default();
        assert!(config_complaints(&cfg).is_empty());
        cfg.legacy_section = true;
        assert_eq!(config_complaints(&cfg), LEGACY_SECTION_NOTE);
        cfg.agents = vec!["nonsence".into()];
        let got = config_complaints(&cfg);
        assert!(got.contains(LEGACY_SECTION_NOTE), "{got}");
        assert!(got.contains("unknown agent in config: nonsence"), "{got}");
    }

    fn held(raw: serde_json::Value) -> LiveConfig {
        LiveConfig {
            cfg: config_from(&raw, false),
            section: raw,
            legacy: false,
            err: String::new(),
        }
    }

    /// Saving a new agent set replaces the list. A refresh of the same
    /// section does not. A failed reread leaves that list where it was,
    /// including while nothing has been detected yet — the empty map is
    /// how a failed read used to draw no agents at all.
    #[test]
    fn a_reread_updates_enabled_agents_and_a_failure_keeps_them() {
        let named = serde_json::json!({
            "auto_detect_agent": false,
            "agents": ["claude", "cursor"]
        });
        let mut live = held(named);
        assert_eq!(
            visible_agents(&HashMap::new(), &live.cfg),
            vec!["+", "claude", "cursor"]
        );

        let changed = apply_reread(
            &mut live,
            Ok((
                serde_json::json!({
                    "auto_detect_agent": false,
                    "agents": ["codex"]
                }),
                false,
            )),
        );
        assert!(changed, "a saved agent list was ignored");
        assert!(live.err.is_empty(), "{}", live.err);
        assert_eq!(
            visible_agents(&HashMap::new(), &live.cfg),
            vec!["+", "codex"]
        );

        let again = apply_reread(
            &mut live,
            Ok((
                serde_json::json!({
                    "auto_detect_agent": false,
                    "agents": ["codex"]
                }),
                false,
            )),
        );
        assert!(!again, "an unchanged file rebuilt the list");
        assert_eq!(live.cfg.agents, vec!["codex".to_string()]);

        let kept = live.cfg.agents.clone();
        let failed = apply_reread(&mut live, Err("expected value at line 1 column 1".into()));
        assert!(!failed);
        assert_eq!(live.cfg.agents, kept, "a failed reread replaced the agents");
        assert!(
            live.err.contains("showing the previous agents"),
            "the pane did not say why: {}",
            live.err
        );
        assert!(
            !live.err.contains("secret-token-value"),
            "a reread error carried a token: {}",
            live.err
        );
        let shown = visible_agents(&HashMap::new(), &live.cfg);
        assert_eq!(shown, vec!["+", "codex"]);
        assert!(
            shown.iter().any(|t| t != "+"),
            "a failed reread drew no agents: {shown:?}"
        );
    }

    /// The file read itself. A broken document is a failure, and neither
    /// the reason nor a later success may carry what the file held. A
    /// missing file is the empty section a restart would read. A later
    /// file that parses is the one used, which is the same rule as startup.
    #[test]
    fn a_broken_settings_file_fails_the_reread_and_names_nothing_it_held() {
        let dir = std::env::temp_dir().join(format!(
            "tt-agent-reread-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&dir);
        let token = "secret-token-value";
        let bad = dir.join("broken.json");
        std::fs::write(
            &bad,
            format!(r#"{{"agent_usage":{{"notion_token":"{token}",}}"#),
        )
        .expect("broken settings");
        let err = read_saved_section(std::slice::from_ref(&bad)).expect_err("a broken file parsed");
        assert!(
            !err.contains(token),
            "the parse error carried a token: {err}"
        );
        assert!(
            !err.contains("notion_token"),
            "the parse error named a secret field: {err}"
        );
        assert!(
            !err.contains(&dir.display().to_string()),
            "the parse error named a path: {err}"
        );

        let (empty, legacy) = read_saved_section(&[dir.join("missing.json")])
            .expect("a missing file is the empty section");
        assert_eq!(empty, serde_json::json!({}));
        assert!(!legacy);

        let good = dir.join("good.json");
        std::fs::write(
            &good,
            r#"{"usage":{"grok_ping":false},"agent_usage":{"auto_detect_agent":false,"agents":["codex"]}}"#,
        )
        .expect("good settings");
        let (raw, legacy) =
            read_saved_section(&[bad.clone(), good.clone()]).expect("the later file");
        assert!(!legacy, "the leftover section won");
        assert_eq!(raw["agents"][0], "codex");

        let unread = read_saved_section(&[dir.clone()]).expect_err("a directory was settings");
        assert!(!unread.contains(token), "{unread}");
        assert!(
            !unread.contains(&dir.display().to_string()),
            "the read error named a path: {unread}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A directory removed from the config while its transcripts are still
    /// part-read must leave both caches. Left in `transcripts`, the
    /// unfinished queue keeps `catching_up` true and the poller on the
    /// short interval for the rest of the process.
    #[test]
    fn a_dropped_claude_dir_stops_owing_a_slice() {
        let kept = "/tmp/kept";
        let dropped = "/tmp/dropped";
        let mut caches = shared::Caches::default();
        caches.transcripts.insert(
            claude::projects_path(dropped),
            shared::Logs::unfinished("session.jsonl"),
        );
        caches
            .transcripts
            .insert(claude::projects_path(kept), shared::Logs::default());
        caches
            .claude_built
            .insert(claude::projects_path(dropped), claude::Built::default());
        caches
            .claude_built
            .insert(claude::projects_path(kept), claude::Built::default());
        assert!(caches.catching_up(), "the unfinished queue did not count");

        let cfg = Config {
            claude_dirs: vec![crate::claude::ClaudeDir {
                path: kept.into(),
                label: String::new(),
            }],
            ..Config::default()
        };
        keep_configured_claude(&mut caches, &cfg);

        assert!(!caches.transcripts.contains_key(&claude::projects_path(dropped)));
        assert!(!caches.claude_built.contains_key(&claude::projects_path(dropped)));
        assert!(caches.transcripts.contains_key(&claude::projects_path(kept)));
        assert!(caches.claude_built.contains_key(&claude::projects_path(kept)));
        assert!(!caches.catching_up(), "a dropped directory kept the short interval");
    }

    #[test]
    fn a_sentence_wraps_rather_than_losing_its_end() {
        assert_eq!(wrap_text("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap_text("", 10), vec![""]);
        // A labelled value's continuation lines sit under the value.
        let got = wrap_pair("plan", "a rather long enterprise sku here", 6, 30);
        assert_eq!(got[0].0, "plan");
        assert_eq!(got[1].0, "");
        assert!(got.len() > 1);
    }

    /// The default profile reuses the `claude` id. A directory with no
    /// files of its own must not overwrite the family presence that the
    /// binary — or a sibling directory — already established, or every
    /// Claude tab disappears.
    #[test]
    fn a_default_dir_with_no_files_does_not_hide_the_other_profiles() {
        let root = std::env::temp_dir().join(format!(
            "tt-claude-presence-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let work = root.join("work");
        let _ = std::fs::create_dir_all(&work);
        std::fs::write(work.join("stats-cache.json"), "{}").expect("a stats cache");
        let cfg = Config {
            claude_dirs: vec![
                crate::claude::ClaudeDir {
                    path: root.join("missing").to_string_lossy().into(),
                    label: String::new(),
                },
                crate::claude::ClaudeDir {
                    path: work.to_string_lossy().into(),
                    label: "work".into(),
                },
            ],
            ..Config::default()
        };
        let found = detect_agents(&cfg);
        assert!(
            found.get("claude").is_some_and(|p| p.present),
            "the family presence went: {found:?}"
        );
        assert!(
            found.get("claude:work").is_some_and(|p| p.present),
            "the custom profile went: {found:?}"
        );
        let tabs = visible_agents(&found, &cfg);
        assert!(
            tabs.iter().any(|t| t == "claude" || t == "claude:work"),
            "no Claude tab survived: {tabs:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A custom profile can exist with only `.credentials.json`. The
    /// family key used to stay false because the first scan named only
    /// `stats-cache.json`, and `visible_agents` then dropped every
    /// Claude tab the moment another agent was present.
    #[test]
    fn a_credential_only_profile_still_shows_the_claude_tabs() {
        let root = std::env::temp_dir().join(format!(
            "tt-claude-creds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let work = root.join("work");
        let _ = std::fs::create_dir_all(&work);
        std::fs::write(work.join(".credentials.json"), "{}").expect("credentials");
        let cfg = Config {
            claude_dirs: vec![
                crate::claude::ClaudeDir {
                    path: root.join("missing").to_string_lossy().into(),
                    label: String::new(),
                },
                crate::claude::ClaudeDir {
                    path: work.to_string_lossy().into(),
                    label: "work".into(),
                },
            ],
            ..Config::default()
        };
        let mut found = detect_agents(&cfg);
        assert!(
            found.get("claude").is_some_and(|p| p.present),
            "the family presence stayed false: {found:?}"
        );
        assert!(
            found.get("claude:work").is_some_and(|p| p.present),
            "the credential-only profile went: {found:?}"
        );
        found.insert("cursor".into(), Presence { present: true });
        let tabs = visible_agents(&found, &cfg);
        assert!(
            tabs.iter().any(|t| t == "claude" || t == "claude:work"),
            "no Claude tab survived beside another agent: {tabs:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extra_claude_dirs_become_their_own_tabs() {
        let found = HashMap::from([
            ("claude".into(), Presence { present: true }),
            ("codex".into(), Presence { present: true }),
        ]);
        let one = Config::default();
        let tabs = visible_agents(&found, &one);
        assert_eq!(tabs, vec!["+", "claude", "codex"]);
        assert_eq!(tab_title("claude"), "CLAUDE");

        let multi = Config {
            claude_dirs: vec![
                crate::claude::ClaudeDir {
                    path: "/tmp/main".into(),
                    label: "main".into(),
                },
                crate::claude::ClaudeDir {
                    path: "/tmp/overflow".into(),
                    label: "overflow".into(),
                },
            ],
            ..Config::default()
        };
        let tabs = visible_agents(&found, &multi);
        assert_eq!(tabs, vec!["+", "claude:main", "claude:overflow", "codex"]);
        assert_eq!(tab_title("claude:main"), "MAIN");
        assert_eq!(tab_title("claude:overflow"), "OVERFLOW");
        assert!(!tabs.iter().any(|t| t == "claude"), "{tabs:?}");
    }

    /// Discovery draws a tab from presence alone. Before the scan, and
    /// after a scan that found nothing, the summary is the only tab: a
    /// tab that appears first reads as an agent that is installed. A yes
    /// is enough on its own — the read that follows can still be loading,
    /// empty or failed, and the tab stays. Naming agents and turning
    /// discovery off keeps those tabs up with no presence map at all,
    /// which is the pane while the first read is in flight.
    #[test]
    fn auto_detect_hides_tabs_until_an_agent_is_present() {
        let discovering = Config::default();
        assert!(discovers(&discovering));
        assert_eq!(visible_agents(&HashMap::new(), &discovering), vec!["+"]);

        let absent: HashMap<String, Presence> = ORDER
            .iter()
            .map(|n| ((*n).to_string(), Presence { present: false }))
            .collect();
        assert_eq!(
            visible_agents(&absent, &discovering),
            vec!["+"],
            "an undetected agent took a tab"
        );

        let mut found = absent;
        found.insert("codex".into(), Presence { present: true });
        assert_eq!(visible_agents(&found, &discovering), vec!["+", "codex"]);

        // The named list is ignored while discovery is on, including for
        // an agent the list names and the scan has not found.
        let forced = Config {
            agents: vec!["claude".into(), "cursor".into()],
            auto_detect_agent: Some(true),
            ..Config::default()
        };
        assert_eq!(visible_agents(&HashMap::new(), &forced), vec!["+"]);
        assert_eq!(visible_agents(&found, &forced), vec!["+", "codex"]);

        let listed = Config {
            agents: vec!["claude".into(), "cursor".into()],
            auto_detect_agent: Some(false),
            ..Config::default()
        };
        assert_eq!(
            visible_agents(&HashMap::new(), &listed),
            vec!["+", "claude", "cursor"]
        );
    }

    #[test]
    fn claude_config_dirs_are_read_from_the_section() {
        let cfg = config_from(
            &serde_json::json!({
                "claude_config_dirs": ["~/.claude", "~/.claude-overflow"]
            }),
            false,
        );
        let paths: Vec<&str> = cfg.claude_dirs.iter().map(|d| d.path.as_str()).collect();
        assert!(
            paths.len() == 2
                && paths[0].ends_with("/.claude")
                && paths[1].ends_with("/.claude-overflow"),
            "{paths:?}"
        );
        let labels: Vec<&str> = cfg.claude_dirs.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, vec!["", "claude-overflow"], "the default carries no label");
        assert!(!crate::claude::single_claude_profile(&cfg.claude_dirs));
    }

    #[test]
    fn an_empty_claude_config_dirs_list_is_the_default() {
        let missing = config_from(&serde_json::json!({}), false);
        let empty = config_from(
            &serde_json::json!({ "claude_config_dirs": [] }),
            false,
        );
        assert_eq!(missing.claude_dirs.len(), 1);
        assert_eq!(empty.claude_dirs.len(), 1);
        assert!(missing.claude_dirs[0].path.ends_with("/.claude"));
        assert_eq!(missing.claude_dirs[0].path, empty.claude_dirs[0].path);
        assert!(crate::claude::single_claude_profile(&empty.claude_dirs));
    }

    /// A bare string and an object in one list, both read, in order.
    ///
    /// The reader this is really about is `config_from`: `tc::cfg_strings`
    /// keeps only the `as_str` entries, so on that call the object half of
    /// this list arrives as nothing and the pane draws one profile out of
    /// two - a directory nobody listed and no error anywhere.
    #[test]
    fn a_mixed_list_reads_both_forms() {
        let cfg = config_from(
            &serde_json::json!({
                "claude_config_dirs": [
                    "~/.claude",
                    { "path": "~/.claude-bbi", "label": "bbi" }
                ]
            }),
            false,
        );
        let paths: Vec<&str> = cfg.claude_dirs.iter().map(|d| d.path.as_str()).collect();
        assert!(
            paths.len() == 2
                && paths[0].ends_with("/.claude")
                && paths[1].ends_with("/.claude-bbi"),
            "{paths:?}"
        );
        let labels: Vec<&str> = cfg.claude_dirs.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, vec!["", "bbi"], "the default carries no label");
        assert!(!crate::claude::single_claude_profile(&cfg.claude_dirs));
        // The default keeps the id it has always had, so anything holding
        // on to a selected tab still finds it.
        assert_eq!(claude_tab_ids(&cfg), vec!["claude", "claude:bbi"]);
        assert_eq!(tab_title("claude"), "CLAUDE");
        assert_eq!(tab_title("claude:bbi"), "BBI");
        // Two unified accounts' tabs read as SpaceXSI per product, not as
        // their internal ids.
        assert_eq!(tab_title("spacexsi"), "SPACEXSI");
        assert_eq!(tab_title("spacexsi:cursor"), "SPACEXSI·CURSOR");
        // The default profile's group keeps the plain heading rather than
        // stuttering `claude - CLAUDE`.
        let headings: Vec<String> = cfg
            .claude_dirs
            .iter()
            .map(|d| crate::claude::summary_heading(&d.label, true))
            .collect();
        assert_eq!(headings, vec!["CLAUDE", "bbi - CLAUDE"]);
    }

    /// One directory, labelled, still draws the tab it always drew.
    #[test]
    fn one_labelled_directory_still_reads_as_claude() {
        let cfg = config_from(
            &serde_json::json!({
                "claude_config_dirs": [
                    { "path": "~/.claude-bbi", "label": "bbi" }
                ]
            }),
            false,
        );
        assert_eq!(cfg.claude_dirs.len(), 1, "{:?}", cfg.claude_dirs);
        assert!(
            cfg.claude_dirs[0].path.ends_with("/.claude-bbi"),
            "{:?}",
            cfg.claude_dirs
        );
        assert!(crate::claude::single_claude_profile(&cfg.claude_dirs));
        assert_eq!(claude_tab_ids(&cfg), vec!["claude"]);
        assert_eq!(tab_title("claude"), "CLAUDE");
        assert_eq!(
            crate::claude::summary_heading(&cfg.claude_dirs[0].label, false),
            "CLAUDE"
        );
    }
}
