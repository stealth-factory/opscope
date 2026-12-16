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

//! What every widget shares: the terminal, the keyboard, and the drawing.
//!
//! It began as a port of `common.py`. The widgets were translated one at
//! a time, and while both versions ran they had to agree on screen, so
//! where a choice existed this kept the earlier behaviour.

mod aliases;
mod analytics;
mod dependencies;
pub mod theme;
mod termtheme;
mod picker;
pub mod palette;
pub mod google;
pub mod notices;
pub mod procfs;
pub mod cgroup;
pub mod agent_work;
pub mod readings;
mod settings;
pub mod statefile;
mod terminal;
mod graphics;
mod shm;
mod placeholder;

pub use terminal::{capabilities, graphics_notice, with_text_sizing, Capabilities};
pub use graphics::{
    braille, line_col, line_row, Canvas, Column, Dot, DotStyle, LineChart, Plot, Segment, Sky,
    StickyRange, Trace,
};

pub use dependencies::{
    Dependencies, Dependency, DependencyStatus, Host, LinuxFamily, Platform, Tool,
    dependency_install_hint, dependency_status, doctor_report, install_command,
    parse_dependencies, parse_os_release, tool_available, unsatisfied_recommended,
    unsatisfied_required,
};
pub use aliases::{alias_problems, resolve_widget};
pub use settings::{register_settings, run_settings, Catalogue, Choice, Discover, SettingsSpec};
pub use theme::{ink, ink_between, ink_on, lift, tint, tint_toward, Role};
/// The footer hint for the command palette, beside `[,] settings` in
/// every widget: one wording, kept here.
pub const PALETTE_HINT: &str = palette::HINT;
/// The theme picker's footer hint, which goes beside [`PALETTE_HINT`] in
/// every footer: the picker has a key of its own as well as a row in the
/// palette.
pub const THEME_HINT: &str = picker::HINT;
/// The palette's fuzzy match, for a widget whose `/` filter should find
/// what the palette would: characters in order, case-insensitive, a match
/// at the start of a word preferred. `None` when it does not match.
pub use picker::fuzzy;
pub use statefile::state_dir;

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

pub const HIDE: &str = "\x1b[?25l";
pub const SHOW: &str = "\x1b[?25h";
pub const HOME: &str = "\x1b[H";
pub const CLEAR: &str = "\x1b[2J";
pub const EL: &str = "\x1b[K";
pub const RST: &str = "\x1b[0m";
pub const NOBG: &str = "\x1b[49m";

/// Ask the terminal to report the wheel, in the encoding that can count
/// past column 223.
///
/// 1000 is button events, 1006 is the SGR extension. The legacy encoding
/// packs the column into a single byte and cannot express one past 223,
/// and the panes here are routinely wider than that - the dashboard tab on
/// this machine measures 345 columns. Nothing reads the column yet; it is
/// SGR from the start so the decoder does not have to be written twice.
///
/// Deliberately *not* 1002 or 1003: those add motion reporting, which is a
/// stream of events nobody here consumes and a cost the terminal pays on
/// every mouse move.
pub const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1006h";

/// And give it back. In the reverse order, which costs nothing and means a
/// terminal that only understood one of them is left as it was found.
pub const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1000l";

/// Keep every widget frame off the shell's screen and out of its scrollback.
const ALT_SCREEN_ENTER: &str = "\x1b[?1049h";
/// Whether this process still owns an alternate screen. Normal quit asks for
/// cleanup twice (Keyboard, then restore_screen); only the first may clear,
/// because the second would already be writing on the restored shell screen.
static ALT_SCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The one thread allowed to write terminal transitions. A process-directed
/// signal can land on any worker; masking only setup/main would leave those
/// workers able to interleave a second restore. They record and return instead.
static TERMINAL_THREAD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// A fatal request is sticky; a queued stop or continue can never erase it.
static DEFERRED_FATAL_SIGNAL: AtomicI32 = AtomicI32::new(0);
/// Stop/continue is state, not a queue: the latest request is the next state.
static DEFERRED_JOB_SIGNAL: AtomicI32 = AtomicI32::new(0);

fn defer_terminal_signal(sig: libc::c_int) -> bool {
    let owner = TERMINAL_THREAD.load(Ordering::Acquire);
    if owner == 0 || unsafe { libc::pthread_self() } as usize == owner {
        return false;
    }
    match sig {
        libc::SIGCONT | libc::SIGTSTP => DEFERRED_JOB_SIGNAL.store(sig, Ordering::Release),
        _ => {
            let _ = DEFERRED_FATAL_SIGNAL.compare_exchange(0, sig, Ordering::AcqRel, Ordering::Acquire);
        }
    }
    true
}

/// Run a worker's request when the terminal-owning thread next waits or polls.
/// No worker writes a second restoration or exits while main is between bytes.
fn service_deferred_terminal_signal() {
    let owner = TERMINAL_THREAD.load(Ordering::Acquire);
    if owner == 0 || unsafe { libc::pthread_self() } as usize != owner {
        return;
    }
    let fatal = DEFERRED_FATAL_SIGNAL.load(Ordering::Acquire);
    if fatal != 0 {
        handle_signal(fatal);
    }
    let sig = DEFERRED_JOB_SIGNAL.swap(0, Ordering::AcqRel);
    match sig {
        0 => {}
        libc::SIGCONT => handle_lost_screen(sig),
        libc::SIGTSTP => handle_suspend(sig),
        _ => handle_signal(sig),
    }
}

/// Resume terminal output before any cleanup write. A stopped output stream
/// otherwise makes TCSADRAIN/write a deadlock when the exit itself is urgent.
fn resume_terminal_output() {
    unsafe { libc::tcflow(libc::STDOUT_FILENO, libc::TCOON); }
}

/// Eight levels used by compact bar charts across the widgets.
pub const SPARK: &[char] = &['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// The dot mask for each pixel in a two-by-four braille cell.
pub const BRAILLE: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

/// A consistent animation for work that has not finished yet.
pub const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Shared by a widget's readers and renderer. Count work, not sleeping threads.
#[derive(Clone, Default)]
pub struct Refresh(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Refresh {
    /// Hold the guard through acquisition and publication, but not the poll wait.
    pub fn start(&self) -> RefreshGuard {
        self.0.fetch_add(1, Ordering::AcqRel);
        RefreshGuard(self.clone())
    }

    pub fn tick(&self, tick: usize) -> Option<usize> {
        (self.0.load(Ordering::Acquire) > 0).then_some(tick)
    }
}

/// Ending one request must not hide another; unwinding also ends the request.
#[must_use = "keep the guard alive until the refresh has finished"]
pub struct RefreshGuard(Refresh);

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::AcqRel);
    }
}

const REFRESH_COLOUR: (u8, u8, u8) = (120, 220, 255);
/// A 2×2 spinner in Braille rows 2–3, aligned with the title text.
/// Three lit corners rotate around the four dot positions.
const REFRESH_SPINNER: &[char] = &['⠖', '⠲', '⠴', '⠦'];
/// Keep a full turn at one second despite using only four distinct frames.
const REFRESH_CYCLE_TICKS: usize = 10;

/// Animation time is independent of data polling and the number of input events.
/// Only use this for decoration/loading indicators, never to invent measurements.
pub fn animation_tick() -> usize {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_millis() / 100) as usize
}

/// Pace an animation against a deadline so rendering time does not slow it down.
/// A missed deadline starts a new interval rather than a burst of catch-up frames.
pub struct FramePacer {
    interval: Duration,
    deadline: Instant,
}

impl FramePacer {
    pub fn new(interval: Duration) -> Self {
        Self { interval, deadline: Instant::now() + interval }
    }

    pub fn wait(&mut self) {
        let now = Instant::now();
        if self.deadline > now {
            std::thread::sleep(self.deadline - now);
        }
        self.deadline = Instant::now() + self.interval;
    }
}

/// Seconds since the Unix epoch, for elapsed-time and cache timestamps.
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Lay coloured braille canvases over one another.
///
/// A cell can only have one foreground colour. Contested cells therefore
/// alternate claimants along each row, rather than allowing the last layer
/// to recolour an entire trace or using biased column parity.
pub fn overlay(
    layers: &[(String, Vec<Vec<u8>>)],
    cols: usize,
    rows: usize,
) -> Vec<Vec<(String, u8)>> {
    let mut cells = vec![vec![(String::new(), 0u8); cols]; rows];
    for y in 0..rows {
        let mut turn = 0usize;
        for x in 0..cols {
            let dots = |canvas: &Vec<Vec<u8>>| {
                canvas.get(y).and_then(|line| line.get(x)).copied().unwrap_or(0)
            };
            let claims: Vec<&(String, Vec<Vec<u8>>)> =
                layers.iter().filter(|(_, canvas)| dots(canvas) != 0).collect();
            let Some((colour, canvas)) = claims.get(turn % claims.len().max(1)) else {
                continue;
            };
            cells[y][x] = ((*colour).clone(), dots(canvas));
            if claims.len() > 1 {
                turn += 1;
            }
        }
    }
    cells
}

/// A foreground colour, as a truecolor escape.
pub fn rgb(r: u8, g: u8, b: u8) -> String {
    format!("\x1b[38;2;{};{};{}m", r, g, b)
}

/// An underline colour, Kitty `Setulc`. Costs no columns.
pub fn underline(r: u8, g: u8, b: u8) -> String {
    format!("\x1b[58;2;{};{};{}m", r, g, b)
}

/// Why a value is underlined. Widgets pass the meaning; core chooses the SGR.
///
/// A cell can carry more than one. The style is curly when the poll is
/// stale, dashed when the window is partial, and a plain underline when
/// only a threshold was crossed. The threshold colour is added on top of
/// whichever style is in force.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// The last poll is older than its interval.
    pub stale: bool,
    /// A window that has not completed, or a figure carried forward.
    pub partial: bool,
    /// A threshold this value has crossed.
    pub threshold: bool,
}

const UNDERLINE_OFF: &str = "\x1b[24m\x1b[59m";

fn opens_underline(colour: &str) -> bool {
    colour.contains("\x1b[4m") || colour.contains("\x1b[4:") || colour.contains("\x1b[58;")
}

/// Foreground `colour` plus the underline for `marks`.
///
/// The result is a colour prefix for [`seg`]: it costs no columns. While
/// the terminal has not answered the underline query, and the negotiation
/// window is still open, this is `colour` unchanged. After a refusal or a
/// missed window it is a plain underline. After `Smulx` it is curly for a
/// stale poll and dashed for a partial window. The threshold colour is
/// sent only once `Setulc` has been acknowledged. [`seg`] leaves leading
/// and trailing whitespace unmarked and closes the mark before the next
/// segment. Widgets opt in by passing this prefix; no mark is automatic.
pub fn marked(colour: &str, marks: Marks) -> String {
    apply_mark(colour, marks, terminal::underline_caps())
}

fn apply_mark(colour: &str, marks: Marks, caps: terminal::UnderlineCaps) -> String {
    if !marks.stale && !marks.partial && !marks.threshold {
        return colour.to_string();
    }
    if caps.support == terminal::UnderlineSupport::Unknown {
        return colour.to_string();
    }
    let mut out = String::from(UNDERLINE_OFF);
    out.push_str(colour);
    match caps.support {
        terminal::UnderlineSupport::Styled if marks.stale => out.push_str("\x1b[4:3m"),
        terminal::UnderlineSupport::Styled if marks.partial => out.push_str("\x1b[4:5m"),
        _ => out.push_str("\x1b[4m"),
    }
    if marks.threshold && caps.colour {
        // The theme's yellow, lifted: marks sit on selected rows too, and
        // the lifted form clears AA 4.5 on the background and every row
        // tint. A darker red measured about 1.55 on black, which is how an
        // underline colour can fail to be seen at all.
        let (r, g, b) = theme::current().lifted(Role::Yellow);
        out.push_str(&underline(r, g, b));
    }
    out
}

/// A background colour. Needs an explicit reset afterwards, or it bleeds
/// along the rest of the row - the same trap as in the Python.
pub fn bg(r: u8, g: u8, b: u8) -> String {
    format!("\x1b[48;2;{};{};{}m", r, g, b)
}

/// The terminal columns occupied by printable text.
///
/// A Kitty unicode placeholder is one column: U+10EEEE, the row and column
/// diacritics, and the image id carried in the foreground colour. Colour and
/// other escapes are not text. An OSC 66 sized block occupies `scale` times
/// the width of its payload.
pub fn display_width(s: &str) -> usize {
    if !s.contains('\u{1b}') && !s.contains(placeholder::PLACEHOLDER) {
        return s.width();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut columns = 0usize;
    let mut visible = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\u{1b}' {
            if let Some((end, _, width)) = sized_span(&chars, i) {
                columns += visible.width();
                visible.clear();
                columns += width;
                i = end;
                continue;
            }
            i = skip_escape(&chars, i);
            continue;
        }
        if chars[i] == placeholder::PLACEHOLDER {
            // One cell: the placeholder and the row/column diacritics after it.
            columns += visible.width();
            visible.clear();
            i += 1;
            while i < chars.len() && placeholder::is_placeholder_diacritic(chars[i]) {
                i += 1;
            }
            columns += 1;
            continue;
        }
        visible.push(chars[i]);
        i += 1;
    }
    columns + visible.width()
}

/// Plain text from an external source, before it is wrapped or styled.
/// Removes all terminal escapes, including source-provided OSC 8 targets.
/// Tabs retain their separator as a space; other control characters vanish.
/// Add widget-owned hyperlinks with `link()` only after this boundary.
pub fn source_text(s: &str) -> String {
    strip_escapes(s)
        .chars()
        .filter_map(|ch| {
            if ch == '\t' {
                Some(' ')
            } else if ch.is_control() {
                None
            } else {
                Some(ch)
            }
        })
        .collect()
}

/// Decode external JSON without admitting terminal markup in any string field.
/// Preserve source whitespace so callers can still select the first line of a
/// commit message, wrap descriptions, or parse structured source fields.
pub fn parse_source_json(s: &str) -> Result<serde_json::Value, serde_json::Error> {
    fn clean(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => {
                *text = strip_escapes(text)
                    .chars()
                    .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
                    .collect();
            }
            serde_json::Value::Array(values) => values.iter_mut().for_each(clean),
            serde_json::Value::Object(values) => values.values_mut().for_each(clean),
            _ => {}
        }
    }
    let mut value = serde_json::from_str(s)?;
    clean(&mut value);
    Ok(value)
}

/// `s` with every escape removed and the characters that were text left
/// in order. An escape that never terminates takes the rest of the string
/// with it: those bytes have not been shown.
/// The cells `from..from + width` of plain text, by display width: a
/// footer hint cut out of the line it was packed into.
fn cells_of(plain: &str, from: usize, width: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for ch in plain.chars() {
        let w = display_width(&ch.to_string());
        if col >= from && col + w <= from + width {
            out.push(ch);
        }
        col += w;
        if col >= from + width {
            break;
        }
    }
    out
}

fn strip_escapes(s: &str) -> String {
    let mut visible = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        if rest.as_bytes()[0] == 0x1b {
            let n = markup_len(rest).unwrap_or(1);
            rest = &rest[n..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        visible.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    visible
}

/// Byte length of one escape at the start of `s`.
///
/// Covers colour, OSC, and the short `ESC` forms. An opener with no
/// terminator consumes whatever is left, so a cut cannot treat the tail
/// of a link target as title text. The length is always a char boundary:
/// a short form counted in raw bytes lands inside a glyph when the byte
/// after ESC is a multibyte lead, and slicing there panics.
fn markup_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.first() != Some(&0x1b) {
        return None;
    }
    if b.len() == 1 {
        return Some(1);
    }
    let n = match b[1] {
        b'[' => {
            let mut i = 2;
            while i < b.len() && !(0x40..=0x7e).contains(&b[i]) {
                i += 1;
            }
            if i < b.len() {
                i += 1;
            }
            i
        }
        b']' | b'P' | b'X' | b'^' | b'_' => {
            let mut i = 2;
            while i < b.len() {
                if b[i] == 0x07 {
                    return Some(char_boundary(s, i + 1));
                }
                if b[i] == b'\\' && b[i - 1] == 0x1b {
                    return Some(char_boundary(s, i + 1));
                }
                i += 1;
            }
            b.len()
        }
        c if (0x20..=0x2f).contains(&c) => b.len().min(3),
        _ => b.len().min(2),
    };
    Some(char_boundary(s, n))
}

/// `n`, moved forward until `s` can be sliced there.
fn char_boundary(s: &str, mut n: usize) -> usize {
    if n > s.len() {
        n = s.len();
    }
    while n < s.len() && !s.is_char_boundary(n) {
        n += 1;
    }
    n
}

/// OSC payload, without the introducer and without BEL or ST.
fn osc_body(escape: &str) -> Option<&str> {
    let rest = escape.strip_prefix("\x1b]")?;
    rest.strip_suffix('\u{7}')
        .or_else(|| rest.strip_suffix("\x1b\\"))
}

/// An `https://` target with no controls and no spaces.
///
/// Anything else is today's plain text. Terminals that do not implement
/// OSC 8 ignore the sequence and show that text either way; a scheme
/// other than `https` is not given the chance.
fn https_uri(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("https://") else {
        return false;
    };
    // `is_control` covers C0, DEL, and C1. A code point above U+007F used
    // to pass the old `>= 0x21` check, so a C1 byte in a target was treated
    // as a link. Space and `\` are not controls; both still end a target.
    !rest.is_empty() && uri.chars().all(|c| !c.is_control() && c != ' ' && c != '\\')
}

/// OSC 8 whose target is `https://`, and the empty OSC 8 that closes one.
///
/// The closer has no scheme. Dropping it would leave the link open
/// across the rest of the row.
fn osc8_kept(body: &str) -> bool {
    let Some(rest) = body.strip_prefix("8;") else {
        return false;
    };
    let Some((params, uri)) = rest.split_once(';') else {
        return false;
    };
    !params.chars().any(char::is_control) && (uri.is_empty() || https_uri(uri))
}

// An internal capability, never emitted to the terminal. Source OSC 8 cannot
// impersonate link(): even a captured widget frame has had this marker removed.
// Entropy acquisition is the only platform-dependent part; failure is closed.
fn link_marker() -> Option<&'static str> {
    static MARKER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    MARKER
        .get_or_init(|| {
            let mut nonce = [0u8; 16];
            std::fs::File::open("/dev/urandom").ok()?.read_exact(&mut nonce).ok()?;
            let token: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
            Some(format!("\x1b]777;opscope-link;{token}\x1b\\"))
        })
        .as_deref()
}

fn keep_escape(escape: &str) -> bool {
    if let Some(body) = escape.strip_prefix("\x1b[") {
        let Some(final_byte) = body.chars().last() else {
            return false;
        };
        if final_byte != 'm' {
            return false;
        }
        let params = &body[..body.len() - final_byte.len_utf8()];
        return params
            .chars()
            .all(|c| c.is_ascii_digit() || c == ';' || c == ':');
    }
    osc_body(escape).is_some_and(osc8_kept)
}

/// Append the OSC 8 closer when a clip kept the opener and cut the end.
///
/// Links do not nest. A closer means one is not open, and an https opener
/// means one is. Counting would let a stray closer at the start of a slice
/// cancel the link that opens after it.
fn close_dangling_link(s: &str) -> String {
    let mut open = false;
    let mut marked = false;
    let mut rest = s;
    while !rest.is_empty() {
        if rest.as_bytes()[0] == 0x1b {
            let n = markup_len(rest).unwrap_or(1);
            if open {
                if opens_underline(&rest[..n]) {
                    marked = true;
                } else if matches!(&rest[..n], "\x1b[24m" | "\x1b[0m") {
                    marked = false;
                }
            }
            if let Some(body) = osc_body(&rest[..n]) {
                if let Some(after) = body.strip_prefix("8;") {
                    if let Some((_, uri)) = after.split_once(';') {
                        if uri.is_empty() {
                            open = false;
                            marked = false;
                        } else if https_uri(uri) {
                            open = true;
                            marked = false;
                        }
                    }
                }
            }
            rest = &rest[n..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        rest = &rest[ch.len_utf8()..];
    }
    if open {
        let off = if marked { "\x1b[24m" } else { "" };
        format!("{s}{off}\x1b]8;;\x1b\\")
    } else {
        s.to_string()
    }
}

/// A title that a pointer can open, as an OSC 8 hyperlink.
///
/// Core owns the escape. Widgets pass the URL a key already copies and
/// the title text; they do not branch on the terminal. Only an `https://`
/// target is wrapped. Every other target leaves the sanitized title unlinked, which is
/// the row a terminal that ignores OSC 8 shows anyway: the sequence is
/// defined to be skipped, so the text does not move and no probe is
/// required before sending it.
/// Clickable titles use a dashed underline when the terminal supports styled
/// underlines, and a plain underline otherwise. Padding is outside the mark.
/// Render the result through core: its private ownership marker is removed
/// only at terminal output. Failure to acquire OS entropy leaves plain text.
pub fn link(url: &str, text: &str) -> String {
    link_with_support(url, text, terminal::underline_caps().support)
}

fn link_with_support(url: &str, text: &str, support: terminal::UnderlineSupport) -> String {
    // Source titles cannot introduce their own escapes or link targets.
    let visible = source_text(text);
    if !https_uri(url) {
        return visible;
    }
    let Some(marker) = link_marker() else {
        return visible;
    };
    let mark = if support == terminal::UnderlineSupport::Styled {
        "\x1b[4:5m"
    } else {
        "\x1b[4m"
    };
    format!("{marker}\x1b]8;;{url}\x1b\\{mark}{visible}\x1b[24m\x1b]8;;\x1b\\")
}

/// Keep the longest character prefix that fits in `width` terminal columns.
///
/// Width is measured on each whole prefix because emoji and script ligatures
/// can occupy fewer columns than the sum of their individual characters.
/// The boolean says that some suffix did not fit. The last number is how
/// many source bytes that prefix took. The returned string can be longer:
/// a clip that opens an OSC 8 link appends the closer, and those bytes are
/// not part of `s`.
fn clip_width(s: &str, width: usize) -> (String, usize, bool, usize) {
    let mut end = 0usize;
    let mut used = 0usize;
    let mut visible = String::with_capacity(s.len());
    let mut at = 0;
    let mut columns = 0;
    let mut scaled_columns = 0;
    while at < s.len() {
        if let Some(n) = markup_len(&s[at..]) {
            if let Some((_, _, block_width)) = sized_span(&s[at..at + n].chars().collect::<Vec<_>>(), 0) {
                scaled_columns += block_width;
                columns = visible.width() + scaled_columns;
                if columns > width {
                    break;
                }
            }
            at += n;
        } else {
            let ch = s[at..].chars().next().unwrap();
            visible.push(ch);
            at += ch.len_utf8();
            // Preserve string-width semantics for combining/emoji sequences,
            // without stripping all preceding escapes for every source byte.
            columns = visible.width() + scaled_columns;
        }
        if columns <= width {
            end = at;
            used = columns;
        }
    }
    let cut = close_dangling_link(&s[..end]);
    (cut, used, end < s.len(), end)
}

/// Break a word that is itself wider than the pane, rather than dropping it.
fn hard_wrap(t: &str, width: usize) -> Vec<String> {
    if t.is_empty() || width == 0 {
        return vec![t.to_string()];
    }
    let mut rest = t;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (chunk, _, _, end) = clip_width(rest, width);
        // `end` is a source offset. `chunk.len()` counts a closer this
        // function invented, and using that as the offset skips text or
        // slices a code point in half.
        if end == 0 {
            let ch = rest.chars().next().unwrap();
            out.push(ch.to_string());
            rest = &rest[ch.len_utf8()..];
            continue;
        }
        rest = &rest[end..];
        out.push(chunk);
    }
    out
}

/// Break prose at spaces so `seg` does not clip the instruction off.
///
/// A word longer than the pane is hard-broken rather than left to overflow.
/// Width zero keeps the whole string: a pane with no room still has to say
/// something, and dropping the text is indistinguishable from no error.
pub fn wrap_words(t: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![t.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in t.split_whitespace() {
        let extra = if line.is_empty() { 0 } else { 1 };
        if !line.is_empty() && display_width(&line) + extra + display_width(word) > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        if display_width(word) > width {
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            out.extend(hard_wrap(word, width));
            continue;
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Truncate or pad a plain string to exactly `n` cells.
pub fn pad(s: &str, n: usize) -> String {
    let (mut out, used, _, _) = clip_width(s, n);
    out.extend(std::iter::repeat(' ').take(n - used));
    out
}

/// Join coloured segments, hard-clipped to `width` printable cells.
///
/// The colour of each segment is a prefix that costs nothing on screen, so
/// only the text counts toward the width. Every widget's layout arithmetic
/// depends on that, which is why escapes have to live in the colour half of
/// the pair and never in the text. A `link()` in the text half is the
/// exception that is still zero width: the escape is skipped by the same
/// measurement, and a clip closes the link so the next column is not part
/// of it. Underlines mark content, skipping its leading and trailing
/// alignment whitespace while retaining every cell.
pub fn seg(parts: &[(&str, String)], width: usize) -> String {
    let mut out = String::new();
    let mut n = 0usize;
    for (colour, text) in parts {
        if n >= width {
            break;
        }
        let room = width - n;
        let (cut, used, clipped, _) = clip_width(text, room);
        out.push_str(colour);
        if opens_underline(colour) {
            let content = cut.trim_matches(char::is_whitespace);
            if content.is_empty() {
                out.push_str(UNDERLINE_OFF);
                out.push_str(&cut);
            } else {
                let start = cut.len() - cut.trim_start_matches(char::is_whitespace).len();
                let end = cut.trim_end_matches(char::is_whitespace).len();
                if start > 0 {
                    out.push_str(UNDERLINE_OFF);
                    out.push_str(&cut[..start]);
                    out.push_str(colour);
                }
                out.push_str(content);
                out.push_str(UNDERLINE_OFF);
                out.push_str(&cut[end..]);
            }
        } else {
            // A row with no mark stays byte-for-byte what it was.
            out.push_str(&cut);
        }
        n += used;
        if clipped {
            // A double-width glyph cannot be drawn in one remaining column.
            // Fill that column instead, and do not expose text after the
            // clipped prefix from this segment or a later one.
            out.extend(std::iter::repeat(' ').take(width - n));
            break;
        }
    }
    out
}

/// The rule across the top of every widget.
///
/// Built short of `w` by whatever the running version takes, because
/// `draw` puts the version on the end of every frame's top row and a rule
/// filled to the edge would lose its `╸` under it.
pub fn title(text: &str, w: usize, colour: &str) -> String {
    title_busy(text, w, colour, None)
}

/// Spend only rule fill on a refresh spinner; the title and version take priority.
pub fn title_busy(text: &str, w: usize, colour: &str, tick: Option<usize>) -> String {
    title_short_of(text, w, colour, tick, top_room(w))
}

/// `title_busy`, built `room` cells short of `w` for what core stamps after it.
fn title_short_of(text: &str, w: usize, colour: &str, tick: Option<usize>, room: usize) -> String {
    let w = w - room;
    let left = "╺━";
    let chrome = display_width(left) + 1;
    if w <= chrome {
        let deco = format!("{left}╸");
        let (cut, _, _, _) = clip_width(&deco, w);
        return format!("{colour}{cut}{RST}");
    }
    let room = w - chrome;
    let wanted = format!(" {} ", text.to_uppercase());
    let (t, t_w, _, _) = clip_width(&wanted, room);
    let fill_room = room.saturating_sub(t_w);
    let spinner = tick.filter(|_| display_width(&wanted) + 2 <= room);
    let fill = if let Some(tick) = spinner {
        let (r, g, b) = REFRESH_COLOUR;
        let frame = (tick % REFRESH_CYCLE_TICKS) * REFRESH_SPINNER.len() / REFRESH_CYCLE_TICKS;
        format!("{}{} {}{colour}{}", rgb(r, g, b), REFRESH_SPINNER[frame], RST,
            "━".repeat(fill_room - 2))
    } else {
        "━".repeat(fill_room)
    };
    format!(
        "{}{}{}{}{}{}{}{}╸{}",
        colour,
        left,
        RST,
        ink(Role::Fg),
        t,
        RST,
        colour,
        fill,
        RST
    )
}

/// The pane a widget has to lay itself out in: the terminal's size, less
/// the rows core is about to put under it.
///
/// Those rows are the notices banner - see [`notices::reserve`]. A widget
/// handed a pane a row or two shorter lays itself out exactly as it would
/// on one: its body scrolls, its footer stays pinned to the bottom of what
/// it was given, and every placement it registers with `footer_at` is in
/// the frame it drew. `draw` then puts the banner on the rows below.
///
/// So call it once a frame, before laying anything out, and hand `draw`
/// the height it returned. A frame drawn at any other height is drawn
/// without the banner, never over it.
pub fn size() -> (usize, usize) {
    let (w, h) = pane_size();
    let taken = notices::reserve(w, h, counter_room(w));
    (w, h - taken)
}

/// Say this frame needs a pane `rows` tall to show everything it has, so
/// the notices banner never takes one of those rows.
///
/// Most widgets never call it: their body scrolls, so a pane a banner
/// shortens loses nothing it cannot scroll back. A widget that sizes a
/// section to the rows it was given, and leaves the section out when they
/// run short, says how tall it needs to be instead, and the banner gives
/// way - the `[!]` counter still says the notices are there. `clocks`
/// lays its world clock out of what the clock above it left over.
///
/// Call it once a frame after `size()`, with the height of everything
/// laid out that must stay on screen. Spent by the next `size()`, like
/// `typing`, so a widget that stops saying it cannot hold the banner off.
pub fn needs_rows(rows: usize) {
    notices::needs_rows(rows);
}

/// The terminal's size, or a sane pair if it will not say.
fn pane_size() -> (usize, usize) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if ok == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        (
            std::cmp::max(8, ws.ws_col as usize),
            std::cmp::max(4, ws.ws_row as usize),
        )
    } else {
        (80, 24)
    }
}

/// Write `text` to the terminal around `draw` rather than through it.
///
/// Whatever it writes is something `draw` did not, so the next frame is
/// painted whole rather than trusting rows that may now be covered.
pub fn out(text: &str) {
    forget_frame();
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(text.as_bytes());
}

pub fn flush() {
    let _ = std::io::stdout().flush();
}

/// The id Kitty uses to replace a pomodoro alert instead of stacking another.
const NOTIFICATION_ID: &str = "opscope-pomodoro";

/// Announce `body` under `title`.
///
/// A terminal advertising both title and body gets one OSC 99 notification
/// with a stable id, so the next alert replaces it. `report` is requested
/// only when the query listed it, and advertised `focus` is turned off, so
/// a click report does not also focus the pane. Other terminals get OSC 9
/// and OSC 777 bytes clocks has always sent.
pub fn notify(title: &str, body: &str) {
    let caps = capabilities();
    let kitty = caps.kitty_notifications.then_some(NotifyKitty {
        report: caps.notification_report,
        focus: caps.notification_focus,
    });
    out(&notify_bytes(title, body, kitty));
    flush();
}

/// One OSC 7501 program-status report: what this pane's program is doing.
///
/// Rex keeps the latest report per pane and turns it into a tab indicator,
/// and - depending on the user's Program Activity settings - a macOS
/// notification, a Dock badge and a sound. `done` is the one that says
/// "finished, come and look".
#[derive(Clone, Debug, PartialEq)]
pub struct Status<'a> {
    /// `idle`, `working`, `done`, `blocked`, `error`, or `clear` to drop
    /// the record.
    pub state: &'a str,
    /// A stable program name - `[A-Za-z0-9_.+-]`, at most 32.
    pub app: &'a str,
    /// 0 to 100, with `working` or `blocked`.
    pub progress: Option<u8>,
    /// A short label.
    pub title: Option<&'a str>,
    /// One line: what it is doing or what finished.
    pub msg: Option<&'a str>,
}

/// Report this pane's program status, where the terminal said it can take
/// one. Every other terminal gets nothing, so no widget branches on Rex.
pub fn program_status(status: &Status) {
    if !capabilities().program_status {
        return;
    }
    STATUS_HELD.store(status.state != "clear", Ordering::Release);
    out(&status_bytes(status));
    flush();
}

/// Whether this pane's last report left a record behind in the terminal.
///
/// Rex keeps a `done` past the exit of the program that sent it, on
/// purpose, so a widget that reported one and then quit - by `q`, by
/// Ctrl-C or by SIGTERM - would leave a finished timer on a tab with
/// nothing running in it. Every exit clears it here, in core, rather than
/// in each widget's quit arm, because the signal path never reaches one:
/// `handle_signal` calls `_exit`. An atomic because that path is a signal
/// handler, and the clear is a constant for the same reason.
static STATUS_HELD: AtomicBool = AtomicBool::new(false);
const STATUS_CLEAR: &str = "\x1b]7501;state=clear\x1b\\";

/// Drop this pane's program-status record, if it left one.
fn clear_program_status() {
    if STATUS_HELD.swap(false, Ordering::AcqRel) {
        out(STATUS_CLEAR);
        flush();
    }
}

/// The same, from a signal handler: one `write`, nothing allocated.
fn clear_program_status_signal() {
    if STATUS_HELD.swap(false, Ordering::AcqRel) {
        unsafe {
            libc::write(
                libc::STDOUT_FILENO,
                STATUS_CLEAR.as_ptr() as *const libc::c_void,
                STATUS_CLEAR.len(),
            );
        }
    }
}

/// The bytes of one report.
///
/// `msg` and `title` are base64 of their UTF-8, with every control
/// character taken out first: the terminal discards a report whole when
/// either decodes to one, and a newline in a message would cost the
/// notification rather than one character of it. Each is cut to 300
/// characters, inside the protocol's 4096-byte cap on the sequence.
pub fn status_bytes(status: &Status) -> String {
    let app: String = status
        .app
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_.+-".contains(*c))
        .take(32)
        .collect();
    let line = |text: &str| -> String {
        let clean: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(300)
            .collect();
        base64(clean.trim().as_bytes())
    };
    let mut pairs = vec![format!("state={}", status.state)];
    if !app.is_empty() {
        pairs.push(format!("app={}", app));
    }
    if let Some(progress) = status.progress {
        pairs.push(format!("progress={}", progress.min(100)));
    }
    if let Some(title) = status.title.filter(|t| !t.trim().is_empty()) {
        pairs.push(format!("title={}", line(title)));
    }
    if let Some(msg) = status.msg.filter(|m| !m.trim().is_empty()) {
        pairs.push(format!("msg={}", line(msg)));
    }
    format!("\x1b]7501;{}\x1b\\", pairs.join(":"))
}

/// Actions the query listed. `focus` is the protocol default, so listing it
/// is what makes `-focus` a value the terminal already understands.
#[derive(Clone, Copy)]
struct NotifyKitty {
    report: bool,
    focus: bool,
}

fn notify_actions(kitty: NotifyKitty) -> String {
    let mut actions = Vec::new();
    if kitty.report {
        actions.push("report");
    }
    if kitty.focus {
        actions.push("-focus");
    }
    if actions.is_empty() {
        String::new()
    } else {
        format!(":a={}", actions.join(","))
    }
}

fn notify_bytes(title: &str, body: &str, kitty: Option<NotifyKitty>) -> String {
    if let Some(kitty) = kitty {
        let title = escape_safe(title);
        let body = escape_safe(body);
        let actions = notify_actions(kitty);
        format!(
            "\x1b]99;i={NOTIFICATION_ID}{actions}:d=0;{title}\x1b\\\x1b]99;i={NOTIFICATION_ID}:p=body;{body}\x1b\\"
        )
    } else {
        let title = plain_notify(title);
        let body = plain_notify(body);
        format!("\x1b]9;{body}\x07\x1b]777;notify;{title};{body}\x07")
    }
}

/// OSC 9 and OSC 777 text. Controls would end the sequence, and a semicolon
/// is how OSC 777 splits the command, the title and the body.
fn plain_notify(text: &str) -> String {
    escape_safe(text).replace(';', "")
}

/// Payload text with the C0 and C1 controls taken out. Those bytes would
/// end the OSC or move the cursor, and a notification is plain text.
fn escape_safe(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !('\u{80}'..='\u{9f}').contains(c))
        .collect()
}

/// Largest scale in `2..=max_scale` whose block fits, or 1 when none does.
///
/// A scale-`s` run occupies `s` rows and `s * text_columns` columns. Anything
/// that does not fit is scale 1: the caller draws its ordinary text, which
/// is the only way a narrow pane cannot wrap or clip the line.
pub fn fitting_scale(text_columns: usize, width: usize, height: usize, max_scale: u8) -> u8 {
    if text_columns == 0 || width == 0 || height == 0 {
        return 1;
    }
    let max_scale = max_scale.clamp(2, 7);
    (2..=max_scale)
        .rev()
        .find(|scale| {
            let scale = *scale as usize;
            scale <= height && text_columns.saturating_mul(scale) <= width
        })
        .unwrap_or(1)
}

/// `fitting_scale` when this terminal answered the text-sizing probe, else 1.
pub fn text_scale(text_columns: usize, width: usize, height: usize, max_scale: u8) -> u8 {
    if !capabilities().text_sizing {
        return 1;
    }
    fitting_scale(text_columns, width, height, max_scale)
}

/// `text` at `scale`, or `text` unchanged at scale 1 and on a terminal that
/// has not acknowledged sizing. The block is `scale` rows tall; the caller
/// leaves the rows under it empty so drawing them does not wipe the glyph.
pub fn sized_text(text: &str, scale: u8) -> String {
    if scale <= 1 || !capabilities().text_sizing {
        return text.to_string();
    }
    sized_sequence(text, scale)
}

fn sized_sequence(text: &str, scale: u8) -> String {
    let scale = scale.clamp(2, 7);
    let payload = escape_safe(text);
    match link_marker() {
        Some(marker) => format!("{marker}\x1b]66;s={scale};{payload}\x07"),
        None => payload,
    }
}

/// Paint `rows` from the top-left.
///
/// Every row is erased before it is written, so a short row cannot leave
/// the tail of the previous frame behind it.
///
/// Only the rows that differ from the last frame are written. Most frames
/// change a row or two - a clock ticking, one bar moving - and repainting
/// every row on every frame is most of the bytes a pane sends, which is
/// what shows as flicker over SSH or with a dozen panes open. The whole
/// frame is still painted on the first draw, when the pane changes size,
/// and after anything else has had the screen. See `paint`.
///
/// The top row always ends in the version that is running, whatever the
/// widget put there. See `lines`.
pub fn draw(rows: &[String], w: usize, h: usize) {
    draw_plots(rows, w, h, &[]);
}

/// Append a section and shift its local plot coordinates with its text rows.
/// A section publishes plots only after rendering completes successfully.
pub fn append_plot_rows(
    rows: &mut Vec<String>,
    plots: &mut Vec<Plot>,
    render: impl FnOnce(&mut Vec<Plot>) -> Vec<String>,
) {
    let mut local = Vec::new();
    let body = render(&mut local);
    for mut plot in local {
        plot.y += rows.len();
        plots.push(plot);
    }
    rows.extend(body);
}

/// The widget's last frame as it built it, before any recolouring: what the
/// theme picker repaints in each theme it previews.
pub(crate) static LAST_FRAME: std::sync::Mutex<Option<(Vec<String>, Vec<Plot>)>> =
    std::sync::Mutex::new(None);

/// Draw text and structured charts together, choosing the terminal backend in core.
pub fn draw_plots(rows: &[String], w: usize, h: usize, plots: &[Plot]) {
    // A stopped tty would block this write, and this is the thread that
    // reads keys. Hold the frame; the next draw after the start character
    // paints it. `SCREEN_LOST` stays set until that draw.
    if output_held() {
        return;
    }
    // The theme is one setting for every widget. A change to it - from the
    // picker in another pane, or config.json edited by hand - is picked up
    // here, and every colour this widget built in the theme it started in
    // is drawn in the theme in force: rows and charts alike.
    if !picker::OPEN.load(Ordering::Acquire) && theme::watch() {
        forget_frame();
    }
    if !picker::OPEN.load(Ordering::Acquire) {
        *LAST_FRAME.lock().unwrap_or_else(|e| e.into_inner()) = Some((rows.to_vec(), plots.to_vec()));
    }
    let rows: Vec<String> = rows.iter().map(|r| theme::recolour(r)).collect();
    let plots: Vec<Plot> = plots.iter().cloned().map(|p| p.recoloured(&theme::recolour)).collect();
    draw_current(&rows, w, h, &plots);
}

/// [`draw_plots`] for a frame already in the theme in force: nothing is
/// recoloured. The theme picker builds its modal in the theme it previews,
/// and recolouring that as though it were in the theme the widget started
/// in maps one role onto another - GitHub Light's white `Bg` is Cobalt2's
/// white `Fg`, so the labels came out in Cobalt2's background and vanished.
/// It recolours the widget's frame itself and hands the whole lot here.
pub(crate) fn draw_current(rows: &[String], w: usize, h: usize, plots: &[Plot]) {
    if output_held() {
        return;
    }
    // What core adds: the counter on the top row and the banner under the
    // widget's frame, both as `size()` decided them for this frame. The
    // banner goes on only when the widget drew at the height `size()`
    // handed it, so it can never be laid over rows the widget thinks it has.
    let chrome = notices::chrome(w);
    let counter = top_counter(w);
    let with_banner: Vec<String>;
    let (rows, h) = match &chrome {
        Some(c) if !c.banner.is_empty() && c.h == h + c.banner.len() => {
            let mut full: Vec<String> = rows.iter().take(h).cloned().collect();
            full.resize(h, String::new());
            // Laid on after the recolour, so put into the theme here.
            full.extend(c.banner.iter().map(|row| theme::classic_now(row)));
            with_banner = full;
            (with_banner.as_slice(), c.h)
        }
        _ => (rows, h),
    };
    *COUNTER_SPOT.lock().unwrap_or_else(|e| e.into_inner()) = counter.as_ref().map(|(_, text)| {
        // After the space that leads it, from where the top row's tail starts.
        (w - top_room_with(w, Some(text)) + 1, display_width(text))
    });
    // A font change is a SIGWINCH. Read the window's pixel fields before
    // this frame is rasterised, unless a cell-size reply already won.
    terminal::apply_pending_cell_size();
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let signalled = SCREEN_LOST.swap(false, Ordering::AcqRel);
    let whole = due(&shown, Instant::now());
    let lost = signalled | whole;
    // Direct images are sent again only when the screen may really have
    // lost them. The periodic whole frame just re-places those: resending
    // every chart every few seconds is most of a dashboard's bandwidth
    // over SSH. A placeholder upload is quiet, so that same whole frame
    // sends the image again. Until it does, a static chart whose image
    // was dropped stays blank. The resend is an upload, not a heal.
    let reset = signalled || shown.as_ref().is_none_or(|s| s.w != w || s.h != h);
    let caps = capabilities();
    // Expire the probe and retired objects before images are published.
    terminal::on_frame();
    let (rows, before, after) = graphics::compose(
        rows,
        plots,
        w,
        h,
        caps.kitty_graphics,
        caps.kitty_placeholders,
        reset,
        whole && !reset,
    );
    let bytes = paint(&mut shown, &rows, w, h, lost, counter.as_ref());
    // Placeholder uploads are in `before`, so the virtual placement exists
    // before the cells that name it. Direct placements stay in `after`.
    let bytes = format!("{before}{bytes}{after}");
    let bytes = terminal::synchronized(bytes, capabilities().synchronized_updates);
    // The resize handler only sets a flag. The query goes out here, before
    // this frame's image chunks, so it cannot land inside one.
    let query = terminal::take_cell_query();
    let bytes = format!("{query}{bytes}");
    // `out` drops a failed write, which a full frame every time could
    // afford: the next one put it right. Rows that never reached the
    // terminal must not be remembered as on it, or they stay wrong until
    // the next whole frame.
    let mut stdout = std::io::stdout();
    if stdout
        .write_all(bytes.as_bytes())
        .and_then(|_| stdout.flush())
        .is_err()
    {
        if !query.is_empty() {
            terminal::restore_cell_query();
        }
        *shown = None;
    }
}

/// What `draw` last left on screen: each row exactly as it was written,
/// after `inert` and the version stamp, and the size it was written for.
///
/// Whole rows rather than cells. Comparing cells would mean taking every
/// row's colour codes apart into a grid first, which is a much larger
/// change for a small extra saving: a row that changed at all is rewritten
/// whole.
struct Shown {
    w: usize,
    h: usize,
    lines: Vec<String>,
    /// When the whole frame was last painted. See `WHOLE_EVERY`.
    whole_at: Instant,
}

/// How long a pane goes between whole frames even when nothing says it
/// needs one.
///
/// The signals and the screen handoffs catch everything this process can
/// see, but not another process writing to the same terminal - a
/// background job printing a status line, `wall`. That scrolls or covers
/// the pane with nothing to say so, and a row that does not change - the
/// title and the version among them - would never be put back. Painting
/// everything this often bounds how long that can last, at the cost of
/// one whole frame in every few seconds of them.
const WHOLE_EVERY: Duration = Duration::from_secs(5);

/// Whether the last whole frame is `WHOLE_EVERY` old at `now`.
fn due(shown: &Option<Shown>, now: Instant) -> bool {
    shown
        .as_ref()
        .is_some_and(|s| now.saturating_duration_since(s.whole_at) >= WHOLE_EVERY)
}

/// `None` until the first frame, and again whenever something other than
/// `draw` has written to the screen - `claim_screen`, `restore_screen`,
/// and a launcher taking the terminal back from a child. A stored frame
/// that no longer matches the screen would leave a stale row there for
/// good, since a row that has not changed is never sent again.
static SHOWN: std::sync::Mutex<Option<Shown>> = std::sync::Mutex::new(None);

/// Set by a signal that means the screen may no longer be what `draw`
/// left there, without the size saying so.
///
/// `SIGWINCH`: the size `draw` is handed catches most resizes, but not one
/// that comes back to the size it started from between two frames, as a
/// pane zoomed and unzoomed does, and the terminal may have reflowed or
/// cut what was on screen on the way.
///
/// `SIGCONT`: `Keyboard` leaves `ISIG` on, so Ctrl-Z stops a widget and
/// the shell writes its job message and prompt over the pane. `fg` brings
/// it back at the same size with no `SIGWINCH`, and without this the
/// shell's text would sit under every row that does not change - the
/// title and the version among them.
static SCREEN_LOST: AtomicBool = AtomicBool::new(false);

/// Ask the next frame to repaint and resend its images in full.
pub(crate) fn screen_lost() {
    SCREEN_LOST.store(true, Ordering::Release);
}
static SESSION_CHANGED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_lost_screen(sig: libc::c_int) {
    if sig == libc::SIGCONT && defer_terminal_signal(sig) {
        return;
    }
    SCREEN_LOST.store(true, Ordering::Release);
    if sig == libc::SIGWINCH {
        terminal::note_resize();
    }
    if sig == libc::SIGCONT {
        SESSION_CHANGED.store(true, Ordering::Release);
        if HAS_TERMIOS.load(Ordering::Acquire) {
            let mut raw = unsafe { SAVED_IOS };
            raw.c_lflag &= !(libc::ICANON | libc::ECHO);
            raw.c_cc[libc::VMIN] = 0;
            raw.c_cc[libc::VTIME] = 0;
            unsafe {
                libc::tcsetattr(TERM_FD.load(Ordering::Acquire), libc::TCSANOW, &raw);
                libc::write(libc::STDOUT_FILENO, MOUSE_ON.as_ptr().cast(), MOUSE_ON.len());
                libc::write(libc::STDOUT_FILENO, HIDE.as_ptr().cast(), HIDE.len());
            }
        }
    }
}

/// Make the next `draw` paint the whole frame.
fn forget_frame() {
    *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The bytes one call to `draw` writes, given what the last one left.
///
/// The whole frame when there is nothing to compare against, the size has
/// changed, or `lost` says the screen was disturbed some other way or is
/// due a whole frame anyway; otherwise each row that differs, and each row
/// a previous sized block covered that this frame does not. Both are
/// reached with a cursor move of core's own and erased from column 0
/// before they are written, exactly as `painted` does it. A frame identical
/// to the last writes nothing at all.
fn paint(
    shown: &mut Option<Shown>,
    rows: &[String],
    w: usize,
    h: usize,
    lost: bool,
    counter: Option<&(&'static str, String)>,
) -> String {
    let mut lines = lines_with(rows, w, h, counter);
    // `NO_COLOR`: every row, the counter and the version included, without
    // a colour, the tints as reverse video.
    if theme::no_color() {
        lines = lines.iter().map(|l| theme::mono(l)).collect();
    }
    let (buf, whole_at) = match shown {
        Some(last) if !lost && last.w == w && last.h == h => {
            let mut buf = String::new();
            for (i, line) in lines.iter().enumerate() {
                // A row the previous sized block covered, and this frame does
                // not, still shows that glyph — or never received the text
                // that was under it. The strings can match either way.
                let uncovered =
                    covering_row(&last.lines, i).is_some() && covering_row(&lines, i).is_none();
                if last.lines.get(i) != Some(line) || uncovered {
                    buf.push_str(&format!("\x1b[{}H", i + 1));
                    put_row(&mut buf, &lines, i);
                }
            }
            (buf, last.whole_at)
        }
        _ => (painted(&lines), Instant::now()),
    };
    *shown = Some(Shown {
        w,
        h,
        lines,
        whole_at,
    });
    buf
}

/// The grey the version is drawn in: the theme's secondary text, which is
/// what the launcher drew it in when it was first shown there.
fn version_ink() -> (u8, u8, u8) {
    theme::colour(Role::Muted)
}

/// What a title keeps for itself before the version gives way to it:
/// `╺━`, a space, a name of eight cells, a space, `╸`, and two cells of
/// rule. `╺━ OPSCOPE ╸` plus two is where the launcher stood it down.
const TITLE_KEEPS: usize = 14;

/// The version as it sits on the top row, leading space included.
fn version_tag() -> String {
    format!(" v{}", version_number())
}

/// The cells the version takes on the top row of a pane `w` wide.
///
/// All of it or none of it: half of `v0.31.0` is worse than no version at
/// all, and a build number that might be missing a digit is one nobody
/// can act on.
fn version_room(w: usize) -> usize {
    let cells = display_width(&version_tag());
    if w >= TITLE_KEEPS + cells {
        cells
    } else {
        0
    }
}

/// Where the notices counter was put on the top row by the last frame:
/// its first column and its width. A click there opens the notices screen,
/// as `!` does, so the counter is clickable in every widget without any of
/// them registering it - and from a text field, where `!` is a character.
static COUNTER_SPOT: std::sync::Mutex<Option<(usize, usize)>> = std::sync::Mutex::new(None);

/// The space before the counter, which keeps it off the title's `╸`.
const COUNTER_GAP: usize = 1;

/// The most the counter may take of a top row `w` wide before the title or
/// the version gives way: what is left after a title of [`TITLE_KEEPS`],
/// the version and the gap. `notices::hint_of` picks the widest wording
/// that fits, and its shortest, `[!] 3`, goes down regardless.
fn counter_room(w: usize) -> usize {
    w.saturating_sub(TITLE_KEEPS + display_width(&version_tag()) + COUNTER_GAP)
}

/// The counter the top row of a pane `w` wide carries this frame, if a
/// notice is outstanding - as `size()` decided it.
fn top_counter(w: usize) -> Option<(&'static str, String)> {
    notices::chrome(w)
        .and_then(|c| c.counter)
        .filter(|(_, text)| display_width(text) + COUNTER_GAP <= w)
}

/// Everything core puts on the end of the top row: the counter when there
/// is one, then the version if what the counter leaves still holds it.
/// The counter comes first because it is the one of the two the reader can
/// act on; the version stands down the way it already does on a narrow
/// pane, all of it or none.
fn top_room_with(w: usize, counter: Option<&str>) -> usize {
    let taken = counter.map_or(0, |text| display_width(text) + COUNTER_GAP);
    taken + version_room(w - taken)
}

/// The cells `title` leaves for core on a pane `w` wide this frame.
fn top_room(w: usize) -> usize {
    top_room_with(w, top_counter(w).as_ref().map(|(_, text)| text.as_str()))
}

/// The `h` rows `draw` puts on screen: each made inert, and the top one
/// stamped with the version. These are what it compares from one frame to
/// the next, so a row is only the same as last time if it would look the
/// same.
///
/// This is where the version goes on, and it goes on here rather than in
/// any widget so that no widget can leave it off, move it or restyle it.
/// A pane on an old build looks exactly like a pane on the new one, and
/// the only way to tell them apart used to be `--version` in another
/// terminal - which is no way at all when a dozen are open at once.
///
/// Two things make that hold against a widget trying:
///
/// - The top row is cut to what the version leaves and the version is
///   appended after a reset, so neither the widget's text nor its colours
///   reach those cells.
/// - Every row is made inert first. Colour escapes pass, and so does an
///   core-generated OSC 8 whose target is `https://` (and its empty closer).
///   Fitting core-generated OSC 66 is also kept. Source OSC is dropped.
///   Anything that can move the cursor or rewrite the screen -
///   a CSI that is not colour, a bare ESC sequence, every other OSC, a
///   carriage return, a backspace - is dropped. Without that, a later row
///   could carry `ESC[1;70H` and write over the version from underneath.
///
/// What this cannot stop is a widget writing to the terminal without
/// `draw` at all. `no_widget_moves_the_cursor_itself` in `check.rs` is
/// the half that watches for that.
#[cfg(test)]
fn lines(rows: &[String], w: usize, h: usize) -> Vec<String> {
    lines_with(rows, w, h, None)
}

/// `lines`, with the notices counter stamped before the version.
fn lines_with(
    rows: &[String],
    w: usize,
    h: usize,
    counter: Option<&(&'static str, String)>,
) -> Vec<String> {
    let room = top_room_with(w, counter.map(|(_, text)| text.as_str()));
    let ground = theme::background();
    (0..h)
        .map(|i| {
            let mut line = rows.get(i).map(|r| inert(r)).unwrap_or_default();
            // The title row is measured as ordinary text. A sized block
            // there would move the cursor under the version.
            if i == 0 || occupied_columns(&line) > w
                || row_scale(&line).is_some_and(|scale| i + scale as usize > h)
            {
                line = without_sizing(&line);
            }
            let line = if i == 0 {
                let line = match graphics_notice() {
                    Some(notice) => with_notice(&line, notice, w, room),
                    None => line,
                };
                stamped_with(&line, w, counter)
            } else {
                line
            };
            // A theme with its own background paints it under every cell:
            // from the start of the row, and again after every reset -
            // the widget's, and the ones the notice and the version stamp
            // put on the top row, which would otherwise drop those cells
            // back to the terminal's. A tint a widget sets still wins
            // until its reset.
            if ground.is_empty() { line } else { on_ground(&line, &ground) }
        })
        .collect()
}

/// The bytes of a whole frame, as `draw` paints it the first time.
#[cfg(test)]
fn frame(rows: &[String], w: usize, h: usize) -> String {
    painted(&lines(rows, w, h))
}

/// `line` with the theme's background `ground` under it: set at the start,
/// and set again after each reset or default-background escape the row
/// carries.
fn on_ground(line: &str, ground: &str) -> String {
    let mut out = String::with_capacity(line.len() + ground.len() * 4);
    out.push_str(ground);
    let mut rest = line;
    while let Some(at) = rest.find("\x1b[") {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = tail.find('m').map(|e| e + 1).filter(|e| tail[2..*e - 1].bytes().all(|b| b.is_ascii_digit() || b == b';' || b == b':'));
        match end {
            Some(e) => {
                let seq = &tail[..e];
                out.push_str(seq);
                if drops_background(&seq[2..seq.len() - 1]) {
                    out.push_str(ground);
                }
                rest = &tail[e..];
            }
            None => {
                out.push_str("\x1b[");
                rest = &tail[2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether an SGR with these parameters leaves the background at the
/// terminal's default: its last word on the background is a full reset or
/// `49`. The parameters are read in order, and the arguments of an extended
/// colour (`38;2;r;g;b`, `48;5;n`, ...) are skipped as a unit, so a channel
/// that happens to be `49` or `0` - Dusk's selection tint is
/// `48;2;39;42;49` - is never read as a command of its own.
fn drops_background(params: &str) -> bool {
    if params.is_empty() {
        return true;
    }
    let words: Vec<&str> = params.split(';').collect();
    let mut dropped = None;
    let mut i = 0;
    while i < words.len() {
        // A colon form (`48:2::r:g:b`) carries its arguments in one word.
        let head = words[i].split(':').next().unwrap_or("");
        let colon = words[i].contains(':');
        match head {
            "" | "0" => dropped = Some(true),
            "49" => dropped = Some(true),
            "48" => dropped = Some(false),
            _ => {}
        }
        if !colon && matches!(head, "38" | "48" | "58") {
            i += match words.get(i + 1).copied() {
                Some("2") => 5,
                Some("5") => 3,
                _ => 1,
            };
            continue;
        }
        i += 1;
    }
    dropped.unwrap_or(false)
}

/// Every one of `lines`, from home.
fn painted(lines: &[String]) -> String {
    let mut buf = String::from(HOME);
    for i in 0..lines.len() {
        put_row(&mut buf, lines, i);
        if i + 1 != lines.len() {
            buf.push_str("\r\n");
        }
    }
    buf
}

/// One row of a frame. A row covered by a sized block above it is cleared
/// around that block, not with erase-in-line from column 0: that erase
/// deletes the whole glyph.
fn put_row(buf: &mut String, lines: &[String], i: usize) {
    if let Some(origin) = covering_row(lines, i) {
        put_covered(buf, origin);
    } else {
        put_line(buf, &lines[i]);
    }
}

/// One row, written where the cursor is, which is column 0.
fn put_line(buf: &mut String, line: &str) {
    // Erase first, then write. A row that fills the pane leaves the
    // cursor on its last column waiting to wrap, and an erase-to-end
    // sent from there erases that column too: the version lost its
    // last digit that way, `v0.32.` for `v0.32.0`, and every rule lost
    // its `╸` without anyone noticing. Erasing from column 0 before the
    // row is written cannot reach anything the row puts down.
    buf.push_str(RST);
    // The erase fills with the background in force, so a themed pane is
    // painted to its right edge, past the end of the row's text.
    buf.push_str(&theme::background());
    buf.push_str(EL);
    if line.contains("\x1b]777;opscope-link;") {
        if let Some(marker) = link_marker() {
            buf.push_str(&line.replace(marker, ""));
        } else {
            buf.push_str(line);
        }
    } else {
        buf.push_str(line);
    }
    buf.push_str(RST);
}

/// The row a sized block above `i` is drawn on, when `i` is one of the
/// rows that block occupies under its first line.
fn covering_row(lines: &[String], i: usize) -> Option<&str> {
    let from = i.saturating_sub(6);
    for origin in (from..i).rev() {
        if let Some((scale, _)) = first_sized(&lines[origin]) {
            if scale > 1 && i < origin + scale as usize {
                return Some(&lines[origin]);
            }
        }
    }
    None
}

/// Clear the gaps around a sized block. Erase-in-line from column 0 would
/// delete the glyph; erase-in-line after the last covered column does not
/// touch it, and the gaps between blocks are spaces.
fn put_covered(buf: &mut String, origin: &str) {
    buf.push_str(RST);
    // As in `put_line`: the spaces and the erase take the background in
    // force, which has to be the theme's for a themed pane.
    buf.push_str(&theme::background());
    let ranges = covered_ranges(origin);
    if ranges.is_empty() {
        buf.push_str(EL);
        return;
    }
    let mut cursor = 0usize;
    for (start, end) in ranges {
        if start > cursor {
            buf.push_str(&format!("\x1b[{}G", cursor + 1));
            buf.push_str(&" ".repeat(start - cursor));
        }
        cursor = end;
    }
    buf.push_str(&format!("\x1b[{}G", cursor + 1));
    buf.push_str(EL);
}

/// Columns a drawn row occupies. Colour costs nothing. A sized block
/// occupies `scale` times the width of its text. Any other escape is
/// skipped whole, so its payload is not columns.
pub fn occupied_columns(row: &str) -> usize {
    let chars: Vec<char> = row.chars().collect();
    let mut i = 0usize;
    let mut columns = 0usize;
    while i < chars.len() {
        if chars[i] == '\x1b' {
            if let Some((end, _, width)) = sized_span(&chars, i) {
                columns += width;
                i = end;
                continue;
            }
            i = skip_escape(&chars, i);
            continue;
        }
        if chars[i] == '\t' {
            columns += 1;
        } else if !chars[i].is_control() {
            columns += display_width(&chars[i].to_string());
        }
        i += 1;
    }
    columns
}

/// Scale of the first sized span in `row`, if it has one.
pub fn row_scale(row: &str) -> Option<u8> {
    first_sized(row).map(|(scale, _)| scale)
}

fn first_sized(row: &str) -> Option<(u8, usize)> {
    let chars: Vec<char> = row.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if let Some((_, scale, width)) = sized_span(&chars, i) {
            return Some((scale, width));
        }
        i += 1;
    }
    None
}

fn covered_ranges(row: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = row.chars().collect();
    let mut i = 0usize;
    let mut column = 0usize;
    let mut ranges = Vec::new();
    while i < chars.len() {
        if chars[i] == '\x1b' {
            if let Some((end, scale, width)) = sized_span(&chars, i) {
                if scale > 1 && width > 0 {
                    ranges.push((column, column + width));
                }
                column += width;
                i = end;
                continue;
            }
            i = skip_escape(&chars, i);
            continue;
        }
        if chars[i] == '\t' {
            column += 1;
        } else if !chars[i].is_control() {
            column += display_width(&chars[i].to_string());
        }
        i += 1;
    }
    ranges
}

/// Index just after the escape that starts at `i`.
fn skip_escape(chars: &[char], i: usize) -> usize {
    if chars.get(i) != Some(&'\x1b') {
        return (i + 1).min(chars.len());
    }
    match chars.get(i + 1) {
        Some('[') => {
            let mut j = i + 2;
            while j < chars.len() && !('\x40'..='\x7e').contains(&chars[j]) {
                j += 1;
            }
            (j + 1).min(chars.len())
        }
        Some(']') | Some('P') | Some('X') | Some('^') | Some('_') => {
            let mut j = i + 2;
            while j < chars.len() {
                if chars[j] == '\x07' {
                    return j + 1;
                }
                if chars[j] == '\x1b' && chars.get(j + 1) == Some(&'\\') {
                    return (j + 2).min(chars.len());
                }
                j += 1;
            }
            chars.len()
        }
        Some(n) if ('\x20'..='\x2f').contains(n) => (i + 3).min(chars.len()),
        Some(_) => (i + 2).min(chars.len()),
        None => i + 1,
    }
}

/// OSC 66 `s=N` with a plain payload. `N` is 2..=7. Anything else is not
/// sized text and is dropped with the other strings.
fn sized_span(chars: &[char], i: usize) -> Option<(usize, u8, usize)> {
    if chars.get(i) != Some(&'\x1b') || chars.get(i + 1) != Some(&']') {
        return None;
    }
    let marker = ['6', '6', ';', 's', '='];
    if chars.get(i + 2..i + 7) != Some(&marker) {
        return None;
    }
    let scale = chars.get(i + 7)?.to_digit(10)? as u8;
    if !(2..=7).contains(&scale) || chars.get(i + 8) != Some(&';') {
        return None;
    }
    let mut j = i + 9;
    let payload_at = j;
    while j < chars.len() {
        let c = chars[j];
        if c == '\x07' {
            return span_end(chars, payload_at, j, j + 1, scale);
        }
        if c == '\x1b' && chars.get(j + 1) == Some(&'\\') {
            return span_end(chars, payload_at, j, j + 2, scale);
        }
        if c.is_control() {
            return None;
        }
        j += 1;
    }
    None
}

fn span_end(chars: &[char], from: usize, to: usize, end: usize, scale: u8) -> Option<(usize, u8, usize)> {
    let payload: String = chars[from..to].iter().collect();
    let columns = (scale as usize).saturating_mul(display_width(&payload));
    Some((end, scale, columns))
}

/// Sized spans replaced by the text they carry, for a row that must stay
/// ordinary: the title, or a block that would be wider than the pane.
fn without_sizing(row: &str) -> String {
    let chars: Vec<char> = row.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if let Some((end, _, _)) = sized_span(&chars, i) {
            // Payload starts after `ESC ] 66 ; s = N ;`.
            let payload: String = chars[i + 9..end]
                .iter()
                .copied()
                .take_while(|c| *c != '\x07' && *c != '\x1b')
                .collect();
            out.push_str(&payload);
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `row`, with every escape that is not a colour, sized text or core-owned link, and every
/// control character, taken out.
///
/// Colour is `ESC [` then digits, `;` and `:`, then `m`. OSC 8 is kept
/// only immediately after the private marker from `link()`, with an `https`
/// target, plus the empty OSC 8 that closes it. Valid OSC 66 sizing is kept
/// outside the title when its block fits the pane, with the same core marker.
/// The marker is internal and
/// removed before terminal output. A tab becomes a space rather than vanishing, since it was
/// meant as a gap; everything else - C0, DEL, and C1, which includes the
/// one-byte CSI `\u{9b}` - goes.
fn inert(row: &str) -> String {
    let mut out = String::with_capacity(row.len());
    let mut rest = row;
    let mut core_link = false;
    while !rest.is_empty() {
        if rest.as_bytes()[0] == 0x1b {
            let n = markup_len(rest).unwrap_or(1);
            let escape = &rest[..n];
            if escape.starts_with("\x1b]777;opscope-link;")
                && link_marker().is_some_and(|marker| escape == marker)
            {
                out.push_str(escape);
                core_link = true;
            } else {
                let opener = osc_body(escape)
                    .and_then(|body| body.strip_prefix("8;"))
                    .and_then(|after| after.split_once(';'))
                    .is_some_and(|(_, uri)| !uri.is_empty());
                let sized = sized_span(&escape.chars().collect::<Vec<_>>(), 0).is_some();
                if (keep_escape(escape) && (!opener || core_link)) || (sized && core_link) {
                    out.push_str(escape);
                }
                core_link = false;
            }
            rest = &rest[n..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        core_link = false;
        if ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    close_dangling_link(&out)
}

/// An inert row cut to what the version leaves of `w`, padded out to
/// exactly that, then the version.
/// The title row with the graphics notice after the title's name, in place
/// of the rule that fills the rest of the row. The name is what identifies a
/// pane, so it stays first. The notice is never cut: where it does not fit
/// whole, its short form (`Kitty unavailable`) is used, and where that does
/// not fit either, the row is left as it was.
fn with_notice(title: &str, notice: &str, w: usize, room: usize) -> String {
    let mut name_end = 0;
    let mut text = String::new();
    let mut i = 0;
    while i < title.len() {
        if title.as_bytes()[i] == 0x1b {
            i += markup_len(&title[i..]).unwrap_or(1);
            continue;
        }
        let c = title[i..].chars().next().unwrap();
        let n = c.len_utf8();
        text.push(c);
        if !matches!(c, '━' | '╸' | ' ') {
            name_end = i + n;
        }
        i += n;
    }
    let name = display_width(text.trim_end_matches(['━', '╸', ' ']));
    let keep = w.saturating_sub(room);
    let short = notice.split(';').next().unwrap_or(notice);
    match [notice, short]
        .into_iter()
        .find(|n| name + display_width(" · ") + display_width(n) <= keep)
    {
        Some(n) => format!("{}{RST} · {n}", close_dangling_link(&title[..name_end])),
        None => title.to_string(),
    }
}

#[cfg(test)]
fn stamped(row: &str, w: usize) -> String {
    stamped_with(row, w, None)
}

/// The top row cut to what core's tail leaves, then the tail: the notices
/// counter in its level's colour, and the version.
fn stamped_with(row: &str, w: usize, counter: Option<&(&'static str, String)>) -> String {
    let room = top_room_with(w, counter.map(|(_, text)| text.as_str()));
    if room == 0 {
        return row.to_string();
    }
    let keep = w - room;
    // Colour escapes cost nothing on screen; only the text is measured,
    // and measured as a whole prefix, as `clip_width` does, because some
    // glyphs are narrower together than apart.
    let mut cut = String::new();
    let mut text = String::new();
    let mut used = 0;
    let mut rest = row;
    while !rest.is_empty() {
        if rest.as_bytes()[0] == 0x1b {
            let n = markup_len(rest).unwrap_or(1);
            cut.push_str(&rest[..n]);
            rest = &rest[n..];
            continue;
        }
        let c = rest.chars().next().unwrap();
        text.push(c);
        let width = display_width(&text);
        if width > keep {
            break;
        }
        cut.push(c);
        used = width;
        rest = &rest[c.len_utf8()..];
    }
    let cut = close_dangling_link(&cut);
    let (r, g, b) = version_ink();
    let mut tail = String::new();
    let mut taken = 0;
    if let Some((colour, text)) = counter {
        // The counter's colour is Classic's, as every notice colour is.
        let colour = theme::classic_now(colour);
        tail.push_str(&format!("{}{colour}{text}{RST}", " ".repeat(COUNTER_GAP)));
        taken = display_width(text) + COUNTER_GAP;
    }
    if version_room(w - taken) > 0 {
        tail.push_str(&format!("{}{}", rgb(r, g, b), version_tag()));
    }
    format!("{cut}{RST}{}{tail}", " ".repeat(keep - used))
}

/// Hide the cursor and clear, and put it all back on the way out.
///
/// Mouse reporting is asked for here, always. It was a setting once, on by
/// default and only ever turned off by mistake, which is a way to break
/// your own pane rather than a way to make anything easier. What it costs
/// is real and small: while the terminal is reporting, a drag belongs to
/// the host rather than to the terminal's own selection, so the way to
/// copy a line out of a widget is that widget's own copy key. Every key is
/// unaffected either way - ctrl-y and ctrl-e still scroll.
pub fn setup() {
    TERMINAL_THREAD.store(unsafe { libc::pthread_self() } as usize, Ordering::Release);
    // An uncaught panic is recorded before Keyboard::drop restores the
    // screen; Drop then prints it on the restored main screen. Caught frame
    // and poller panics keep using the same recording hook.
    arm_panic_hook();
    unsafe {
        let handler = handle_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
        // Quit joins the same restore path. Flag 1 delivers Ctrl-\ as a
        // report rather than as the byte the terminal driver would turn
        // into SIGQUIT, and a default terminate would skip the pop.
        libc::signal(libc::SIGQUIT, handler);
        libc::signal(libc::SIGTSTP, handle_suspend as *const () as libc::sighandler_t);
        // `sigaction` rather than `signal`, so that `SA_RESTART` is ours to
        // ask for rather than the platform's to decide: `SIGWINCH` arrives
        // in bursts during a resize, and a write it interrupts would be a
        // row the terminal never got.
        let mut lost: libc::sigaction = std::mem::zeroed();
        lost.sa_sigaction = handle_lost_screen as *const () as libc::sighandler_t;
        lost.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut lost.sa_mask);
        libc::sigaction(libc::SIGWINCH, &lost, std::ptr::null_mut());
        libc::sigaction(libc::SIGCONT, &lost, std::ptr::null_mut());
    }
    claim_screen();
}

/// Hide the cursor, clear, and ask for mouse reports.
///
/// `setup` does this once at start. A launcher that handed the terminal to
/// a child has to do it again: `restore_screen` (and the child's own exit)
/// turn reporting off, and without this the menu comes back unable to
/// scroll.
///
/// Unconditional, and no config decides it - see `setup`. Asking for
/// reports is the only conditional that went: every teardown path still
/// turns them off, because a terminal left reporting outlives the process
/// that asked for it.
pub fn claim_screen() {
    resume_terminal_output();
    // A delivered signal runs only after the enter bytes have landed. Without
    // this hold, it could clear the shell between publishing ACTIVE and 1049h.
    let _hold = terminal::block_handled_signals();
    forget_frame();
    graphics::cleanup();
    terminal::claim_terminal();
    ALT_SCREEN_ACTIVE.store(true, Ordering::Release);
    out(&format!("{}{}{}{}{}", ALT_SCREEN_ENTER, MOUSE_ON, HIDE, CLEAR, HOME));
    flush();
}

/// The bytes every exit writes after deleting images and popping the keyboard
/// protocol. Built as a constant so the signal handler never formats,
/// allocates, or takes the stdout lock - any of which can deadlock if the
/// signal arrives while `draw` is already writing.
///
/// Mouse-off leads, because leaving it on outlives the process. Synchronized
/// updates end before the cursor is shown and SGR is reset. Clear and home are
/// the floor for a terminal that ignores the alternate screen; leaving 1049 is
/// last, restores the shell's original screen, and keeps frames out of its
/// scrollback. Ending a synchronized update and disabling reports that were
/// never enabled are both harmless, and avoid a conditional diverging between
/// normal, panic and signal exits.
const SCREEN_RESTORE: &str = concat!(
    "\x1b[?1006l",
    "\x1b[?1000l",
    // Light/dark reports (mode 2031), which outlive the process the same
    // way: the next switch would be typed at the shell.
    "\x1b[?2031l",
    "\x1b[?2026l",
    "\x1b[?25h",
    "\x1b[0m",
    "\x1b[2J",
    "\x1b[H",
    "\x1b[?1049l"
);

/// Saved cbreak settings, written by `Keyboard` and read by the handler.
///
/// The flag is published after the struct, so a handler that sees it true
/// sees a complete copy. A mutex is not an option: locking one from a
/// signal handler is how the previous version could hang instead of
/// restoring the terminal.
static TERM_FD: AtomicI32 = AtomicI32::new(-1);
static HAS_TERMIOS: AtomicBool = AtomicBool::new(false);
static mut SAVED_IOS: libc::termios = unsafe { std::mem::zeroed() };

fn remember_termios(fd: i32, ios: libc::termios) {
    unsafe {
        SAVED_IOS = ios;
    }
    TERM_FD.store(fd, Ordering::Release);
    HAS_TERMIOS.store(true, Ordering::Release);
}

fn forget_termios() {
    HAS_TERMIOS.store(false, Ordering::Release);
}

/// Restore the saved termios and the screen, using only async-signal-safe
/// calls, then `_exit`. `process::exit` runs atexit handlers and can
/// deadlock on the same stdout lock `draw` holds; Drop on `Keyboard` never
/// runs either way, so the handler has to give the shell its echo back.
fn restore_terminal_signal() {
    resume_terminal_output();
    // Do not let a second handled signal interrupt this transition either.
    // Like the keyboard cleanup guard below, this uses pthread_sigmask and no
    // allocation or lock, and restores the previous mask when it returns.
    let _hold = terminal::block_handled_signals();
    // Suspend and a signalled exit both come through here. Disarm shared
    // memory without unlinking: `shm_unlink` is not async-signal-safe, and
    // calling it here can stop the handler from restoring the terminal.
    // Resume and `Keyboard` drop collect the objects.
    shm::disarm_for_signal();
    graphics::cleanup_signal();
    terminal::cleanup_signal();
    if HAS_TERMIOS.load(Ordering::Acquire) {
        let fd = TERM_FD.load(Ordering::Acquire);
        if fd >= 0 {
            let ios = unsafe { SAVED_IOS };
            unsafe {
                libc::tcsetattr(fd, libc::TCSANOW, &ios);
            }
        }
    }
    if ALT_SCREEN_ACTIVE.load(Ordering::Acquire) {
        unsafe {
            libc::write(
                libc::STDOUT_FILENO,
                SCREEN_RESTORE.as_ptr() as *const libc::c_void,
                SCREEN_RESTORE.len(),
            );
        }
        // Only a completed restore counts as inactive. The signal hold above
        // means no second handler can skip the write in between.
        ALT_SCREEN_ACTIVE.store(false, Ordering::Release);
    }
}

extern "C" fn handle_signal(sig: libc::c_int) {
    if defer_terminal_signal(sig) {
        return;
    }
    // Exit only, not suspend: a pane stopped with Ctrl-Z is still there.
    clear_program_status_signal();
    restore_terminal_signal();
    unsafe { libc::_exit(128 + sig); }
}

extern "C" fn handle_suspend(sig: libc::c_int) {
    if defer_terminal_signal(sig) {
        return;
    }
    restore_terminal_signal();
    // SIGSTOP needs no disposition changes and SIGCONT restores cbreak above.
    unsafe { libc::kill(libc::getpid(), libc::SIGSTOP); }
}

/// Put the terminal back the way it was found.
pub fn restore_screen() {
    resume_terminal_output();
    // Publish inactive only after the restore has been written and flushed.
    // Otherwise a fatal signal in that window would skip its own last write.
    let _hold = terminal::block_handled_signals();
    clear_program_status();
    forget_frame();
    graphics::cleanup();
    terminal::release_terminal();
    terminal::cleanup_signal();
    let restore = ALT_SCREEN_ACTIVE.load(Ordering::Acquire);
    if restore {
        out(SCREEN_RESTORE);
    }
    flush();
    if restore {
        ALT_SCREEN_ACTIVE.store(false, Ordering::Release);
    }
}

/// Fit hint groups onto as few lines as possible without splitting one.
///
/// A hint that gets cut in half teaches a key that does not exist, so the
/// line wraps instead of truncating - the rule the whole repo follows.
///
/// A thin call onto `pack_hints_placed`, which does the packing and also
/// records where each hint landed. Every widget that draws a footer calls
/// this one - fifteen call sites - and its signature is not going to change
/// under them; a widget that wants its footer clickable asks for the placed
/// form instead. Written this way round rather than as two packers so the
/// two cannot drift: a footer that is clickable in the wrong places would
/// be worse than one that is not clickable at all.
pub fn pack_hints(hints: &[Vec<(&str, String)>], width: usize, sep: &str) -> Vec<String> {
    pack_hints_placed(hints, width, sep).lines
}

/// The four glyphs the control standard leans on, and the keys they mean.
///
/// The same table `check.rs` reads footers with, for the same reason: a
/// hint that names its key as an arrow is naming a key, and a reader that
/// only understood brackets would call half of these footers keyless.
const HINT_GLYPHS: &[(char, &str)] = &[
    ('\u{21b5}', "enter"), // ↵
    ('\u{2192}', "right"), // →
    ('\u{2190}', "left"),  // ←
    ('\u{2191}', "up"),    // ↑
    ('\u{2193}', "down"),  // ↓
];

/// Where one hint landed in a packed footer, and the key it names.
///
/// Columns are terminal cells from the start of the footer line, not
/// bytes: a hint drawn after `↑↓ select` starts ten columns along, and the
/// `↑↓` is two of them rather than six.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintSpot {
    /// What a click here should arrive as, in the names `poll` already
    /// returns - `"q"`, `"enter"`, `"left"`.
    pub key: String,
    /// Which packed line it is on, counting from zero.
    pub line: usize,
    /// Its first column within that line, counting from zero.
    pub col: usize,
    /// How many columns it occupies, not counting the separator after it.
    pub width: usize,
}

/// A packed footer that remembers where its hints went.
#[derive(Debug, Clone, Default)]
pub struct Footer {
    /// Exactly what `pack_hints` returns for the same arguments.
    pub lines: Vec<String>,
    /// One entry per hint that names exactly one key. A hint naming two -
    /// `↑↓ select` - or none is drawn like any other and has no entry,
    /// because there is no honest answer to which key clicking it sent.
    pub spots: Vec<HintSpot>,
}

/// The one key a hint teaches, or nothing when it does not teach exactly one.
///
/// Two forms count first: a single character in brackets, and one of the
/// arrow-and-return glyphs. Both are unambiguous about which characters are
/// the key, which is what a click needs.
///
/// `[±]25` is the case that proves that rule. One glyph standing for two
/// arms, `+` and `-`, so a click on it has no single answer and gets none.
///
/// A hint that names its key neither way falls back to its **leading
/// token**, when that token is a key with a name - `ctrl-u clear`,
/// `esc done`, `tab to add another`. This is not the loose reading
/// `check.rs` does, which takes any single letter anywhere inside a footer:
/// there, a whole footer is one string and the key could be anywhere in it,
/// so recovering it means guessing. Here each hint arrives on its own and
/// this tree writes the key first, every time, so the first token is the
/// key or the hint has none. Nothing else in the sentence is read, which is
/// what keeps `clear` and `done` from becoming keys.
///
/// Only as a fallback, and that ordering matters: `esc / [,] back` names
/// two keys for one action, and counting both would make it ambiguous and
/// take away a spot it already had. The bracket wins, the synonym is
/// ignored, and the hint stays clickable.
fn hint_key(plain: &str) -> Option<String> {
    let chars: Vec<char> = plain.chars().collect();
    // Every key the hint could be taken to name, in the order they appear.
    // Collected rather than counted so that one entry meaning no key - the
    // `±` case - is told apart from no entries at all.
    let mut named: Vec<Option<String>> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        // `[q]uit`, and `[↵] open` which means the same as a bare ↵.
        // The same four rules `check.rs` separates a hint from a string
        // that merely contains brackets with, because the two readers have
        // to agree about what a footer teaches: exactly one character
        // between the brackets kills `[::1]` and `[[bin]]`, that character
        // not being `{` kills the placeholder `[{}]`, an alphanumeric
        // before the `[` kills `args[0]`, and a `.`, `(` or `[` after the
        // `]` kills `][0].as_str()`.
        let bracketed = chars[i] == '['
            && chars.get(i + 2) == Some(&']')
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
            && chars
                .get(i + 3)
                .is_none_or(|c| *c != '.' && *c != '(' && *c != '[');
        if bracketed {
            let glyph = chars[i + 1];
            let key = match HINT_GLYPHS.iter().find(|(g, _)| *g == glyph) {
                Some((_, name)) => Some((*name).to_string()),
                None if glyph == '{' || glyph == '\u{b1}' => None,
                None => Some(glyph.to_string()),
            };
            named.push(key);
            i += 3;
            continue;
        }
        if let Some((_, name)) = HINT_GLYPHS.iter().find(|(g, _)| *g == chars[i]) {
            named.push(Some((*name).to_string()));
        }
        i += 1;
    }
    if let [one] = named.as_slice() {
        return one.clone();
    }
    if !named.is_empty() {
        // More than one bracketed key or glyph: genuinely ambiguous, and
        // the leading token cannot break the tie.
        return None;
    }
    // The keys that have names rather than characters, as `poll` returns
    // them. `ctrl-` plus one letter covers the editing keys a text field
    // binds without listing each.
    const NAMED: &[&str] = &[
        "esc", "tab", "enter", "backspace", "pgup", "pgdn", "home", "end",
    ];
    let first = plain.split_whitespace().next()?;
    // A named key in brackets is the same key: `[ctrl-k]cmds`, `[esc] back`.
    // The bracket closes the name, so the word fused onto it is not read.
    let first = match first.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((inside, _)) => inside,
        None => first,
    };
    let lowered = first.to_lowercase();
    let known = NAMED.contains(&lowered.as_str())
        || (lowered.strip_prefix("ctrl-")).is_some_and(|rest| {
            rest.chars().count() == 1 && rest.chars().all(|c| c.is_ascii_alphabetic())
        });
    known.then_some(lowered)
}

/// Pack a footer and record where every hint landed.
///
/// The lines are the ones `pack_hints` draws - same wrapping, same
/// separator, same refusal to split a hint - and the spots are what turns
/// a click into a key. Hand the result to `Keyboard::footer_at` and every
/// hint that names one key becomes clickable at once, including hints
/// added to the footer later: the widget registers the footer, not the
/// hints, so there is nothing per-hint to forget.
pub fn pack_hints_placed(hints: &[Vec<(&str, String)>], width: usize, sep: &str) -> Footer {
    let mut lines: Vec<String> = Vec::new();
    let mut spots: Vec<HintSpot> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut used = 0usize;
    for hint in hints {
        // Summed per piece rather than measured on the joined string,
        // which is what the widths have always been: the two differ where
        // a piece ends mid-grapheme, and the footers are built to the
        // first.
        let plain: usize = hint.iter().map(|(_, t)| display_width(t)).sum();
        let extra = if current.is_empty() {
            plain
        } else {
            plain + display_width(sep)
        };
        if !current.is_empty() && used + extra > width {
            lines.push(current.join(sep));
            current = Vec::new();
            used = 0;
        }
        let piece: String = hint
            .iter()
            .map(|(c, t)| format!("{}{}", c, t))
            .collect::<Vec<_>>()
            .join("");
        let col = if current.is_empty() {
            0
        } else {
            used + display_width(sep)
        };
        let text: String = hint.iter().map(|(_, t)| t.as_str()).collect();
        if let Some(key) = hint_key(&text) {
            spots.push(HintSpot {
                key,
                line: lines.len(),
                col,
                width: plain,
            });
        }
        used = col + plain;
        current.push(piece);
    }
    if !current.is_empty() {
        lines.push(current.join(sep));
    }
    Footer { lines, spots }
}

/// One tab of a strip: the title, an optional one-cell state marker in its
/// own colour, and an optional badge (e.g. a count) drawn dim after the marker.
pub struct Tab {
    pub title: String,
    pub marker: Option<(String, &'static str)>, // (colour, one display cell)
    pub badge: Option<String>,
}

/// Draws the strip; `open` is the full colour for the open tab (the caller
/// composes tint+accent), `closed` the colour for the others, `dim` the
/// badge colour. Returns the lines and, per column of each tab's title,
/// `(line, col, tab index)` for clicks.
///
/// The placements come back with the row because this is where the widths
/// are known - a tab is its title plus the two brackets, and working the
/// layout out again at the click would be a second copy that drifts the
/// first time a tab changed shape. One entry per column rather than a
/// range, the same idiom the row placements use along the other axis: an
/// exact match then says a click landed on a tab rather than in the gap
/// beside it.
///
/// Brackets as well as the tint mark the open tab: which tab is open must
/// not depend on a background colour surviving. Both forms are the title
/// plus two columns - `[TITLE]` and ` TITLE ` - which is what lets the
/// brackets mark it without the strip shifting under them.
///
/// A tab is never split across lines, for the reason `pack_hints` never
/// splits a key hint: half a name teaches a tab that does not exist. It
/// goes to the next line whole, or - where a single tab is wider than the
/// pane - it stays on a line of its own and `seg` clips it, which is the
/// safe end of it. The marker and badge are inside the fit check for the
/// same reason: leaving the marker out let `seg` clip a `·` and a marked
/// tab read as an unmarked one. A badge that still does not fit on a line
/// of its own is left off: `seg` would clip `100` down to `1`, and a
/// shorter count is a different count. The gap after the badge is not part
/// of that fit: clipping the gap leaves the count whole, and requiring the
/// gap dropped a one-cell count the line could hold.
pub fn tab_strip(
    active: usize,
    tabs: &[Tab],
    w: usize,
    open: &str,
    closed: &str,
    dim: &str,
) -> (Vec<String>, Vec<(usize, usize, usize)>) {
    let mut lines: Vec<String> = Vec::new();
    let mut placed: Vec<(usize, usize, usize)> = Vec::new();
    let mut parts: Vec<(String, String)> = vec![(RST.to_string(), " ".into())];
    let mut at = 1usize;
    let flush = |parts: &mut Vec<(String, String)>, lines: &mut Vec<String>| {
        let refs: Vec<(&str, String)> = parts.iter().map(|(c, t)| (c.as_str(), t.clone())).collect();
        lines.push(seg(&refs, w.saturating_sub(1)));
        *parts = vec![(RST.to_string(), " ".into())];
    };
    for (i, tab) in tabs.iter().enumerate() {
        let wide = display_width(&tab.title) + 2;
        let room = w.saturating_sub(1);
        let mut badge_len = tab.badge.as_deref().map(display_width).unwrap_or(0);
        if at > 1 && at + wide + 1 + badge_len + 1 > room {
            flush(&mut parts, &mut lines);
            at = 1;
        }
        // The badge's own cells have to fit. The gap after it may be clipped;
        // a clipped count would not.
        let show_badge = badge_len > 0 && at + wide + 1 + badge_len <= room;
        if !show_badge {
            badge_len = 0;
        }
        let here = i == active;
        parts.push((
            if here { open.to_string() } else { closed.to_string() },
            if here {
                format!("[{}]", tab.title)
            } else {
                format!(" {} ", tab.title)
            },
        ));
        placed.extend((at..at + wide).map(|col| (lines.len(), col, i)));
        at += wide + 1 + badge_len + 1;
        parts.push(match &tab.marker {
            Some((colour, cell)) => (colour.clone(), (*cell).to_string()),
            None => (RST.to_string(), " ".into()),
        });
        if show_badge {
            if let Some(badge) = &tab.badge {
                parts.push((dim.to_string(), badge.clone()));
            }
        }
        parts.push((RST.to_string(), " ".into()));
    }
    flush(&mut parts, &mut lines);
    (lines, placed)
}

/// Where a tab cursor lands after moving `by` tabs among `count`.
///
/// rem_euclid rather than %, because the left key drives this negative
/// and Rust's % keeps the sign where Python's does not. Named rather than
/// inlined so a test can reach the arithmetic the loop actually runs.
pub fn step_tab(at: i64, by: i64, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    (at + by).rem_euclid(count as i64) as usize
}

/// The frame cell a click key names, or nothing if the key is not one.
///
/// Zero-based and in the widget's own coordinates: `(0, 0)` is the first
/// cell of `rows[0]` as handed to `draw`. The terminal counts rows and
/// columns from one and the subtraction is done here, once, rather than in
/// every widget that ever hit-tests a click.
///
/// A click arrives as a key because that is the whole shape of mouse
/// support here - the mouse is a second route to something a key already
/// does, never a capability of its own. It is deliberately more than one
/// character long: every place in this tree that types an unrecognised key
/// into a filter or a text field guards on `chars().count() == 1` first,
/// so a click cannot be typed into a search box by a widget that has not
/// heard of it.
pub fn click_at(key: &str) -> Option<(usize, usize)> {
    let rest = key.strip_prefix("click:")?;
    let (col, row) = rest.split_once(',')?;
    Some((col.parse().ok()?, row.parse().ok()?))
}

/// Which item is drawn on frame row `y`, for a body that is not a plain list.
///
/// `row_at` answers a list whose items are one row each, laid end to end -
/// the launcher's. Most widgets here are not that: charts, section
/// headings, blank spacers and multi-line rows all sit between the items,
/// so the nth row of the frame is not the nth item.
///
/// The bookkeeping is already half done in every one of them. A widget
/// records where its cursor landed so `follow` can chase it -
/// `cursor = Some(rows.len())` while the body is being built - and
/// recording every item the same way costs one `push` in a loop that is
/// already running. An item drawn across several rows pushes one entry per
/// row it occupies; matching is exact rather than nearest, so a click below
/// the last item selects nothing instead of selecting the last item.
///
/// `head` is how many rows stay pinned above the window - the title - and
/// `scroll` is where the window starts in what is left. Rows above the
/// head are the pinned ones and belong to no item.
pub fn item_at(y: usize, head: usize, scroll: usize, placed: &[(usize, usize)]) -> Option<usize> {
    if y < head {
        return None;
    }
    // The window shows `rest[scroll..]` starting at frame row `head`, and
    // `rest` starts at body row `head` - so the two heads cancel and a
    // frame row is its body row minus the scroll.
    let body = y + scroll;
    placed
        .iter()
        .find(|(row, _)| *row == body)
        .map(|(_, item)| *item)
}

/// Resolve a frame's row clicks, before its keys are matched.
///
/// A click on a row the cursor is not on moves the cursor there. A click on
/// the row it is already on becomes `enter` - the key that opens whatever is
/// selected, and the one the footer already names. So the gesture is two
/// routes to two keys rather than one new capability, and it is the widget's
/// own `enter` arm that does the opening. That is the point of rewriting the
/// key rather than acting here: this cannot drift from what the keyboard
/// does, because it *is* what the keyboard does.
///
/// Why this and not a double-click. The terminal never says how many times
/// somebody clicked - an SGR report carries a button and a cell and nothing
/// else - so recognising a double-click means holding the last press's cell
/// and timestamp and inventing a threshold, which is state on the input path
/// and a tunable nobody can see. And the affordance here is better: the
/// selected row is tinted, so a reader can see that the next click will open
/// it. A double-click shows nothing before it fires.
///
/// `off_list` says what a click that lands on no row becomes, and it is a
/// decision each widget makes rather than a default. `Some("esc")` suits a
/// widget whose selection can be empty and whose footer says so - `latency`
/// hints `[esc] clear focus`, so clicking away from the host list is a
/// second route to a key that is already named. `None` everywhere else,
/// because in most widgets `esc` closes a detail screen or clears a filter,
/// and a click on a chart that shut the screen would be a capability nobody
/// asked for.
///
/// Every key that is not a click is left alone. A click that only moved the
/// cursor is replaced with an empty key: nothing in this tree matches one -
/// every arm that takes an arbitrary key guards on `chars().count() == 1`
/// first - and it keeps the rewrite in one place rather than leaving a click
/// for a catch-all to find again.
///
/// Returns where the cursor should go, or `None` if no click moved it.
pub fn rows_clicked(
    keys: &mut [String],
    at: Option<usize>,
    head: usize,
    scroll: usize,
    placed: &[(usize, usize)],
    off_list: Option<&str>,
) -> Option<usize> {
    let mut moved = None;
    for key in keys.iter_mut() {
        let Some((_, y)) = click_at(key) else { continue };
        let Some(row) = item_at(y, head, scroll, placed) else {
            if let Some(name) = off_list {
                *key = name.to_string();
            }
            continue;
        };
        // The cursor as it stands *now*, so two clicks in one poll read the
        // way two clicks always do: the first moves, the second opens.
        if moved.or(at) == Some(row) {
            *key = "enter".to_string();
        } else {
            moved = Some(row);
            key.clear();
        }
    }
    moved
}


/// Where settings are looked for, in order of preference.
///
/// The Python's third place is "beside the script", which a compiled
/// binary does not have: its own directory is target/release, where nobody
/// would put a config. The working directory stands in for it, since that
/// is the project directory when a widget is started from a pane, and the
/// executable's own directory is kept last for a binary shipped with one
/// beside it.
/// What this project was called before it was opscope.
///
/// Assembled from pieces rather than written out, because these two are the
/// only strings in the tree that a rename of the old name must NOT touch -
/// and the first pass of that rename replaced them both, which is precisely
/// how somebody's tokens quietly stop being found. A test drives both
/// paths; this is the belt to its braces.
const LEGACY_DIR: &str = concat!("terminal", "-", "toys");
const LEGACY_ENV: &str = concat!("TERMINAL", "_", "TOYS", "_CONFIG");

pub fn config_paths() -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    // OPSCOPE_CONFIG first, then the name this project used before it was
    // called opscope. Both are kept, and the old one is not deprecated on
    // a timer: a widget that silently stops finding its settings shows an
    // empty pane, which is indistinguishable from a source with no data -
    // the exact failure this codebase spends most of its checks avoiding.
    // Costing two getenv calls to never do that is a good trade.
    for var in ["OPSCOPE_CONFIG", LEGACY_ENV] {
        if let Ok(env) = std::env::var(var) {
            if !env.is_empty() {
                found.push(std::path::PathBuf::from(env));
            }
        }
    }
    let xdg = std::env::var("XDG_CONFIG_HOME").ok().filter(|s| !s.is_empty());
    let home = std::env::var("HOME").unwrap_or_default();
    let base = std::path::PathBuf::from(xdg.unwrap_or(format!("{}/.config", home)));
    // Same again for the config directory. New name wins where both exist,
    // so moving the file is how you migrate and nothing has to be deleted.
    found.push(base.join("opscope/config.json"));
    found.push(base.join(format!("{}/config.json", LEGACY_DIR)));
    if let Ok(cwd) = std::env::current_dir() {
        found.push(cwd.join("config.json"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            found.push(dir.join("config.json"));
        }
    }
    found
}

/// One section of the config file, or an empty object.
///
/// The first readable file wins, and a malformed one falls back to the
/// defaults rather than stopping a running panel - a widget on a wall
/// should not vanish because a comma went missing in a file it shares.
pub fn load_config(section: &str) -> serde_json::Value {
    // The file's permissions are the same fact in every pane, so it is
    // raised here, once, as a Core notice - not glued onto a widget's fetch
    // error, where it made a working pane read as a failing one.
    notices::raise_config_permissions();
    for path in config_paths() {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let parsed: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(found) = parsed.get(section) {
            return found.clone();
        }
        return serde_json::json!({});
    }
    serde_json::json!({})
}

/// The file `load_config` would actually read: the first path that exists
/// and parses. `None` when nothing does, so a writer can create the
/// preferred location rather than guessing — writing anywhere else is a
/// silent no-op, because the next `load_config` will not look there.
pub fn resolved_config_path() -> Option<std::path::PathBuf> {
    first_readable_config(&config_paths())
}

/// The same rule as `load_config`, pointed at an explicit list so a test
/// can feed it files without touching `OPSCOPE_CONFIG` and racing every
/// other test that reads `config_paths`.
pub fn first_readable_config(paths: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    for path in paths {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        if serde_json::from_str::<serde_json::Value>(&text).is_ok() {
            return Some(path.clone());
        }
    }
    None
}

/// Where a new config should be created when nothing yet parses.
///
/// The first entry of `config_paths` is the highest-priority location, so
/// a file created there is the one the next `load_config` will read.
pub fn default_config_path() -> std::path::PathBuf {
    config_paths()
        .into_iter()
        .next()
        .expect("config_paths is never empty")
}

/// A setting, or the default when it is absent or the wrong shape.
pub fn cfg_f64(cfg: &serde_json::Value, key: &str, fallback: f64) -> f64 {
    cfg.get(key).and_then(|v| v.as_f64()).unwrap_or(fallback)
}

/// A wait that `Duration::from_secs_f64` will accept.
///
/// A missing or malformed setting falls back. A value that is finite and
/// positive is kept. Anything else - negative, NaN, infinite - used to
/// panic the poller after the first read, which froze the pane on its
/// initial data with no error, the same silence a dead thread leaves.
pub fn poll_secs(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else if fallback.is_finite() && fallback > 0.0 {
        fallback
    } else {
        1.0
    }
}

pub fn cfg_usize(cfg: &serde_json::Value, key: &str, fallback: usize) -> usize {
    cfg.get(key)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(fallback)
}

pub fn cfg_str(cfg: &serde_json::Value, key: &str, fallback: &str) -> String {
    cfg.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(fallback)
        .to_string()
}

/// A list of settings, or the default when nobody has given one.
///
/// A list that is there and empty is an answer, not the absence of one, and
/// it is the one case the earlier version got wrong: it read `[]` as "unset"
/// and handed back the fallback, so `"hosts": []` had latency pinging two
/// addresses the config had just said it did not want. Absent means nobody
/// has said what they want and a default is a kindness; present means they
/// have, and substituting a list of our own is the widget talking about
/// something it was not asked about.
///
/// Anything that is not an array at all - a string where a list belongs -
/// is not an answer either, so it falls back with the absent case.
pub fn cfg_strings(cfg: &serde_json::Value, key: &str, fallback: &[&str]) -> Vec<String> {
    match cfg.get(key).and_then(|v| v.as_array()) {
        Some(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect(),
        None => fallback.iter().map(|s| s.to_string()).collect(),
    }
}

/// Ask the terminal to put `text` on the system clipboard, via OSC 52.
///
/// The terminal emulator performs the copy, so this reaches the machine you
/// are sitting at even when the program runs on a remote host over SSH.
/// Multiplexers must be willing to forward it. Returns false when stdout is
/// not a terminal, so callers can fall back to showing the text instead.
pub fn clipboard(text: &str) -> bool {
    if unsafe { libc::isatty(1) } == 0 {
        return false;
    }
    out(&format!("\x1b]52;c;{}\x07", base64(text.as_bytes())));
    flush();
    true
}

/// Standard base64, because OSC 52 carries its payload that way.
fn base64(data: &[u8]) -> String {
    const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut block = [0u8; 3];
        block[..chunk.len()].copy_from_slice(chunk);
        let packed = u32::from(block[0]) << 16 | u32::from(block[1]) << 8 | u32::from(block[2]);
        for i in 0..4 {
            // Each output character is six bits; the ones past the end of a
            // short chunk are padding rather than zeroes.
            if i <= chunk.len() {
                out.push(SET[(packed >> (18 - 6 * i) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Green through amber to red.
///
/// Used wherever a fraction is a temperature - CPU, memory, how close a
/// number is to a limit - so the same load reads the same colour whichever
/// widget is showing it. High means bad: that is the contract, and a
/// fraction where high means *good* belongs in [`health`] instead.
///
/// Its hot end is unreadable on a tinted row, which is what [`heat_on`] is
/// for. Anything drawn through a composed tint - selected, blocked,
/// finished - calls that instead. A fraction where high is good belongs
/// on [`health`] / [`health_on`].
pub fn heat(frac: f64) -> String {
    let (r, g, b) = theme::heat_colour(frac, false);
    rgb(r, g, b)
}

/// [`heat`] with its hot end lifted far enough to be read on a tinted row.
///
/// `heat`'s hot stop is `rgb(255, 40, 30)`, which measures 3.18 against the
/// selected-row tint `bg(38, 56, 76)` - well under the AA 4.5 CLAUDE.md
/// asks for, with the failing band running from about `frac` 0.81 upward.
/// Nothing saw it for as long as the ramp has existed, because `check.rs`
/// measures the colours a palette *declares* and a ramp computed at run
/// time declares none. The two tints herdr-panes keeps for a blocked and a
/// finished pane failed too, at 4.35 and 3.85.
///
/// Only the hot half moves, and only when `tinted`: green runs 240 down to
/// 130 instead of down to 40. The worst step of the lifted ramp then
/// measures 4.83 on the selection tint, 6.60 and 5.85 on the other two.
/// The cool half is left alone because green is 255 across all of it and it
/// already clears every tint here.
///
/// **Green is the lift because green is the only lever.** Red is already
/// 255 at the hot end, and blue carries a weight of 0.0722 in the relative
/// luminance sum against green's 0.7152 - pushing blue from 26 to 120, all
/// the way to pink, buys about two units of green and costs the ramp its
/// saturation for nothing. So the price is paid in hue: the lifted hot end
/// is a strong orange rather than a red. The alternative was a red that
/// cannot be read, on the one row the reader is looking at.
///
/// `heat_on(frac, false)` is `heat` itself rather than a copy of its
/// arithmetic, so the ramp everyone recognises cannot drift from this one.
pub fn heat_on(frac: f64, tinted: bool) -> String {
    let (r, g, b) = theme::heat_colour(frac, tinted);
    rgb(r, g, b)
}

/// The same ramp as [`heat`], for a fraction where **high is good**.
///
/// A success rate, a pass rate, a share merged, a share completed: the
/// healthy end of those is 100%, which is the opposite of a temperature.
/// The fraction is subtracted from one before it reaches `heat`, so a high
/// rate draws green and a low one draws red, and the two kinds of number
/// still share one ramp - the reason `heat` lives in core at all.
///
/// **The subtraction is the point, not a slip.** Delete it and the scale
/// runs backwards end to end: a board that merged 97% of its pull requests
/// draws bright red while one that dropped 95% of them draws green, which
/// is exactly the bug this was written to fix. `health(0.5)` and
/// `heat(0.5)` are the same yellow, so the midpoint gives nothing away and
/// only the ends say which way round it is.
pub fn health(frac: f64) -> String {
    heat(1.0 - frac.clamp(0.0, 1.0))
}

/// [`health`] on a tinted row - still inverted, and lifted by [`heat_on`].
///
/// The subtraction is why the unreadable end matters more here than it does
/// for a temperature. `heat` sends a *high* load to the hot stop, which is
/// a machine already in trouble; `health` sends a *low* rate there, so the
/// steps that cannot be read on a selected row are a struggling account and
/// a cycle that has finished almost nothing - the two readings someone
/// selects a row in order to read.
pub fn health_on(frac: f64, tinted: bool) -> String {
    heat_on(1.0 - frac.clamp(0.0, 1.0), tinted)
}

/// The clause every "set this config key" message ends with.
///
/// The settings screen is one keypress away and already knows which file is
/// in force. Sending the reader to hand-edit a JSON file is the thing this
/// exists to stop, and building the words here is what keeps them the same
/// in every widget.
pub const SET_IN_SETTINGS: &str = "press `,` to set it here";

/// A missing-config line, always ending with [`SET_IN_SETTINGS`].
pub fn missing_config(said: &str) -> String {
    format!("{} — {SET_IN_SETTINGS}", said.trim_end())
}

/// Error lines, wrapped so the instruction is not the half `seg` clips off.
///
/// Continuation lines sit under the `!` rather than under the first word.
pub fn error_rows(colour: &str, said: &str, w: usize) -> Vec<String> {
    let width = w.saturating_sub(1).max(1);
    let budget = width.saturating_sub(3).max(1);
    wrap_words(said, budget)
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 { " ! " } else { "   " };
            seg(&[(colour, format!("{lead}{line}"))], width)
        })
        .collect()
}

/// What the pane says about the filters it is applying, or `None`.
///
/// One wording for every widget that filters, because these panes sit side
/// by side: `302 of 685 shown · failed only · /auth`. The count says it is a
/// subset and each active filter is named, in the order the widget lists
/// them. `None` when nothing is filtered — a pane that announces "no
/// filters" is noise, and the widget keeps its own unfiltered count line.
///
/// No leading space: the caller adds the lead its other rows use, and hands
/// the result to [`seg`], which clips. The filters come last so that the
/// half a narrow pane cuts is the least load-bearing half.
///
/// With nothing on the board at all the count is dropped and the filters
/// are named on their own: `0 of 0 shown` describes no subset and reads,
/// on a pane still fetching, as a figure about something.
pub fn filter_row(shown: usize, of: usize, filters: &[String]) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    if of == 0 {
        return Some(filters.join(" · "));
    }
    Some(format!("{} of {} shown · {}", shown, of, filters.join(" · ")))
}

/// What a board a filter emptied says, or `None` when no filter emptied it.
///
/// The founding hazard: a section that is not drawn looks exactly like a
/// section with nothing in it, and an empty list under an unstated filter is
/// the same reading — *there is nothing* against *you cannot see whether
/// there is*. So the count of what the filter is holding back comes before
/// the filters themselves, and a source that is genuinely empty (`of == 0`)
/// gets `None`: the filter did not empty that, and the widget's own wording
/// for an empty source is the honest one.
pub fn filtered_to_nothing(of: usize, filters: &[String]) -> Option<String> {
    (!filters.is_empty() && of > 0).then(|| {
        format!(
            "nothing matches · all {} hidden by the filter · {}",
            of,
            filters.join(" · ")
        )
    })
}

/// Draw the reason a widget cannot run, and hold until q.
///
/// Exiting with a message loses it: a widget lives in a pane that is not
/// being watched at the moment it starts, and a line printed to a shell
/// that then sits at a prompt is indistinguishable from the widget never
/// having been launched. This stays on screen until somebody reads it.
///
/// `needed` is formatted as `needs ss, ping`. For a reason that is not a
/// missing tool — `unsupported()` when this kernel has no source — use
/// `cannot_start_because`.
pub fn cannot_start(name: &str, needed: &[String], why: &[&str], install: &str) {
    cannot_start_because(name, &format!("needs {}", needed.join(", ")), why, install);
}

/// The same persistent missing-tool screen, with the owning widget's
/// settings reachable even though its normal UI could not start.
pub fn cannot_start_with_settings(
    name: &str,
    needed: &[String],
    why: &[&str],
    install: &str,
    settings: SettingsSpec,
) {
    cannot_start_inner(
        name,
        &format!("needs {}", needed.join(", ")),
        why,
        install,
        Some(settings),
    );
}

/// Same screen as `cannot_start`, with the reason already worded.
///
/// Every widget that cannot run on this kernel passes `unsupported()`, so
/// the sentence on screen is the same one.
pub fn cannot_start_because(name: &str, reason: &str, why: &[&str], install: &str) {
    cannot_start_inner(name, reason, why, install, None);
}

/// Check the calling widget's owned dependency declaration before it starts.
///
/// Required tools block on the same persistent screen as every other startup
/// failure. A missing recommended tool never blocks - losing an enhancement
/// must not make a useful widget unavailable - but it is not dropped either:
/// each one is raised as an Info notice, so the pane says what it is doing
/// without and `opscope doctor` is one key away from being mentioned.
pub fn dependencies_available(
    name: &str,
    source: &str,
    settings: Option<SettingsSpec>,
) -> bool {
    let dependencies = match parse_dependencies(source) {
        Ok(dependencies) => dependencies,
        Err(error) => {
            let message = format!("dependencies.json is invalid: {error}");
            cannot_start_inner(
                name,
                "has an invalid dependency declaration",
                &[&message],
                "",
                settings,
            );
            return false;
        }
    };
    let host = Host::detect();
    raise_missing_recommended(&dependencies, &host);
    let missing = unsatisfied_required(&dependencies, host.platform);
    if missing.is_empty() {
        return true;
    }

    let reason = format!(
        "needs {}",
        missing
            .iter()
            .map(|(dependency, _)| {
                if dependency.version_text == "*" {
                    dependency.tool.command().to_string()
                } else {
                    format!("{} {}", dependency.tool.command(), dependency.version_text)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    );
    let lines: Vec<String> = missing
        .iter()
        .map(|(dependency, status)| {
            let status = match status {
                DependencyStatus::Missing => "is not installed or is not on PATH".to_string(),
                DependencyStatus::TooOld(version) => format!(
                    "is {version}; this widget requires {}",
                    dependency.version_text
                ),
                DependencyStatus::VersionUnknown => format!(
                    "is present, but its version could not be checked against {}",
                    dependency.version_text
                ),
                DependencyStatus::Available(_) => unreachable!(
                    "unsatisfied_required only returns statuses that do not satisfy"
                ),
            };
            match &dependency.why {
                Some(why) => format!("{} {status}. {why}", dependency.tool.command()),
                None => format!("{} {status}.", dependency.tool.command()),
            }
        })
        .collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let needed: Vec<Dependency> = missing.into_iter().map(|(dependency, _)| dependency).collect();
    let install = dependency_install_hint(&host, &needed);
    cannot_start_inner(name, &reason, &refs, &install, settings);
    false
}

/// One Info notice per recommended tool this host lacks.
fn raise_missing_recommended(dependencies: &Dependencies, host: &Host) {
    for (dependency, status) in unsatisfied_recommended(dependencies, host.platform) {
        let command = dependency.tool.command();
        let what = match status {
            DependencyStatus::TooOld(version) => format!(
                "{command} is {version}; {} is recommended",
                dependency.version_text
            ),
            DependencyStatus::VersionUnknown => format!(
                "{command}'s version could not be checked (recommended {})",
                dependency.version_text
            ),
            _ => format!("{command} is not installed (recommended)"),
        };
        let install = dependency_install_hint(host, std::slice::from_ref(&dependency));
        let mut detail = dependency.why.clone().unwrap_or_default();
        if !detail.is_empty() && !detail.ends_with('.') {
            detail.push('.');
        }
        if !detail.is_empty() {
            detail.push(' ');
        }
        detail.push_str(&format!(
            "The widget runs without it. To add it: {install}. `opscope doctor` lists every tool."
        ));
        notices::raise(
            notices::Notice::info(dependency.tool.recommended_notice_id(), what)
                .detail(detail)
                .source("tools"),
        );
    }
}

fn cannot_start_inner(
    name: &str,
    reason: &str,
    why: &[&str],
    install: &str,
    settings: Option<SettingsSpec>,
) {
    let bad = ink(Role::Red);
    let dim = ink(Role::Muted);
    let txt = ink(Role::Fg);
    setup();
    let mut keyboard = Keyboard::new();
    loop {
        for key in keyboard.poll() {
            if key == "," {
                if let Some(spec) = settings {
                    run_settings(&mut keyboard, spec);
                    continue;
                }
            }
            if key == "q" || key == "Q" {
                keyboard.restore();
                restore_screen();
                return;
            }
        }
        let (w, h) = size();
        let mut rows = vec![title(name, w, &bad), String::new()];
        rows.push(seg(
            &[
                (bad.as_str(), " cannot start · ".into()),
                (txt.as_str(), reason.to_string()),
            ],
            w - 1,
        ));
        rows.push(String::new());
        for line in why {
            rows.push(seg(&[(dim.as_str(), format!(" {}", line))], w - 1));
        }
        if !install.is_empty() {
            rows.push(String::new());
            rows.push(seg(
                &[
                    (dim.as_str(), " try: ".into()),
                    (txt.as_str(), install.to_string()),
                ],
                w - 1,
            ));
        }
        let mut hints = Vec::new();
        if settings.is_some() {
            hints.push(vec![(dim.as_str(), "[,] settings".into())]);
        }
        hints.push(vec![(dim.as_str(), "[q]uit".into())]);
        let foot: Vec<String> = pack_hints(&hints, w.saturating_sub(2), "  ")
            .into_iter()
            .map(|line| format!(" {}", line))
            .collect();
        rows.truncate(h.saturating_sub(foot.len()));
        while rows.len() < h.saturating_sub(foot.len()) {
            rows.push(String::new());
        }
        rows.extend(foot);
        draw(&rows, w, h);
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Warn when a config file holding a token is readable by others.
///
/// Any widget that takes a token writes it into this file, so the check
/// belongs beside the loader rather than in whichever widget happened to
/// need it first.
///
/// The file checked is the one `load_config` reads - the first that exists
/// *and parses* - not merely the first that exists: a malformed earlier
/// candidate is skipped by the loader, so it must be skipped here too, or
/// the file actually holding the tokens goes unchecked.
pub fn config_token_warning() -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let path = resolved_config_path()?;
    let mode = std::fs::metadata(&path).ok()?.permissions().mode() & 0o077;
    (mode != 0).then(|| "config.json is readable by others; chmod 600 it".into())
}

/// One HTTPS GET, returning the body.
///
/// Through curl rather than an HTTP crate, for the same reason every other
/// source here is a subprocess: this collection reads `ss`, `ping`,
/// `tailscale` and `herdr` the same way, and a TLS stack would be forty
/// dependencies and a megabyte to do what curl already does on every
/// machine these run on.
///
/// The headers go in on **stdin**, never in the arguments. `/proc/<pid>/
/// cmdline` is world-readable, so a token on the command line is a token
/// handed to every user on the box for as long as the request lasts - and
/// these widgets exist partly to keep one out of the source tree.
pub fn get(url: &str, headers: &[(&str, &str)], seconds: u64) -> Result<String, String> {
    get_following(url, headers, seconds, "")
}

/// `get`, refusing any redirect rather than following it.
///
/// For a request carrying a sign-in cookie. A custom header goes to every
/// request curl makes, and some curl builds forward it across hosts on a
/// redirect, so a request that holds a whole account's session is not let
/// leave the host it was addressed to. A redirect is an error instead,
/// which curl words as having reached its redirect limit.
pub fn get_without_redirects(url: &str, headers: &[(&str, &str)], seconds: u64) -> Result<String, String> {
    get_following(url, headers, seconds, "--max-redirs 0\n")
}

fn get_following(url: &str, headers: &[(&str, &str)], seconds: u64, extra: &str) -> Result<String, String> {
    use std::io::Write;
    let mut config = format!(
        "--silent\n--show-error\n--fail\n--location\n{}--max-time {}\n--url {}\n",
        extra,
        seconds,
        quoted(url)
    );
    for (name, value) in headers {
        config.push_str(&format!("--header {}\n", quoted(&format!("{}: {}", name, value))));
    }
    let mut child = std::process::Command::new("curl")
        .arg("--config")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child
        .stdin
        .take()
        .ok_or("curl would not take its configuration")?
        .write_all(config.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }
    // curl's own message, which names the status code for --fail. Whatever
    // it says, it must not be allowed to carry the header back out.
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if said.is_empty() {
        format!("curl exited {}", out.status.code().unwrap_or(-1))
    } else {
        said
    })
}

/// One HTTPS GET, returning the body and its headers.
///
/// Same reason as `post_json`: a rate limit is only knowable from the
/// headers, and a widget that polls REST every minute should be able to
/// say how much of its hour it has left. `get` keeps the body-only shape
/// the other callers already use.
pub fn get_with_headers(
    url: &str,
    headers: &[(&str, &str)],
    seconds: u64,
) -> Result<(String, Vec<(String, String)>), String> {
    let (status, body, found) = get_answer(url, headers, seconds)?;
    if !(200..300).contains(&status) {
        return Err(refused(status, &body));
    }
    Ok((body, found))
}

/// One HTTPS GET that hands back every answer, refusals included, whole.
///
/// `get_with_headers` squeezes a refusal onto one capped line, which is
/// right for showing it and wrong for reading it: Vercel puts the flag
/// that says which kind of 403 this is after a long message, past the cap.
/// Only a failure to reach the server at all is an `Err` here.
pub fn get_answer(
    url: &str,
    headers: &[(&str, &str)],
    seconds: u64,
) -> Result<(u16, String, Vec<(String, String)>), String> {
    use std::io::Write;
    let mut config = format!(
        "--silent\n--show-error\n--request GET\n--location\n--dump-header -\n\
         --max-time {}\n--url {}\n",
        seconds,
        quoted(url)
    );
    for (name, value) in headers {
        config.push_str(&format!("--header {}\n", quoted(&format!("{}: {}", name, value))));
    }
    let mut child = std::process::Command::new("curl")
        .arg("--config")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child
        .stdin
        .take()
        .ok_or("curl would not take its configuration")?
        .write_all(config.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if said.is_empty() {
            format!("curl exited {}", out.status.code().unwrap_or(-1))
        } else {
            said
        });
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (head, body) = split_response(&text);
    let status = head
        .first()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let found: Vec<(String, String)> = head
        .iter()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
        .collect();
    Ok((status, body, found))
}

/// Strip a URL down to a hostname, keeping a numeric port.
pub fn normalize_github_hostname(raw: &str) -> String {
    let raw = raw.trim();
    // A scheme is case-insensitive, so `HTTPS://` is stripped like `https://`.
    let lower = raw.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &raw[8..]
    } else if lower.starts_with("http://") {
        &raw[7..]
    } else {
        raw
    };
    let host = rest
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or(raw);
    host.to_string()
}

/// Hostname from the widget's `enterprise_hostname`, then from the named env var.
///
/// Widgets read both keys with `cfg_str` and pass them here. An empty hostname
/// reads `env_name`, and only when one is named: a variable read by default
/// would move every GitHub widget, and the github.com token it holds, onto
/// whatever host some other tool put there. Empty after that means the
/// public github.com API (`api.github.com`).
pub fn github_enterprise_hostname(hostname: &str, env_name: &str) -> Option<String> {
    if !hostname.trim().is_empty() {
        let host = normalize_github_hostname(hostname);
        if !host.is_empty() {
            return Some(host);
        }
    }
    let env_name = env_name.trim();
    if env_name.is_empty() {
        return None;
    }
    match std::env::var(env_name) {
        Ok(value) if !value.trim().is_empty() => {
            let host = normalize_github_hostname(&value);
            if host.is_empty() { None } else { Some(host) }
        }
        _ => None,
    }
}

/// Where a configured GitHub host is actually called.
enum GithubHostKind {
    /// `api.github.com`, including a hostname of `github.com` or `api.github.com`.
    Public,
    /// Enterprise Cloud with data residency. `host` is `api.<tenant>.ghe.com`.
    Cloud(String),
    /// Any other host, called the way GitHub Enterprise Server is.
    Server(String),
}

fn classify_github_host(hostname: Option<&str>) -> GithubHostKind {
    let Some(raw) = hostname.filter(|h| !h.trim().is_empty()) else {
        return GithubHostKind::Public;
    };
    let normalized = normalize_github_hostname(raw);
    if normalized.is_empty() {
        return GithubHostKind::Public;
    }
    let (name, port) = split_github_host_port(&normalized);
    if name.is_empty() {
        return GithubHostKind::Public;
    }
    let lower = name.to_ascii_lowercase();
    if lower == "github.com" || lower == "api.github.com" {
        return GithubHostKind::Public;
    }
    let with_port = |api_name: &str| match port {
        Some(p) => format!("{api_name}:{p}"),
        None => api_name.to_string(),
    };
    // Data residency tenants are `*.ghe.com` on the web and `api.*.ghe.com` on the API.
    // A host that already starts with `api.` is the API host; do not prefix it again.
    if lower.ends_with(".ghe.com") {
        if lower.starts_with("api.") {
            GithubHostKind::Cloud(with_port(name))
        } else {
            GithubHostKind::Cloud(with_port(&format!("api.{name}")))
        }
    } else {
        GithubHostKind::Server(with_port(name))
    }
}

/// Split `host` or `host:port`. A colon inside the name is left alone.
fn split_github_host_port(host: &str) -> (&str, Option<&str>) {
    match host.rsplit_once(':') {
        Some((name, port))
            if !name.is_empty()
                && !name.contains(':')
                && !port.is_empty()
                && port.chars().all(|c| c.is_ascii_digit()) =>
        {
            (name, Some(port))
        }
        _ => (host, None),
    }
}

/// Whether `hostname` is called the way GitHub Enterprise Server is.
///
/// Server ships its own schema releases, so a field github.com and
/// `*.ghe.com` both have can be missing there. A widget that asks for one
/// checks this first and leaves it out.
pub fn github_host_is_server(hostname: Option<&str>) -> bool {
    matches!(classify_github_host(hostname), GithubHostKind::Server(_))
}

/// GraphQL endpoint for `hostname`, or github.com when `hostname` is absent.
///
/// A `*.ghe.com` tenant is called at `https://api.<host>/graphql`. Any other
/// enterprise host is called at `https://<host>/api/graphql`.
pub fn github_graphql_url(hostname: Option<&str>) -> String {
    match classify_github_host(hostname) {
        GithubHostKind::Public => "https://api.github.com/graphql".to_string(),
        GithubHostKind::Cloud(host) => format!("https://{host}/graphql"),
        GithubHostKind::Server(host) => format!("https://{host}/api/graphql"),
    }
}

/// REST API base for `hostname`, or github.com when `hostname` is absent.
///
/// A `*.ghe.com` tenant is called at `https://api.<host>`. Any other
/// enterprise host is called at `https://<host>/api/v3`. Paths start with
/// `/repos/...` either way.
pub fn github_rest_base_url(hostname: Option<&str>) -> String {
    match classify_github_host(hostname) {
        GithubHostKind::Public => "https://api.github.com".to_string(),
        GithubHostKind::Cloud(host) => format!("https://{host}"),
        GithubHostKind::Server(host) => format!("https://{host}/api/v3"),
    }
}

/// One HTTPS POST of a JSON body, returning the body and its headers.
///
/// The headers come back because a rate limit is only knowable from them,
/// and a widget that polls an API every two minutes should be able to say
/// how much of its hour it has left.
///
/// Not `--fail`: a GraphQL endpoint answers 200 with an errors array, and
/// on a 4xx the body is usually the only thing that says what was wrong.
/// The status is read off the dumped headers instead.
pub fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    seconds: u64,
) -> Result<(String, Vec<(String, String)>), String> {
    let (status, body, found) = post_answer(url, headers, body, seconds)?;
    if !(200..300).contains(&status) {
        return Err(refused(status, &body));
    }
    Ok((body, found))
}

/// One HTTPS POST that hands back every answer, refusals included, whole.
///
/// `post_json`'s twin of `get_answer`. `refused()` squeezes a refusal onto
/// one line capped at 200 characters, which is right for showing it and
/// wrong for reading it: Google puts the quota bucket, the API that is not
/// enabled and the `error_description` of a refused sign-in inside a JSON
/// body that routinely runs past the cap. Only a failure to reach the
/// server at all is an `Err` here.
///
/// The body goes in with `--data`, so a caller sending a form passes its
/// own `Content-Type: application/x-www-form-urlencoded`; nothing here
/// assumes JSON beyond the name of the function that usually calls it.
pub fn post_answer(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    seconds: u64,
) -> Result<(u16, String, Vec<(String, String)>), String> {
    post_answer_with(url, headers, body, seconds, "")
}

/// The configuration `post_answer_with` hands curl on stdin. `extra` is
/// whole option lines, each ending in a newline, added after the rest.
///
/// Read after the user's own `.curlrc`, so a line here overrides one
/// there: that is how a caller pins something a `.curlrc` could
/// otherwise change for it, such as following a redirect.
pub(crate) fn post_config(url: &str, headers: &[(&str, &str)], body: &str, seconds: u64, extra: &str) -> String {
    let mut config = format!(
        "--silent\n--show-error\n--request POST\n--dump-header -\n\
         --max-time {}\n--url {}\n--data {}\n{}",
        seconds,
        quoted(url),
        quoted(body),
        extra
    );
    for (name, value) in headers {
        config.push_str(&format!("--header {}\n", quoted(&format!("{}: {}", name, value))));
    }
    config
}

/// `post_answer` with curl option lines of the caller's own added; see
/// `post_config`.
pub(crate) fn post_answer_with(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    seconds: u64,
    extra: &str,
) -> Result<(u16, String, Vec<(String, String)>), String> {
    use std::io::Write;
    let config = post_config(url, headers, body, seconds, extra);
    let mut child = std::process::Command::new("curl")
        .arg("--config")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child
        .stdin
        .take()
        .ok_or("curl would not take its configuration")?
        .write_all(config.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if said.is_empty() {
            format!("curl exited {}", out.status.code().unwrap_or(-1))
        } else {
            said
        });
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (head, body) = split_response(&text);
    let status = head
        .first()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let found: Vec<(String, String)> = head
        .iter()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
        .collect();
    Ok((status, body, found))
}

/// What a refused POST says: the status, and the body that explains it.
///
/// The status on its own is the half of a refusal that never says what to
/// do about it. Linear and GitHub put the missing scope, the malformed
/// field and the expired token in the body - which is the case the comment
/// on `post_json` keeps the body for - and returning `HTTP 400` alone sent
/// a reader to the API documentation for something the API had already
/// explained.
///
/// Squeezed onto one line and capped the way every other subprocess
/// complaint here is, so an HTML error page cannot take the whole pane.
pub fn refused(status: u16, body: &str) -> String {
    let plain = strip_escapes(body);
    let said = source_text(&plain.split_whitespace().collect::<Vec<_>>().join(" "));
    let said: String = said.chars().take(200).collect();
    if said.is_empty() {
        format!("HTTP {}", status)
    } else {
        format!("HTTP {}: {}", status, said)
    }
}

/// Split curl's `--dump-header -` output into its last header block and
/// the body under it.
///
/// The last block, because a redirect or a `100 Continue` leaves earlier
/// ones in front of it, and the one that describes the response is the one
/// nearest the body.
fn split_response(text: &str) -> (Vec<String>, String) {
    let mut head: Vec<String> = Vec::new();
    let mut rest = text;
    loop {
        let mut lines = Vec::new();
        let mut at = 0usize;
        let mut ended = false;
        for line in rest.split_inclusive('\n') {
            at += line.len();
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                ended = true;
                break;
            }
            lines.push(trimmed.to_string());
        }
        if !ended || lines.is_empty() || !lines[0].starts_with("HTTP/") {
            break;
        }
        head = lines;
        rest = &rest[at..];
    }
    (head, rest.to_string())
}

/// A value for curl's config format, which takes double quotes and
/// backslash escapes and would otherwise stop at the first space - or, for
/// a GraphQL query, at the end of its first line.
fn quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Proportions as one bar: (fraction, colour) pairs to coloured segments.
///
/// A bar beats a pie in a character grid - no aliasing, and the eye compares
/// lengths far better than angles. The last segment takes whatever rounding
/// left over, so the bar is always exactly its width.
pub fn stacked_bar(parts: &[(f64, String)], width: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for (i, (frac, colour)) in parts.iter().enumerate() {
        let n = if i + 1 == parts.len() {
            width.saturating_sub(used)
        } else {
            ((frac * width as f64).round() as usize).min(width.saturating_sub(used))
        };
        if n > 0 {
            out.push((colour.clone(), "█".repeat(n)));
            used += n;
        }
    }
    out
}

/// A filled fraction of a fixed-width track.
pub fn meter(frac: f64, n: usize) -> String {
    let filled = ((frac.clamp(0.0, 1.0) * n as f64).round() as usize).min(n);
    format!("{}{}", "█".repeat(filled), "░".repeat(n - filled))
}

pub(crate) const EIGHTHS: &[char] = &[' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
/// Where a window of `room` rows has to start to keep `row` in view.
///
/// Every list here that is longer than its pane is drawn whole and shown
/// through a window, and they all move it the same way: linear's board and
/// its detail screens, herdr-panes' three sections. It is one function so
/// that a test can break it, which a copy inlined in each could not have.
pub fn follow(at: usize, row: usize, room: usize) -> usize {
    if row < at {
        row
    } else if row + 1 > at + room {
        row + 1 - room
    } else {
        at
    }
}


/// Vertical bar chart, one column per value.
///
/// Each cell resolves an eighth of a row through the partial-block glyphs,
/// so a five-row chart has forty levels rather than five. `hi` fixes the
/// full-scale value so two charts can share a scale and stay comparable.
pub fn vbars(columns: &[(f64, String)], height: usize, hi: f64) -> Vec<Vec<(String, String)>> {
    let hi = if hi > 0.0 {
        hi
    } else {
        columns.iter().map(|(v, _)| *v).fold(0.0, f64::max).max(1.0)
    };
    (0..height)
        .map(|r| {
            let top = hi * (height - r) as f64 / height as f64;
            let bottom = hi * (height - r - 1) as f64 / height as f64;
            columns
                .iter()
                .map(|(value, colour)| {
                    let ch = if *value >= top {
                        '█'
                    } else if *value <= bottom {
                        ' '
                    } else {
                        let step = ((value - bottom) / (top - bottom) * 8.0) as usize;
                        EIGHTHS[step.clamp(1, 8)]
                    };
                    (colour.clone(), ch.to_string())
                })
                .collect()
        })
        .collect()
}

/// Bar chart hanging downward from a baseline above it.
///
/// Paired with `vbars` and a shared `hi`, this makes a diverging chart: one
/// series growing up, another down, one column per day.
///
/// The partial-block glyphs are all bottom-anchored, so a downward bar
/// cannot resolve an eighth of a cell the way `vbars` does - only `▀`
/// exists as a top-anchored partial. Half a cell is ample once peaks are
/// scaled, and the alternative needs the terminal's background painted,
/// which these widgets deliberately never do.
pub fn vbars_down(columns: &[(f64, String)], height: usize, hi: f64) -> Vec<Vec<(String, String)>> {
    let hi = if hi > 0.0 {
        hi
    } else {
        columns.iter().map(|(v, _)| *v).fold(0.0, f64::max).max(1.0)
    };
    (0..height)
        .map(|r| {
            let full = hi * (r + 1) as f64 / height as f64;
            let empty = hi * r as f64 / height as f64;
            columns
                .iter()
                .map(|(value, colour)| {
                    let ch = if *value >= full {
                        '█'
                    } else if *value <= empty {
                        ' '
                    } else if (value - empty) / (full - empty) >= 0.5 {
                        '▀'
                    } else {
                        ' '
                    };
                    (colour.clone(), ch.to_string())
                })
                .collect()
        })
        .collect()
}

/// Column heights in 0..1 bouncing like a level meter, for pending data.
///
/// Two sine waves of different periods per column, so neighbours move
/// together enough to read as one instrument but never march in lockstep.
/// Deterministic in `tick`, so every frame is reproducible and no random
/// source is needed.
pub fn dance(width: usize, tick: usize, phase: f64) -> Vec<f64> {
    (0..width)
        .map(|i| {
            let t = tick as f64;
            let i = i as f64;
            let a = (t * 0.55 + i * 0.85 + phase).sin();
            let b = (t * 0.31 + i * 0.41 + phase * 1.7).sin();
            (0.5 + 0.33 * a + 0.17 * b).clamp(0.08, 1.0)
        })
        .collect()
}

/// Blend two colours, for fading a placeholder into real data.
pub fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> String {
    let t = t.clamp(0.0, 1.0);
    let step = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round() as u8;
    rgb(step(a.0, b.0), step(a.1, b.1), step(a.2, b.2))
}

/// The next entry after `current`, wrapping; for a key that cycles.
pub fn cycle<T: PartialEq + Copy>(choices: &[T], current: T) -> T {
    // A value that is not one of the choices starts from the first, as
    // common.py's ValueError branch does. unwrap_or(0) then +1 started from
    // the second instead, silently skipping a choice whenever the current
    // setting came from a config file or an argument rather than from a
    // previous press of the key.
    match choices.iter().position(|c| *c == current) {
        Some(at) => choices[(at + 1) % choices.len()],
        None => choices[0],
    }
}

/// Where `tab` goes next, on the rule every widget with focusable sections
/// follows.
///
/// `lens` is how long each section is right now. Focus moves to the next
/// section after the current one and, from the last, off the end to `None` -
/// so there is a way to put the cursor away, which a ring that only cycles
/// between the sections does not give you.
///
/// Empty sections are stepped over. A section with no rows is not a place
/// you can be: focusing one leaves the arrows moving an index nothing is
/// drawn from and a footer offering "select" over nothing, which reads as a
/// key that has stopped working. From `None`, this is also how you find the
/// first section worth entering.
pub fn next_section(focus: Option<usize>, lens: &[usize]) -> Option<usize> {
    let from = focus.map_or(0, |at| at + 1);
    (from..lens.len()).find(|&at| lens[at] > 0)
}

/// One step of the cursor when a section has the focus.
///
/// Returns the section and row it lands on, or `None` when it leaves the
/// sections entirely - which happens at exactly two places: up from the first
/// row of the first section, and down from the last row of the last one.
///
/// Everywhere else the sections read as one continuous list. Walking off the
/// bottom of a section steps into the top of the next, and walking off the
/// top steps into the *bottom* of the one above - the row you were about to
/// reach if the two had been a single list. Stepping out to nothing in the
/// middle of a screen made the arrows stop for a reason the screen could not
/// show, and left `tab` as the only way to reach a section you were sitting
/// right next to.
///
/// Empty sections are stepped over in both directions, for the reason
/// `next_section` steps over them. A section that empties under the cursor
/// escapes rather than trapping it.
pub fn step_across_sections(
    focus: usize,
    at: usize,
    lens: &[usize],
    down: bool,
) -> Option<(usize, usize)> {
    let len = lens.get(focus).copied().unwrap_or(0);
    if down {
        if at + 1 < len {
            return Some((focus, at + 1));
        }
        let next = (focus + 1..lens.len()).find(|&i| lens[i] > 0)?;
        Some((next, 0))
    } else {
        if at > 0 && at < len {
            return Some((focus, at - 1));
        }
        let above = (0..focus.min(lens.len())).rev().find(|&i| lens[i] > 0)?;
        Some((above, lens[above] - 1))
    }
}

/// A placeholder bar with a highlight sweeping across it.
///
/// For values that are being refetched: showing the previous number while a
/// new one is in flight states something false, and blanking the row makes
/// the layout jump. A shimmering grey bar says "pending" without either.
pub fn skeleton(width: usize, tick: usize, span: usize) -> Vec<(String, String)> {
    let period = width + span * 2;
    let centre = (tick % period) as f64 - span as f64;
    let mut out: Vec<(String, String)> = Vec::new();
    for i in 0..width {
        let near = (1.0 - (i as f64 - centre).abs() / span as f64).max(0.0);
        let level = (58.0 + near * 118.0) as u8;
        let colour = rgb(level, level, level.saturating_add(8));
        match out.last_mut() {
            Some((had, run)) if *had == colour => run.push('█'),
            _ => out.push((colour, "█".to_string())),
        }
    }
    out
}

/// Whether a section is actually present in the config being read.
///
/// `load_config` returns `{}` for a section that is missing, so emptiness
/// alone cannot tell "not set" from "set under the name this widget used
/// to have". Presence is what decides, and it has to be asked of the same
/// file `load_config` would read - the first one on `config_paths` that
/// parses, not merely the first that exists.
///
/// Callers keep both names as string literals at the call site rather than
/// passing them through here as variables, because `widgets/tests/check.rs`
/// reads `load_config("…")` literally and a name it cannot see is a name it
/// cannot check.
pub fn config_has_section(name: &str) -> bool {
    for path in config_paths() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        // The first file that parses is the one that answers, matching
        // load_config: a later file is never consulted, so a section in it
        // is not the section this widget would read.
        return parsed.get(name).is_some();
    }
    false
}

/// How long ago something happened, in the one form every widget uses.
///
/// Four tiers rather than three. `pr` grew its own copy of this with a
/// floor of one minute, so a poll that had just landed read "updated 1m
/// ago" - which is how a working widget describes itself as a minute
/// stale, and it was visible on the wall. Seconds matter for a source
/// polled every thirty of them; days matter for one that has not answered
/// since Tuesday.
///
/// Zero or negative is "--", not "0s": a widget that has never fetched has
/// no age, and printing one invents a poll that did not happen.
pub fn ago(t: f64) -> String {
    if t <= 0.0 {
        return "--".into();
    }
    age((now() - t).max(0.0))
}

/// The same tiers, for a span already measured rather than a timestamp.
///
/// Both shapes are needed and both were written twice: `gha` had one for
/// how long a run took and another for how stale the board was, differing
/// only in whether they subtracted from now. Keeping the tiers in one
/// place is the point - two ladders that agree today drift the first time
/// one of them gains a tier.
pub fn age(secs: f64) -> String {
    let s = secs.max(0.0);
    if s < 90.0 {
        format!("{}s", s as i64)
    } else if s < 5400.0 {
        format!("{}m", (s / 60.0) as i64)
    } else if s < 172_800.0 {
        format!("{}h", (s / 3600.0) as i64)
    } else {
        format!("{}d", (s / 86400.0) as i64)
    }
}

/// The tail of the status line under a polling widget's title.
///
/// Two facts, in the same words and the same order everywhere: when the
/// source last answered, and how much of the API budget is left. The lead
/// is the widget's own - "10 accounts", "51 of at least 665 open" - because
/// that part genuinely differs and flattening it would cost `pr` a promise
/// its doc page has made since before the port.
///
/// The budget goes amber under a thousand. That threshold was in `github`
/// and `gha` already and in neither case written down; here it is once.
/// A widget whose API reports no ceiling passes `None` and the segment is
/// absent rather than showing a limit of zero.
pub fn polled(
    fetched: f64,
    rate: Option<(i64, i64)>,
    dim: &str,
    ok: &str,
    warn: &str,
) -> Vec<(String, String)> {
    let mut out = vec![(dim.to_string(), format!("   updated {} ago", ago(fetched)))];
    if let Some((left, limit)) = rate {
        let colour = if left > 1000 { ok } else { warn };
        out.push((colour.to_string(), format!("   {}/{} api", left, limit)));
    }
    out
}

/// One step of a fetch that runs in more than one.
///
/// `at` and `of` are how a paginating step says where it has got to. `of`
/// is an Option on purpose: plenty of sources hand over a page and a cursor
/// without ever saying how many pages there are, and a total guessed from
/// the first page is a number nobody measured. No total means the step
/// counts up and says so; it does not draw a bar to an invented end.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub label: String,
    pub done: bool,
    pub at: usize,
    pub of: Option<usize>,
    t0: f64,
    pub took: f64,
}

/// What a poller is working through, for the pane to draw while it waits.
///
/// Lives behind the same mutex the rest of a widget's shared state does.
/// The poller calls `begin`, `count` and `finish`; the drawing thread reads
/// `steps`. Nothing here fails: a progress report that can return an error
/// is a second failure path guarding a cosmetic feature.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    steps: Vec<Step>,
}

impl Progress {
    pub fn new() -> Progress {
        Progress { steps: Vec::new() }
    }

    /// Start a step, or reopen one already listed under the same label.
    pub fn begin(&mut self, label: &str) {
        if let Some(s) = self.steps.iter_mut().find(|s| s.label == label) {
            s.done = false;
            s.t0 = now();
            return;
        }
        self.steps.push(Step {
            label: label.to_string(),
            done: false,
            at: 0,
            of: None,
            t0: now(),
            took: 0.0,
        });
    }

    /// Move a step's counter on. Starts the step if it has not begun.
    pub fn count(&mut self, label: &str, at: usize, of: Option<usize>) {
        if self.steps.iter().all(|s| s.label != label) {
            self.begin(label);
        }
        if let Some(s) = self.steps.iter_mut().find(|s| s.label == label) {
            s.at = at;
            // A total, once given, is not unlearned by a later page that
            // omits it - but a source that revises it is believed.
            if of.is_some() {
                s.of = of;
            }
            s.took = now() - s.t0;
        }
    }

    pub fn finish(&mut self, label: &str) {
        if let Some(s) = self.steps.iter_mut().find(|s| s.label == label) {
            s.done = true;
            s.took = now() - s.t0;
        }
    }

    pub fn clear(&mut self) {
        self.steps.clear();
    }

    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// How far a step has got, in words.
///
/// `12/40` when the source said how many there are, `12` when it did not.
/// Never a percentage of an unknown total, and never `0/0`.
pub fn step_count(at: usize, of: Option<usize>) -> String {
    match of {
        Some(total) if total > 0 => format!("{}/{}", at, total),
        _ if at > 0 => format!("{}", at),
        _ => String::new(),
    }
}

/// The steps as rows: a spinner on the one in flight, a tick behind it.
///
/// Lifted out of `pr`, which had it first and put the reason in a comment
/// worth keeping: a shimmer says "wait" and nothing else, but the fetch
/// really does run in stages, so showing them reads like a machine doing
/// something rather than a placeholder.
pub fn progress_rows(
    steps: &[Step],
    w: usize,
    tick: usize,
    done_colour: &str,
    live_colour: &str,
    txt: &str,
    dim: &str,
) -> Vec<String> {
    let spin = SPINNER[tick % SPINNER.len()];
    steps
        .iter()
        .map(|s| {
            let count = step_count(s.at, s.of);
            seg(
                &[
                    (
                        if s.done { done_colour } else { live_colour },
                        format!("   {}  ", if s.done { '✓' } else { spin }),
                    ),
                    (
                        if s.done { txt } else { dim },
                        pad(&s.label, w.saturating_sub(30).max(16)),
                    ),
                    (dim, format!("{:>9}", count)),
                    (
                        dim,
                        format!(
                            "{:>7}",
                            if s.took > 0.0 {
                                format!("{:.1}s", s.took)
                            } else {
                                String::new()
                            }
                        ),
                    ),
                ],
                w.saturating_sub(1),
            )
        })
        .collect()
}

/// A label that is visibly still working, for a source that has not answered.
///
/// Two rows: the label behind a Braille spinner, and one sweeping line under
/// it. The movement is the whole point. A pane waiting on a slow API and a
/// pane whose poller has died draw the same static sentence, and telling
/// those apart is most of what `widgets/tests/check.rs` exists for - so the
/// wait says "still going" the only way a terminal can.
///
/// It deliberately claims no progress. There is no bar creeping towards a
/// total nobody counted: a widget that knows how far along it is should say
/// so in words, and one that does not should not draw a number it invented.
///
/// `lit` colours the spinner, `dim` the label. Both are passed in rather
/// than chosen here, because every palette in this repo is defined beside
/// the widget that uses it and the contrast check reads those files.
pub fn waiting(label: &str, w: usize, tick: usize, lit: &str, dim: &str) -> Vec<String> {
    waiting_with(label, &[], w, tick, lit, lit, dim, dim)
}

/// The same wait, showing what the poller is actually working through.
///
/// With steps it draws them and drops the sweep: the counter moving is a
/// better "still alive" signal than a shimmer, and it is a true one. With
/// no steps it is exactly `waiting` - which is the honest state for a
/// poller that has not reported any, rather than an empty list implying
/// nothing is happening.
#[allow(clippy::too_many_arguments)]
pub fn waiting_with(
    label: &str,
    steps: &[Step],
    w: usize,
    tick: usize,
    lit: &str,
    done_colour: &str,
    txt: &str,
    dim: &str,
) -> Vec<String> {
    let head = seg(
        &[
            (lit, format!("  {} ", SPINNER[tick % SPINNER.len()])),
            (dim, label.to_string()),
        ],
        w.saturating_sub(1),
    );
    if !steps.is_empty() {
        let mut rows = vec![head];
        rows.extend(progress_rows(steps, w, tick, done_colour, lit, txt, dim));
        return rows;
    }
    // Twice the tick, so the sweep is quicker than the spinner and the two
    // do not appear to be one mechanism running slow.
    let mut line: Vec<(&str, String)> = vec![(RST, "  ".into())];
    let shimmer = skeleton(w.saturating_sub(6).max(10), tick * 2, 7);
    for (colour, txt) in &shimmer {
        line.push((colour.as_str(), txt.clone()));
    }
    vec![head, seg(&line, w.saturating_sub(1))]
}

/// Cell widths for `count` bars that fill `room` columns exactly.
///
/// The remainder goes to the leftmost bars rather than being dropped on the
/// floor by integer division: stopping short of the right edge leaves no way
/// to tell a finished chart from a truncated one. Twenty-eight days across
/// fifty-nine columns is two cells each and three columns wasted, which
/// reads as a chart that gave up.
pub fn spread(count: usize, room: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    if count >= room {
        // One cell each and the caller decides what to drop: silently
        // returning fewer widths than bars would lose data without saying so.
        return vec![1; count];
    }
    let (slot, extra) = (room / count, room % count);
    (0..count)
        .map(|i| slot + usize::from(i < extra))
        .collect()
}

/// Widths for a row's text columns that grow with the pane.
///
/// Each column is `(min, want)`: `min` is the width it keeps however narrow
/// the pane, so a table does not reflow on every resize below its threshold,
/// and `want` is the widest thing it has to show this frame. `room` is what
/// is left of the row once its fixed cells (marks, separators, numbers) are
/// counted. Every column starts at its minimum and the rest of `room` goes
/// to the columns still cutting something, evenly, each stopping once its
/// widest value fits - so the space goes to whichever column is truncating
/// and never to padding. What no column wants is left over rather than
/// spread, and the caller draws it as the blank end of the row.
///
/// Fixed widths were what this replaced: a workspace capped at 18 cells
/// stayed cut at 18 on a 200-column pane with a hundred columns blank.
pub fn fit_columns(room: usize, columns: &[(usize, usize)]) -> Vec<usize> {
    let mut widths: Vec<usize> = columns.iter().map(|&(min, _)| min).collect();
    let mut spare = room.saturating_sub(widths.iter().sum());
    loop {
        let needy: Vec<usize> = (0..columns.len())
            .filter(|&i| columns[i].1 > widths[i])
            .collect();
        if needy.is_empty() || spare == 0 {
            return widths;
        }
        let share = spare / needy.len();
        if share == 0 {
            // Fewer cells than columns wanting one: leftmost first, the
            // same rule `spread` uses for its remainder.
            for &i in needy.iter().take(spare) {
                widths[i] += 1;
            }
            return widths;
        }
        for &i in &needy {
            let give = share.min(columns[i].1 - widths[i]);
            widths[i] += give;
            spare -= give;
        }
    }
}

/// Which of these required commands are not on PATH.
pub fn missing(programs: &[&str]) -> Vec<String> {
    let path = std::env::var("PATH").unwrap_or_default();
    programs
        .iter()
        .filter(|p| {
            !path.split(':').any(|dir| {
                let candidate = std::path::Path::new(dir).join(p);
                // `is_file` is not enough: shutil.which, which the Python
                // uses, also requires the executable bit. A readable but
                // non-executable file of the right name on PATH would
                // otherwise count as the tool being present, and the widget
                // would start and then fail on every call instead of saying
                // up front what it needs.
                candidate.is_file()
                    && std::fs::metadata(&candidate)
                        .map(|m| m.permissions().mode() & 0o111 != 0)
                        .unwrap_or(false)
            })
        })
        .map(|p| p.to_string())
        .collect()
}

/// Why a widget cannot run on this kernel.
///
/// One sentence, used by every widget that has no source here, so four
/// wordings do not grow as four widgets grow a macOS path. The OS name is
/// what rustc calls this target (`linux`, `macos`), not a marketing name.
pub fn unsupported() -> String {
    format!("does not run on {}", std::env::consts::OS)
}


// The last panic this thread caught, as a line worth putting on screen.
//
// Filled by the hook `guard_frame` installs. `catch_unwind` hands back the
// payload, which is the message, but not where it came from - and a panic
// with no location is a bug report nobody can act on. The hook is the only
// place the location exists.
//
// Per-thread, because that is the scope a panic actually has: it unwinds on
// the thread that panicked and `catch_unwind` catches it on the same one.
// Shared, a poller dying in the background would overwrite what the frame
// was about to say about itself - two failures, one row, and the wrong one
// drawn.
//
// A plain comment, not a doc comment: rustc does not attach one to a
// `thread_local!` invocation and warns that it is unused.
thread_local! {
    static LAST_PANIC: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}
static HOOK: std::sync::Once = std::sync::Once::new();

/// Arm the hook that records a panic as a line, rather than writing it to
/// stderr over a full-screen widget.
pub fn record_panics() {
    arm_panic_hook();
}

/// The panic this thread just caught, if the hook saw it. Taken so a
/// poller's `catch_unwind` can put the reason on the pane it feeds, instead
/// of a generic "poller stopped" that looks like a quiet source.
pub fn take_panic_reason() -> Option<String> {
    LAST_PANIC
        .try_with(|held| held.borrow_mut().take())
        .ok()
        .flatten()
}

/// Take the panic hook over, so a panic is a row rather than a mess.
///
/// The default hook writes to stderr, which on a full-screen widget lands on
/// top of the frame in the wrong colours and survives the redraw. Recorded
/// instead, and drawn where it can be read.
///
/// `RUST_BACKTRACE` adds Rust's captured backtrace to the same record. On an
/// uncaught panic, Keyboard::drop prints both after leaving 1049, so asking
/// for a backtrace cannot put the whole explanation back on the hidden screen.
fn arm_panic_hook() {
    HOOK.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let where_ = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_else(|| "somewhere".into());
            // The payload is the message for the two shapes `panic!` and
            // `unwrap` produce; anything else is a type nobody can print.
            let what = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panicked".into());
            let backtrace = if std::env::var("RUST_BACKTRACE").is_ok_and(|value| value != "0") {
                format!("\nstack backtrace:\n{}", std::backtrace::Backtrace::force_capture())
            } else {
                String::new()
            };
            // A hook runs on the panicking thread, so this lands in that
            // thread's own slot.
            let said = format!("{what} ({where_}){backtrace}");
            let _ = LAST_PANIC.try_with(|held| *held.borrow_mut() = Some(said));
        }));
    });
}

/// Build a frame, and draw the reason instead if building it panics.
///
/// A widget's frame is built fresh every tick from whatever the pollers have
/// left behind, and one bad value in one section used to take the whole pane
/// with it: the panic unwound past the loop, `Drop` put the terminal back,
/// and the pane went to a shell prompt. Everything else the widget knew went
/// with it - the other sections, the quota that was fine, the keys - and
/// what the reader got was a pane that had simply gone.
///
/// The frame is the right thing to guard, and the only thing. It is rebuilt
/// from scratch each tick, so nothing carries over from the attempt that
/// failed: there is no half-written state to reason about, which is what
/// makes catching a panic here honest rather than reckless. A poller keeps
/// its own guard, because it owns state that *does* carry over.
///
/// The failure is drawn, not swallowed. A pane that looks fine while a
/// section is missing is the founding hazard here, so the frame says what
/// broke and where, keeps the title, and keeps the footer - `q` still
/// quits, and `r` gets a fresh attempt on the next tick, which is all a
/// transient bad value needs.
pub fn guard_frame(
    widget: &str,
    w: usize,
    h: usize,
    build: impl FnOnce() -> Vec<String>,
) -> Vec<String> {
    arm_panic_hook();
    // `AssertUnwindSafe` because the closure borrows the widget's own state
    // to read it. Nothing here writes it back on the failing path: the rows
    // returned are the ones built below, and the next tick starts again
    // from the state the pollers own.
    let mut rows = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build)) {
        Ok(rows) => return rows,
        Err(_) => {
            let mut rows = vec![title(widget, w, &ink(Role::Accent)), String::new()];
            rows.extend(fault_rows(widget, w));
            rows
        }
    };
    while rows.len() < h {
        rows.push(String::new());
    }
    rows.truncate(h);
    rows
}

/// Build one section of a frame, and say what broke instead if it panics.
///
/// The narrower half of the same idea, and the one worth reaching for
/// first: a widget's chrome - its title, its tabs, its footer - is cheap
/// and almost never the thing that fails, so wrapping only the part that
/// reads the data leaves the reader a pane they can still steer. The keys
/// keep working because the footer is still drawn, and the section that
/// broke says so where it would have been, which is the one thing an empty
/// section must never be mistaken for.
pub fn guard_rows(what: &str, w: usize, build: impl FnOnce() -> Vec<String>) -> Vec<String> {
    arm_panic_hook();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build)) {
        Ok(rows) => rows,
        Err(_) => fault_rows(what, w),
    }
}

/// The rows drawn where something that panicked would have been.
fn fault_rows(widget: &str, w: usize) -> Vec<String> {
    let said = take_panic_reason().unwrap_or_else(|| "panicked, with nothing recorded".into());
    let width = w.saturating_sub(1);
    let mut rows = vec![
        seg(
            &[(
                ink(Role::Red).as_str(),
                format!(" {widget} could not draw this frame."),
            )],
            width,
        ),
        String::new(),
    ];
    for line in wrap(&said, w.saturating_sub(3).max(12)) {
        rows.push(seg(&[(ink(Role::Fg).as_str(), format!("  {line}"))], width));
    }
    rows.push(String::new());
    for line in wrap(
        "The data behind it is still being collected, so this may clear on \
         its own. [r] tries again now, [q] quits.",
        w.saturating_sub(3).max(12),
    ) {
        rows.push(seg(&[(ink(Role::Muted).as_str(), format!("  {line}"))], width));
    }
    rows
}

/// Break a sentence to a width, on spaces, without splitting a word.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let need = word.chars().count();
        if !line.is_empty() && line.chars().count() + 1 + need > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod github_api_tests {
    use super::*;

    #[test]
    fn enterprise_cloud_urls_use_the_api_subdomain() {
        assert_eq!(
            github_graphql_url(Some("acme.ghe.com")),
            "https://api.acme.ghe.com/graphql"
        );
        assert_eq!(
            github_rest_base_url(Some("acme.ghe.com")),
            "https://api.acme.ghe.com"
        );
        assert_eq!(
            github_graphql_url(Some("https://acme.ghe.com/api/v3")),
            "https://api.acme.ghe.com/graphql"
        );
        assert_eq!(
            github_rest_base_url(Some("api.acme.ghe.com")),
            "https://api.acme.ghe.com"
        );
        assert_eq!(
            github_graphql_url(Some("API.Acme.ghe.com")),
            "https://API.Acme.ghe.com/graphql"
        );
        assert_eq!(
            github_graphql_url(Some("Acme.GHE.com:8443")),
            "https://api.Acme.GHE.com:8443/graphql"
        );
        assert_eq!(github_graphql_url(None), "https://api.github.com/graphql");
        assert_eq!(github_rest_base_url(None), "https://api.github.com");
        assert_eq!(github_graphql_url(Some("")), "https://api.github.com/graphql");
        assert_eq!(github_graphql_url(Some("github.com")), "https://api.github.com/graphql");
        assert_eq!(github_rest_base_url(Some("api.github.com")), "https://api.github.com");
    }

    #[test]
    fn other_enterprise_hosts_use_the_server_paths() {
        assert_eq!(
            github_graphql_url(Some("ghe.example.com")),
            "https://ghe.example.com/api/graphql"
        );
        assert_eq!(
            github_rest_base_url(Some("ghe.example.com")),
            "https://ghe.example.com/api/v3"
        );
        assert_eq!(
            normalize_github_hostname("https://acme.ghe.com/api/v3/"),
            "acme.ghe.com"
        );
        assert_eq!(
            github_graphql_url(Some("HTTPS://acme.ghe.com")),
            "https://api.acme.ghe.com/graphql"
        );
        assert_eq!(normalize_github_hostname("Http://ghe.example.com/"), "ghe.example.com");
        assert!(github_host_is_server(Some("ghe.example.com")));
        assert!(!github_host_is_server(Some("acme.ghe.com")));
        assert!(!github_host_is_server(Some("github.com")));
        assert!(!github_host_is_server(None));
    }

    struct RestoreEnv {
        key: &'static str,
        prev: Option<String>,
    }

    impl RestoreEnv {
        fn set(key: &'static str, value: &str) -> Self {
            let prev = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, prev }
        }
    }

    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            match &self.prev {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn enterprise_hostname_prefers_config_then_env() {
        let _held = RestoreEnv::set("OPSCOPE_TEST_GHE_HOST", "https://from-env.ghe.com/api");
        assert_eq!(
            github_enterprise_hostname(" https://from-config.ghe.com/ ", "OPSCOPE_TEST_GHE_HOST")
                .as_deref(),
            Some("from-config.ghe.com")
        );
        assert_eq!(
            github_enterprise_hostname("  ", "OPSCOPE_TEST_GHE_HOST").as_deref(),
            Some("from-env.ghe.com")
        );
        assert_eq!(github_enterprise_hostname("", "OPSCOPE_TEST_GHE_HOST_UNSET"), None);
    }

    #[test]
    fn an_unnamed_env_var_is_never_read() {
        // Opt-in: with no variable named, a value some other tool exported
        // must not move the widget off github.com.
        let _held = RestoreEnv::set("GITHUB_ENTERPRISE_HOSTNAME", "ambient.ghe.com");
        assert_eq!(github_enterprise_hostname("", ""), None);
        assert_eq!(github_enterprise_hostname("", "   "), None);
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                out.push(c);
                continue;
            }
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
        out
    }

    /// A frame that panics is a frame that says so, not a pane that goes.
    #[test]
    fn a_panic_while_building_a_frame_becomes_the_frame() {
        let rows = guard_frame("netwatch", 70, 12, || panic!("index 4 out of range"));
        let joined = rows.iter().map(|r| plain(r)).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("NETWATCH"), "the title went: {joined}");
        assert!(joined.contains("could not draw this frame"), "{joined}");
        // The reason reaches the reader, with where it came from - a panic
        // nobody can locate is a bug report nobody can act on.
        assert!(joined.contains("index 4 out of range"), "{joined}");
        assert!(joined.contains("lib.rs:"), "no location: {joined}");
        // And the way out is on screen.
        assert!(joined.contains("[q] quits"), "{joined}");
        // Exactly the height it was given, like any other frame.
        assert_eq!(rows.len(), 12);
        for row in &rows {
            assert!(plain(row).chars().count() <= 70, "{row:?}");
        }
    }

    /// A section that panicked must never come back empty.
    ///
    /// This is the founding hazard of the whole collection, reached from a
    /// new direction: an empty section and a section that could not be
    /// built look identical, and the reader would take "no data" from a
    /// pane that actually hit a bug. `guard_rows` is the form the widgets
    /// use, so it is the form this has to hold for.
    #[test]
    fn a_section_that_panicked_is_never_silently_empty() {
        let rows = guard_rows("codex", 80, || panic!("no rate for gpt-5.6-sol"));
        assert!(!rows.is_empty(), "a panic drew nothing at all");
        let joined = rows.iter().map(|r| plain(r)).collect::<Vec<_>>().join(" ");
        assert!(joined.contains("codex"), "{joined}");
        assert!(joined.contains("could not draw"), "{joined}");
        assert!(joined.contains("no rate for gpt-5.6-sol"), "{joined}");
        // No title and no padding: this goes inside a frame the widget is
        // still drawing the rest of, so it must not claim the pane.
        assert!(!joined.contains('╺'), "it drew a title over the widget's own");
        assert!(rows.len() < 12, "it padded a section to a frame: {}", rows.len());
        for row in &rows {
            assert!(plain(row).chars().count() <= 80, "{row:?}");
        }
    }

    /// And the way out is on screen, because a pane the reader cannot steer
    /// is one they will kill from another window.
    /// A zero-wide pane used to underflow `w - 1` while drawing the
    /// recovery rows, so the recovery itself panicked and the original
    /// reason never reached the screen.
    #[test]
    fn a_zero_wide_fault_still_draws() {
        let rows = guard_rows("w", 0, || panic!("boom"));
        assert!(!rows.is_empty(), "a zero-wide fault drew nothing");
    }

    /// A name longer than the pane must not wrap the recovery frame.
    #[test]
    fn a_narrow_fault_frame_stays_inside_its_width() {
        for w in 1..=16 {
            let rows = guard_frame("netwatch", w, 8, || panic!("boom"));
            for row in &rows {
                assert!(
                    display_width(&plain(row)) <= w,
                    "w={w} overflowed: {row:?}"
                );
            }
        }
    }

    #[test]
    fn the_fault_says_how_to_get_out_of_it() {
        let joined = guard_rows("w", 90, || panic!("boom"))
            .iter()
            .map(|r| plain(r))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("[q] quits"), "{joined}");
        assert!(joined.contains("[r]"), "{joined}");
    }

    /// The ordinary path is untouched: the rows the widget built, as they
    /// were, with nothing added and nothing measured twice.
    #[test]
    fn a_frame_that_builds_is_handed_back_unchanged() {
        let built = vec!["one".to_string(), "two".to_string()];
        let rows = guard_frame("ports", 40, 9, || built.clone());
        assert_eq!(rows, built);
    }

    /// Whatever the payload is, something readable reaches the row. An
    /// `unwrap` on a `None` panics with a `String`, `panic!` with a
    /// `&str`, and a panic carrying neither still has to say something.
    #[test]
    fn every_shape_of_panic_says_something() {
        for (name, rows) in [
            ("str", guard_frame("w", 60, 8, || panic!("plain str"))),
            (
                "string",
                guard_frame("w", 60, 8, || {
                    let missing: Option<u8> = None;
                    missing.expect("a value that was not there");
                    Vec::new()
                }),
            ),
            (
                "other",
                guard_frame("w", 60, 8, || std::panic::panic_any(7u8)),
            ),
        ] {
            let joined = rows.iter().map(|r| plain(r)).collect::<Vec<_>>().join(" ");
            assert!(joined.contains("could not draw"), "{name}: {joined}");
            let said = joined.split("frame.").nth(1).unwrap_or("");
            assert!(said.trim().len() > 4, "{name} said nothing: {joined}");
        }
    }
}

/// Non-blocking key input, decoding the sequences arrows arrive as.
///
/// Returns names for special keys and the bare character otherwise, and
/// restores the terminal's settings when dropped - including when the
/// widget exits by panicking.
pub struct Keyboard {
    fd: i32,
    saved: Option<libc::termios>,
    buf: Vec<u8>,
    /// What has arrived but not yet decoded. Kept between polls, because a
    /// sequence can be torn across two reads on a slow link and half an
    /// arrow key is not an Escape.
    pending: String,
    /// A bare ESC is held for one poll before it counts as Escape: it is
    /// indistinguishable from the start of a sequence still arriving.
    lone_esc: bool,
    /// When `pending` began with a terminal string that has not finished,
    /// so one that never does is let go as keys instead of holding them.
    string_since: Option<Instant>,
    /// Where this frame's footer hints are - key, frame row, first column,
    /// width - so a click on one arrives as the key it names. Empty until
    /// a widget registers a footer, which is what makes clickable hints
    /// something a widget opts into rather than something that happens to
    /// it.
    hints: Vec<(String, usize, usize, usize)>,
    /// Each registered hint as the palette lists it: its key, and its text
    /// as the footer drew it - `[r]estart`, `[↵] open`.
    actions: Vec<(String, String)>,
    /// Set by `typing` and spent by the next `poll`: a text field is open,
    /// so `!` is a character for it rather than the notices screen.
    typing: bool,
    /// Keys decoded but not yet handed back, because a `!` or a counter
    /// click among them cannot be read until the widget has acted on the
    /// keys before it - see `poll`.
    held: Vec<String>,
}

impl Keyboard {
    pub fn new() -> Keyboard {
        let fd = std::io::stdin().as_raw_fd();
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        let is_tty = unsafe { libc::isatty(fd) } == 1;
        let saved = if is_tty && unsafe { libc::tcgetattr(fd, &mut saved) } == 0 {
            let mut raw = saved;
            // cbreak, not full raw: characters arrive unbuffered and
            // unechoed, while the terminal keeps translating signals.
            raw.c_lflag &= !(libc::ICANON | libc::ECHO);
            raw.c_cc[libc::VMIN] = 0;
            raw.c_cc[libc::VTIME] = 0;
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
            remember_termios(fd, saved);
            Some(saved)
        } else {
            None
        };
        // A test that builds a Keyboard to hit-test a footer must not start
        // the session: the query goes to stdout, and a reply in that process
        // can push flag 1 onto a stream the test never captured.
        //
        // The terminal's colours are asked for first, and to the end. The
        // colour query reads stdin on its own and stops at a Device
        // Attributes reply; started after `terminal::start`, it read the
        // capability queries' DA as its own, gave up before the colours
        // came, and `auto` was Dusk for the life of the process. Asked
        // here, it is also never asked on the draw path later, where a
        // theme changed to `auto` would otherwise have it eat keys.
        #[cfg(not(test))]
        if saved.is_some() {
            let _ = terminal::terminal_theme();
            terminal::start();
        }
        Keyboard {
            pending: termtheme::take_typed(),
            lone_esc: false,
            string_since: None,
            fd,
            saved,
            buf: Vec::new(),
            hints: Vec::new(),
            actions: Vec::new(),
            typing: false,
            // Keys the palette had already read when it switched to this
            // widget. Taken once, so they are not still there for a restart.
            held: palette::take_handoff_keys(),
        }
    }

    /// Give back the terminal's line settings and original screen.
    ///
    /// A normal quit calls this and `restore_screen`; a panic unwinds through
    /// here without reaching the latter. Both therefore write exactly the
    /// signal path's `SCREEN_RESTORE`, rather than the weaker mouse-only reset
    /// that used to leave the last panic-covered frame behind. Handing the
    /// terminal to a child uses the same leave before `reclaim` enters again.
    ///
    /// Unlike the signal handler this may allocate and take the lock, since
    /// unwinding has already released whatever `draw` was holding.
    pub fn restore(&mut self) {
        resume_terminal_output();
        let _hold = terminal::block_handled_signals();
        // A redirected stdin has no saved termios, but setup may still own
        // stdout's alternate screen. Screen cleanup must not be gated on the
        // termios Option: that stranded 1049 precisely on the panic path.
        let saved = self.saved.take();
        clear_program_status();
        graphics::cleanup();
        terminal::release_terminal();
        // Panic, a normal exit, and handing the terminal to a child all
        // come through here. The signal paths pop in `cleanup_signal`.
        terminal::pop_keyboard();
        forget_termios();
        if let Some(saved) = saved {
            // TCSADRAIN could wait forever on stopped output beneath the
            // signal hold. The restore bytes are flushed explicitly below.
            unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &saved) };
        }
        let restore = ALT_SCREEN_ACTIVE.load(Ordering::Acquire);
        if restore {
            out(SCREEN_RESTORE);
        }
        flush();
        if restore {
            ALT_SCREEN_ACTIVE.store(false, Ordering::Release);
        }
    }

    /// Take the terminal back after handing it to a child.
    ///
    /// `restore` gives the saved settings back and forgets them, which is
    /// right on the way out and wrong in a launcher: the menu has to
    /// return to cbreak once the widget it started has finished with the
    /// terminal. Anything typed while the child had the keyboard belongs
    /// to the child, so what is left of it is dropped rather than
    /// delivered to the menu a moment later.
    pub fn reclaim(&mut self) {
        if self.saved.is_some() || unsafe { libc::isatty(self.fd) } != 1 {
            return;
        }
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(self.fd, &mut saved) } != 0 {
            return;
        }
        let mut raw = saved;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &raw) };
        remember_termios(self.fd, saved);
        self.saved = Some(saved);
        self.buf.clear();
        self.pending.clear();
        self.lone_esc = false;
        self.string_since = None;
        self.held.clear();
        // Whatever was on screen while the child had the terminal was the
        // child's, so no placement of ours describes it. Dropped for the
        // same reason the buffered input above is.
        self.hints.clear();
        forget_frame();
        // Enter the alternate screen before capability queries resume: those
        // belong to this widget, not to the child's restored main screen.
        claim_screen();
        terminal::start();
    }

    /// Make this frame's footer clickable.
    ///
    /// `top` is the frame row the footer's first line is drawn on and
    /// `indent` how far right it is shifted, both zero-based and in the
    /// same coordinates `click_at` reports - `rows[0]` as handed to `draw`
    /// is row zero. Most footers are indented by one, because most of them
    /// are drawn as `format!(" {}", line)`.
    ///
    /// Call it every frame, beside the draw. The footer moves when the
    /// pane resizes and wraps onto a second line when it narrows, so a
    /// placement kept from an older frame sends whatever key used to be
    /// under the pointer - and a hint that fires the wrong key is worse
    /// than one that fires none.
    ///
    /// Registering nothing is how a widget turns hint clicks back off:
    /// pass a footer with no spots, or simply never call this.
    pub fn footer_at(&mut self, footer: &Footer, top: usize, indent: usize) {
        self.actions = footer
            .spots
            .iter()
            .filter_map(|spot| {
                let line = footer.lines.get(spot.line)?;
                let text = cells_of(&strip_escapes(line), spot.col, spot.width);
                let text = text.trim();
                (!text.is_empty()).then(|| (spot.key.clone(), text.to_string()))
            })
            .collect();
        self.hints = footer
            .spots
            .iter()
            .map(|spot| {
                (
                    spot.key.clone(),
                    top + spot.line,
                    indent + spot.col,
                    spot.width,
                )
            })
            .collect();
    }

    /// Forget where the hints were.
    ///
    /// Any screen that takes the terminal over in this process has to call
    /// this on the way in, because the placements belong to the frame that
    /// was on screen and that frame has just been replaced. The settings
    /// screen shares the caller's `Keyboard`, and without this the
    /// launcher's `[q]uit` spot sat over settings' `[r]eload`: clicking
    /// reload backed out of settings instead, which is the exact failure
    /// `footer_at` warns about, arriving through a door it left open.
    pub fn forget_footer(&mut self) {
        self.hints.clear();
        self.actions.clear();
    }

    /// The widget's footer hints, each as its key and the text the footer
    /// drew for it: what the palette offers as this widget's own actions.
    /// Read before `forget_footer`, which the palette calls on the way in.
    pub(crate) fn footer_actions(&self) -> Vec<(String, String)> {
        self.actions.clone()
    }

    /// A click on a registered hint, as the key that hint names.
    ///
    /// Anything else is handed back untouched, clicks included: a click
    /// that missed every hint still reaches the widget as `click:x,y`, and
    /// that is what `row_at` is for.
    fn hint_under(&self, key: String) -> String {
        let Some((x, y)) = click_at(&key) else {
            return key;
        };
        // The notices counter core stamped on the top row. Not `!`: a typed
        // `!` is a character while a text field is open, and a click on
        // the counter is never typing, so it stays its own key until
        // `poll` has opened the screen with it.
        if y == 0 {
            if let Some((col, width)) = *COUNTER_SPOT.lock().unwrap_or_else(|e| e.into_inner()) {
                if x >= col && x < col + width {
                    return COUNTER_CLICK.to_string();
                }
            }
        }
        for (name, row, col, width) in &self.hints {
            if y == *row && x >= *col && x < col + width {
                return name.clone();
            }
        }
        key
    }

    /// Wait between frames, waking immediately when terminal input arrives.
    /// Does not consume input; poll() still owns decoding and protocol replies.
    pub fn wait(&self, timeout: Duration) {
        service_deferred_terminal_signal();
        // Keys `poll` held back are already here: the next frame is theirs.
        if !self.held.is_empty() {
            return;
        }
        if self.saved.is_none() {
            std::thread::sleep(timeout);
            return;
        }
        // Resolve a held Escape promptly without spinning on incomplete input.
        let timeout = if self.pending.is_empty() { timeout } else {
            timeout.min(Duration::from_millis(20))
        };
        let mut fd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
        unsafe { libc::poll(&mut fd, 1, millis); }
        // Signals interrupt the wait so resize/resume is handled next frame.
        // A hung-up descriptor is always ready; avoid a busy loop on disconnect.
        if fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            std::thread::sleep(timeout);
        }
    }

    /// Say a text field is open, so the next `poll` hands `!` back as the
    /// character typed rather than opening the notices screen.
    ///
    /// Call it on every pass that a filter box, a `/` search or a line
    /// editor has the keyboard, just before `poll`:
    ///
    /// ```ignore
    /// if typing {
    ///     keyboard.typing();
    /// }
    /// let mut keys = keyboard.poll();
    /// ```
    ///
    /// Spent by that one poll rather than held until someone turns it off,
    /// so a widget that closes its field without saying so cannot leave `!`
    /// dead for the rest of the session - the worst it can do is open the
    /// screen from a field, which is on screen at once rather than silent.
    pub fn typing(&mut self) {
        self.typing = true;
    }

    /// Hold `tail` for the next poll, ahead of anything already waiting.
    ///
    /// A screen opened from inside a modal's own loop reads `held` first,
    /// so the rest of the batch that pressed ↵ reaches that screen rather
    /// than the modal that opened it.
    pub(crate) fn hold(&mut self, tail: Vec<String>) {
        hold_ahead(&mut self.held, tail);
    }

    /// Every key waiting, decoded. Empty when nothing has been pressed.
    ///
    /// `!` is answered here, for every widget: it opens the notices screen
    /// and comes back when the reader backs out, and the widget's next
    /// frame paints over it. Not while a text field is open - see
    /// `typing` - and a click on the `[!]` counter opens it even then.
    ///
    /// Whether a `!` is text depends on every key before it, and a paste or
    /// a fast typist puts `/a!b` in one read: the `/` opens the filter that
    /// makes the `!` a character. So a read is handed back only up to the
    /// next `!` or counter click, and the rest is held for the next poll,
    /// by which time the widget has acted on what came before and said
    /// `typing()` again if a field is now open. Keys after the one that
    /// opens the screen are the screen's, in order.
    ///
    /// Never returns once the terminal has gone away: see `leave_after_hangup`.
    pub fn poll(&mut self) -> Vec<String> {
        let typing = std::mem::take(&mut self.typing);
        let fresh = self.poll_keys();
        // The terminal switched light and dark. A widget built its palette
        // once, from the colours it asked for at start, so it starts again
        // and asks again - the way saving its settings does. Only when the
        // theme in force is the terminal's own: a named theme did not change.
        // Not while a modal with a captured frame is up: the picker, the
        // palette. Nor under an unsaved edit - a field being typed in, the
        // settings screen - which a restart would throw away. The switch is
        // kept for the poll after they close rather than taken and dropped.
        if !typing
            && !picker::OPEN.load(Ordering::Acquire)
            && !palette::OPEN.load(Ordering::Acquire)
            && !settings::SCREEN_OPEN.load(Ordering::Acquire)
            && terminal::SCHEME_CHANGED.swap(false, Ordering::AcqRel)
            && theme::current().id == "terminal"
        {
            settings::relaunch(self);
        }
        // A theme changed in the picker in another pane, or in config.json
        // by hand, does not restart this widget: `draw_plots` picks it up
        // and draws the next frame in it (`theme::watch`).
        self.held.extend(fresh);
        let (mut keys, opens) = next_turn(&mut self.held, typing, notices::answers_bang());
        if opens {
            notices::run(self);
        }
        // ctrl-k opens the command palette over whatever widget this is;
        // ctrl-t opens the theme picker directly. Both are answered here
        // for every widget, and neither opens over another screen - not
        // over the picker or palette, and not from the settings or
        // notices screen, where a second screen would clear the outer
        // one's flag when it closed.
        let free = || {
            !palette::OPEN.load(Ordering::Acquire)
                && !picker::OPEN.load(Ordering::Acquire)
                && !settings::SCREEN_OPEN.load(Ordering::Acquire)
                && !notices::screen_open()
        };
        if free() && split_at(&mut keys, &mut self.held, palette::KEY) {
            // A footer action run from the palette is its key, handed to
            // the widget as if it were typed: the widget's own arm runs it.
            if let Some(key) = palette::run(self) {
                keys.push(key);
            }
        }
        if free() && split_at(&mut keys, &mut self.held, picker::KEY) {
            let (base_rows, base_plots) = LAST_FRAME
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_default();
            picker::run_over(self, &base_rows, &base_plots);
        }
        keys
    }

    fn poll_keys(&mut self) -> Vec<String> {
        service_deferred_terminal_signal();
        if self.saved.is_none() {
            return Vec::new();
        }
        if hung_up(self.fd) {
            self.leave_after_hangup();
        }
        if SESSION_CHANGED.swap(false, Ordering::AcqRel) {
            graphics::cleanup();
            forget_frame();
            // Suspend used the same alternate-screen leave as an exit. Resume
            // claims a fresh screen before restarting capability negotiation.
            claim_screen();
            terminal::start();
        }
        let mut chunk = [0u8; 64];
        loop {
            let flags = unsafe { libc::fcntl(self.fd, libc::F_GETFL) };
            unsafe { libc::fcntl(self.fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
            let n = std::io::stdin().read(&mut chunk);
            unsafe { libc::fcntl(self.fd, libc::F_SETFL, flags) };
            match n {
                Ok(0) | Err(_) => break,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
            }
        }
        self.pending
            .push_str(&String::from_utf8_lossy(&self.buf).to_string());
        self.buf.clear();
        let keys = settle(
            &mut self.pending,
            &mut self.lone_esc,
            &mut self.string_since,
            Instant::now(),
        );
        keys.into_iter().map(|key| self.hint_under(key)).collect()
    }
}

/// Put `tail` at the front of `held`, ahead of anything already waiting.
///
/// `held` is read by the next `poll` first, so keys put here reach
/// whatever runs next - a screen opened from inside `run`, or the keyboard
/// after this poll returns. Ahead of the rest because these keys arrived
/// earlier than anything already waiting.
fn hold_ahead(held: &mut Vec<String>, tail: Vec<String>) {
    let mut rest = std::mem::take(held);
    held.extend(tail);
    held.append(&mut rest);
}

/// Take `key` out of `keys` and hold everything after it for the screen
/// that key opens.
///
/// The screen runs inside the poll that saw the key, and its own `poll`
/// reads `held` first - the same split [`next_turn`] makes for `!`. So a
/// paste of `ctrl-k`, `not`, ↵ reaches the palette with `not` and ↵ still
/// to come, instead of handing them to the widget once the box closes.
fn split_at(keys: &mut Vec<String>, held: &mut Vec<String>, key: &str) -> bool {
    let Some(at) = keys.iter().position(|k| k == key) else {
        return false;
    };
    let tail: Vec<String> = keys.split_off(at + 1);
    keys.pop();
    hold_ahead(held, tail);
    true
}

/// What a click on the notices counter arrives as inside `Keyboard`, until
/// `poll` has opened the screen with it. Not a key any widget answers, and
/// not `click:x,y`, so a widget handed one does nothing with it.
const COUNTER_CLICK: &str = "click:notices";

/// One poll's share of the keys waiting in `held`, and whether it opens
/// the notices screen.
///
/// A key at the front that opens the screen is taken alone: a `!` while no
/// text field has the keyboard, or a click on the counter whatever does.
/// Neither opens anything when the channel cannot answer - not started, or
/// its screen already up, where `!` is the key that closes it. Otherwise
/// everything up to the next `!` or counter click is handed back, and what
/// is left waits until the widget has acted on it.
fn next_turn(held: &mut Vec<String>, typing: bool, answers: bool) -> (Vec<String>, bool) {
    let decides = |k: &String| k == "!" || k == COUNTER_CLICK;
    if let Some(first) = held.first() {
        if answers && (first == COUNTER_CLICK || (first == "!" && !typing)) {
            held.remove(0);
            return (Vec::new(), true);
        }
    }
    let cut = held
        .iter()
        .skip(1)
        .position(decides)
        .map(|at| at + 1)
        .unwrap_or(held.len());
    (held.drain(..cut).collect(), false)
}

impl Keyboard {
    /// Exit, because the terminal this widget was drawing on is gone.
    ///
    /// When a pane's terminal closes - the tmux server killed, the window
    /// shut - SIGHUP goes to the terminal's session, and a widget that is
    /// not in that session, or that inherited SIGHUP ignored, never hears
    /// it. Nothing else stops it: every read is an empty one, every write
    /// fails silently, and the pollers carry on polling. One copy of
    /// agent-usage ran like that for six hours at 95% CPU with nobody able
    /// to see it. So `poll`, which every widget calls every frame, looks
    /// for the hang-up itself and leaves.
    ///
    /// The terminal is not restored: there is nothing left to restore it
    /// for, and draining output to a terminal nobody reads is a way to
    /// block forever. What outlives the process - shared-memory images -
    /// is still released. `_exit` rather than `exit`, so no flush of
    /// buffered output can wait on the dead terminal either.
    fn leave_after_hangup(&mut self) -> ! {
        self.saved = None;
        forget_termios();
        graphics::cleanup();
        unsafe { libc::_exit(128 + libc::SIGHUP) }
    }
}

/// Whether the terminal on `fd` has hung up.
///
/// A terminal whose other end has closed is always readable and every read
/// of it returns nothing, which with `VMIN` at zero is exactly what a live
/// terminal with no key pressed returns - so a read cannot tell the two
/// apart and `poll` has to. Only `POLLHUP` counts: `POLLNVAL` is a
/// descriptor that is not open, which is not this, and some platforms
/// report it for terminals that are perfectly alive.
fn hung_up(fd: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let ready = unsafe { libc::poll(&mut p, 1, 0) };
    ready > 0 && p.revents & libc::POLLHUP != 0
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        let panicking = std::thread::panicking();
        self.restore();
        if panicking {
            // The panic hook records rather than writes while the alternate
            // screen still owns the terminal. Now that restore has left it,
            // put the reason on the shell's screen where it survives.
            if let Some(reason) = take_panic_reason() {
                eprintln!("{reason}");
            }
        }
    }
}

/// Turn a run of input bytes into key names.
/// How long the unmapped escape sequence at the front of `s` is, in chars.
///
/// The shapes a terminal actually sends: CSI is ESC [ then parameter
/// digits and semicolons then a final letter or tilde; SS3 is ESC O then
/// one letter. Anything matching is a key this program does not use -
/// Delete, a function key, a focus report, a bracketed-paste marker - and
/// must be swallowed whole. Emitting it a character at a time is how F9
/// came to reset the pomodoro count, "0" being a real binding in clocks.
fn escape_len(s: &[char]) -> Option<usize> {
    if s.first() != Some(&'\x1b') {
        return None;
    }
    match s.get(1) {
        Some('[') => {
            let mut i = 2;
            while matches!(s.get(i), Some(c) if ('\x20'..='\x3f').contains(c)) {
                i += 1;
            }
            match s.get(i) {
                Some(c) if ('\x40'..='\x7e').contains(c) => Some(i + 1),
                _ => None,
            }
        }
        Some('O') => match s.get(2) {
            Some(c) if c.is_ascii_alphabetic() => Some(3),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `s` is the start of a sequence that has not finished arriving.
///
/// ESC, ESC O, and ESC [ with only parameter characters after it can all
/// still become a key. Holding them costs nothing - the next read either
/// completes the sequence or makes it a malformed escape - and it is the
/// difference between a torn arrow key being an arrow and it being three
/// characters that other keys are bound to.
/// An SGR mouse report: how many characters it took, and the wheel key it
/// means if it is one.
///
/// `ESC [ < button ; column ; row M` for a press, `m` for a release. The
/// wheel is button 64 up and 65 down, and it only ever presses - there is
/// no release to pair with, which is why a wheel `m` is not a thing to
/// wait for.
///
/// Returns `Some((len, None))` for a report that is well-formed and means
/// nothing here - a release, a middle or right button, a drag. Those are
/// consumed rather than passed on, because a report nobody handles must
/// still not arrive as keystrokes.
///
/// A report still arriving returns `None` and is left in the buffer for
/// the next poll, which is what the caller does with every other partial
/// sequence.
fn mouse_report(s: &[char]) -> Option<(usize, Option<String>)> {
    if s.first() != Some(&'\x1b') || s.get(1) != Some(&'[') || s.get(2) != Some(&'<') {
        return None;
    }
    // Button, column, row. The column and row were read past and thrown
    // away while only the wheel meant anything; a click is a position or
    // it is nothing, so all three are kept now.
    let mut fields = [0u32; 3];
    let mut field = 0usize;
    let mut digits = 0;
    let mut i = 3;
    loop {
        while let Some(c) = s.get(i).filter(|c| c.is_ascii_digit()) {
            if let Some(slot) = fields.get_mut(field) {
                // Saturating, so a terminal sending a preposterous number
                // cannot wrap it round into one that means something else.
                *slot = slot.saturating_mul(10).saturating_add(*c as u32 - '0' as u32);
            }
            digits += 1;
            i += 1;
        }
        if s.get(i) == Some(&';') {
            field += 1;
            i += 1;
            continue;
        }
        break;
    }
    if digits == 0 {
        return None;
    }
    match s.get(i) {
        Some(end @ ('M' | 'm')) => {
            let press = *end == 'M';
            // SGR adds Shift (4), Meta (8) and Control (16) to the
            // button. A modified wheel is still a wheel - 68 is
            // shift-up, 81 is ctrl-down - and matching the bare 64/65
            // only would consume those reports without scrolling. The
            // same goes for a click: a ctrl-click is a click, since
            // nothing here gives a modifier a meaning of its own.
            let key = match fields[0] & !(4 | 8 | 16) {
                64 => Some("wheel-up".to_string()),
                65 => Some("wheel-down".to_string()),
                // The left button going down, and only that. The release
                // is where a drag ends, and a drag is the terminal's own
                // text selection - or, inside Luvus, its copy gesture. A
                // widget that acted on the release would be answering the
                // end of somebody else's gesture. Button 1 and 2 are the
                // middle and right, which nothing here binds: a menu
                // reachable only by right-clicking has no hint, no --help
                // line and no doc row, and is invisible to the check that
                // would have caught that.
                0 if press => Some(format!(
                    "click:{},{}",
                    // The terminal counts from one and the widget counts
                    // from zero, `rows[0]` being the top line `draw`
                    // paints. Converted here so no widget has to hold the
                    // off-by-one.
                    fields[1].saturating_sub(1),
                    fields[2].saturating_sub(1)
                )),
                _ => None,
            };
            Some((i + 1, key))
        }
        // Nothing yet, or something that is not a terminator: incomplete.
        _ => None,
    }
}

/// Longest terminal string held while waiting for its terminator. Replies
/// this program asks for are a few dozen characters.
const MAX_PENDING_STRING: usize = 1024;

/// How long an unfinished terminal string may sit before it is treated as
/// keys. A reply arrives in one burst; `ESC ]` that goes quiet is Alt+].
const STRING_PATIENCE: Duration = Duration::from_millis(250);

fn still_arriving(s: &[char]) -> bool {
    match s {
        [] => false,
        ['\x1b'] => true,
        ['\x1b', 'O'] => true,
        // A terminal string (a protocol reply) still waiting for its BEL or
        // ESC \. Its body never holds an ESC except as the first half of
        // that terminator, so an ESC anywhere else is a new key - Alt+]
        // followed by an arrow or Escape - and the string was never one.
        // Bounded too, so a stray introducer cannot swallow input forever;
        // `Keyboard::poll` also gives up on one that stops arriving.
        ['\x1b', '_' | ']' | 'P' | '^' | 'X', rest @ ..] => {
            rest.len() < MAX_PENDING_STRING
                && !rest
                    .iter()
                    .take(rest.len().saturating_sub(1))
                    .any(|c| *c == '\x1b')
        }
        // A mouse report that has not reached its M or m yet. Without this
        // arm the `<` fails the test below, the report is declared
        // malformed, and the ESC is dropped one character at a time -
        // which hands the widget `[`, `<`, digits and `;` as keystrokes.
        // A wheel turn arriving across two reads is not unusual; it is
        // what a poll landing mid-sequence looks like.
        ['\x1b', '[', '<', rest @ ..] => rest
            .iter()
            .all(|c| c.is_ascii_digit() || *c == ';'),
        ['\x1b', '[', rest @ ..] => rest
            .iter()
            .all(|c| ('\x20'..='\x3f').contains(c)),
        _ => false,
    }
}

/// Decode what has arrived, then let go of a terminal string that has been
/// left unfinished for too long.
fn settle(
    pending: &mut String,
    lone_esc: &mut bool,
    since: &mut Option<Instant>,
    now: Instant,
) -> Vec<String> {
    let arrived = pending.len();
    let mut signals = Vec::new();
    let mut flow = Vec::new();
    // One snapshot for this poll. Flag 1 reports the bytes the line
    // discipline used to eat, so the saved termios — not the usual
    // defaults — decides which of them are signals or flow control.
    let tty = saved_line_discipline();
    let mut keys = decode_reporting(pending, lone_esc, &mut signals, &mut flow, &tty);
    if pending.len() < arrived {
        // decode consumed something, and an unfinished string can only
        // follow what it consumed: whatever is held now started in this
        // read, so it gets its own patience.
        *since = None;
    }
    keys.extend(release_stale_string(
        pending,
        lone_esc,
        since,
        now,
        &mut signals,
        &mut flow,
        &tty,
    ));
    // Hold or release frames before a signal runs. A stop must not
    // `tcflow` the tty: the next draw would block this thread, and on
    // Linux a typed start character does not clear a programmatic stop.
    // SIGINT and SIGQUIT do not return.
    apply_output_flow(&flow);
    raise_legacy_signals(&signals);
    keys
}

/// Let go of a terminal string that started arriving and then stopped.
///
/// `ESC ]` is how a terminal sends Alt+], and Escape then `]` inside one
/// read looks the same. Both look like the start of a reply, and without
/// this every later key would be held behind them. The ESC is dropped and
/// the rest decoded as keys, which is what happened to `ESC ]` before
/// replies were understood at all.
fn release_stale_string(
    pending: &mut String,
    lone_esc: &mut bool,
    since: &mut Option<Instant>,
    now: Instant,
    signals: &mut Vec<libc::c_int>,
    flow: &mut Vec<OutputFlow>,
    tty: &LineDiscipline,
) -> Vec<String> {
    // decode() leaves only an unfinished tail, so an introducer here is a
    // string still waiting for its terminator.
    let head: Vec<char> = pending.chars().take(2).collect();
    if !matches!(head.as_slice(), ['\x1b', '_' | ']' | 'P' | '^' | 'X']) {
        *since = None;
        return Vec::new();
    }
    let started = *since.get_or_insert(now);
    if now.duration_since(started) < STRING_PATIENCE {
        return Vec::new();
    }
    *since = None;
    pending.remove(0);
    decode_reporting(pending, lone_esc, signals, flow, tty)
}

/// The name a single legacy byte already has, shared with `CSI u` so the
/// two forms cannot drift. vim's scroll pair, readline's kill-line and
/// kill-to-end, and the palette's key are named rather than left as
/// control bytes: a widget matching `"\x05"` reads as a typo, and a
/// control byte in a match arm is invisible to anyone scanning the file
/// for its keys. Those are safe to take. The terminal is in cbreak with
/// the saved `ISIG` and `IXON` still on, so the bytes those modes
/// intercept never arrive here as themselves. Flag 1 sends the same
/// chords as `CSI u`, and [`legacy_named`] turns them back into the
/// signals or the flow control the saved termios describes.
fn name_byte(ch: char) -> String {
    match ch {
        '\r' | '\n' => "enter".to_string(),
        '\t' => "tab".to_string(),
        '\u{7f}' | '\u{8}' => "backspace".to_string(),
        '\u{1b}' => "esc".to_string(),
        '\u{19}' => "ctrl-y".to_string(),
        '\u{5}' => "ctrl-e".to_string(),
        '\u{15}' => "ctrl-u".to_string(),
        '\u{14}' => "ctrl-t".to_string(),
        '\u{b}' => "ctrl-k".to_string(),
        c => c.to_string(),
    }
}

/// The byte a legacy terminal emits for Ctrl held with `ch`, from the
/// keyboard protocol's legacy ctrl table. Keys the table leaves untouched
/// stay the character itself.
fn ctrl_legacy(ch: char) -> char {
    match ch.to_ascii_lowercase() {
        ' ' | '@' | '2' => '\0',
        'a'..='z' => char::from((ch.to_ascii_lowercase() as u32 as u8) & 0x1f),
        '[' | '3' => '\u{1b}',
        '\\' | '4' => '\u{1c}',
        ']' | '5' => '\u{1d}',
        '^' | '6' | '~' => '\u{1e}',
        '/' | '7' | '_' => '\u{1f}',
        '?' | '8' => '\u{7f}',
        other => other,
    }
}

fn shifted(ch: char) -> char {
    match ch {
        'a'..='z' => ch.to_ascii_uppercase(),
        '`' => '~',
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        other => other,
    }
}

fn read_number(s: &[char], i: &mut usize) -> Option<u32> {
    let start = *i;
    let mut n = 0u32;
    while let Some(c) = s.get(*i).filter(|c| c.is_ascii_digit()) {
        n = n.saturating_mul(10).saturating_add(*c as u32 - '0' as u32);
        *i += 1;
    }
    (*i > start).then_some(n)
}

/// A finished `CSI … u` key report: how many characters it took, and the
/// legacy name of a press or a repeat. A release is consumed and named
/// nothing. Anything that is not this shape returns `None` so the legacy
/// decoder still owns it.
///
/// Alt does not change the name. A legacy terminal sends Alt as an ESC
/// prefix, and that prefix is discarded, so Alt+a is already `"a"`. The
/// CSI form has to produce that same name or a widget's match arm would
/// see a key it was not written for. The gain is that Alt+[ arrives as
/// `[` instead of sitting in the buffer as an unfinished control sequence.
fn kitty_press(s: &[char], tty: &LineDiscipline) -> Option<(usize, Option<LegacyPress>)> {
    if s.first() != Some(&'\x1b') || s.get(1) != Some(&'[') {
        return None;
    }
    let mut i = 2;
    if !s.get(i).is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let code = read_number(s, &mut i)?;
    while s.get(i) == Some(&':') {
        i += 1;
        read_number(s, &mut i)?;
    }
    let mut modifiers = 1u32;
    let mut event = 1u32;
    if s.get(i) == Some(&';') {
        i += 1;
        if s.get(i).is_some_and(|c| c.is_ascii_digit()) {
            modifiers = read_number(s, &mut i)?;
        }
        if s.get(i) == Some(&':') {
            i += 1;
            event = read_number(s, &mut i).unwrap_or(1);
        }
        if s.get(i) == Some(&';') {
            i += 1;
            while s.get(i).is_some_and(|c| c.is_ascii_digit() || *c == ':') {
                i += 1;
            }
        }
    }
    if s.get(i) != Some(&'u') {
        return None;
    }
    i += 1;
    if event == 3 {
        return Some((i, None));
    }
    Some((i, legacy_named(code, modifiers, tty)))
}

/// What the line discipline would have done with a byte before flag 1
/// turned that byte into a `CSI u` report.
///
/// Taken from the termios `Keyboard` saved, not from the usual defaults.
/// No saved tty means none of these bytes are special: there is no driver
/// underneath to have eaten them.
#[derive(Clone, Copy, Debug)]
struct LineDiscipline {
    isig: bool,
    intr: u8,
    quit: u8,
    susp: u8,
    ixon: bool,
    start: u8,
    stop: u8,
}

impl LineDiscipline {
    fn inactive() -> Self {
        Self {
            isig: false,
            intr: 0,
            quit: 0,
            susp: 0,
            ixon: false,
            start: 0,
            stop: 0,
        }
    }

    fn from_termios(ios: &libc::termios) -> Self {
        let cc = |index: usize| ios.c_cc[index] as u8;
        Self {
            isig: ios.c_lflag & libc::ISIG != 0,
            intr: cc(libc::VINTR),
            quit: cc(libc::VQUIT),
            susp: cc(libc::VSUSP),
            ixon: ios.c_iflag & libc::IXON != 0,
            start: cc(libc::VSTART),
            stop: cc(libc::VSTOP),
        }
    }

    /// `IXON` is consulted before `ISIG`. That is the order the line
    /// discipline uses, so a byte configured as both stops output and does
    /// not also raise the signal.
    fn flow_for(&self, ch: char) -> Option<OutputFlow> {
        if !self.ixon || !ch.is_ascii() {
            return None;
        }
        let byte = ch as u8;
        if special_char(byte, self.stop) {
            Some(OutputFlow::Stop)
        } else if special_char(byte, self.start) {
            Some(OutputFlow::Start)
        } else {
            None
        }
    }

    fn signal_for(&self, ch: char) -> Option<libc::c_int> {
        if !self.isig || !ch.is_ascii() {
            return None;
        }
        let byte = ch as u8;
        if special_char(byte, self.intr) {
            Some(libc::SIGINT)
        } else if special_char(byte, self.quit) {
            Some(libc::SIGQUIT)
        } else if special_char(byte, self.susp) {
            Some(libc::SIGTSTP)
        } else {
            None
        }
    }
}

/// A configured special character. `_POSIX_VDISABLE` — 0 on Linux, 0xff on
/// macOS — means the slot is off, not that the NUL or 0xff byte is special.
fn special_char(byte: u8, configured: u8) -> bool {
    configured != libc::_POSIX_VDISABLE as u8 && byte == configured
}

/// The termios `Keyboard` saved before it entered cbreak. The flag is
/// published after the struct, so a reader that sees it set sees the copy.
fn saved_line_discipline() -> LineDiscipline {
    if !HAS_TERMIOS.load(Ordering::Acquire) {
        return LineDiscipline::inactive();
    }
    let ios = unsafe { SAVED_IOS };
    LineDiscipline::from_termios(&ios)
}

/// Stop or restart terminal output, the thing `IXON` did with `VSTOP` and
/// `VSTART` before those bytes were delivered as reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputFlow {
    Stop,
    Start,
}

/// Set while frames are held. `draw` checks it and returns without writing.
/// The keyboard poll keeps running, so the start character and Ctrl-C still
/// arrive. `TCOOFF` is the wrong tool: it stops the tty this thread writes,
/// and the read never happens.
static OUTPUT_HELD: AtomicBool = AtomicBool::new(false);

fn output_held() -> bool {
    OUTPUT_HELD.load(Ordering::Acquire)
}

fn apply_output_flow(actions: &[OutputFlow]) {
    for action in actions {
        match action {
            OutputFlow::Stop => OUTPUT_HELD.store(true, Ordering::Release),
            OutputFlow::Start => {
                // Only a real resume forgets the frame. A start character
                // while output is already running must not repaint.
                if OUTPUT_HELD.swap(false, Ordering::AcqRel) {
                    forget_frame();
                    screen_lost();
                }
            }
        }
    }
}

/// A press `CSI u` turns into. A release is the `None` beside the length,
/// not a variant: it is consumed and names nothing.
enum LegacyPress {
    Key(String),
    /// The chord whose legacy byte is the saved VINTR, VSUSP, or VQUIT.
    Signal(libc::c_int),
    /// The chord whose legacy byte is the saved VSTOP or VSTART.
    Flow(OutputFlow),
}

/// The key name `code` with Kitty's modifier field would have under the
/// legacy encoding. Shift-tab stays unnamed: legacy sends `CSI Z`, which
/// is dropped. Modifiers this program has no binding for are dropped too.
///
/// Printable non-ASCII is the character itself. Alt is an ESC prefix in
/// the legacy encoding and that prefix is not part of the name, so
/// Alt+é and é agree. Functional keys this program does not bind stay
/// unnamed, including the private-use numbers flag 1 uses for them.
fn legacy_named(code: u32, modifiers: u32, tty: &LineDiscipline) -> Option<LegacyPress> {
    let bits = modifiers.saturating_sub(1) & !0b1100_0000;
    if bits & !0b0111 != 0 {
        return None;
    }
    let shift = bits & 1 != 0;
    let ctrl = bits & 4 != 0;
    // Flag 1 gives keypad keys their own numbers. Legacy mode sends the
    // non-keypad key, which is the name already matched below.
    if let Some(name) = keypad_motion(code) {
        return Some(LegacyPress::Key(name.to_string()));
    }
    // The keypad number is already the key. Shift and Ctrl must not run it
    // through the main-keyboard tables: Ctrl+keypad 4 is not VQUIT, and
    // Shift+keypad 1 is not `!`.
    if let Some(ch) = keypad_text(code) {
        return Some(LegacyPress::Key(ch.to_string()));
    }
    match code {
        27 if !shift && !ctrl => return Some(LegacyPress::Key("esc".to_string())),
        13 if !shift => return Some(LegacyPress::Key("enter".to_string())),
        9 if !shift => return Some(LegacyPress::Key("tab".to_string())),
        127 | 8 if !shift => return Some(LegacyPress::Key("backspace".to_string())),
        _ => {}
    }
    let ch = char::from_u32(code)?;
    if ch.is_control() || is_private_use(ch) {
        return None;
    }
    named_text(ch, shift, ctrl, tty)
}

/// Enter and the keypad arrows, as the legacy sequences already name them.
/// Insert, delete and begin have no name in this decoder, so they are absent.
fn keypad_motion(code: u32) -> Option<&'static str> {
    Some(match code {
        57414 => "enter",
        57417 => "left",
        57418 => "right",
        57419 => "up",
        57420 => "down",
        57421 => "pgup",
        57422 => "pgdn",
        57423 => "home",
        57424 => "end",
        _ => return None,
    })
}

/// Keypad digits and the operators a numpad sends as text. `57399` is 0.
fn keypad_text(code: u32) -> Option<char> {
    Some(match code {
        57399..=57408 => char::from(b'0' + (code - 57399) as u8),
        57409 => '.',
        57410 => '/',
        57411 => '*',
        57412 => '-',
        57413 => '+',
        57415 => '=',
        57416 => ',',
        _ => return None,
    })
}

fn is_private_use(ch: char) -> bool {
    matches!(
        ch,
        '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}'
    )
}

fn named_text(ch: char, shift: bool, ctrl: bool, tty: &LineDiscipline) -> Option<LegacyPress> {
    // Shift is not part of the legacy byte: Ctrl-Shift-C is its own report,
    // and the driver never saw 0x03 for it. Alt is a prefix the driver still
    // acts on, so Alt-Ctrl-C signals and Alt-Ctrl-S still stops output.
    if ctrl && !shift {
        let byte = ctrl_legacy(ch);
        if let Some(action) = tty.flow_for(byte) {
            return Some(LegacyPress::Flow(action));
        }
        if let Some(sig) = tty.signal_for(byte) {
            return Some(LegacyPress::Signal(sig));
        }
    }
    if !ch.is_ascii() {
        return Some(LegacyPress::Key(ch.to_string()));
    }
    let produced = if ctrl {
        ctrl_legacy(ch)
    } else if shift {
        shifted(ch)
    } else {
        ch
    };
    Some(LegacyPress::Key(name_byte(produced)))
}

fn raise_legacy_signals(signals: &[libc::c_int]) {
    for &sig in signals {
        unsafe { libc::raise(sig) };
    }
}

/// Turn what the terminal sent into key names, leaving anything incomplete
/// in `buf` for the next poll.
///
/// This mirrors common.py's Keyboard.poll rather than reinventing it: the
/// order of the checks is what decides whether an unknown key is silently
/// ignored or arrives as a handful of characters that other keys are bound
/// to.
/// Key names only. Signal chords are not names; [`settle`] raises them.
/// Tests read this. The live poll goes through [`decode_reporting`].
#[cfg(test)]
fn decode(buf: &mut String, lone_esc: &mut bool) -> Vec<String> {
    let mut signals = Vec::new();
    let mut flow = Vec::new();
    // No saved tty in a decoder test. Assuming ^C and ^S here would make
    // the result depend on whichever terminal happened to run the suite.
    decode_reporting(
        buf,
        lone_esc,
        &mut signals,
        &mut flow,
        &LineDiscipline::inactive(),
    )
}

fn decode_reporting(
    buf: &mut String,
    lone_esc: &mut bool,
    signals: &mut Vec<libc::c_int>,
    flow: &mut Vec<OutputFlow>,
    tty: &LineDiscipline,
) -> Vec<String> {
    const SEQUENCES: &[(&str, &str)] = &[
        ("\x1b[A", "up"),
        ("\x1b[B", "down"),
        ("\x1b[C", "right"),
        ("\x1b[D", "left"),
        ("\x1bOA", "up"),
        ("\x1bOB", "down"),
        ("\x1bOC", "right"),
        ("\x1bOD", "left"),
        ("\x1b[5~", "pgup"),
        ("\x1b[6~", "pgdn"),
        ("\x1b[H", "home"),
        ("\x1b[F", "end"),
        // The other encoding of the same two keys. Which one arrives
        // depends on the terminal and on whether it is in application
        // cursor mode, so both have to be understood or Home and End work
        // on some clients and not others.
        ("\x1b[1~", "home"),
        ("\x1b[4~", "end"),
    ];
    let mut keys = Vec::new();
    let mut chars: Vec<char> = buf.chars().collect();
    let mut at = 0usize;
    while at < chars.len() {
        if chars[at] == '\x1b' {
            let rest: String = chars[at..].iter().collect();
            if let Some(len) = terminal::string_len(&chars[at..]) {
                terminal::reply(&chars[at..at + len].iter().collect::<String>());
                at += len;
                continue;
            }
            // Longest wins: ESC [ 1 ~ is Home, not ESC [ 1 followed by ~.
            let found = SEQUENCES
                .iter()
                .filter(|(seq, _)| rest.starts_with(seq))
                .max_by_key(|(seq, _)| seq.chars().count());
            if let Some((seq, name)) = found {
                keys.push((*name).to_string());
                at += seq.chars().count();
                continue;
            }
            // Mouse first, because nothing below can see it. An SGR report
            // is `ESC [ < b ; x ; y M`, and the `<` stops `escape_len` and
            // `still_arriving` alike - both only walk digits and `;` after
            // `ESC [`. Without this branch the ESC is dropped one character
            // at a time and the rest of the report arrives as keystrokes:
            // `[`, `<`, digits, `;`, `M`. On a widget with a filter that is
            // typing into it; on one without, `M` is whatever `M` does.
            if let Some((len, mouse)) = mouse_report(&chars[at..]) {
                at += len;
                if let Some(name) = mouse {
                    keys.push(name);
                }
                continue;
            }
            // Kitty keyboard protocol, before the catch-all that drops
            // unknown CSI. `CSI 27 u` is the Escape key and is finished in
            // this poll; a bare ESC is still a prefix and still waits.
            if let Some((len, key)) = kitty_press(&chars[at..], tty) {
                at += len;
                match key {
                    Some(LegacyPress::Key(name)) => keys.push(name),
                    Some(LegacyPress::Signal(sig)) => signals.push(sig),
                    Some(LegacyPress::Flow(action)) => flow.push(action),
                    None => {}
                }
                continue;
            }
            if let Some(len) = escape_len(&chars[at..]) {
                terminal::reply(&chars[at..at + len].iter().collect::<String>());
                at += len; // a sequence this program does not map; drop it
                continue;
            }
            if still_arriving(&chars[at..]) {
                // Either a bare ESC or a half-arrived sequence. A bare ESC
                // only counts as Escape once a second poll has found
                // nothing following it; a longer prefix is simply kept,
                // since it cannot be Escape at all.
                if chars.len() - at == 1 {
                    if *lone_esc {
                        at += 1;
                        *lone_esc = false;
                        keys.push("esc".to_string());
                    } else {
                        *lone_esc = true;
                    }
                }
                break;
            }
            at += 1; // malformed; discard the ESC and carry on
            continue;
        }
        let ch = chars[at];
        at += 1;
        keys.push(name_byte(ch));
    }
    chars.drain(..at);
    *buf = chars.into_iter().collect();
    if buf != "\x1b" {
        *lone_esc = false;
    }
    keys
}

/// Run a command and give up on it after `seconds`.
///
/// std's `.output()` waits forever, and every one of these commands talks
/// to something that can stop answering - a tailnet coordination server,
/// a Herdr socket, a wedged `ss`. The Pythons all pass a timeout; the port
/// dropped them, so a hung child froze the poll thread with no error and
/// the pane kept drawing its last frame as though it were current.
///
/// Returns everything the child produced, so a caller that needs the exit
/// status or stderr - to say why a command refused - still has them. Both
/// pipes are captured for that reason: `run` below and `ports`'s `refusal`
/// each read `stderr` to name a refusal, and while it was sent to /dev/null
/// they had nothing to read, so "tailscale serve needs an operator" and
/// every other permission, login and bad-argument message arrived as an
/// exit status or as the word "refused".
pub fn run_full(args: &[&str], seconds: u64) -> Result<std::process::Output, String> {
    run_full_in(args, seconds, None)
}

/// [`run_full`], started in `dir` rather than in this process's own
/// directory - for a command that answers differently inside a repository.
pub fn run_full_in(
    args: &[&str],
    seconds: u64,
    dir: Option<&std::path::Path>,
) -> Result<std::process::Output, String> {
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    let Some((program, rest)) = args.split_first() else {
        return Err("no command given".into());
    };
    let mut command = Command::new(program);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let child = command
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {}", program, e))?;
    let pid = child.id() as i32;
    let (tx, rx) = mpsc::channel();
    // wait_with_output drains both pipes while it waits; doing the wait on
    // this side and the reads afterwards would deadlock on a child that
    // fills its stdout or stderr buffer.
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(std::time::Duration::from_secs(seconds)) {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("{}: {}", program, e)),
        Err(_) => {
            // SIGKILL rather than SIGTERM: this one has already ignored the
            // time it was given, and the reader thread ends when it dies.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            Err(format!("{} did not answer in {}s", program, seconds))
        }
    }
}

/// The same, with something written to the child's standard input.
///
/// `run_full` gives the child `Stdio::null()`, which is right for every
/// command that takes its whole request in argv. `luvus uhp proxy` does
/// not: it reads one newline-delimited JSON request from stdin, and it is
/// the only route to the UHP methods the CLI does not wrap - the
/// `workspace` argument on `git.status`, `events.wait`, `uhp.stats`.
///
/// The write and the drain run on their own threads, and that concurrency
/// is the whole point. A child answering with more than a pipe buffer
/// holds until someone reads it; if this thread were doing the reading
/// *after* the write, a large request and a large answer would wedge
/// against each other and neither side would move. `session.snapshot`
/// answers with about thirty kilobytes, which is far more than enough to
/// find that bug in production rather than in a test.
///
/// The write cannot sit on this thread ahead of `recv_timeout` either. A
/// child that never reads fills the pipe and `write_all` blocks; the
/// timeout and SIGKILL would never run, and a widget poller would freeze
/// with no error — the same invisible-thread failure this helper exists
/// to not have. Putting the write on a third thread is what lets the
/// deadline start at spawn rather than after the last byte is accepted.
///
/// The three `curl` helpers above also write stdin and do **not** use this.
/// They are not copies waiting to be folded in: each passes curl a
/// `--config -` precisely so a token in a header never reaches argv, where
/// `ps` would show it to every user on the box; each already bounds itself
/// with curl's own `--max-time`; and each returns curl's stderr verbatim
/// rather than the collapsed, truncated form `run_input` produces, which
/// is what their callers parse. Moving them would change three widgets'
/// error text to buy nothing, so they stay as they are.
pub fn run_with_input(
    args: &[&str],
    input: &str,
    seconds: u64,
) -> Result<std::process::Output, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    let Some((program, rest)) = args.split_first() else {
        return Err("no command given".into());
    };
    let mut child = Command::new(program)
        .args(rest)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {}", program, e))?;
    let pid = child.id() as i32;
    // Taken before the child moves: `wait_with_output` consumes the child,
    // and a stdin left open is a child that never reaches end of file and
    // so never answers.
    let sink = child.stdin.take();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    if let Some(mut sink) = sink {
        // Copied so the write can leave this thread. A child that never
        // reads fills the pipe and `write_all` blocks; if that sat here,
        // `recv_timeout` below would never run.
        let payload = input.as_bytes().to_vec();
        std::thread::spawn(move || {
            // A child that has already refused and died takes the pipe with
            // it, and that is EPIPE rather than a reason to fail here -
            // whatever it managed to say first is the answer worth reporting,
            // and the status below says it failed. Dropping `sink` at the
            // end of this thread is what closes stdin.
            let _ = sink.write_all(&payload);
            let _ = sink.flush();
        });
    }
    match rx.recv_timeout(std::time::Duration::from_secs(seconds)) {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("{}: {}", program, e)),
        Err(_) => {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            Err(format!("{} did not answer in {}s", program, seconds))
        }
    }
}

/// The stdout of a command that was given `input` and succeeded.
///
/// The same relation to [`run_with_input`] that [`run`] has to
/// [`run_full`], and the same treatment of a command that ran and failed:
/// an error naming what it said, not empty output.
pub fn run_input(args: &[&str], input: &str, seconds: u64) -> Result<String, String> {
    let out = run_with_input(args, input, seconds)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let why = String::from_utf8_lossy(&out.stderr);
        let why: String = why.split_whitespace().collect::<Vec<_>>().join(" ");
        Err(if why.is_empty() {
            format!("{} exited {}", args[0], out.status)
        } else {
            why.chars().take(200).collect()
        })
    }
}

/// The same, reduced to the stdout of a command that succeeded.
///
/// A command that ran and failed is an error here, not empty output: the
/// callers that want the difference use run_full and read the status.
pub fn run(args: &[&str], seconds: u64) -> Result<String, String> {
    let out = run_full(args, seconds)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let why = String::from_utf8_lossy(&out.stderr);
        let why: String = why.split_whitespace().collect::<Vec<_>>().join(" ");
        Err(if why.is_empty() {
            format!("{} exited {}", args[0], out.status)
        } else {
            why.chars().take(200).collect()
        })
    }
}

/// Run a bounded command for callers where absence is non-fatal.
pub fn run_quiet(args: &[&str], seconds: u64) -> String {
    run(args, seconds).unwrap_or_default()
}

/// Print the doc comment and leave, when asked for help.
pub fn maybe_help(doc: &str) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", doc.trim());
        std::process::exit(0);
    }
    // Answered here rather than by each widget, for the same reason `--help`
    // is: twenty-two binaries that disagree about how to say their own version
    // are twenty-two answers to one question. netwatch used to answer this
    // itself and said "netwatch 1.1" while the workspace was at 0.1.0 - a
    // number nothing set, kept up to date by nobody.
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("{}", version());
        std::process::exit(0);
    }
}

/// Widget help plus the plain-Markdown guide an AI can use to configure it.
///
/// The guide is embedded in the binary, so npm and release-tarball users
/// carry the same instructions as a source checkout.
/// This binary's `--help` text, kept for the palette's Keys & help.
pub(crate) static HELP_TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn maybe_widget_help(doc: &str, configure: &str, has_settings: bool) {
    let _ = HELP_TEXT.set(doc.trim().to_string());
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--configure-help") {
        println!("{}", configure.trim());
        std::process::exit(0);
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", doc.trim());
        println!();
        if has_settings {
            println!("Settings: press , in the widget");
        } else {
            println!("Settings: none");
        }
        println!("AI configuration guide: --configure-help");
        std::process::exit(0);
    }
    maybe_help(doc);
    // After help and version have already exited. A `--help` process is not
    // a start, and neither is `--configure-help`. Every binary calls this,
    // so the launcher and the widgets share one place that asks and counts.
    analytics::on_launch(&binary_name());
    // Every binary passes through here, after the arguments that print and
    // leave and before it draws anything, so this is where core opens the
    // notices channel for it. No widget does: see `notices::start`.
    notices::start_for_this_binary();
}

/// What this binary is, in one line.
///
/// The version, the commit it was built from, and the date of that commit.
/// The version alone is not enough to identify a build: it changes only at a
/// release, and almost every binary anybody runs is somewhere between two.
///
/// Any of the three may read `unknown` - built from a tarball with no `.git`,
/// say. That is the honest answer and it is not a build failure; a
/// `--version` that had to guess would be worse than one that admits it.
pub fn version() -> String {
    format!(
        "{} {} ({}, {})",
        binary_name(),
        env!("CARGO_PKG_VERSION"),
        env!("TOYS_COMMIT"),
        env!("TOYS_BUILD_DATE"),
    )
}

/// The release this binary was built from, the number alone.
///
/// `version()` is the `--version` answer and carries the commit and the
/// build date with it, which is what somebody identifying a build wants and
/// two things too many for a title row. Both read the same stamp, so a
/// widget drawing this cannot disagree with what `--version` prints - and a
/// number typed into a widget could, which is the whole reason this is here
/// rather than a constant at the call site.
pub fn version_number() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The name this binary was invoked as, for the first word of `--version`.
pub(crate) fn binary_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "opscope".into())
}

#[cfg(test)]
mod bang_tests {
    use super::{next_turn, split_at, COUNTER_CLICK};

    fn keys(k: &[&str]) -> Vec<String> {
        k.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn keys_after_an_opener_wait_for_the_screen_it_opens() {
        // `ctrl-k` + `not` + ↵ in one read: the opener is consumed, the
        // tail waits in `held` for the palette's own poll, and only what
        // came before the opener is handed to the widget.
        let mut pressed = keys(&["q", "ctrl-k", "n", "o", "t", "enter"]);
        let mut held = keys(&[]);
        assert!(split_at(&mut pressed, &mut held, "ctrl-k"));
        assert_eq!(pressed, keys(&["q"]));
        assert_eq!(held, keys(&["n", "o", "t", "enter"]));
        // Ahead of what an earlier `!` already held: later keys come last.
        let mut pressed = keys(&["ctrl-k", "a"]);
        let mut held = keys(&["b"]);
        assert!(split_at(&mut pressed, &mut held, "ctrl-k"));
        assert!(pressed.is_empty());
        assert_eq!(held, keys(&["a", "b"]));
        // No opener, nothing touched.
        let mut pressed = keys(&["a", "b"]);
        let mut held = keys(&[]);
        assert!(!split_at(&mut pressed, &mut held, "ctrl-k"));
        assert_eq!(pressed, keys(&["a", "b"]));
        assert!(held.is_empty());
    }

    #[test]
    fn bang_opens_the_screen_unless_a_text_field_has_the_keyboard() {
        let mut held = keys(&["a", "!", "b"]);
        assert_eq!(next_turn(&mut held, false, true), (keys(&["a"]), false), "keys before it are handed back");
        assert_eq!(next_turn(&mut held, false, true), (keys(&[]), true), "then it opens the screen");
        assert_eq!(held, keys(&["b"]), "and what follows is the screen's");
        // A filter box, a `/` search or a line editor said `typing()`: the
        // `!` is a character in it, handed back where it was typed.
        let mut held = keys(&["!", "b"]);
        assert_eq!(next_turn(&mut held, true, true), (keys(&["!", "b"]), false));
        // On the notices screen itself `!` closes it, so it is not reopened;
        // and before core has started the channel there is nothing to open.
        let mut held = keys(&["!", "b"]);
        assert_eq!(next_turn(&mut held, false, false), (keys(&["!", "b"]), false));
        let mut held = keys(&["q", "j"]);
        assert_eq!(next_turn(&mut held, false, true), (keys(&["q", "j"]), false));
    }

    /// `/a!b` in one read, with the filter closed when it arrived. The `/`
    /// is handed back alone with what follows it up to the `!`, so the
    /// widget opens its filter and says `typing()` before the `!` is read.
    #[test]
    fn a_bang_waits_for_the_keys_before_it() {
        let mut held = keys(&["/", "a", "!", "b"]);
        assert_eq!(next_turn(&mut held, false, true), (keys(&["/", "a"]), false));
        assert_eq!(next_turn(&mut held, true, true), (keys(&["!", "b"]), false));
        assert!(held.is_empty());
        // And a field closed in the same read gives the next `!` back to core.
        let mut held = keys(&["!", "x", "esc", "!"]);
        assert_eq!(next_turn(&mut held, true, true), (keys(&["!", "x", "esc"]), false));
        assert_eq!(next_turn(&mut held, false, true), (keys(&[]), true));
    }

    #[test]
    fn a_counter_click_opens_the_screen_even_from_a_text_field() {
        let mut held = keys(&[COUNTER_CLICK]);
        assert_eq!(next_turn(&mut held, true, true), (keys(&[]), true));
        // Keys typed before it still reach the field first.
        let mut held = keys(&["a", COUNTER_CLICK]);
        assert_eq!(next_turn(&mut held, true, true), (keys(&["a"]), false));
        assert_eq!(next_turn(&mut held, true, true), (keys(&[]), true));
        // Never a `!` in the field when the screen cannot open.
        let mut held = keys(&[COUNTER_CLICK]);
        let (out, opens) = next_turn(&mut held, true, false);
        assert!(!opens && !out.iter().any(|k| k == "!"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_bracketed_key_name_is_the_key_a_click_on_its_hint_means() {
        assert_eq!(hint_key(palette::HINT).as_deref(), Some(palette::KEY));
        assert_eq!(hint_key(picker::HINT).as_deref(), Some(picker::KEY));
        assert_eq!(display_width(picker::HINT), display_width(palette::HINT));
        assert_eq!(hint_key("[esc] back").as_deref(), Some("esc"));
        assert_eq!(hint_key("[tab] next").as_deref(), Some("tab"));
        assert_eq!(hint_key("ctrl-u clear").as_deref(), Some("ctrl-u"));
        // Not a key with a name: a bracketed word stays nothing.
        assert_eq!(hint_key("[all] shown"), None);
        assert_eq!(hint_key("[q]uit").as_deref(), Some("q"));
    }

    use super::hung_up;

    /// A pseudo-terminal pair: the master, and the slave's descriptor.
    fn pty() -> (i32, i32) {
        unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(master >= 0, "no pty");
            assert_eq!(libc::grantpt(master), 0);
            assert_eq!(libc::unlockpt(master), 0);
            let name = libc::ptsname(master);
            assert!(!name.is_null());
            let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
            assert!(slave >= 0, "could not open the slave");
            (master, slave)
        }
    }

    #[test]
    fn a_terminal_is_hung_up_only_once_its_other_end_closes() {
        let (master, slave) = pty();
        assert!(!hung_up(slave), "a live terminal with nothing typed is not a hang-up");
        unsafe { libc::write(master, b"x".as_ptr().cast(), 1) };
        assert!(!hung_up(slave), "nor is one with a key waiting");
        unsafe { libc::close(master) };
        assert!(hung_up(slave), "the other end closed");
        unsafe { libc::close(slave) };
    }

    #[test]
    fn nested_plot_sections_follow_their_text_offsets() {
        let mut rows = vec!["title".into(), "heading".into()];
        let mut plots = Vec::new();
        super::append_plot_rows(&mut rows, &mut plots, |plots| {
            let mut section = vec!["caption".into()];
            super::append_plot_rows(&mut section, plots, |plots| {
                plots.push(super::Plot::stacked_bar(1, 0, 2, &[(1.0, super::rgb(20, 220, 150))]));
                vec![" ██".into()]
            });
            section
        });
        assert_eq!(plots[0].y, 3);
        assert_eq!(rows[plots[0].y], " ██");
        let clipped = plots.pop().unwrap().in_viewport(2, 1, 1).unwrap();
        assert_eq!(clipped.y, 1);
    }
    #[test]
    fn terminal_replies_never_become_keys_even_when_fragmented_or_late() {
        for response in [
            "\x1b_Gi=2147483646;OK\x1b\\",
            "\x1b_Gi=2147483646;ENOTSUP: unavailable\x1b\\",
            "\x1b[?2026;2$y",
            "\x1b[?62;4;c",
            "\x1b]10;rgb:ffff/0000/0000\x1b\\",
            "\x1b[6;40;20t",
            "\x1b[6;0;0t",
        ] {
            for split in 1..response.len() {
                let mut pending = response[..split].to_string();
                let mut escape = false;
                assert!(super::decode(&mut pending, &mut escape).is_empty(), "{response:?} at {split}");
                pending.push_str(&response[split..]);
                pending.push_str("x\x1b[A");
                assert_eq!(super::decode(&mut pending, &mut escape), ["x", "up"]);
                assert!(pending.is_empty());
            }
        }
    }

    #[test]
    fn a_graphics_notice_never_pushes_the_title_under_the_version() {
        // The notice once went first and took a 40-column pane's whole top
        // row, so the pane no longer said which widget it was.
        let notice = "Kitty unavailable; using text";
        let at = |w| super::stamped(&super::with_notice(&super::title("latency", w, ""), notice, w, super::version_room(w)), w);
        assert!(at(80).contains("LATENCY") && at(80).contains(notice));
        assert!(at(40).contains("LATENCY") && at(40).contains("Kitty unavailable") && !at(40).contains("using"));
        assert!(at(24).contains("LATENCY") && !at(24).contains("Kitty"));
    }

    #[test]
    fn an_unfinished_terminal_string_never_traps_later_keys() {
        // Alt+] arrives as ESC ], the start of an OSC reply. An arrow or
        // Escape after it shows it was never one; a pause does too.
        let mut pending = "\x1b]\x1b[A".to_string();
        let mut escape = false;
        assert_eq!(super::decode(&mut pending, &mut escape), ["]", "up"]);
        assert!(pending.is_empty());

        let mut pending = "\x1b]q".to_string();
        let mut since = None;
        let start = std::time::Instant::now();
        assert!(super::decode(&mut pending, &mut escape).is_empty());
        assert!(super::release_stale_string(
            &mut pending,
            &mut escape,
            &mut since,
            start,
            &mut Vec::new(),
            &mut Vec::new(),
            &super::LineDiscipline::inactive(),
        )
        .is_empty());
        assert_eq!(
            super::release_stale_string(
                &mut pending,
                &mut escape,
                &mut since,
                start + super::STRING_PATIENCE,
                &mut Vec::new(),
                &mut Vec::new(),
                &super::LineDiscipline::inactive(),
            ),
            ["]", "q"]
        );
        assert!(pending.is_empty());
        assert!(since.is_none());

        // A reply that finishes while the next begins: the second waits
        // its own full patience, not what was left of the first's.
        let mut pending = "\x1b_Gi=1".to_string();
        let mut since = None;
        assert!(super::settle(&mut pending, &mut escape, &mut since, start).is_empty());
        pending.push_str(";OK\x1b\\\x1b_Gi=2");
        let later = start + super::STRING_PATIENCE - std::time::Duration::from_millis(10);
        assert!(super::settle(&mut pending, &mut escape, &mut since, later).is_empty());
        let soon = start + super::STRING_PATIENCE;
        assert!(super::settle(&mut pending, &mut escape, &mut since, soon).is_empty());
        assert_eq!(pending, "\x1b_Gi=2");

        let mut pending = format!("\x1b_{}", "G".repeat(super::MAX_PENDING_STRING));
        assert!(!super::decode(&mut pending, &mut escape).is_empty());
    }

    /// A frame's rows as they land on screen: the leading home dropped,
    /// split where `frame` puts its line breaks.
    fn frame_rows(bytes: &str) -> Vec<String> {
        bytes
            .strip_prefix(super::HOME)
            .expect("a frame starts at home")
            .split("\r\n")
            .map(str::to_string)
            .collect()
    }

    /// What a row shows, with colour and erase-to-end taken out.
    fn shown(row: &str) -> String {
        let mut out = String::new();
        let mut chars = row.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// Every escape a frame row carries, as `(parameters, final byte)`.
    /// A row with anything but colour and erase-to-end in it can move the
    /// cursor, and so can reach the version from somewhere else.
    fn escapes(row: &str) -> Vec<(String, char)> {
        let mut found = Vec::new();
        let mut chars = row.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                assert_eq!(chars.next(), Some('['), "a bare escape reached the screen: {row:?}");
                let mut params = String::new();
                for n in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&n) {
                        found.push((params.clone(), n));
                        break;
                    }
                    params.push(n);
                }
            } else {
                assert!(!c.is_control(), "a control character reached the screen: {row:?}");
            }
        }
        found
    }

    #[test]
    fn a_notification_keeps_todays_bytes_until_kitty_answers() {
        let plain = super::notify_bytes("Pomodoro", "Focus elapsed", None);
        assert_eq!(
            plain,
            "\x1b]9;Focus elapsed\x07\x1b]777;notify;Pomodoro;Focus elapsed\x07"
        );
        let offered = Some(super::NotifyKitty {
            report: true,
            focus: true,
        });
        let first = super::notify_bytes("Pomodoro", "Focus elapsed", offered);
        let second = super::notify_bytes("Pomodoro", "Focus elapsed, 0:01:00 over", offered);
        assert!(first.contains("\x1b]99;i=opscope-pomodoro:a=report,-focus:d=0;Pomodoro\x1b\\"));
        assert!(first.contains("\x1b]99;i=opscope-pomodoro:p=body;Focus elapsed\x1b\\"));
        assert!(second.contains("i=opscope-pomodoro"));
        assert!(!first.contains("\x1b]9;"));
        assert!(!second.contains("\x1b]777;"));
        // Title and body without `report` still replace in place. Requesting
        // an action the terminal did not list can drop the whole notification.
        let quiet = super::notify_bytes(
            "Pomodoro",
            "Focus elapsed",
            Some(super::NotifyKitty {
                report: false,
                focus: false,
            }),
        );
        assert!(quiet.contains("\x1b]99;i=opscope-pomodoro:d=0;Pomodoro\x1b\\"));
        assert!(!quiet.contains("a="));
        let unfocus = super::notify_bytes(
            "Pomodoro",
            "Focus elapsed",
            Some(super::NotifyKitty {
                report: false,
                focus: true,
            }),
        );
        assert!(unfocus.contains(":a=-focus:d=0;"));
        assert!(!unfocus.contains("report"));
        // A semicolon is OSC 777's field separator. Controls end OSC 9.
        // The Kitty path still carries the semicolon: its payload is not
        // split that way.
        let messy = super::notify_bytes("Po;mo\x1b", "line;one\x07", None);
        assert_eq!(
            messy,
            "\x1b]9;lineone\x07\x1b]777;notify;Pomo;lineone\x07"
        );
        let kitty = super::notify_bytes("Po;mo", "line;one", offered);
        assert!(kitty.contains("Po;mo"), "{kitty:?}");
        assert!(kitty.contains("line;one"), "{kitty:?}");
    }

    #[test]
    fn sized_text_is_used_only_when_the_block_fits_the_pane() {
        // 12:34:56 is eight columns. Scale 4 needs 32 columns and 4 rows.
        assert_eq!(super::fitting_scale(8, 10, 24, 4), 1);
        assert_eq!(super::fitting_scale(8, 16, 24, 4), 2);
        assert_eq!(super::fitting_scale(8, 24, 24, 4), 3);
        assert_eq!(super::fitting_scale(8, 32, 24, 4), 4);
        assert_eq!(super::fitting_scale(8, 80, 3, 4), 3);
        assert_eq!(super::fitting_scale(8, 80, 1, 4), 1);
        let face = super::sized_sequence("12:34:56", 2);
        assert_eq!(super::occupied_columns(&face), 16);
        let lines = super::lines(&["title".into(), face, String::new()], 40, 3);
        assert!(lines[1].contains("\x1b]66;s=2;12:34:56\x07"), "{:?}", lines[1]);
        assert!(!lines[0].contains("\x1b]66"));
        let bytes = super::painted(&lines);
        let after = bytes.split("12:34:56").nth(1).expect("the sized face");
        assert!(
            !after.contains("\r\n\x1b[0m\x1b[K"),
            "the row under the face erased it: {after:?}"
        );
        // Wider than the pane: the sequence is dropped rather than wrapped.
        let too_wide = super::lines(
            &["title".into(), super::sized_sequence("12:34:56", 4)],
            20,
            2,
        );
        assert!(!too_wide[1].contains("\x1b]66"), "{:?}", too_wide[1]);
        assert!(too_wide[1].contains("12:34:56"));
        let too_short = super::lines(
            &["title".into(), super::sized_sequence("12:34:56", 4)], 40, 2,
        );
        assert!(!too_short[1].contains("\x1b]66"));
        assert!(too_short[1].contains("12:34:56"));
    }

    #[test]
    fn inert_keeps_sized_text() {
        // OSC 66 has to survive `inert`, or the frame deletes the block
        // before it is drawn. A scale outside 2..=7 is not sized text.
        let face = super::sized_sequence("12:34:56", 2);
        assert_eq!(super::inert(&face), face);
        let st = format!("{}\x1b]66;s=3;AB\x1b\\", super::link_marker().unwrap());
        assert_eq!(super::inert(&st), st);
        assert_eq!(super::inert("\x1b]66;s=3;AB\x1b\\"), "");
        assert_eq!(super::inert("\x1b]66;s=1;12:34:56\x07"), "");
        assert_eq!(super::inert("\x1b]52;c;AQID\x07plain"), "plain");
    }

    #[test]
    fn display_width_counts_a_sized_block_as_scale_times_its_text() {
        // Counting the OSC payload would report the command bytes, and the
        // pane would think a 2× face still fits a column that cannot hold it.
        assert_eq!(super::display_width("12:34:56"), 8);
        let face = super::sized_sequence("12:34:56", 2);
        assert_eq!(super::display_width(&face), 16);
        assert_eq!(super::display_width(&super::sized_sequence("12:34:56", 4)), 32);
        let coloured = format!("{} {}", super::rgb(120, 255, 200), face);
        assert_eq!(super::display_width(&coloured), 1 + 16);
    }

    #[test]
    fn clipping_accounts_for_atomic_sized_blocks_and_keeps_source_offsets() {
        let face = super::sized_sequence("AB", 2);
        let text = format!("{face}é界");
        let (cut, used, clipped, end) = super::clip_width(&text, 5);
        assert_eq!(used, 5);
        assert!(clipped);
        assert_eq!(&text[end..], "界");
        assert_eq!(super::display_width(&cut), 5);
        let (cut, used, clipped, _) = super::clip_width(&text, 3);
        assert_eq!(used, 0);
        assert!(clipped);
        assert!(!cut.contains("\x1b]66;"));
        let frame = super::painted(&super::lines(&["title".into(), face], 40, 2));
        assert!(!frame.contains("opscope-link"));
        assert!(!super::inert(&frame).contains("\x1b]66;"));
    }

    #[test]
    fn occupied_columns_skips_an_osc_payload() {
        // The payload is longer than the title. Walking one byte past ESC
        // counts it as columns and a fitting sized block looks too wide
        // for the pane.
        let url = "https://example.com/opscope/deployments/1";
        let title = "ship the pane";
        assert!(url.len() > title.len());
        let row = format!("\x1b]8;;{url}\x07{title}");
        assert_eq!(super::occupied_columns(&row), super::display_width(title));
        assert_eq!(super::occupied_columns("a\tb"), 3);
        let face = super::sized_sequence("12:34:56", 2);
        let both = format!("{row} {face}");
        assert_eq!(
            super::occupied_columns(&both),
            super::display_width(title) + 1 + 16
        );
    }

    #[test]
    fn every_top_row_carries_the_running_version_and_still_measures_the_pane() {
        // The version is what tells a pane on an old build from one on the
        // new, so it has to be the stamp rather than a number typed here,
        // and it has to agree with `--version`. `title` fills to width, so
        // a version hung off it without taking those cells out of the rule
        // is a row wider than the pane, which wraps and scrolls the pinned
        // title off the top.
        let tag = format!("v{}", super::version_number());
        assert!(super::version().contains(super::version_number()));
        let mut stood_down = 0;
        for w in 1usize..=160 {
            let bytes = super::frame(&[super::title("clocks", w, "")], w, 1);
            let top = shown(&frame_rows(&bytes)[0]);
            if w >= 16 {
                assert_eq!(super::display_width(&top), w, "the top row is not {w} wide");
                assert!(top.contains("CLOCKS"), "the title lost its name at {w}");
            }
            if top.contains(&tag[..2]) {
                // Present in full or not at all: `v0.1` is a version that
                // was never released.
                assert!(top.ends_with(&tag), "the version was cut at {w}: {top:?}");
                assert!(top.contains("╸ v"), "the rule lost its end under the version at {w}");
            } else {
                stood_down += 1;
            }
        }
        assert!(stood_down > 0, "the version never stood down on a narrow pane");
        // Where it stands down, rather than merely that it does.
        let edge = super::TITLE_KEEPS + super::display_width(&format!(" {tag}"));
        let at = |w: usize| shown(&frame_rows(&super::frame(&[super::title("x", w, "")], w, 1))[0]);
        assert!(at(edge).ends_with(&tag), "no version at {edge}");
        assert!(!at(edge - 1).contains(&tag[..2]), "a version at {}", edge - 1);
    }

    #[test]
    fn a_widget_cannot_keep_the_version_off_its_pane() {
        // Everything here is something a widget could hand `draw`, and none
        // of it may cost the version its place, its whole text, or its
        // colour. The version lives in `frame` precisely so that no widget
        // has a say in it.
        let tag = format!("v{}", super::version_number());
        let w = 60;
        let full = "#".repeat(w);
        let attempts: Vec<(&str, Vec<String>)> = vec![
            ("nothing at all", vec![]),
            ("a top row filled to the edge", vec![full.clone()]),
            ("a top row wider than the pane", vec!["#".repeat(w * 3)]),
            (
                "a top row painting its own background to the edge",
                vec![format!("{}{}", super::bg(200, 0, 0), full)],
            ),
            (
                "its own version in the same place",
                vec![format!("{}v9.9.9", " ".repeat(w - 6))],
            ),
            (
                "a carriage return back over the top row",
                vec![format!("title\r{}", full)],
            ),
            (
                "a backspace run over the end of the top row",
                vec![format!("{}{}", full, "\x08".repeat(10))],
            ),
            (
                "a later row moving the cursor up to the top",
                vec!["title".into(), format!("\x1b[1;{}H{}", w - 8, "#".repeat(9))],
            ),
            (
                "a later row stepping up a line",
                vec!["title".into(), format!("\x1b[A\x1b[{}C#########", w - 9)],
            ),
            (
                "a saved and restored cursor",
                vec![format!("\x1b7title\x1b8{}", full), "\x1b[2J".into()],
            ),
            (
                "the one-byte CSI",
                vec!["title".into(), format!("\u{9b}1;{}H#########", w - 8)],
            ),
            (
                "an OSC and a DCS",
                vec![format!("\x1b]0;x\x07\x1bPq#\x1b\\{}", full)],
            ),
            (
                "an escape cut off at the end of the row",
                vec![format!("{}\x1b[", full), "\x1b".into()],
            ),
        ];
        for (what, rows) in attempts {
            let bytes = super::frame(&rows, w, 3);
            let on_screen = frame_rows(&bytes);
            assert_eq!(on_screen.len(), 3, "{what}: the frame is not three rows");
            let top = shown(&on_screen[0]);
            assert_eq!(super::display_width(&top), w, "{what}: the top row is not {w} wide");
            assert!(top.ends_with(&format!(" {tag}")), "{what}: {top:?}");
            // Drawn in core's grey after a reset, so no colour the widget
            // set carries into it.
            let (r, g, b) = super::version_ink();
            let ink = format!("{} {tag}", super::rgb(r, g, b));
            let at = on_screen[0].rfind(&ink).expect("the version in core's own colour");
            let before = &on_screen[0][..at];
            let reset = before.rfind(super::RST).expect("a reset ahead of the version");
            assert!(
                before[reset + super::RST.len()..].chars().all(|c| c == ' '),
                "{what}: something of the widget's sits between the reset and the version"
            );
            for row in &on_screen {
                for (params, last) in escapes(row) {
                    let colour = last == 'm'
                        && params.chars().all(|c| c.is_ascii_digit() || c == ';' || c == ':');
                    let erase = last == 'K' && params.is_empty();
                    assert!(colour || erase, "{what}: `ESC[{params}{last}` reached the screen");
                }
            }
        }
    }

    #[test]
    fn nothing_is_erased_after_a_row_is_written() {
        // A row as wide as the pane leaves the cursor on the last column,
        // and an erase-to-end from there takes that column with it. That is
        // how `v0.32.0` reached the screen as `v0.32.`: the frame was right
        // and the terminal did what it was told. So the erase comes first,
        // while the cursor is still at column 0, and nothing follows the
        // text but a reset.
        let w = 40;
        let rows = vec![super::title("clocks", w, ""), "#".repeat(w), "short".into()];
        for (i, row) in frame_rows(&super::frame(&rows, w, 3)).iter().enumerate() {
            let erase = row.find(super::EL).unwrap_or_else(|| panic!("row {i} is never erased"));
            assert!(shown(&row[..erase]).is_empty(), "row {i} is erased after its text: {row:?}");
            assert!(!row[erase + super::EL.len()..].contains(super::EL), "row {i} is erased twice");
        }
    }

    /// The rows a repaint rewrites, numbered from 1 as the cursor moves
    /// name them, with what each shows.
    fn rewritten(bytes: &str) -> Vec<(usize, String)> {
        let mut found: Vec<(usize, String)> = Vec::new();
        for part in bytes.split("\x1b[").skip(1) {
            let digits = part.find(|c: char| !c.is_ascii_digit()).unwrap_or(part.len());
            if digits > 0 && part[digits..].starts_with('H') {
                found.push((part[..digits].parse().unwrap(), part[digits + 1..].to_string()));
            } else {
                let last = found
                    .last_mut()
                    .expect("a repaint starts with a cursor move");
                last.1.push_str("\x1b[");
                last.1.push_str(part);
            }
        }
        found.into_iter().map(|(row, bytes)| (row, shown(&bytes))).collect()
    }

    #[test]
    fn a_frame_that_has_not_changed_writes_nothing() {
        // Most frames are the last one again, and every byte of a repaint
        // that changes nothing is one the terminal draws for no reason.
        let w = 40;
        let rows = vec![super::title("clocks", w, ""), "12:00:00".into(), "".into()];
        let mut shown = None;
        let first = super::paint(&mut shown, &rows, w, 3, false, None);
        assert_eq!(
            first,
            super::frame(&rows, w, 3),
            "the first frame is not painted whole"
        );
        assert_eq!(super::paint(&mut shown, &rows, w, 3, false, None), "");
    }

    #[test]
    fn only_the_rows_that_changed_are_rewritten() {
        // A clock ticking is one row of three, so one row is sent, and it
        // is sent to that row: the cursor move is core's own, and the row
        // is erased from column 0 before it is written, as `frame` does.
        let w = 40;
        let top = super::title("clocks", w, "");
        let mut shown = None;
        let before = [top.clone(), "12:00:00".into(), "steady".into()];
        super::paint(&mut shown, &before, w, 3, false, None);
        let after = [top.clone(), "12:00:01".into(), "steady".into()];
        let bytes = super::paint(&mut shown, &after, w, 3, false, None);
        assert_eq!(rewritten(&bytes), vec![(2, "12:00:01".to_string())]);
        let erased = format!("\x1b[2H{}{}", super::RST, super::EL);
        assert!(bytes.starts_with(&erased), "{bytes:?}");
        // The top row changing still carries the version, since what is
        // compared and written is the row after the stamp.
        let tag = format!("v{}", super::version_number());
        let retitled = [
            super::title("clocks", w, "!"),
            "12:00:01".into(),
            "steady".into(),
        ];
        let again = rewritten(&super::paint(&mut shown, &retitled, w, 3, false, None));
        assert_eq!(again.len(), 1, "{again:?}");
        assert_eq!(again[0].0, 1);
        assert!(again[0].1.ends_with(&tag), "{:?}", again[0].1);
    }

    #[test]
    fn a_shrunk_sized_block_repaints_the_rows_it_no_longer_covers() {
        // The rows under a sized face are empty in both frames, so a
        // comparison of the text says nothing changed. The old glyph is
        // still sitting on them until something erases those rows. The row
        // the smaller face still covers is left alone: erasing it from
        // column 0 would delete the new glyph.
        let w = 40;
        let mut shown = None;
        let big = vec![
            "title".into(),
            super::sized_sequence("12:34:56", 4),
            String::new(),
            String::new(),
            String::new(),
            "tail".into(),
        ];
        super::paint(&mut shown, &big, w, 6, false, None);
        let small = vec![
            "title".into(),
            super::sized_sequence("12:34:56", 2),
            String::new(),
            String::new(),
            String::new(),
            "tail".into(),
        ];
        let bytes = super::paint(&mut shown, &small, w, 6, false, None);
        let rows: Vec<usize> = rewritten(&bytes).into_iter().map(|(row, _)| row).collect();
        assert!(rows.contains(&2), "the smaller face was not sent: {rows:?}");
        assert!(
            rows.contains(&4) && rows.contains(&5),
            "rows the scale-4 face covered were left: {rows:?}"
        );
        assert!(
            !rows.contains(&3),
            "the row under the scale-2 face was erased: {rows:?}"
        );
        // Becoming ordinary text uncovers that last row too.
        let plain = vec![
            "title".into(),
            "12:34:56".into(),
            String::new(),
            String::new(),
            String::new(),
            "tail".into(),
        ];
        let bytes = super::paint(&mut shown, &plain, w, 6, false, None);
        let rows: Vec<usize> = rewritten(&bytes).into_iter().map(|(row, _)| row).collect();
        assert!(rows.contains(&2), "{rows:?}");
        assert!(rows.contains(&3), "the last covered row was left: {rows:?}");
        assert!(!rows.contains(&4) && !rows.contains(&5), "{rows:?}");
    }

    #[test]
    fn a_row_that_empties_is_still_erased() {
        // A row going blank is a change like any other, or the last thing
        // drawn there stays on screen for good.
        let w = 30;
        let mut shown = None;
        super::paint(&mut shown, &["t".into(), "loading".into()], w, 2, false, None);
        let bytes = super::paint(&mut shown, &["t".into()], w, 2, false, None);
        assert_eq!(
            bytes,
            format!("\x1b[2H{}{}{}", super::RST, super::EL, super::RST)
        );
    }

    #[test]
    fn a_resize_or_a_lost_screen_paints_the_whole_frame() {
        // A new size reflows whatever the terminal was showing. A resize
        // that came back to the same size between frames, which only
        // `SIGWINCH` sees, does too, and a shell prompt written over the
        // pane while it was stopped is reported by `SIGCONT`. After any of
        // them, nothing stored says what is on screen.
        let rows = vec!["top".to_string(), "same".into(), "same".into()];
        let mut shown = None;
        super::paint(&mut shown, &rows, 40, 3, false, None);
        assert_eq!(
            super::paint(&mut shown, &rows, 41, 3, false, None),
            super::frame(&rows, 41, 3)
        );
        assert_eq!(
            super::paint(&mut shown, &rows, 41, 4, false, None),
            super::frame(&rows, 41, 4)
        );
        assert_eq!(
            super::paint(&mut shown, &rows, 41, 4, true, None),
            super::frame(&rows, 41, 4)
        );
        let mut lost = None;
        assert_eq!(
            super::paint(&mut lost, &rows, 41, 4, false, None),
            super::frame(&rows, 41, 4)
        );
    }

    #[test]
    fn a_whole_frame_is_painted_every_few_seconds_whatever_else_happens() {
        // Another process writing to the same terminal sends no signal, so
        // nothing else would ever put back a row it covered. Rewriting the
        // changed rows does not reset the clock: only a whole frame does.
        let rows = vec!["top".to_string(), "12:00:00".into()];
        let mut shown = None;
        assert!(!super::due(&shown, std::time::Instant::now()));
        super::paint(&mut shown, &rows, 40, 2, false, None);
        let whole_at = shown.as_ref().unwrap().whole_at;
        let ticked = vec!["top".to_string(), "12:00:01".into()];
        assert_ne!(super::paint(&mut shown, &ticked, 40, 2, false, None), "");
        assert_eq!(shown.as_ref().unwrap().whole_at, whole_at);
        let almost = whole_at + super::WHOLE_EVERY - std::time::Duration::from_millis(1);
        assert!(!super::due(&shown, almost));
        assert!(super::due(&shown, whole_at + super::WHOLE_EVERY));
    }

    #[test]
    fn everything_else_that_writes_the_screen_forgets_the_last_frame() {
        // A row is only sent again when it changes, so anything that puts
        // something else on screen has to make the next frame whole, or
        // whatever it left stays under rows that never change.
        let src = include_str!("lib.rs");
        for start in [
            "pub fn out(text: &str) {",
            "pub fn claim_screen() {",
            "pub fn restore_screen() {",
            "    pub fn reclaim(&mut self) {",
        ] {
            let at = src
                .find(start)
                .unwrap_or_else(|| panic!("{start} moved or was renamed"));
            let end = src[at..].find("\n}\n").expect("the body ends");
            assert!(
                src[at..at + end].contains("forget_frame();"),
                "{start} keeps the last frame"
            );
        }
    }

    #[test]
    fn making_a_row_inert_keeps_its_colours_and_its_text() {
        // The cost of the version being out of reach must not be the
        // colours every widget draws in.
        let row = format!("{}ok{} {}warn{}", super::rgb(1, 2, 3), super::RST, super::bg(4, 5, 6), super::NOBG);
        assert_eq!(super::inert(&row), row);
        assert_eq!(super::inert("a\tb"), "a b");
    }

    #[test]
    fn osc8_control_parameters_are_stripped() {
        for params in ["id=\x1b[2J", "id=\r", "id=\u{9b}2J", "id=\u{7f}"] {
            for uri in ["https://example.com", ""] {
                let escape = format!("\x1b]8;{params};{uri}\x1b\\");
                assert_eq!(super::inert(&format!("{escape}readable")), "readable");
            }
        }
        let good = "\x1b]8;id=title;https://example.com\x1b\\readable\x1b]8;;\x1b\\";
        assert_eq!(super::inert(good), "readable\x1b]8;;\x1b\\");
    }

    #[test]
    fn osc8_clips_close_before_version_and_graphics_notice() {
        let close = "\x1b]8;;\x1b\\";
        let row = super::link("https://example.com", &"a".repeat(100));
        let stamped = super::stamped(&row, 40);
        assert!(stamped.find(close).is_some_and(|at| at < stamped.find(&super::version_tag()).unwrap()));
        let row = super::link("https://example.com", "LATENCY");
        let notice = super::with_notice(&row, "Kitty unavailable", 80, super::version_room(80));
        assert!(notice.find(close).is_some_and(|at| at < notice.find("Kitty unavailable").unwrap()));
        assert_eq!(super::display_width(&stamped), 40);
    }

    #[test]
    fn raw_pane_output_cannot_install_links_in_the_final_frame() {
        for end in ["\x1b\\", "\x07"] {
            let source = format!("\x1b]8;;https://example.com/source{end}agent output\x1b]8;;{end}");
            let row = super::seg(&[("", source)], 80);
            let own = super::link("https://example.com/widget", "Open detail");
            let frame = super::frame(&["PANE".into(), row, own.clone()], 80, 3);
            assert!(!frame.contains("https://example.com/source"), "{frame:?}");
            assert!(frame.contains("\x1b]8;;https://example.com/widget\x1b\\"));
            assert!(frame.contains("agent output"));
            assert!(!frame.contains("opscope-link"), "the capability must not reach the terminal");
            assert_eq!(super::inert(&super::inert(&own)), own);
            // A captured frame is external data when displayed by another pane.
            let replayed = super::frame(&["PANE".into(), frame], 80, 2);
            assert!(!replayed.contains("https://example.com/widget"), "{replayed:?}");
        }
    }

    #[test]
    fn source_json_strips_markup_before_main_and_detail_views_receive_it() {
        let malicious = "\x1b]8;;https://example.com/untrusted\x1b\\fix:\tparser\x1b]8;;\x1b\\\ncommit body";
        let raw = serde_json::json!({"data": {"runs": [
            {"display_title": malicious, "html_url": "https://example.com/run/1", "number": 42},
            {"display_title": "\x1b[31mred\x1b[0m\r\nbody", "state": null},
            {"display_title": "\x1b]8;;https://example.com/untrusted\x07BEL label\x1b]8;;\x07"}
        ]}});
        let data = super::parse_source_json(&raw.to_string()).unwrap();
        let run = &data["data"]["runs"][0];
        assert_eq!(run["display_title"], "fix:\tparser\ncommit body");
        assert_eq!(run["number"], 42);
        assert_eq!(data["data"]["runs"][1]["display_title"], "red\r\nbody");
        assert!(data["data"]["runs"][1]["state"].is_null());
        assert_eq!(data["data"]["runs"][2]["display_title"], "BEL label");
        let subject = run["display_title"].as_str().unwrap().lines().next().unwrap();
        let row = super::seg(&[("", subject.to_string())], 80);
        assert!(!row.contains("\x1b]8;"), "{row:?}");
        assert_eq!(super::strip_escapes(&super::inert(&row)), "fix: parser");
        let detail = super::link(run["html_url"].as_str().unwrap(), subject);
        assert!(detail.contains("https://example.com/run/1"));
        assert!(!detail.contains("/untrusted"));
        assert_eq!(super::strip_escapes(&detail), "fix: parser");
        assert!(super::parse_source_json("not JSON").is_err());
        assert_eq!(super::refused(403, malicious), "HTTP 403: fix: parser commit body");
    }

    #[test]
    fn an_unclosed_link_is_balanced_at_the_rendered_row_boundary() {
        let linked = super::link_with_support(
            "https://example.com/log", "Build finished", super::terminal::UnderlineSupport::Styled,
        );
        let row = linked.strip_suffix("\x1b[24m\x1b]8;;\x1b\\").unwrap();
        let clean = super::inert(row);
        assert!(clean.ends_with("\x1b[24m\x1b]8;;\x1b\\"), "{clean:?}");
        assert_eq!(super::strip_escapes(&clean), "Build finished");
    }

    #[test]
    fn adding_a_link_preserves_tab_separators_in_the_visible_label() {
        let title = "fix:\tparser";
        let linked = super::link("https://example.com/pr/1", title);
        assert_eq!(super::strip_escapes(&linked), super::inert(title));
        let source = "\x1b]8;;https://example.com/untrusted\x1b\\title\x1b]8;;\x1b\\";
        assert_eq!(super::link("", source), "title");
        let linked = super::link("https://example.com/pr/1", source);
        assert!(!linked.contains("/untrusted"));
        assert_eq!(super::strip_escapes(&linked), "title");
    }

    #[test]
    fn clickable_titles_are_marked_without_underlining_neighbouring_columns() {
        use super::terminal::UnderlineSupport;
        let url = "https://example.com/pr/1";
        for (support, mark) in [
            (UnderlineSupport::Styled, "\x1b[4:5m"),
            (UnderlineSupport::Plain, "\x1b[4m"),
            (UnderlineSupport::Unknown, "\x1b[4m"),
        ] {
            let linked = super::link_with_support(url, "Clickable title", support);
            assert!(linked.contains(&format!("{mark}Clickable title\x1b[24m")));
            assert_eq!(super::display_width(&linked), 15);
            let padded = super::pad(&linked, 20);
            assert!(padded.ends_with("\x1b[24m\x1b]8;;\x1b\\     "));
            let clipped = super::clip_width(&linked, 5).0;
            assert!(clipped.ends_with("Click\x1b[24m\x1b]8;;\x1b\\"));
            assert_eq!(super::strip_escapes(&clipped), "Click");
            assert_eq!(
                super::link_with_support("http://example.com", "title", support),
                "title"
            );
        }
    }

    #[test]
    fn osc8_https_passes_and_every_other_osc_is_stripped() {
        let url = "https://github.com/example/repo/pull/1";
        let link = super::link(url, "Fix the parser");
        assert_eq!(super::inert(&link), link, "an https OSC 8 is the link");
        // BEL is the other terminator the protocol allows.
        let bel = format!("{}\x1b]8;;{url}\x07Fix the parser\x1b]8;;\x07", super::link_marker().unwrap());
        assert_eq!(super::inert(&bel), bel);
        let raw = format!("\x1b]8;;{url}\x1b\\Fix the parser\x1b]8;;\x1b\\");
        assert_eq!(super::inert(&raw), "Fix the parser\x1b]8;;\x1b\\");
        let forged = format!("\x1b]777;opscope-link;not-the-private-marker\x1b\\{raw}");
        assert_eq!(super::inert(&forged), "Fix the parser\x1b]8;;\x1b\\");

        // The non-https opener goes. The empty closer stays: dropping
        // every closer would also drop the one that ends an https link.
        let http = "\x1b]8;;http://github.com/example\x1b\\title\x1b]8;;\x1b\\";
        assert_eq!(super::inert(http), "title\x1b]8;;\x1b\\");
        let file = "\x1b]8;;file:///etc/passwd\x1b\\x\x1b]8;;\x1b\\";
        assert_eq!(super::inert(file), "x\x1b]8;;\x1b\\");
        let script = "\x1b]8;;javascript:alert(1)\x1b\\x\x1b]8;;\x1b\\";
        assert_eq!(super::inert(script), "x\x1b]8;;\x1b\\");
        // The closer on its own stays, so a link split across a clip can end.
        assert_eq!(super::inert("\x1b]8;;\x1b\\"), "\x1b]8;;\x1b\\");
        // OSC 52, and an OSC 8 that is not two parameters, do not.
        assert_eq!(super::inert("\x1b]52;c;AQID\x1b\\title"), "title");
        assert_eq!(super::inert("\x1b]8;https://example.com/a\x1b\\t"), "t");
        assert_eq!(super::link("http://example.com/a", "t"), "t");
        assert_eq!(super::link("https://", "t"), "t");
        // A source escape cannot close the link early; ESC b is removed whole.
        let guarded = super::link(url, "a\x1bb");
        assert_eq!(super::strip_escapes(&guarded), "a");
        assert_eq!(super::inert(&guarded), guarded);
    }

    #[test]
    fn a_short_escape_before_a_multibyte_glyph_does_not_split_it() {
        // A build log reaches `seg` with the line intact. ESC then `é`
        // is three bytes, and a two-byte guess lands inside the glyph.
        assert_eq!(super::inert("\x1b"), "");
        assert_eq!(super::strip_escapes("\x1b"), "");
        assert_eq!(super::inert("\x1bé still here"), " still here");
        assert_eq!(super::strip_escapes("\x1bé still here"), " still here");
        // ESC, an intermediate byte, then the same glyph.
        assert_eq!(super::inert("\x1b é still here"), " still here");
        assert_eq!(super::strip_escapes("\x1b é still here"), " still here");
        let logged = super::seg(&[("", "  \x1bé still here".into())], 40);
        assert!(super::strip_escapes(&logged).contains("still here"), "{logged:?}");
    }

    #[test]
    fn an_https_target_rejects_a_c1_control() {
        assert!(super::https_uri("https://example.com/ok"));
        let nel = "https://example.com/\u{85}x";
        assert!(!super::https_uri(nel), "U+0085 is a C1 control");
        assert_eq!(super::link(nel, "title"), "title");
        let csi = "https://example.com/\u{9b}x";
        assert!(!super::https_uri(csi), "U+009B is a C1 control");
        assert_eq!(super::link(csi, "title"), "title");
        assert!(!super::https_uri("https://example.com/a b"));
    }

    #[test]
    fn a_stray_closer_does_not_cancel_the_link_opened_after_it() {
        // A clip can start on the closer of a link that was cut away.
        // That closer is not a nesting level, so the opener after it
        // still has to be closed.
        let url = "https://example.com/opscope";
        let opener = format!("\x1b]8;;{url}\x1b\\title");
        let sliced = format!("\x1b]8;;\x1b\\{opener}");
        assert_eq!(
            super::close_dangling_link(&sliced),
            format!("{sliced}\x1b]8;;\x1b\\")
        );
        let balanced = super::link(url, "title");
        assert_eq!(super::close_dangling_link(&balanced), balanced);
        assert_eq!(
            super::close_dangling_link(&opener),
            format!("{opener}\x1b]8;;\x1b\\")
        );
    }

    #[test]
    fn an_https_osc8_occupies_only_its_title() {
        // The target is longer than the title. Counting those bytes as
        // columns would shove the rest of the row. The sequence itself
        // stays: dropping it would close the link by deleting it.
        let title = "ship the pane";
        let url = "https://example.com/opscope/deployments/1";
        assert!(url.len() > title.len());
        let linked = super::link(url, title);
        assert_eq!(super::inert(&linked), linked);
        assert_eq!(super::display_width(&linked), super::display_width(title));
        assert!(linked.contains(url));
    }

    #[test]
    fn a_linked_title_measures_the_same_as_the_plain_one() {
        let title = "Fix the parser";
        let url = "https://github.com/example/repo/pull/1";
        let linked = super::link(url, title);
        assert_eq!(super::display_width(&linked), super::display_width(title));
        assert_eq!(super::strip_escapes(&linked), title);
        let padded = super::pad(&linked, 20);
        assert_eq!(super::display_width(&padded), 20);
        assert_eq!(super::strip_escapes(&padded).trim_end(), title);
        // Clipping keeps the visible prefix and closes the link, so the
        // next column is not part of the target.
        let clipped = super::seg(&[("", linked.clone())], 4);
        assert_eq!(super::display_width(&clipped), 4);
        assert_eq!(super::strip_escapes(&clipped), "Fix ");
        assert!(clipped.ends_with("\x1b]8;;\x1b\\"), "{clipped:?}");
        assert_eq!(
            super::display_width(&super::seg(&[("", title.into())], 4)),
            super::display_width(&clipped)
        );
    }

    #[test]
    fn an_unfiltered_pane_says_nothing_about_filters() {
        // A pane that always announces "no filters" is noise, and the
        // widget's own count line already reads correctly without help.
        assert_eq!(super::filter_row(685, 685, &[]), None);
        assert_eq!(super::filtered_to_nothing(685, &[]), None);
    }

    #[test]
    fn a_filtered_pane_says_the_count_is_a_subset_and_names_each_filter() {
        let filters = vec!["failed only".to_string(), "/auth".to_string()];
        let said = super::filter_row(302, 685, &filters).expect("a filter is on");
        assert_eq!(said, "302 of 685 shown · failed only · /auth");
        // The subset reading has to survive a narrow pane, so the counts
        // come before the filter names: at 26 columns this is what is left.
        let clipped = super::seg(&[("", said)], 26);
        assert!(clipped.contains("302 of 685"), "{clipped}");
    }

    #[test]
    fn an_empty_board_names_the_filter_without_a_count_of_nothing() {
        // `0 of 0 shown` is a figure about nothing, and a pane still
        // fetching drew it for a second as though it meant something.
        let filters = vec!["failed only".to_string()];
        assert_eq!(super::filter_row(0, 0, &filters).as_deref(), Some("failed only"));
    }

    #[test]
    fn a_board_a_filter_emptied_says_the_filter_emptied_it() {
        let filters = vec!["production only".to_string()];
        let said = super::filtered_to_nothing(685, &filters).expect("a filter is on");
        assert!(said.contains("nothing matches"), "{said}");
        assert!(
            said.contains("685 hidden by the filter"),
            "an empty list under an unstated filter reads as an empty source: {said}"
        );
        assert!(said.contains("production only"), "{said}");
        // Narrow panes clip the tail, so the reason has to lead.
        let clipped = super::seg(&[("", said)], 20);
        assert!(clipped.contains("nothing matches"), "{clipped}");
    }

    #[test]
    fn an_empty_source_is_not_reported_as_emptied_by_a_filter() {
        // A filter cannot have hidden anything when there was nothing to
        // hide: an account with no deployments is an empty source, and
        // blaming the filter for it is the same lie in the other direction.
        let filters = vec!["failed only".to_string()];
        assert_eq!(super::filtered_to_nothing(0, &filters), None);
    }

    #[test]
    fn a_missing_config_line_names_the_settings_key() {
        // One product, one clause. A widget that built its own wording
        // would be the next place this drifted, which is how the five
        // originals all pointed at a file instead of at `,`.
        let got = super::missing_config("no token: set github.token or $GITHUB_TOKEN");
        assert!(
            got.ends_with(super::SET_IN_SETTINGS),
            "the clause must be the constant, not a paraphrase: {got}"
        );
        assert!(got.contains("`,`"), "{got}");
        assert!(
            got.starts_with("no token: set github.token"),
            "the reason has to stay: {got}"
        );
    }

    #[test]
    fn a_missing_config_line_wraps_so_the_settings_key_survives() {
        // The clause is the reason this helper exists, and it is the half
        // `seg` used to clip off at eighty columns.
        let said = super::missing_config(
            "no token: set github.token or $GITHUB_TOKEN (needs repo + read:org)",
        );
        let rows = super::error_rows("", &said, 80);
        assert!(rows.len() > 1, "one line means it was clipped, not wrapped: {rows:?}");
        let shown = rows.join("\n");
        // The clause itself may wrap; the key it names must still be there.
        assert!(shown.contains("`,`"), "{shown}");
        assert!(shown.contains("github.token"), "{shown}");
        for word in super::SET_IN_SETTINGS.split_whitespace() {
            assert!(shown.contains(word), "missing {word:?} in {shown}");
        }
    }

    #[test]
    fn a_word_wider_than_the_pane_is_broken_rather_than_dropped() {
        let lines = super::wrap_words("supercalifragilistic", 8);
        assert!(lines.iter().all(|l| super::display_width(l) <= 8), "{lines:?}");
        assert_eq!(lines.concat(), "supercalifragilistic");
    }

    #[test]
    fn a_hard_break_of_a_linked_word_keeps_a_multibyte_glyph() {
        // Width 1 cuts before `é`. The closer appended to that chunk is
        // seven bytes, which is enough to land inside `é` if the wrap
        // advances by the chunk's length instead of the source it read.
        let word = "X123456éY";
        let linked = super::link("https://example.com/opscope", word);
        let lines = super::wrap_words(&linked, 1);
        let shown: String = lines.iter().map(|l| super::strip_escapes(l)).collect();
        assert_eq!(shown, word);
        assert!(lines.iter().all(|l| super::display_width(l) <= 1), "{lines:?}");
        assert!(lines.iter().any(|l| super::strip_escapes(l) == "é"));
    }

    #[test]
    fn a_step_never_counts_towards_a_total_nobody_gave() {
        // The whole reason `of` is an Option. A source that pages without
        // saying how many pages there are gets a rising count, not a bar
        // creeping towards a number this code made up.
        assert_eq!(super::step_count(0, None), "");
        assert_eq!(super::step_count(7, None), "7");
        assert_eq!(super::step_count(7, Some(40)), "7/40");
        // And nothing renders "0/0" for a step that has begun with an empty
        // set, which reads as a stall rather than as nothing to do.
        assert_eq!(super::step_count(0, Some(0)), "");
    }

    #[test]
    fn a_total_once_given_survives_a_page_that_omits_it() {
        let mut p = super::Progress::new();
        p.begin("runs");
        p.count("runs", 1, Some(40));
        p.count("runs", 2, None);
        assert_eq!(p.steps()[0].of, Some(40), "the ceiling was forgotten");
        assert_eq!(p.steps()[0].at, 2);
        // A source that revises its own total is believed, though.
        p.count("runs", 3, Some(41));
        assert_eq!(p.steps()[0].of, Some(41));
        assert!(!p.steps()[0].done);
        p.finish("runs");
        assert!(p.steps()[0].done);
        p.clear();
        assert!(p.is_empty(), "a finished pass still claimed to be working");
    }

    #[test]
    fn a_wait_that_does_not_move_is_indistinguishable_from_a_dead_poller() {
        // The point of the helper is the movement, so the test is that
        // consecutive ticks differ. A static sentence would pass any
        // assertion about the label alone, which is how this would rot.
        let frames: Vec<Vec<String>> = (0..6)
            .map(|t| super::waiting("waiting for GitHub…", 60, t, "", ""))
            .collect();
        for pair in frames.windows(2) {
            assert_ne!(pair[0], pair[1], "two ticks drew the same frame");
        }
        for f in &frames {
            assert_eq!(f.len(), 2, "a label row and a sweep row");
            assert!(f[0].contains("waiting for GitHub…"), "{}", f[0]);
        }
        // Narrow panes still get both rows rather than a panic on the
        // saturating widths.
        for w in [0usize, 1, 4, 12] {
            assert_eq!(super::waiting("x", w, 3, "", "").len(), 2, "width {}", w);
        }
    }

    #[test]
    fn the_window_chases_a_cursor_it_cannot_see() {
        // Stated as what the reader sees rather than as the arithmetic:
        // wherever the cursor is, the window has to contain it, and it has
        // to move as little as it can to do that.
        let holds = |at: usize, row: usize, room: usize| row >= at && row < at + room;
        for room in [1usize, 3, 20] {
            for start in [0usize, 5, 30] {
                for row in [0usize, 4, 7, 12, 40] {
                    let moved = follow(start, row, room);
                    assert!(holds(moved, row, room), "row {} not in {}..+{}", row, moved, room);
                    // Not moved at all when it did not need to be.
                    if holds(start, row, room) {
                        assert_eq!(moved, start, "moved without needing to");
                    }
                }
            }
        }
        // Reaching down puts the cursor on the last row, not past it.
        assert_eq!(follow(0, 40, 20) + 20, 41);
        // Reaching up puts it on the first.
        assert_eq!(follow(30, 4, 20), 4);
    }


    // The rule every widget with focusable sections follows. It is tested
    // here rather than in each widget because "the same rule everywhere" is
    // a claim two hand-written copies cannot keep.

    #[test]
    fn tab_walks_the_sections_and_then_off_the_end() {
        let lens = [3usize, 2, 4];
        assert_eq!(next_section(None, &lens), Some(0), "opens into the first");
        assert_eq!(next_section(Some(0), &lens), Some(1));
        assert_eq!(next_section(Some(1), &lens), Some(2));
        assert_eq!(
            next_section(Some(2), &lens),
            None,
            "the last section leads out, not back to the first"
        );
    }

    #[test]
    fn tab_steps_over_sections_with_nothing_in_them() {
        // The middle one is empty: focusing it would offer "select" over
        // nothing and the next arrow would silently leave again.
        assert_eq!(next_section(Some(0), &[3, 0, 4]), Some(2));
        assert_eq!(next_section(None, &[0, 0, 4]), Some(2), "skips a run of them");
        assert_eq!(next_section(Some(0), &[3, 0, 0]), None, "nothing left to enter");
        assert_eq!(next_section(None, &[0, 0, 0]), None, "an empty screen has nowhere to go");
    }

    #[test]
    fn walking_off_a_section_steps_into_the_next_one() {
        let lens = [3usize, 2, 4];
        // down, out of the first section and into the top of the second
        assert_eq!(step_across_sections(0, 1, &lens, true), Some((0, 2)));
        assert_eq!(step_across_sections(0, 2, &lens, true), Some((1, 0)));
        // up, out of the second and into the *bottom* of the first - the row
        // you were about to reach if the two had been one list
        assert_eq!(step_across_sections(1, 1, &lens, false), Some((1, 0)));
        assert_eq!(step_across_sections(1, 0, &lens, false), Some((0, 2)));
    }

    #[test]
    fn only_the_two_far_ends_leave_the_sections() {
        let lens = [3usize, 2, 4];
        assert_eq!(
            step_across_sections(0, 0, &lens, false),
            None,
            "up from the first row of the first section"
        );
        assert_eq!(
            step_across_sections(2, 3, &lens, true),
            None,
            "down from the last row of the last section"
        );
        // and nowhere in between
        for (focus, at) in [(0usize, 2usize), (1, 0), (1, 1), (2, 0)] {
            assert!(
                step_across_sections(focus, at, &lens, true).is_some()
                    || step_across_sections(focus, at, &lens, false).is_some(),
                "section {} row {} had nowhere to go",
                focus,
                at
            );
        }
    }

    #[test]
    fn a_whole_section_can_be_crossed_in_either_direction() {
        // Every row of every section, in order, walking down and back up.
        let lens = [2usize, 1, 3];
        let mut seen = vec![(0usize, 0usize)];
        let (mut f, mut a) = (0usize, 0usize);
        while let Some((nf, na)) = step_across_sections(f, a, &lens, true) {
            seen.push((nf, na));
            f = nf;
            a = na;
        }
        assert_eq!(
            seen,
            vec![(0, 0), (0, 1), (1, 0), (2, 0), (2, 1), (2, 2)],
            "walking down did not visit every row once, in order"
        );
        let mut back = vec![(f, a)];
        while let Some((nf, na)) = step_across_sections(f, a, &lens, false) {
            back.push((nf, na));
            f = nf;
            a = na;
        }
        back.reverse();
        assert_eq!(back, seen, "walking back up did not retrace the same path");
    }

    #[test]
    fn empty_sections_are_stepped_over_in_both_directions() {
        assert_eq!(step_across_sections(0, 2, &[3, 0, 4], true), Some((2, 0)));
        assert_eq!(step_across_sections(2, 0, &[3, 0, 4], false), Some((0, 2)));
        assert_eq!(
            step_across_sections(0, 2, &[3, 0, 0], true),
            None,
            "nothing below but empties"
        );
    }

    #[test]
    fn a_section_that_empties_under_the_cursor_escapes() {
        // Sections are rebuilt every frame and can shrink or vanish.
        assert_eq!(step_across_sections(1, 0, &[3, 0, 4], true), Some((2, 0)));
        assert_eq!(step_across_sections(1, 0, &[3, 0, 4], false), Some((0, 2)));
        assert_eq!(step_across_sections(0, 7, &[3, 2, 0], false), None);
        assert_eq!(step_across_sections(0, 7, &[3, 2, 0], true), Some((1, 0)));
    }

    /// One more hint costs at most one more line.
    ///
    /// netwatch's detail screen leans on this: it sizes the body against the
    /// footer, then adds the scroll position as a seventh hint and re-packs.
    /// It reserves exactly one line for that. If a hint could ever push the
    /// footer two lines further, the body would lose a row the position had
    /// already counted and the label would name a row nobody can see.
    ///
    /// It holds because the packing is greedy and in order: whatever comes
    /// before a hint packs the same way whether that hint follows or not, so
    /// the new one either joins the last line or starts a single new one.
    #[test]
    fn appending_a_hint_adds_at_most_one_line() {
        let hint = |t: &str| vec![("", t.to_string())];
        let base = vec![
            hint("↑↓ select"),
            hint("tab next section"),
            hint("[c]opy"),
            hint("[r]ezero"),
            hint("←/esc back"),
            hint("[q]uit"),
        ];
        for width in 8..=120usize {
            let before = pack_hints(&base, width, "  ").len();
            let mut after_hints = base.clone();
            after_hints.push(hint("rows   1- 43 of  45"));
            let after = pack_hints(&after_hints, width, "  ").len();
            assert!(
                after == before || after == before + 1,
                "width {}: {} lines became {}",
                width,
                before,
                after
            );
            // And the hints that were already there are untouched.
            assert_eq!(
                pack_hints(&base, width, "  ")[..before.saturating_sub(1)],
                pack_hints(&after_hints, width, "  ")[..before.saturating_sub(1)],
                "width {}: an earlier line was repacked",
                width
            );
        }
    }
    use super::*;

    #[test]
    fn a_file_without_the_executable_bit_is_still_missing() {
        // shutil.which, which the Python uses, requires the bit. Checking
        // only is_file() would let a readable non-executable of the right
        // name count as the tool, so the widget would start and then fail
        // on every call rather than saying up front what it needs.
        let dir = std::env::temp_dir().join(format!("toys-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("definitely-not-a-real-tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();

        // PATH is process-wide and cargo runs a binary's tests in parallel,
        // so this is held for as long as the value is borrowed. `missing()`
        // reads PATH, and a second test calling it mid-swap would see a
        // directory holding one fake tool - failing for a reason that has
        // nothing to do with what it was testing, and only sometimes.
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let held = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", dir.to_string_lossy().to_string());

        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o644)).unwrap();
        let not_executable = missing(&["definitely-not-a-real-tool"]);

        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let executable = missing(&["definitely-not-a-real-tool"]);

        std::env::set_var("PATH", held);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(not_executable, vec!["definitely-not-a-real-tool"], "0644 counted as present");
        assert!(executable.is_empty(), "0755 was not found: {:?}", executable);
    }


    #[test]
    fn a_query_survives_its_own_newlines() {
        // A GraphQL query is several lines. Unescaped, curl's config parser
        // would read the second one as another option.
        assert_eq!(quoted("query {\n  issues\n}"), "\"query {\\n  issues\\n}\"");
        assert_eq!(quoted("a\tb"), "\"a\\tb\"");
    }

    #[test]
    fn the_headers_that_count_are_the_ones_next_to_the_body() {
        // A redirect leaves its own block in front. The response is the one
        // nearest the body, and everything before it is history.
        let text = "HTTP/2 301\r\nlocation: /x\r\n\r\n\
                    HTTP/2 200\r\nX-RateLimit-Requests-Remaining: 2491\r\n\r\n\
                    {\"data\": 1}";
        let (head, body) = split_response(text);
        assert_eq!(head[0], "HTTP/2 200");
        assert_eq!(body, "{\"data\": 1}");
        // A body containing a blank line of its own is not mistaken for a
        // header block, because a block has to open with HTTP/.
        let plain = "HTTP/2 200\r\n\r\nline\n\nline";
        let (head, body) = split_response(plain);
        assert_eq!(head[0], "HTTP/2 200");
        assert_eq!(body, "line\n\nline");
    }

    #[test]
    fn a_curl_config_value_survives_spaces_and_quotes() {
        assert_eq!(quoted("simple"), "\"simple\"");
        // A header is "Name: value" and the space is the whole reason this
        // exists - unquoted, curl would read the rest as another option.
        assert_eq!(
            quoted("Authorization: Bearer abc"),
            "\"Authorization: Bearer abc\""
        );
        assert_eq!(quoted("a\"b"), "\"a\\\"b\"");
        assert_eq!(quoted("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn a_stacked_bar_is_exactly_its_width() {
        let hue = |n: u8| rgb(n, n, n);
        // Thirds do not divide ten, and the last segment absorbs the
        // rounding rather than leaving a gap at the end.
        let parts = vec![
            (1.0 / 3.0, hue(1)),
            (1.0 / 3.0, hue(2)),
            (1.0 / 3.0, hue(3)),
        ];
        let drawn: usize = stacked_bar(&parts, 10)
            .iter()
            .map(|(_, t)| display_width(t))
            .sum();
        assert_eq!(drawn, 10);
        // A part that rounds to nothing takes no segment at all, rather
        // than an empty one.
        let tiny = vec![(0.001, hue(1)), (0.999, hue(2))];
        assert_eq!(stacked_bar(&tiny, 10).len(), 1);
    }

    #[test]
    fn a_meter_fills_and_clamps() {
        assert_eq!(meter(0.0, 4), "░░░░");
        assert_eq!(meter(0.5, 4), "██░░");
        assert_eq!(meter(1.0, 4), "████");
        // Over and under are clamped: a percentage above 100 must not
        // draw a bar wider than its track.
        assert_eq!(meter(2.0, 4), "████");
        assert_eq!(meter(-1.0, 4), "░░░░");
    }

    #[test]
    fn bars_resolve_eighths_of_a_row() {
        let hue = rgb(0, 0, 0);
        let columns = vec![(1.0, hue.clone()), (0.5, hue.clone()), (0.0, hue.clone())];
        let rows = vbars(&columns, 1, 1.0);
        assert_eq!(rows[0][0].1, "█");
        assert_eq!(rows[0][1].1, "▄");
        assert_eq!(rows[0][2].1, " ");
        // Hanging downward there is only one partial glyph, so half a cell
        // rounds to it and less than half to nothing.
        let down = vbars_down(&columns, 1, 1.0);
        assert_eq!(down[0][0].1, "█");
        assert_eq!(down[0][1].1, "▀");
        assert_eq!(down[0][2].1, " ");
    }

    #[test]
    fn the_placeholder_moves_but_never_leaves_the_track() {
        // Every column stays inside the range a bar chart can draw, at
        // every tick - a value outside it would render as an empty cell
        // and read as data rather than as waiting.
        for tick in 0..40 {
            for value in dance(12, tick, 0.0) {
                assert!((0.08..=1.0).contains(&value), "{} at tick {}", value, tick);
            }
        }
        // Deterministic, so a frame can be reproduced.
        assert_eq!(dance(4, 7, 0.0), dance(4, 7, 0.0));
        assert_ne!(dance(4, 7, 0.0), dance(4, 8, 0.0));
    }

    #[test]
    fn the_shimmer_covers_its_width_and_moves() {
        let drawn = |tick: usize| -> String {
            skeleton(20, tick, 7).iter().map(|(_, t)| t.clone()).collect()
        };
        // Always exactly its width, whatever the phase: the row it stands
        // in for has a fixed size.
        for tick in 0..40 {
            assert_eq!(display_width(&drawn(tick)), 20, "at tick {}", tick);
        }
        // And the highlight actually travels, or it is just a grey bar.
        let runs = |tick: usize| skeleton(20, tick, 7).len();
        assert!((0..40).map(runs).collect::<std::collections::HashSet<_>>().len() > 1);
    }

    #[test]
    fn spread_fills_its_room_exactly() {
        // Twenty-eight days across fifty-nine columns: the three left over
        // go to the leftmost bars rather than leaving the chart short.
        let widths = spread(28, 59);
        assert_eq!(widths.len(), 28);
        assert_eq!(widths.iter().sum::<usize>(), 59);
        assert_eq!(widths[0], 3);
        assert_eq!(widths[27], 2);
        // More bars than columns is one cell each, and the caller decides
        // what to drop - returning fewer widths would lose data silently.
        assert_eq!(spread(10, 4), vec![1; 10]);
        assert!(spread(0, 10).is_empty());
    }

    #[test]
    fn a_wide_pane_spends_its_width_on_the_column_being_cut() {
        // A workspace capped at 18 stayed cut at 18 on any pane: the room
        // has to reach the column whose value does not fit.
        assert_eq!(fit_columns(100, &[(6, 5), (18, 40)]), vec![6, 40]);
        // Two columns cutting share the spare evenly, and each stops once
        // it fits, handing what it did not need to the other.
        assert_eq!(fit_columns(40, &[(6, 30), (18, 30)]), vec![14, 26]);
        assert_eq!(fit_columns(60, &[(6, 10), (18, 60)]), vec![10, 50]);
        // An odd cell goes left, as `spread` does it.
        assert_eq!(fit_columns(25, &[(6, 30), (18, 30)]), vec![7, 18]);
    }

    #[test]
    fn a_narrow_pane_keeps_every_column_at_its_minimum() {
        // Below its minimum the row is clipped by `seg` as before; columns
        // never shrink under it, so the table does not jump as it narrows.
        assert_eq!(fit_columns(10, &[(6, 30), (18, 30)]), vec![6, 18]);
        // Nothing wanting more leaves the rest of the row blank, not padded
        // into the columns.
        assert_eq!(fit_columns(200, &[(6, 4), (18, 12)]), vec![6, 18]);
        assert!(fit_columns(50, &[]).is_empty());
    }

    #[test]
    fn a_blend_reaches_both_ends() {
        assert_eq!(mix((0, 0, 0), (10, 20, 30), 0.0), rgb(0, 0, 0));
        assert_eq!(mix((0, 0, 0), (10, 20, 30), 1.0), rgb(10, 20, 30));
        assert_eq!(mix((0, 0, 0), (10, 20, 30), 0.5), rgb(5, 10, 15));
    }

    #[test]
    fn a_painted_theme_background_survives_every_reset_in_a_row() {
        let ground = "\x1b[48;2;34;37;43m";
        let row = format!("a{}b\x1b[0mc\x1b[mdd\x1b[1;49me\x1b[38;2;1;2;3mf", bg(9, 9, 9));
        let out = on_ground(&row, ground);
        assert!(out.starts_with(ground), "{out:?}");
        // After each full reset and each default-background escape, the
        // ground again; a colour escape alone does not need it.
        assert_eq!(out.matches(ground).count(), 4, "{out:?}");
        assert!(out.contains(&format!("{}b", bg(9, 9, 9))), "the widget's own tint is kept");
        // Text is untouched, and an escape that is not SGR passes as it was.
        assert_eq!(on_ground("plain", ground), format!("{ground}plain"));
        assert!(on_ground("x\x1b[2Ky", ground).ends_with("x\x1b[2Ky"));
    }

    #[test]
    fn a_colour_channel_is_never_read_as_a_background_reset() {
        let ground = "\x1b[48;2;34;37;43m";
        // Dusk's selection tint ends in a blue channel of 49.
        let row = format!("{}sel\x1b[38;2;0;49;0mx\x1b[38;5;49my", bg(39, 42, 49));
        let out = on_ground(&row, ground);
        assert_eq!(out.matches(ground).count(), 1, "only the ground at the start: {out:?}");
        assert!(drops_background("0"));
        assert!(drops_background(""));
        assert!(drops_background("1;49"));
        assert!(drops_background("48;2;1;2;3;0"));
        assert!(!drops_background("48;2;39;42;49"));
        assert!(!drops_background("38;2;49;0;0"));
        assert!(!drops_background("49;48;5;49"));
        assert!(!drops_background("48:2::39:42:49"));
    }

    #[test]
    fn the_ground_reaches_the_cells_the_version_stamp_reset() {
        let ground = "\x1b[48;2;255;255;255m";
        let stamped = stamped_with("title", 60, None);
        let out = on_ground(&stamped, ground);
        // Every reset the stamp wrote is followed by the ground, so the
        // padding and the version sit on the theme's background.
        assert_eq!(out.matches(RST).count(), stamped.matches(RST).count());
        assert_eq!(
            out.matches(&format!("{RST}{ground}")).count(),
            stamped.matches(RST).count(),
            "{out:?}"
        );
    }

    #[test]
    fn heat_runs_green_to_red_through_amber() {
        // The ends and the middle, since every widget reads the same scale
        // and a drift in it would make one pane disagree with the next.
        // The theme's own green, yellow and red: here opscope Classic.
        let at = |role: Role| {
            let (r, g, b) = theme::colour(role);
            rgb(r, g, b)
        };
        assert_eq!(heat(0.0), at(Role::Green));
        assert_eq!(heat(0.5), at(Role::Yellow));
        assert_eq!(heat(1.0), at(Role::Red));
        // Out of range is clamped rather than wrapped: a CPU reading over
        // 100% on a multicore box must not come back green.
        assert_eq!(heat(2.0), heat(1.0));
        assert_eq!(heat(-1.0), heat(0.0));
    }

    #[test]
    fn a_healthy_rate_is_greener_than_a_poor_one() {
        // The channels rather than the strings, so the palette can be
        // retuned without touching this - but the *direction* cannot be
        // flipped without failing here. Drop the subtraction in `health`
        // and a 97% merge rate goes back to drawing bright red.
        let channels = |esc: &str| -> (u16, u16, u16) {
            let body = esc.trim_start_matches("\x1b[38;2;").trim_end_matches('m');
            let n: Vec<u16> = body.split(';').map(|x| x.parse().unwrap()).collect();
            (n[0], n[1], n[2])
        };
        let (good_r, good_g, _) = channels(&health(0.97));
        let (poor_r, poor_g, _) = channels(&health(0.05));
        // Strictly, both ways round: an inversion that clamped both ends
        // to the same colour would slip past a `>=`.
        assert!(good_g > poor_g, "97% is not greener than 5%");
        assert!(good_r < poor_r, "97% is not less red than 5%");
        // The ends are the ramp's own ends, just swapped, and the midpoint
        // is the same yellow either way round - which is why the midpoint
        // cannot be the thing that pins the direction.
        assert_eq!(health(1.0), heat(0.0));
        assert_eq!(health(0.0), heat(1.0));
        assert_eq!(health(0.5), heat(0.5));
        // Out of range is clamped, as in `heat`: a rate computed from a
        // count that has not settled yet must not wrap round to red.
        assert_eq!(health(2.0), health(1.0));
        assert_eq!(health(-1.0), health(0.0));
    }

    #[test]
    fn a_program_status_report_is_one_clean_osc_7501() {
        let bytes = super::status_bytes(&super::Status {
            state: "working",
            app: "opscope-clocks",
            progress: Some(40),
            title: Some("Pomodoro"),
            msg: Some("FOCUS · 15 min left"),
        });
        assert_eq!(
            bytes,
            format!(
                "\x1b]7501;state=working:app=opscope-clocks:progress=40:title={}:msg={}\x1b\\",
                super::base64("Pomodoro".as_bytes()),
                super::base64("FOCUS · 15 min left".as_bytes())
            )
        );
        // A control character would make the terminal drop the report
        // whole, so it becomes a space; progress caps at 100; an app name
        // keeps only what the protocol allows.
        let bytes = super::status_bytes(&super::Status {
            state: "done",
            app: "opscope clocks!",
            progress: Some(250),
            title: None,
            msg: Some("FOCUS elapsed\nnow"),
        });
        assert!(bytes.contains("app=opscopeclocks:"), "{bytes:?}");
        assert!(bytes.contains("progress=100"), "{bytes:?}");
        assert!(bytes.contains(&format!("msg={}", super::base64("FOCUS elapsed now".as_bytes()))));
        assert!(!bytes.contains("title="));
        // `clear` with nothing else is the whole report.
        let clear = super::status_bytes(&super::Status {
            state: "clear",
            app: "",
            progress: None,
            title: None,
            msg: None,
        });
        assert_eq!(clear, "\x1b]7501;state=clear\x1b\\");
        // The exit paths write a constant, since one is a signal handler;
        // it has to be the same report.
        assert_eq!(clear, super::STATUS_CLEAR);
        // Every exit clears: `q` through `restore_screen`, Ctrl-C and
        // SIGTERM through `handle_signal`, which never reaches a widget, and
        // a panic through `Keyboard::restore` when Drop unwinds.
        let src = include_str!("lib.rs");
        for (start, call) in [
            ("pub fn restore_screen() {", "clear_program_status();"),
            ("pub fn restore(&mut self) {", "clear_program_status();"),
            ("extern \"C\" fn handle_signal(", "clear_program_status_signal();"),
        ] {
            let at = src.find(start).unwrap_or_else(|| panic!("{start} moved"));
            let end = src[at..].find("\n}\n").expect("the body ends");
            assert!(src[at..at + end].contains(call), "{start} leaves the status behind");
        }
        // Without the capability nothing is written: `program_status` is a
        // no-op on every terminal that did not answer the probe, and the
        // test process negotiated nothing.
        assert!(!super::capabilities().program_status);
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        // Hand-rolled, and its output is invisible: the copy notice shows
        // the URL whatever actually landed on the clipboard, so a wrong
        // encoder would look like it worked. RFC 4648 section 10.
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        // The two characters that separate base64 from base64url, and a
        // byte above 127, since a URL may carry either.
        assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64("é".as_bytes()), "w6k=");
    }


    #[test]
    fn the_config_search_includes_the_working_directory() {
        // The bug this exists for: a compiled binary looked only beside
        // itself, which is target/release, and silently used defaults
        // while a real config sat in the project directory.
        let paths = config_paths();
        let cwd = std::env::current_dir().unwrap().join("config.json");
        assert!(paths.contains(&cwd), "cwd missing from {:?}", paths);
        assert!(
            paths.iter().any(|p| p.to_string_lossy().contains(".config/opscope")),
            "the xdg location must stay, for an installed binary"
        );
    }

    #[test]
    fn the_config_search_still_finds_the_old_name() {
        // When this project was renamed from terminal-toys to opscope, the
        // bulk rename replaced the very strings that were added to keep the
        // old location working - so the fallback was written, renamed away,
        // and would have shipped looking correct. An install whose config
        // stops being found does not report an error: every widget draws an
        // empty pane, which is what a source with no data looks like.
        //
        // Both names are asserted here so the next rename cannot repeat it.
        let paths = config_paths();
        let all = paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all.contains(".config/terminal-toys/config.json"),
            "the pre-rename config directory was dropped: {:?}",
            paths
        );
        let new_at = all.find(".config/opscope/").expect("new path present");
        let old_at = all
            .find(".config/terminal-toys/")
            .expect("old path present");
        assert!(
            new_at < old_at,
            "the current name must win where both files exist"
        );
    }

    #[test]
    fn first_readable_config_is_the_first_that_parses() {
        // load_config returns from the first file that *parses*, even when
        // that file has no such section. A writer that picks any later
        // path is editing a file nobody will read.
        let dir = std::env::temp_dir().join(format!(
            "opscope-config-path-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let broken = dir.join("broken.json");
        let first = dir.join("first.json");
        let second = dir.join("second.json");
        std::fs::write(&broken, "{").unwrap();
        std::fs::write(&first, "{\"a\":1}").unwrap();
        std::fs::write(&second, "{\"b\":2}").unwrap();
        let missing = dir.join("missing.json");
        assert_eq!(
            first_readable_config(&[missing, broken.clone(), first.clone(), second]),
            Some(first)
        );
        assert_eq!(first_readable_config(&[broken]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_config_env_var_still_works() {
        // Same reasoning as above, for the environment variable. Set both
        // and the new one wins; set only the old one and it is still read.
        assert_eq!(LEGACY_ENV, "TERMINAL_TOYS_CONFIG");
        assert_eq!(LEGACY_DIR, "terminal-toys");
    }

    /// The threshold underline: the theme's yellow.
    fn yellow_underline() -> String {
        let (r, g, b) = theme::current().lifted(Role::Yellow);
        underline(r, g, b)
    }

    #[test]
    fn a_mark_keeps_the_text_and_names_the_style() {
        let ink = "\x1b[38;2;1;2;3m";
        let caps = |support, colour| terminal::UnderlineCaps { support, colour };
        let stale = apply_mark(
            ink,
            Marks { stale: true, ..Marks::default() },
            caps(terminal::UnderlineSupport::Styled, false),
        );
        assert!(stale.contains("\x1b[4:3m"), "{stale:?}");
        assert!(!stale.contains("\x1b[4:5m"), "{stale:?}");
        let partial = apply_mark(
            ink,
            Marks { partial: true, ..Marks::default() },
            caps(terminal::UnderlineSupport::Styled, true),
        );
        assert!(partial.contains("\x1b[4:5m"), "{partial:?}");
        assert!(!partial.contains("\x1b[58;"), "{partial:?}");
        let over = apply_mark(
            ink,
            Marks { threshold: true, ..Marks::default() },
            caps(terminal::UnderlineSupport::Styled, true),
        );
        assert!(over.contains("\x1b[4m"), "{over:?}");
        assert!(over.contains(&yellow_underline()), "{over:?}");
        assert!(!over.contains("\x1b[4:3m") && !over.contains("\x1b[4:5m"), "{over:?}");
        // Stale wins the style; the threshold colour still rides on it.
        let both = apply_mark(
            ink,
            Marks { stale: true, threshold: true, partial: true },
            caps(terminal::UnderlineSupport::Styled, true),
        );
        assert!(both.contains("\x1b[4:3m") && both.contains(&yellow_underline()));
        assert!(!both.contains("\x1b[4:5m"));
        let plain = apply_mark(
            ink,
            Marks { stale: true, partial: true, threshold: true },
            caps(terminal::UnderlineSupport::Plain, false),
        );
        assert!(plain.contains("\x1b[4m"), "{plain:?}");
        assert!(!plain.contains("\x1b[4:"), "{plain:?}");
        assert!(!plain.contains("\x1b[58;"), "{plain:?}");
        let held = apply_mark(
            ink,
            Marks { stale: true, ..Marks::default() },
            caps(terminal::UnderlineSupport::Unknown, false),
        );
        assert_eq!(held, ink);
        // The colour prefix already starts with the reset. A following
        // segment is what shows that `seg` turns the underline off after
        // the marked text, rather than leaving it to run into the next one.
        let line = seg(&[(plain.as_str(), "12".into()), (ink, "34".into())], 8);
        let after = line.split_once("12").expect("marked text").1;
        let next = after.find("34").expect("unmarked text");
        assert!(
            after[..next].contains(UNDERLINE_OFF),
            "the reset has to follow the marked text: {line:?}"
        );
        let bare = seg(&[(ink, "12".into()), (ink, "34".into())], 8);
        assert!(!bare.contains(UNDERLINE_OFF));
        assert!(bare.contains("12") && bare.contains("34"));
    }

    #[test]
    fn seg_underlines_content_without_alignment_padding() {
        // Read the SGR state at each printable character, as a terminal
        // does: finding a reset anywhere cannot prove padding is unmarked.
        let rendered = |line: &str| {
            let mut chars = line.chars();
            let mut underlined = false;
            let mut visible = String::new();
            let mut marked = String::new();
            while let Some(ch) = chars.next() {
                if ch == '\x1b' {
                    assert_eq!(chars.next(), Some('['));
                    let sgr: String = chars.by_ref().take_while(|&ch| ch != 'm').collect();
                    match sgr.as_str() {
                        "4" | "4:3" | "4:5" => underlined = true,
                        "0" | "24" => underlined = false,
                        _ => {}
                    }
                } else {
                    visible.push(ch);
                    if underlined {
                        marked.push(ch);
                    }
                }
            }
            (visible, marked)
        };
        for (support, marks) in [
            (terminal::UnderlineSupport::Plain, Marks { stale: true, ..Marks::default() }),
            (terminal::UnderlineSupport::Styled, Marks { stale: true, ..Marks::default() }),
            (terminal::UnderlineSupport::Styled, Marks { partial: true, ..Marks::default() }),
            (terminal::UnderlineSupport::Styled, Marks { threshold: true, ..Marks::default() }),
        ] {
            let ink = rgb(225, 235, 245);
            let marked = apply_mark(&ink, marks, terminal::UnderlineCaps { support, colour: true });
            for (text, width, visible, underlined) in [
                (" -35% ", 10, " -35% next", "-35%"),
                (" -35% ", 2, " -", "-"),
                (" -35% ", 1, " ", ""),
                (" -35% ", 0, "", ""),
                ("   ", 7, "   next", ""),
                ("  high load  ", 17, "  high load  next", "high load"),
                ("\u{3000}字 ", 9, "\u{3000}字 next", "字"),
                ("\u{3000}字 ", 2, "\u{3000}", ""),
            ] {
                let line = seg(&[(&marked, text.into()), (&ink, "next".into())], width);
                let shown = rendered(&line);
                assert!(display_width(&shown.0) <= width, "{line:?}");
                assert_eq!(shown, (visible.into(), underlined.into()), "{line:?}");
            }
        }
    }

    #[test]
    fn seg_counts_only_the_text() {
        let red = rgb(255, 0, 0);
        // Twelve printable cells asked for, twelve delivered, however many
        // escape bytes rode along with them.
        let line = seg(&[(red.as_str(), "hello world!!!".into())], 12);
        let visible: String = line.replace(&red, "");
        assert_eq!(display_width(&visible), 12);
    }

    #[test]
    fn seg_drops_and_pads_a_wide_glyph_that_cannot_fit() {
        // The CJK glyph occupies two columns. Character counting admits it
        // into a three-column row after "ab", making the terminal wrap.
        let line = seg(&[("", "ab界after".into())], 3);
        assert_eq!(line, "ab ");
        assert_eq!(display_width(&line), 3);

        // Emoji has the same common two-column shape.
        let emoji = seg(&[("", "x🙂after".into())], 2);
        assert_eq!(emoji, "x ");
        assert_eq!(display_width(&emoji), 2);

        // String width is sequence-aware: this joined emoji is two columns,
        // not the four its two visible scalar characters occupy separately.
        let joined = seg(&[("", "x👩‍💻".into())], 3);
        assert_eq!(joined, "x👩‍💻");
        assert_eq!(display_width(&joined), 3);
    }

    #[test]
    fn pad_is_exact_in_both_directions() {
        assert_eq!(display_width(&pad("ab", 5)), 5);
        assert_eq!(pad("abcdefgh", 3), "abc");
        assert_eq!(pad("界", 1), " ");
        assert_eq!(pad("界", 3), "界 ");
        assert_eq!(display_width(&pad("🙂", 3)), 3);
        assert_eq!(pad("👩‍💻", 4), "👩‍💻  ");
        assert_eq!(pad("لا", 2), "لا ");
    }

    #[test]
    fn refresh_tracks_overlapping_work_and_unwinding() {
        let refresh = Refresh::default();
        assert_eq!(refresh.tick(0), None);
        let first = refresh.start();
        let second = refresh.clone().start();
        assert_eq!(refresh.tick(3), Some(3));
        drop(first);
        assert_eq!(refresh.tick(4), Some(4));
        drop(second);
        assert_eq!(refresh.tick(5), None);
        let failed: Result<(), ()> = (|| {
            let _work = refresh.start();
            Err(())
        })();
        assert!(failed.is_err());
        assert_eq!(refresh.tick(6), None);
        let worker = refresh.clone();
        assert!(std::thread::spawn(move || {
            let _work = worker.start();
            panic!("failed acquisition");
        }).join().is_err());
        assert_eq!(refresh.tick(7), None);
    }

    #[test]
    fn busy_title_preserves_text_width_and_version_room() {
        let colour = rgb(0, 255, 170);
        for text in ["agent usage", "network latency monitor", "月界", ""] {
            for w in 0..=160 {
                let idle = title(text, w, &colour);
                assert_eq!(title_busy(text, w, &colour, None), idle);
                let wanted = format!(" {} ", text.to_uppercase());
                let fits = display_width(&wanted) + 5 <= w - version_room(w);
                for tick in 0..=REFRESH_CYCLE_TICKS {
                    let busy = title_busy(text, w, &colour, Some(tick));
                    assert_eq!(display_width(&strip(&busy)) + version_room(w), w);
                    if fits {
                        let frame = (tick % REFRESH_CYCLE_TICKS) * REFRESH_SPINNER.len() / REFRESH_CYCLE_TICKS;
                        assert!(strip(&busy).contains(&format!("{wanted}{} ", REFRESH_SPINNER[frame])));
                    } else {
                        assert_eq!(busy, idle, "spinner displaced title at {w}");
                    }
                }
            }
        }
    }

    #[test]
    fn busy_title_frame_keeps_the_version_and_spends_only_rule_fill() {
        let colour = rgb(0, 255, 170);
        let tag = format!("v{}", super::version_number());
        for w in 26usize..=160 {
            let top = shown(&frame_rows(&super::frame(
                &[super::title_busy("network latency monitor", w, &colour, Some(2))],
                w,
                1,
            ))[0]);
            assert_eq!(super::display_width(&top), w, "the busy row is not {w} wide");
            assert!(top.ends_with(&tag), "the version was cut at {w}: {top:?}");
        }
        let wide = shown(&frame_rows(&super::frame(
            &[super::title_busy("network latency monitor", 80, &colour, Some(2))],
            80,
            1,
        ))[0]);
        assert!(wide.contains("NETWORK LATENCY MONITOR"));
        assert!(wide.contains(REFRESH_SPINNER[0]));
        assert!(wide.ends_with(&tag));
    }

    #[test]
    fn refresh_colour_clears_aa_on_backdrop_and_selection_tints() {
        let luminance = |(r, g, b): (u8, u8, u8)| {
            let channel = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        };
        let fg = luminance(REFRESH_COLOUR);
        for bg in [(16, 20, 26), (28, 44, 62), (38, 56, 76), (46, 26, 30), (22, 46, 34)] {
            let bg_lum = luminance(bg);
            let contrast = (fg.max(bg_lum) + 0.05) / (fg.min(bg_lum) + 0.05);
            assert!(contrast >= 4.5, "refresh colour on {bg:?}: {contrast:.2}");
        }
    }

    #[test]
    fn title_fills_the_width_the_version_leaves() {
        // `draw` puts the version on the end of the top row, so the rule
        // stops short by exactly that much and the two meet at the edge.
        let plain = strip(&title("clocks", 40, &rgb(0, 255, 170)));
        assert_eq!(display_width(&plain) + version_room(40), 40);
        assert!(plain.contains(" CLOCKS "));
        assert_eq!(
            display_width(&strip(&title("月", 30, &rgb(0, 255, 170)))) + version_room(30),
            30
        );
        for w in 0..=12 {
            assert!(
                display_width(&strip(&title("netwatch", w, &rgb(0, 255, 170)))) <= w,
                "title overflowed a {w}-wide pane"
            );
        }
    }

    /// One poll's worth of input, decoded from a fresh keyboard.
    fn keys(text: &str) -> Vec<String> {
        let mut buf = text.to_string();
        let mut held = false;
        decode(&mut buf, &mut held)
    }

    #[test]
    fn a_setting_that_is_not_a_choice_starts_from_the_first() {
        let choices = [0.2f64, 0.5, 1.0, 2.0];
        assert_eq!(cycle(&choices, 0.2), 0.5);
        assert_eq!(cycle(&choices, 2.0), 0.2, "the last wraps to the first");
        // A value from config or an argument that is not on the list. This
        // returned 0.5 - the second - so the first choice could never be
        // reached by pressing the key.
        assert_eq!(cycle(&choices, 3.3), 0.2);
    }

    #[test]
    fn arrows_decode_to_names() {
        assert_eq!(keys("\x1b[A"), vec!["up"]);
        assert_eq!(keys("\x1b[B\x1b[B"), vec!["down", "down"]);
        assert_eq!(keys("q"), vec!["q"]);
        // Both encodings of Home and End, since terminals disagree.
        assert_eq!(keys("\x1b[H"), vec!["home"]);
        assert_eq!(keys("\x1b[1~"), vec!["home"]);
        assert_eq!(keys("\x1b[F"), vec!["end"]);
        assert_eq!(keys("\x1b[4~"), vec!["end"]);
        assert_eq!(keys("\r"), vec!["enter"]);
    }

    #[test]
    fn a_key_this_program_does_not_use_is_dropped_whole() {
        // Each of these used to arrive as "esc" plus its own bytes as
        // separate keys, and those bytes are live bindings elsewhere: "0"
        // resets the pomodoro count in clocks, "1" and "2" reorder
        // netwatch. Pressing F9 must do nothing, not reset a counter.
        for seq in [
            "\x1b[3~",    // Delete
            "\x1b[20~",   // F9
            "\x1b[15~",   // F5
            "\x1bOP",     // F1
            "\x1b[I",     // focus in
            "\x1b[O",     // focus out
            "\x1b[200~",  // bracketed paste begins
            "\x1b[Z",     // shift-tab
            "\x1b[1;5C",  // ctrl-right
        ] {
            assert_eq!(keys(seq), Vec::<String>::new(), "{:?} leaked a key", seq);
        }
        // And it does not swallow what follows it.
        assert_eq!(keys("\x1b[3~q"), vec!["q"]);
    }

    #[test]
    fn a_mouse_report_becomes_a_key_or_nothing_at_all() {
        // The wheel, both ways: button 64 up, 65 down, in SGR.
        assert_eq!(keys("\x1b[<64;10;5M"), vec!["wheel-up"]);
        assert_eq!(keys("\x1b[<65;10;5M"), vec!["wheel-down"]);
        // Modifiers sit in bits 2-4 and must not hide a wheel turn.
        // 4 is Shift, 8 is Meta, 16 is Control; they add, so 64+4+16
        // is a ctrl-shift wheel-up and still has to scroll.
        assert_eq!(keys("\x1b[<68;10;5M"), vec!["wheel-up"]);
        assert_eq!(keys("\x1b[<72;10;5M"), vec!["wheel-up"]);
        assert_eq!(keys("\x1b[<80;10;5M"), vec!["wheel-up"]);
        assert_eq!(keys("\x1b[<84;10;5M"), vec!["wheel-up"]);
        assert_eq!(keys("\x1b[<69;10;5M"), vec!["wheel-down"]);
        assert_eq!(keys("\x1b[<73;10;5M"), vec!["wheel-down"]);
        assert_eq!(keys("\x1b[<81;10;5M"), vec!["wheel-down"]);
        assert_eq!(keys("\x1b[<85;10;5M"), vec!["wheel-down"]);
        // The left button going down arrives as a key carrying where it
        // landed, counted from zero: the terminal's column 12 row 34 is
        // column 11 row 33 of the frame the widget built.
        assert_eq!(keys("\x1b[<0;12;34M"), vec!["click:11,33"]);
        // The release is not a second click. It is where a drag ends, and
        // a drag is the terminal's own text selection.
        assert_eq!(keys("\x1b[<0;12;34m"), Vec::<String>::new());
        // Middle and right are consumed and mean nothing: an action
        // reachable only by right-clicking has no hint, no --help line and
        // no doc row, so nobody would ever find it.
        assert_eq!(keys("\x1b[<1;12;34M"), Vec::<String>::new());
        assert_eq!(keys("\x1b[<2;12;34M"), Vec::<String>::new());
        // A modified click is still a click, as a modified wheel is still
        // a wheel. 4 is Shift, 8 Meta, 16 Control.
        assert_eq!(keys("\x1b[<4;12;34M"), vec!["click:11,33"]);
        assert_eq!(keys("\x1b[<16;12;34M"), vec!["click:11,33"]);
        // A click past column 223, for the same reason the wheel is tested
        // there: the legacy encoding cannot express one and SGR can.
        assert_eq!(keys("\x1b[<0;300;41M"), vec!["click:299,40"]);
        // The leak this branch exists to stop. escape_len and
        // still_arriving both walk only digits and `;` after ESC-[, so the
        // `<` stopped them both and the report was torn up one character
        // at a time. On a widget with a filter open, that is typing into
        // it; on one without, `M` is whatever `M` does.
        for report in ["\x1b[<64;1;1M", "\x1b[<0;200;90M"] {
            let got = keys(report);
            for leaked in ["[", "<", ";", "M", "m", "6", "4", "0"] {
                assert!(
                    !got.iter().any(|k| k == leaked),
                    "{:?} leaked {:?} out of {:?}",
                    report,
                    leaked,
                    got
                );
            }
        }
        // A column past 223, which the legacy encoding cannot express and
        // which these panes reach - the dashboard here is 345 wide.
        assert_eq!(keys("\x1b[<65;300;40M"), vec!["wheel-down"]);
        // What follows a report is still read.
        assert_eq!(keys("\x1b[<64;1;1Mq"), vec!["wheel-up", "q"]);
        // A half-arrived report waits rather than being torn up.
        assert_eq!(keys("\x1b[<64;1"), Vec::<String>::new());
        // vim's own scroll pair, named rather than left as control bytes.
        assert_eq!(keys("\x19"), vec!["ctrl-y"]);
        assert_eq!(keys("\x05"), vec!["ctrl-e"]);
        assert_eq!(keys("\x15"), vec!["ctrl-u"]);
        // The palette's key, by both encodings.
        assert_eq!(keys("\x0b"), vec!["ctrl-k"]);
    }

    #[test]
    fn click_at_reads_back_what_the_decoder_wrote() {
        // The two halves are written apart - one in mouse_report, one in
        // click_at - so the round trip is what says they agree.
        assert_eq!(keys("\x1b[<0;1;1M"), vec!["click:0,0"]);
        assert_eq!(click_at("click:0,0"), Some((0, 0)));
        assert_eq!(click_at("click:299,40"), Some((299, 40)));
        // Anything that is not a click reads as nothing, so a widget can
        // ask of every key it is handed without matching first.
        for key in ["q", "enter", "wheel-up", "click:", "click:1", "click:a,b", ""] {
            assert_eq!(click_at(key), None, "{:?} read as a click", key);
        }
    }

    #[test]
    fn a_packed_footer_records_the_columns_its_hints_landed_on() {
        let hints = |_: ()| -> Vec<Vec<(&'static str, String)>> {
            vec![
                vec![("", "[a]lpha".to_string())],
                vec![("", "[b]ravo".to_string())],
                vec![("", "[c]harlie".to_string())],
            ]
        };
        // Worked out by hand at width 16, separator two columns wide:
        // `[a]lpha` is seven and starts the line at column 0; `[b]ravo` is
        // another seven and needs 7 + 2 + 7 = 16, which fits exactly, so
        // it starts at column 9; `[c]harlie` would need 16 + 2 + 9 and
        // wraps to a line of its own.
        let wide = pack_hints_placed(&hints(()), 16, "  ");
        assert_eq!(wide.lines, vec!["[a]lpha  [b]ravo", "[c]harlie"]);
        assert_eq!(
            wide.spots,
            vec![
                HintSpot { key: "a".into(), line: 0, col: 0, width: 7 },
                HintSpot { key: "b".into(), line: 0, col: 9, width: 7 },
                HintSpot { key: "c".into(), line: 1, col: 0, width: 9 },
            ]
        );
        // One column narrower and the exact fit stops fitting, which moves
        // `[b]ravo` to the start of the next line. Asserted rather than
        // described: a placement that did not move when the pane did would
        // be sending the key that used to be under the pointer, and a
        // hint firing the wrong key is worse than one firing none.
        let narrow = pack_hints_placed(&hints(()), 15, "  ");
        assert_eq!(narrow.lines, vec!["[a]lpha", "[b]ravo", "[c]harlie"]);
        assert_eq!(
            narrow.spots,
            vec![
                HintSpot { key: "a".into(), line: 0, col: 0, width: 7 },
                HintSpot { key: "b".into(), line: 1, col: 0, width: 7 },
                HintSpot { key: "c".into(), line: 2, col: 0, width: 9 },
            ]
        );
    }

    #[test]
    fn only_a_hint_naming_exactly_one_key_is_clickable() {
        let spots = |text: &str| {
            pack_hints_placed(&[vec![("", text.to_string())]], 80, "  ")
                .spots
                .into_iter()
                .map(|s| s.key)
                .collect::<Vec<_>>()
        };
        // The forms this tree writes a key in.
        assert_eq!(spots("[q]uit"), vec!["q"]);
        assert_eq!(spots("[d] cloudflare"), vec!["d"]);
        assert_eq!(spots("\u{21b5} launch"), vec!["enter"]);
        assert_eq!(spots("[\u{21b5}] open"), vec!["enter"]);
        // Two keys in one hint, which is the launcher's own `↑↓ select`.
        // Drawn like any other and clickable nowhere, because there is no
        // honest answer to which of the two a click sent.
        assert_eq!(spots("\u{2191}\u{2193} select"), Vec::<String>::new());
        // `[±]25` is one glyph standing for two arms, `+` and `-`. Same
        // answer for the same reason.
        assert_eq!(spots("[\u{b1}]25"), Vec::<String>::new());
        // A key named as the hint's leading token, which is how the
        // settings screen writes half of its footer. Only the first token
        // is read, so the words after it stay words.
        assert_eq!(spots("esc done"), vec!["esc"]);
        assert_eq!(spots("ctrl-u clear"), vec!["ctrl-u"]);
        assert_eq!(spots("tab to add another"), vec!["tab"]);
        assert_eq!(spots("esc closes"), vec!["esc"]);
        // And nothing else in the sentence is a key, which is what stops
        // `clear` and `done` and `closes` from becoming one.
        assert_eq!(spots("name it and set it"), Vec::<String>::new());
        assert_eq!(spots("type to add one"), Vec::<String>::new());
        assert_eq!(spots("or i to close"), Vec::<String>::new());
        // The leading token is a fallback, never a tie-breaker. This names
        // two keys for one action; counting both would make it ambiguous
        // and take away a spot it already had, so the bracket wins.
        assert_eq!(spots("esc / [,] back"), vec![","]);
        // Three keys for one action is still ambiguous - the glyphs are
        // counted before the fallback is reached.
        assert_eq!(spots("tab / \u{2191}\u{2193} to open or remove one"), Vec::<String>::new());
        // Brackets that are not a key, each of which has been in a footer
        // or beside one.
        for text in ["[::1]:8080", "[[bin]]", "args[0]", "[{}] rows"] {
            assert_eq!(spots(text), Vec::<String>::new(), "{:?} offered a key", text);
        }
    }

    /// The packer as it stood before it learned to record placements,
    /// copied verbatim.
    ///
    /// Kept so the claim below can be false. Comparing `pack_hints` with
    /// `pack_hints_placed().lines` would compare the new packer with
    /// itself, since the first is a call onto the second - sixty widths of
    /// `x == y` where `y` is spelled `x`, which no edit to this file could
    /// ever turn red. What has to hold is that the footers already in the
    /// tree did not move, and only the old body can say that.
    fn shipped_pack_hints(hints: &[Vec<(&str, String)>], width: usize, sep: &str) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut current: Vec<String> = Vec::new();
        let mut used = 0usize;
        for hint in hints {
            let plain: usize = hint.iter().map(|(_, t)| display_width(t)).sum();
            let extra = if current.is_empty() {
                plain
            } else {
                plain + display_width(sep)
            };
            if !current.is_empty() && used + extra > width {
                lines.push(current.join(sep));
                current = Vec::new();
                used = 0;
            }
            let piece: String = hint
                .iter()
                .map(|(c, t)| format!("{}{}", c, t))
                .collect::<Vec<_>>()
                .join("");
            if current.is_empty() {
                used = plain;
            } else {
                used += plain + display_width(sep);
            }
            current.push(piece);
        }
        if !current.is_empty() {
            lines.push(current.join(sep));
        }
        lines
    }

    #[test]
    fn the_placed_packer_wraps_exactly_where_the_shipped_one_did() {
        let hint = |pieces: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
            pieces.iter().map(|(c, t)| (*c, (*t).to_string())).collect()
        };
        let footers: Vec<Vec<Vec<(&str, String)>>> = vec![
            // The launcher's own, coloured and in two pieces per hint -
            // the shape that would catch a width summed on the joined
            // string instead of per piece.
            vec![
                hint(&[("\x1b[36m", "\u{2191}\u{2193}"), ("\x1b[90m", " select")]),
                hint(&[("\x1b[36m", "\u{21b5}"), ("\x1b[90m", " launch")]),
                hint(&[("\x1b[90m", "[,] settings")]),
                hint(&[("\x1b[90m", "[q]uit")]),
            ],
            // Hints of wildly uneven length, so the wrap points are not
            // regular and an off-by-one in the running total shows.
            vec![
                hint(&[("", "[a]")]),
                hint(&[("", "[b]ravo charlie delta")]),
                hint(&[("", "[c]")]),
                hint(&[("", "[d]elta")]),
                hint(&[("", "[\u{b1}]25")]),
            ],
            // Wide glyphs and a hint longer than most panes, which is the
            // case a naive byte count gets wrong.
            vec![
                hint(&[("", "\u{1f7e2} [g]reen")]),
                hint(&[("", "[l]onger than any sensible pane will ever be")]),
                hint(&[("", "esc closes")]),
            ],
            // A hint whose pieces split one grapheme - a woman and a
            // laptop joined by a zero-width joiner, drawn in two coloured
            // halves. Summed per piece that is four columns; measured on
            // the joined string it is two, and the wrap points move. The
            // footers here are built to the per-piece sum, so that is what
            // has to be preserved rather than the tidier-looking answer.
            vec![
                hint(&[("\x1b[36m", "\u{1f469}"), ("\x1b[90m", "\u{200d}\u{1f4bb} [w]ork")]),
                hint(&[("", "[q]uit")]),
                hint(&[("", "[r]eload the whole thing")]),
            ],
            // One hint, and none at all.
            vec![hint(&[("", "[q]uit")])],
            vec![],
        ];
        for (which, hints) in footers.iter().enumerate() {
            for width in 1..80 {
                assert_eq!(
                    shipped_pack_hints(hints, width, "  "),
                    pack_hints_placed(hints, width, "  ").lines,
                    "footer {} wraps differently at width {}",
                    which,
                    width
                );
                // And the separator is not baked in: `·` is what half the
                // footers here use.
                assert_eq!(
                    shipped_pack_hints(hints, width, " \u{b7} "),
                    pack_hints_placed(hints, width, " \u{b7} ").lines,
                    "footer {} wraps differently at width {} with a dot separator",
                    which,
                    width
                );
            }
        }
    }


    #[test]
    fn item_at_finds_the_item_drawn_on_a_row_and_no_other() {
        // A body the shape these widgets actually build: a pinned title,
        // a chart, a heading, then rows - two of which are two lines tall.
        //
        //   body 0  title            (pinned)
        //   body 1  chart
        //   body 2  chart
        //   body 3  heading
        //   body 4  item 0
        //   body 5  item 1, line one
        //   body 6  item 1, line two
        //   body 7  item 2
        let placed = [(4usize, 0usize), (5, 1), (6, 1), (7, 2)];
        // Unscrolled, the frame row is the body row.
        assert_eq!(item_at(4, 1, 0, &placed), Some(0));
        assert_eq!(item_at(5, 1, 0, &placed), Some(1));
        // The second line of a two-line item is that item, because the
        // widget pushed an entry for it. Nothing else could know.
        assert_eq!(item_at(6, 1, 0, &placed), Some(1));
        assert_eq!(item_at(7, 1, 0, &placed), Some(2));
        // The chart and the heading belong to nobody, and neither does a
        // row past the last item - matched exactly rather than to the
        // nearest, so a click on the blank space below a short list does
        // not quietly select its last row.
        for y in [1, 2, 3, 8, 20] {
            assert_eq!(item_at(y, 1, 0, &placed), None, "frame row {}", y);
        }
        // Scrolled by three, the window shows body 4 upwards at frame row
        // 1, right under the pinned title.
        assert_eq!(item_at(1, 1, 3, &placed), Some(0));
        assert_eq!(item_at(2, 1, 3, &placed), Some(1));
        assert_eq!(item_at(4, 1, 3, &placed), Some(2));
        // The pinned rows are the title's, whatever the scroll - and the
        // scroll chosen here is the one that puts an item's body row under
        // frame row 0, so dropping the head guard returns item 0 for a
        // click on the title. At scroll 3 that row lands on the heading and
        // the assertion would pass without the guard doing anything.
        assert_eq!(item_at(0, 1, 4, &placed), None);
        assert_eq!(item_at(1, 1, 4, &placed), Some(1));
        // And a body with nothing selectable in it answers nothing.
        assert_eq!(item_at(4, 1, 0, &[]), None);
    }

    #[test]
    fn a_second_click_on_the_selected_row_is_enter() {
        // Three one-row items at frame rows 4, 5 and 6.
        let placed = [(4usize, 0usize), (5, 1), (6, 2)];
        let at = |keys: &[&str], sel: Option<usize>| {
            let mut keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
            let moved = rows_clicked(&mut keys, sel, 1, 0, &placed, None);
            (keys, moved)
        };

        // A click on a row that is not selected moves the cursor and is
        // spent doing it.
        assert_eq!(at(&["click:3,6"], Some(0)), (vec!["".to_string()], Some(2)));
        // A click on the row already under the cursor is the key that opens
        // it, and does not move anything.
        assert_eq!(at(&["click:3,4"], Some(0)), (vec!["enter".to_string()], None));
        // Two clicks on the same row in one poll: the first selects, the
        // second opens. Reading `at` rather than the running cursor would
        // make the second one select again and nothing would ever open.
        assert_eq!(
            at(&["click:3,6", "click:3,6"], Some(0)),
            (vec!["".to_string(), "enter".to_string()], Some(2))
        );
        // Nothing selected yet - the first click only selects.
        assert_eq!(at(&["click:3,4"], None), (vec!["".to_string()], Some(0)));
        // A click that hits no row is left exactly as it was, for whatever
        // else the widget does with clicks.
        assert_eq!(at(&["click:3,9"], Some(0)), (vec!["click:3,9".to_string()], None));
        // Unless the widget asked for one to mean something. `latency`
        // hints `[esc] clear focus`, so a click away from its host list is
        // a second route to a key its footer already names.
        let mut off = vec!["click:3,9".to_string(), "click:3,5".to_string()];
        assert_eq!(
            rows_clicked(&mut off, Some(0), 1, 0, &placed, Some("esc")),
            Some(1),
            "a click that did land on a row still moves the cursor"
        );
        assert_eq!(off, vec!["esc".to_string(), "".to_string()]);
        // And a key is a key. `enter` typed at the keyboard is untouched,
        // which is what makes this safe to run over every poll.
        assert_eq!(
            at(&["q", "enter", "wheel-up"], Some(0)),
            (vec!["q".to_string(), "enter".to_string(), "wheel-up".to_string()], None)
        );
    }

    #[test]
    fn a_registered_footer_turns_a_click_into_the_key_the_hint_names() {
        let hints: Vec<Vec<(&str, String)>> = vec![
            vec![("", "[a]lpha".into())],
            vec![("", "[b]ravo".into())],
            vec![("", "[c]harlie".into())],
        ];
        let footer = pack_hints_placed(&hints, 16, "  ");
        let mut kb = Keyboard::new();
        // Drawn at frame row 20, indented one column - the shape almost
        // every footer here is drawn in.
        kb.footer_at(&footer, 20, 1);
        // `[a]lpha` occupies columns 1-7 of row 20, `[b]ravo` 10-16, and
        // `[c]harlie` columns 1-9 of row 21.
        assert_eq!(kb.hint_under("click:1,20".into()), "a");
        assert_eq!(kb.hint_under("click:7,20".into()), "a");
        assert_eq!(kb.hint_under("click:10,20".into()), "b");
        assert_eq!(kb.hint_under("click:9,21".into()), "c");
        // The separator between two hints is not either of them, and
        // neither is the column before the indent.
        assert_eq!(kb.hint_under("click:8,20".into()), "click:8,20");
        assert_eq!(kb.hint_under("click:0,20".into()), "click:0,20");
        // A click that missed every hint is handed back as a click, which
        // is how a widget hit-tests its own rows.
        assert_eq!(kb.hint_under("click:4,3".into()), "click:4,3");
        // And a key is a key.
        assert_eq!(kb.hint_under("enter".into()), "enter");
        // Registering an empty footer takes the hints back off, which is
        // what a widget that stops drawing one has to be able to do.
        kb.footer_at(&Footer::default(), 20, 1);
        assert_eq!(kb.hint_under("click:1,20".into()), "click:1,20");
        // And so does forgetting them outright, which is what a screen
        // borrowing somebody else's keyboard has to do on the way in. The
        // settings screen shares the launcher's: before it did this, the
        // launcher's `[q]uit` spot sat over settings' `[r]eload`, and
        // clicking reload backed out of settings.
        kb.footer_at(&footer, 20, 1);
        assert_eq!(kb.hint_under("click:1,20".into()), "a");
        kb.forget_footer();
        assert_eq!(kb.hint_under("click:1,20".into()), "click:1,20");
    }

    #[test]
    fn a_bare_escape_waits_one_poll_before_it_counts() {
        // ESC alone is indistinguishable from the first byte of a sequence
        // still arriving, so it is held. Two polls with nothing following
        // make it Escape; a poll that completes an arrow makes it an arrow.
        let mut buf = "\x1b".to_string();
        let mut held = false;
        assert_eq!(decode(&mut buf, &mut held), Vec::<String>::new());
        assert!(held);
        assert_eq!(decode(&mut buf, &mut held), vec!["esc"]);
        assert!(buf.is_empty());

        // The torn arrow: ESC in one read, "[A" in the next.
        let mut buf = "\x1b".to_string();
        let mut held = false;
        assert_eq!(decode(&mut buf, &mut held), Vec::<String>::new());
        buf.push_str("[A");
        assert_eq!(decode(&mut buf, &mut held), vec!["up"]);
        assert!(buf.is_empty());
    }

    /// Legacy bytes and `CSI u` name the same keys. Escape is the one that
    /// is not the same shape: the legacy byte has to wait a poll, because
    /// it might be the start of a sequence, and `CSI 27 u` is already finished.
    #[test]
    fn legacy_and_csi_u_name_esc_ctrl_alt_and_the_editing_keys_alike() {
        let mut buf = "\u{1b}".to_string();
        let mut held = false;
        assert!(decode(&mut buf, &mut held).is_empty(), "a bare escape still waits");
        assert_eq!(decode(&mut buf, &mut held), vec!["esc".to_string()]);

        let same = [
            ("\r", "\u{1b}[13u", "enter"),
            ("\n", "\u{1b}[13u", "enter"),
            ("\t", "\u{1b}[9u", "tab"),
            ("\u{7f}", "\u{1b}[127u", "backspace"),
            ("\u{8}", "\u{1b}[127u", "backspace"),
            ("\u{19}", "\u{1b}[121;5u", "ctrl-y"),
            ("\u{5}", "\u{1b}[101;5u", "ctrl-e"),
            ("\u{15}", "\u{1b}[117;5u", "ctrl-u"),
            ("\u{b}", "\u{1b}[107;5u", "ctrl-k"),
            ("\u{14}", "\u{1b}[116;5u", "ctrl-t"),
            // Alt is an ESC prefix in legacy, and that prefix is not part of the name.
            ("\u{1b}a", "\u{1b}[97;3u", "a"),
            ("\u{1b}I", "\u{1b}[105;4u", "I"),
            ("\u{1b}\u{19}", "\u{1b}[121;7u", "ctrl-y"),
        ];
        for (legacy, csi, name) in same {
            assert_eq!(keys(legacy), vec![name.to_string()], "legacy {legacy:?}");
            assert_eq!(keys(csi), vec![name.to_string()], "csi {csi:?}");
        }
        // One poll, not two: the protocol's Escape key does not wait.
        assert_eq!(keys("\u{1b}[27u"), vec!["esc".to_string()]);
        // Alt+[ is no longer an unfinished CSI. Legacy holds that prefix.
        assert_eq!(keys("\u{1b}[91;3u"), vec!["[".to_string()]);
        let mut held_prefix = "\u{1b}[".to_string();
        let mut waiting = false;
        assert!(decode(&mut held_prefix, &mut waiting).is_empty());
        assert_eq!(held_prefix, "\u{1b}[");
        // A release is not a second press. A repeat is the key again.
        assert_eq!(keys("\u{1b}[121;5:3u"), Vec::<String>::new());
        assert_eq!(keys("\u{1b}[121;5:2u"), vec!["ctrl-y".to_string()]);
        // Shift-tab stays dropped, in both encodings.
        assert_eq!(keys("\u{1b}[Z"), Vec::<String>::new());
        assert_eq!(keys("\u{1b}[9;2u"), Vec::<String>::new());
        // The report is one key, and what follows it is still read.
        assert_eq!(
            keys("\u{1b}[121;5uq"),
            vec!["ctrl-y".to_string(), "q".to_string()]
        );
        // A query reply is not a key. Neither is a half-arrived report.
        assert_eq!(keys("\u{1b}[?0u"), Vec::<String>::new());
        let mut partial = "\u{1b}[121".to_string();
        assert!(decode(&mut partial, &mut waiting).is_empty());
        assert_eq!(partial, "\u{1b}[121");
    }

    /// Flag 1 reports the usual ISIG chords as CSI u. On a tty with the
    /// ordinary special characters they are signals, not key names.
    #[test]
    fn csi_u_ctrl_c_z_and_backslash_are_the_legacy_signals() {
        let chord = [
            ("\u{1b}[99;5u", libc::SIGINT),
            ("\u{1b}[122;5u", libc::SIGTSTP),
            ("\u{1b}[92;5u", libc::SIGQUIT),
            // Alt is a prefix; the driver still interrupts on the byte.
            ("\u{1b}[99;7u", libc::SIGINT),
            // Ctrl-4 on the main keyboard is the same VQUIT byte as Ctrl-\.
            // Keypad 4 is not: that number stays the digit.
            ("\u{1b}[52;5u", libc::SIGQUIT),
        ];
        for (sequence, sig) in chord {
            let (names, signals, flow) = reported(sequence);
            assert!(names.is_empty(), "{sequence}");
            assert!(flow.is_empty(), "{sequence}");
            assert_eq!(signals, vec![sig], "{sequence}");
        }
        // A release is not a second signal. A repeat is the signal again.
        assert!(reported("\u{1b}[99;5:3u").1.is_empty());
        assert_eq!(reported("\u{1b}[99;5:2u").1, vec![libc::SIGINT]);
        // Ctrl-Shift-C was never the INTR byte.
        let (names, signals, _) = reported("\u{1b}[99;6u");
        assert!(signals.is_empty());
        assert_eq!(names, vec!["\u{3}"]);
        // What follows the chord is still a key.
        let (names, signals, _) = reported("\u{1b}[99;5uq");
        assert_eq!(signals, vec![libc::SIGINT]);
        assert_eq!(names, vec!["q"]);
    }

    /// No saved tty does not invent the usual ^C/^Z/^\/^S characters.
    #[test]
    fn without_a_saved_tty_ctrl_chords_are_ordinary_keys() {
        let (names, signals, flow) = decode_tty(
            "\u{1b}[99;5u\u{1b}[122;5u\u{1b}[92;5u\u{1b}[115;5u\u{1b}[113;5u",
            &super::LineDiscipline::inactive(),
        );
        assert!(signals.is_empty());
        assert!(flow.is_empty());
        assert_eq!(names, vec!["\u{3}", "\u{1a}", "\u{1c}", "\u{13}", "\u{11}"]);
    }

    /// ISIG, VINTR, VQUIT and VSUSP come from the saved termios, including
    /// a disabled slot and a remap. IXON's VSTOP and VSTART do too, and
    /// flow control wins when one byte is configured as both.
    #[test]
    fn csi_u_signals_and_flow_follow_the_saved_termios() {
        let off = libc::_POSIX_VDISABLE as u8;
        let quiet = termios_tty(false, false, 0x03, 0x1c, 0x1a, 0x11, 0x13);
        let (names, signals, flow) = decode_tty("\u{1b}[99;5u\u{1b}[115;5u", &quiet);
        assert!(signals.is_empty() && flow.is_empty());
        assert_eq!(names, vec!["\u{3}", "\u{13}"]);

        // intr = ^X, quit stays ^\, suspend is disabled, IXON is off.
        let remapped = termios_tty(true, false, 0x18, 0x1c, off, 0x11, 0x13);
        let (names, signals, flow) = decode_tty("\u{1b}[120;5u", &remapped);
        assert_eq!(signals, vec![libc::SIGINT]);
        assert!(names.is_empty() && flow.is_empty());
        let (names, signals, _) = decode_tty("\u{1b}[99;5u\u{1b}[122;5u", &remapped);
        assert!(signals.is_empty());
        assert_eq!(names, vec!["\u{3}", "\u{1a}"]);
        let (_, signals, _) = decode_tty("\u{1b}[92;5u", &remapped);
        assert_eq!(signals, vec![libc::SIGQUIT]);

        // IXON on, stop remapped to ^Y. That report stops output. Ctrl-S is
        // not the stop character, so it is a key. Alt is still only a prefix.
        let flow_tty = termios_tty(true, true, 0x03, 0x1c, 0x1a, 0x11, 0x19);
        let (names, signals, flow) = decode_tty("\u{1b}[121;5u", &flow_tty);
        assert_eq!(flow, vec![super::OutputFlow::Stop]);
        assert!(names.is_empty() && signals.is_empty());
        let (names, _, flow) = decode_tty("\u{1b}[115;5u\u{1b}[113;5u\u{1b}[113;7u", &flow_tty);
        assert_eq!(names, vec!["\u{13}"]);
        assert_eq!(
            flow,
            vec![super::OutputFlow::Start, super::OutputFlow::Start]
        );

        // The usual start and stop bytes, and a disabled stop.
        let usual = termios_tty(true, true, 0x03, 0x1c, 0x1a, 0x11, 0x13);
        let (names, signals, flow) = decode_tty("\u{1b}[115;5u\u{1b}[113;5u", &usual);
        assert!(names.is_empty() && signals.is_empty());
        assert_eq!(
            flow,
            vec![super::OutputFlow::Stop, super::OutputFlow::Start]
        );
        let stopped = termios_tty(true, true, 0x03, off, 0x1a, 0x11, off);
        let (names, signals, flow) = decode_tty("\u{1b}[115;5u\u{1b}[92;5u\u{1b}[99;5u", &stopped);
        assert!(flow.is_empty());
        assert_eq!(signals, vec![libc::SIGINT]);
        assert_eq!(names, vec!["\u{13}", "\u{1c}"]);

        // One byte set as both VSTOP and VINTR stops output and does not signal.
        let both = termios_tty(true, true, 0x03, 0x1c, 0x1a, 0x11, 0x03);
        let (names, signals, flow) = decode_tty("\u{1b}[99;5u", &both);
        assert!(names.is_empty() && signals.is_empty());
        assert_eq!(flow, vec![super::OutputFlow::Stop]);
    }

    /// Keypad numbers flag 1 sends are the legacy non-keypad names.
    #[test]
    fn keypad_reports_use_the_legacy_names() {
        let same = [
            (57414, "enter"),
            (57399, "0"),
            (57400, "1"),
            (57408, "9"),
            (57409, "."),
            (57410, "/"),
            (57411, "*"),
            (57412, "-"),
            (57413, "+"),
            (57415, "="),
            (57416, ","),
            (57417, "left"),
            (57418, "right"),
            (57419, "up"),
            (57420, "down"),
            (57421, "pgup"),
            (57422, "pgdn"),
            (57423, "home"),
            (57424, "end"),
        ];
        for (code, name) in same {
            assert_eq!(keys(&format!("\u{1b}[{code}u")), vec![name], "{code}");
        }
        // Shift and Ctrl leave the keypad character as it is.
        assert_eq!(keys("\u{1b}[57400;2u"), vec!["1"]);
        assert_eq!(keys("\u{1b}[57403;5u"), vec!["4"]);
        assert!(reported("\u{1b}[57403;5u").1.is_empty());
        assert_eq!(keys("\u{1b}[57404;3u"), vec!["5"]);
        assert_eq!(keys("\u{1b}[57419;5u"), vec!["up"]);
        // Insert, delete, begin and the media keys have no legacy name here.
        for code in [57425, 57426, 57427, 57428, 57358] {
            assert_eq!(
                keys(&format!("\u{1b}[{code}u")),
                Vec::<String>::new(),
                "{code}"
            );
        }
    }

    /// Alt+é is an ESC prefix in legacy and `CSI 233;3u` with flag 1.
    #[test]
    fn alt_plus_a_printable_non_ascii_key_matches_the_legacy_prefix() {
        let same = [
            ("é", "\u{1b}[233u", "é"),
            ("\u{1b}\u{e9}", "\u{1b}[233;3u", "é"),
            ("\u{1b}你", "\u{1b}[20320;3u", "你"),
        ];
        for (legacy, csi, name) in same {
            assert_eq!(keys(legacy), vec![name.to_string()], "legacy {legacy:?}");
            assert_eq!(keys(csi), vec![name.to_string()], "csi {csi:?}");
        }
    }

    fn reported(text: &str) -> (Vec<String>, Vec<libc::c_int>, Vec<super::OutputFlow>) {
        decode_tty(text, &standard_tty())
    }

    fn decode_tty(
        text: &str,
        tty: &super::LineDiscipline,
    ) -> (Vec<String>, Vec<libc::c_int>, Vec<super::OutputFlow>) {
        let mut buf = text.to_string();
        let mut held = false;
        let mut signals = Vec::new();
        let mut flow = Vec::new();
        let names = super::decode_reporting(&mut buf, &mut held, &mut signals, &mut flow, tty);
        (names, signals, flow)
    }

    /// The special characters a freshly opened terminal uses: ISIG and IXON
    /// on, intr ^C, quit ^\, susp ^Z, start ^Q, stop ^S.
    fn standard_tty() -> super::LineDiscipline {
        termios_tty(true, true, 0x03, 0x1c, 0x1a, 0x11, 0x13)
    }

    fn termios_tty(
        isig: bool,
        ixon: bool,
        intr: u8,
        quit: u8,
        susp: u8,
        start: u8,
        stop: u8,
    ) -> super::LineDiscipline {
        let mut ios: libc::termios = unsafe { std::mem::zeroed() };
        if isig {
            ios.c_lflag |= libc::ISIG;
        }
        if ixon {
            ios.c_iflag |= libc::IXON;
        }
        ios.c_cc[libc::VINTR] = intr;
        ios.c_cc[libc::VQUIT] = quit;
        ios.c_cc[libc::VSUSP] = susp;
        ios.c_cc[libc::VSTART] = start;
        ios.c_cc[libc::VSTOP] = stop;
        super::LineDiscipline::from_termios(&ios)
    }

    #[test]
    fn an_incomplete_sequence_stays_in_the_buffer() {
        // Half of Home arrives; nothing is emitted and the half is kept,
        // rather than being spent as "esc" and a bracket.
        let mut buf = "\x1b[1".to_string();
        let mut held = false;
        assert_eq!(decode(&mut buf, &mut held), Vec::<String>::new());
        assert_eq!(buf, "\x1b[1");
        buf.push('~');
        assert_eq!(decode(&mut buf, &mut held), vec!["home"]);
    }

    #[test]
    fn hints_wrap_rather_than_split() {
        let dim = rgb(1, 1, 1);
        let hints: Vec<Vec<(&str, String)>> = vec![
            vec![(dim.as_str(), "[a]lpha".into())],
            vec![(dim.as_str(), "[b]ravo".into())],
            vec![(dim.as_str(), "[c]harlie".into())],
        ];
        let lines = pack_hints(&hints, 20, "  ");
        assert!(lines.len() > 1);
        for line in &lines {
            let plain = strip(line);
            assert!(display_width(&plain) <= 20, "{:?} is too wide", plain);
            // A hint is never cut in half.
            assert!(!plain.ends_with("[c]har"));
        }

        let wide = vec![
            vec![(dim.as_str(), "[a]界".into())],
            vec![(dim.as_str(), "[b]🙂".into())],
        ];
        assert_eq!(pack_hints(&wide, 10, "  ").len(), 2);
    }

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                while let Some(n) = chars.next() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// A list that is there and empty said something; a list that is not
    /// there did not. The first version read both as "unset", so
    /// `"hosts": []` had latency pinging the two resolvers its config had
    /// just declined.
    #[test]
    fn an_empty_list_is_an_answer_and_a_missing_one_is_not() {
        let fallback = ["1.1.1.1", "8.8.8.8"];
        let said_none = serde_json::json!({ "hosts": [] });
        assert!(
            cfg_strings(&said_none, "hosts", &fallback).is_empty(),
            "an empty list is the answer, not the absence of one"
        );
        let silent = serde_json::json!({ "window": 600 });
        assert_eq!(
            cfg_strings(&silent, "hosts", &fallback),
            vec!["1.1.1.1".to_string(), "8.8.8.8".to_string()],
            "nobody said, so the default is a kindness"
        );
        // Not a list at all is not an answer either.
        let wrong = serde_json::json!({ "hosts": "1.1.1.1" });
        assert_eq!(cfg_strings(&wrong, "hosts", &fallback).len(), 2);
        let given = serde_json::json!({ "hosts": ["a.example", "b.example"] });
        assert_eq!(
            cfg_strings(&given, "hosts", &fallback),
            vec!["a.example".to_string(), "b.example".to_string()]
        );
    }

    #[test]
    fn a_broken_refresh_does_not_reach_from_secs_f64() {
        // Duration::from_secs_f64 panics on anything that is not finite
        // and positive. A config of -1, or `nan` from a mistyped `-n`,
        // used to take the poller down after the first read.
        assert_eq!(poll_secs(-1.0, 120.0), 120.0);
        assert_eq!(poll_secs(f64::NAN, 30.0), 30.0);
        assert_eq!(poll_secs(f64::INFINITY, 4.0), 4.0);
        assert_eq!(poll_secs(0.0, 2.0), 2.0);
        assert_eq!(poll_secs(15.0, 120.0), 15.0);
        // A broken fallback still has to be a duration.
        assert_eq!(poll_secs(-1.0, f64::NAN), 1.0);
    }

    #[test]
    fn every_exit_writes_the_same_complete_restore_sequence() {
        // This exact &'static str is what the signal handler writes with
        // write(2), without allocation or a lock; normal and panic restores
        // send the same constant through the ordinary output path. Mouse-off
        // leads because reporting outlives the process, and 1049 leave is last
        // so no later write lands on the shell's restored screen.
        assert_eq!(
            SCREEN_RESTORE,
            concat!(
                "\x1b[?1006l", "\x1b[?1000l", "\x1b[?2031l", "\x1b[?2026l",
                "\x1b[?25h", "\x1b[0m", "\x1b[2J", "\x1b[H", "\x1b[?1049l"
            )
        );
        assert!(SCREEN_RESTORE.starts_with(MOUSE_OFF), "mouse-off must lead");
        assert!(SCREEN_RESTORE.ends_with("\x1b[?1049l"), "leaving the alternate screen must be last");
        assert_eq!(ALT_SCREEN_ENTER, "\x1b[?1049h");
    }

    /// The status names that a request was refused; only the body names
    /// what to do about it.
    #[test]
    fn a_refused_post_carries_what_the_api_said() {
        let said = refused(401, "{\"message\":\"Bad credentials\"}");
        assert!(said.contains("401"), "{:?}", said);
        assert!(said.contains("Bad credentials"), "{:?}", said);
        // A body over several lines still arrives as one row.
        let wrapped = refused(403, "{\n  \"message\": \"Resource not accessible\"\n}");
        assert!(!wrapped.contains('\n'), "{:?}", wrapped);
        assert!(wrapped.contains("Resource not accessible"), "{:?}", wrapped);
        // An error page cannot spend the whole pane.
        let long = refused(502, &"x".repeat(4000));
        assert!(long.chars().count() < 240, "{} characters", long.chars().count());
        // And a server that says nothing still says which refusal it was.
        assert_eq!(refused(500, "   \n"), "HTTP 500");
    }

    /// stderr is where a command says why it refused. It was sent to
    /// /dev/null, so `run` and `ports`'s `refusal` - both of which read it -
    /// had nothing to read, and a permission or login failure arrived as an
    /// exit status.
    ///
    /// `/bin/sh` by absolute path, not `sh`. A release build failed on a
    /// macOS runner with `sh: No such file or directory` - the shell was
    /// there, the PATH the job inherited was not what it should have been.
    /// The behaviour under test has nothing to do with PATH lookup, and a
    /// test that can fail for a reason it is not testing blocks releases
    /// and teaches people to re-run until it is green. `/bin/sh` is
    /// guaranteed on both platforms this ships to.
    #[test]
    fn a_command_that_failed_hands_back_what_it_complained() {
        const SH: &str = "/bin/sh";
        let out = run_full(&[SH, "-c", "echo 'needs an operator' >&2; exit 3"], 5)
            .expect("sh ran");
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("needs an operator"),
            "stderr was {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let why = run(&[SH, "-c", "echo 'needs an operator' >&2; exit 3"], 5)
            .expect_err("exit 3 is an error");
        assert!(why.contains("needs an operator"), "{:?}", why);
        // Capturing stderr must not cost stdout on the way past.
        assert_eq!(run(&[SH, "-c", "echo fine"], 5).unwrap().trim(), "fine");
    }

    /// The bug this helper exists to not have.
    ///
    /// Writing stdin and reading stdout from one thread wedges as soon as
    /// the child's answer outgrows a pipe buffer - the child stops to have
    /// its output read, the writer stops to have its input taken, and
    /// neither moves again. A pipe buffer is 64KB on Linux and smaller on
    /// macOS, so the payload here is deliberately past both. `cat` is the
    /// smallest child that answers with exactly what it was given, and it
    /// needs no shell to do it.
    #[test]
    fn a_large_answer_does_not_wedge_against_a_large_request() {
        const CAT: &str = "/bin/cat";
        let big = "x".repeat(200_000);
        let out = run_input(&[CAT], &big, 20).expect("cat answered");
        assert_eq!(out.len(), big.len(), "cat gave back {} bytes", out.len());
        assert_eq!(out, big);
    }

    #[test]
    fn input_reaches_the_child_and_stdin_is_closed_after_it() {
        const SH: &str = "/bin/sh";
        // `wc -l` answers only at end of file, so a non-zero count is also
        // proof that stdin was closed rather than merely written to.
        let out = run_input(&[SH, "-c", "wc -l"], "one\ntwo\nthree\n", 5).expect("wc ran");
        assert_eq!(out.trim(), "3");
        // The same failure contract as `run`: what it complained, not empty.
        let why = run_input(&[SH, "-c", "echo 'no such method' >&2; exit 1"], "{}\n", 5)
            .expect_err("exit 1 is an error");
        assert!(why.contains("no such method"), "{:?}", why);
    }

    #[test]
    fn a_child_that_never_answers_is_given_up_on() {
        const SH: &str = "/bin/sh";
        let began = std::time::Instant::now();
        // Another test temporarily replaces PATH. This fixture must still
        // sleep, and exec keeps the timed-out process itself as the sleeper.
        let why = run_input(&[SH, "-c", "exec /bin/sleep 30"], "ignored\n", 1)
            .expect_err("a sleeping child is a timeout");
        assert!(why.contains("did not answer in 1s"), "{:?}", why);
        // And it actually gave up rather than waiting the full thirty.
        assert!(began.elapsed().as_secs() < 10, "took {:?}", began.elapsed());
    }

    /// The timeout must cover the write, not just the wait after it.
    ///
    /// A pipe buffer is 64KB on Linux and smaller on macOS. A child that
    /// never reads (`sleep`) leaves that buffer full, and `write_all` of a
    /// payload past both sizes blocks until someone kills the child. If
    /// that write ran on this thread, `recv_timeout` would never be
    /// entered and the helper would hang for as long as the child lived.
    #[test]
    fn a_child_that_never_reads_is_given_up_on() {
        const SH: &str = "/bin/sh";
        let big = "x".repeat(200_000);
        let began = std::time::Instant::now();
        let why = run_input(&[SH, "-c", "exec /bin/sleep 30"], &big, 1)
            .expect_err("a child that never reads is a timeout");
        assert!(why.contains("did not answer in 1s"), "{:?}", why);
        assert!(began.elapsed().as_secs() < 10, "took {:?}", began.elapsed());
    }

    /// The text a line draws, escapes removed.
    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn tab(title: &str) -> Tab {
        Tab { title: title.into(), marker: None, badge: None }
    }

    #[test]
    fn the_open_tab_is_bracketed_and_both_forms_share_a_width() {
        let tabs = || vec![tab("A"), tab("B"), tab("C")];
        let (lines, _) = tab_strip(1, &tabs(), 40, "", "", "");
        let text = plain(&lines.join("\n"));
        assert!(text.contains("[B]"), "{text}");
        assert!(text.contains(" A "), "{text}");
        assert!(text.contains(" C "), "{text}");
        // The bracketed and the spaced form are the same two columns
        // wider than the title, so switching which is open moves nothing.
        let wide: Vec<usize> = (0..3)
            .map(|active| display_width(&plain(&tab_strip(active, &tabs(), 40, "", "", "").0[0])))
            .collect();
        assert!(wide.iter().all(|&n| n == wide[0]), "{wide:?}");
    }

    #[test]
    fn tabs_wrap_whole_and_placements_follow_the_line() {
        // From 11 up a tab (its 8 columns, marker, gap) fits whole; below
        // it `seg` clips, which is the documented end of a too-wide tab.
        let tabs = || (0..6).map(|_| tab("REGION")).collect::<Vec<_>>();
        for w in 11..=40 {
            let (lines, placed) = tab_strip(0, &tabs(), w, "", "", "");
            let text: Vec<String> = lines.iter().map(|l| plain(l)).collect();
            for line in &text {
                assert!(display_width(line) <= w - 1, "w {w}: {line:?}");
            }
            // Every title lands whole on one line - a split one would sit
            // cut at a line's end.
            assert_eq!(text.concat().matches("REGION").count(), 6, "w {w}: {text:?}");
            for &(row, col, i) in &placed {
                let want = if i == 0 { "[REGION]" } else { " REGION " };
                let on: String = text[row].chars().skip(col).take(1).collect();
                assert!(want.contains(on.as_str()), "w {w} col {col}: {on:?} in {text:?}");
            }
        }
    }

    #[test]
    fn a_marker_is_never_clipped() {
        let tabs = || {
            (0..4)
                .map(|_| Tab {
                    title: "REGION".into(),
                    marker: Some((String::new(), "·")),
                    badge: None,
                })
                .collect::<Vec<_>>()
        };
        for w in 11..=40 {
            let (lines, placed) = tab_strip(0, &tabs(), w, "", "", "");
            let text: Vec<String> = lines.iter().map(|l| plain(l)).collect();
            // Every marker a line holds is drawn on it; a clipped one
            // would leave the count short.
            for (row, line) in text.iter().enumerate() {
                let mut tabs_here: Vec<usize> = placed
                    .iter()
                    .filter(|&&(r, _, _)| r == row)
                    .map(|&(_, _, i)| i)
                    .collect();
                tabs_here.dedup();
                assert_eq!(line.matches('·').count(), tabs_here.len(), "w {w}: {text:?}");
            }
        }
    }

    #[test]
    fn a_badge_shows_only_when_given() {
        let tabs = vec![
            Tab { title: "US".into(), marker: Some((String::new(), "·")), badge: Some("2".into()) },
            tab("GB"),
        ];
        let (lines, _) = tab_strip(0, &tabs, 40, "", "", "");
        let text = plain(&lines.join("\n"));
        // The badge sits right after the marker cell.
        assert!(text.contains("·2"), "{text}");
        assert!(!text.contains(" GB 2"), "{text}");
        let (lines, _) = tab_strip(
            0,
            &[Tab { title: "US".into(), marker: Some((String::new(), "·")), badge: None }],
            40,
            "",
            "",
            "",
        );
        assert!(!plain(&lines.join("\n")).contains('2'));
    }

    #[test]
    fn a_badge_that_does_not_fit_is_left_off() {
        // Width 8, room 7. `[US]` plus the marker and the gap fill the line,
        // so `100` would be clipped to `1`.
        let tabs = [Tab {
            title: "US".into(),
            marker: Some((String::new(), "·")),
            badge: Some("100".into()),
        }];
        let (lines, _) = tab_strip(0, &tabs, 8, "", "", "");
        let text = plain(&lines.join("\n"));
        assert!(text.contains("[US]"), "{text}");
        assert!(text.contains('·'), "{text}");
        assert!(!text.contains('1'), "{text}");
        assert!(!text.contains("100"), "{text}");
    }

    #[test]
    fn a_badge_that_fits_without_the_trailing_gap_is_shown() {
        // Width 8, room 7. ` [US]·1` fills the line; the gap after the count
        // does not, and clipping that gap leaves the count whole.
        let tabs = [Tab {
            title: "US".into(),
            marker: Some((String::new(), "·")),
            badge: Some("1".into()),
        }];
        let (lines, _) = tab_strip(0, &tabs, 8, "", "", "");
        let text = plain(&lines[0]);
        assert_eq!(text, " [US]·1", "{text}");
    }

    #[test]
    fn step_tab_wraps_at_every_count() {
        for count in 1..=6 {
            assert_eq!(step_tab(0, -1, count), count - 1, "left from the first of {count}");
            assert_eq!(step_tab(count as i64 - 1, 1, count), 0, "right from the last of {count}");
        }
        assert_eq!(step_tab(0, -1, 0), 0);
    }
}
