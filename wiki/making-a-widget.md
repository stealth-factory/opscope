# Making a widget

[← wiki](README.md)

How to add a widget to opscope. Nearly every rule here exists because
something shipped broken, and most are enforced by `widgets/tests/check.rs`.

## Before anything: does it have a real source?

**Every number on screen is real.** That is the founding rule and the one
worth defending. Widgets that could not be wired to a true source were deleted
rather than faked; `matrix` is the sole exception and computes nothing on
purpose.

The rule is about where a number comes from, not about stillness. A figure may
animate from one reading to the next as long as it comes to rest on the real
reading. What is ruled out is a resting value nobody measured: a guess filling
a gap, a trend drawn past the last sample, or motion when the source reported
no change. `AGENTS.md` has the full wording.

So the first question is not "what would look good" but "what tells the truth
here, and can this binary reach it?" If the answer is a plausible-looking
simulation, stop.

Second question: **is it already filed?** The
[Linear project](https://linear.app/stealth-company/project/opscope-e829b47d84b8/issues)
tracks planned widgets and decisions already made.

## What ships must carry what it needs

Third-party crates are fine. A dependency the user must install separately
before the widget runs is not. The build absorbs them — `rusqlite` is taken
with `bundled` so SQLite compiles in, and `ldd` on a release binary shows only
libc, libm and libgcc. **A crate that wants a system library at run time is the
one kind that cannot come in.**

External *tools* are different and allowed. A widget needing `curl`, `ss`,
`ping`, `tailscale` or `herdr` declares it in its owned `dependencies.json`.
Required tools stop on the shared dependency screen; recommended tools appear
in `opscope doctor` without blocking the widget. Package names and distro
detection live in `opscope-core`, so a widget never hardcodes `apt` on a
machine that may use `dnf`, `pacman`, or `apk`.

## One folder owns the widget

```text
widgets/src/widgets/<name>/
├── main.rs         Rust entry point, UI, and local tests
├── parse.rs        platform-independent parsers and their tests (when the widget parses source text)
├── linux.rs        Linux acquisition only (when sources differ by OS)
├── macos.rs        macOS acquisition only (when sources differ by OS)
├── help.txt        `--help` summary and controls
├── README.md       data provenance, preview, keys, and configuration
├── CONFIGURE.md    plain guidance for an AI helping a user configure it
├── dependencies.json  required and recommended external tools
└── settings.json   defaults, field order, and field help (when configurable)
```

Private Rust modules stay in the same folder; `agent-usage` is the largest
example. `every_widget_owns_its_complete_folder` enforces the five required
files.

The public `opscope` binary is different. Its source is
`widgets/src/launcher/`: it launches widgets and embeds their help and README
previews, but is not counted or packaged as a widget. It has no settings and
no `,` screen — it owned one shared key, `terminal.mouse`, and that was
retired, so every setting in the tree now belongs to the widget that reads
it.

## Platforms: `cfg` decides where bytes come from

Keep the parser visible to every build. The platform split has three tiers:

1. **Parsers are always compiled and always tested.** Put pure functions from
   text or bytes to values in `parse.rs`, name them `parse_*`, and take the
   input as `&str`. Never put a parser, its module, or its tests behind
   `cfg(target_os)`: the macOS CI build would otherwise never compile a Linux
   parser or its tests, so broken Linux code could sit behind a green build.
2. **Use `cfg(target_os)` for acquisition only.** Opening `/proc`, spawning a
   platform command, or calling a platform C API belongs in `linux.rs` or
   `macos.rs`. Select those files as one `host` module from `main.rs`:

   ```rust
   #[cfg(target_os = "linux")]
   #[path = "linux.rs"]
   mod host;
   #[cfg(target_os = "macos")]
   #[path = "macos.rs"]
   mod host;
   ```

   Both acquisition modules feed the same platform-independent state and
   drawing code. Keep shared wording and behaviour in `opscope-core` rather
   than duplicating it between hosts.
3. **Detect differences within an OS at run time.** Whether a tool is on
   `PATH`, whether `ping` accepts a flag, and whether a kernel exposes a
   feature cannot be decided by the build target. Probe them when the widget
   runs and either use the result or explain what is unavailable.

If an OS has no truthful source, do not draw an empty table. Return
`tc::unsupported()`, whose reason is `does not run on {os}`, and render it with
`tc::cannot_start_because()`. That makes an unsupported widget visibly
different from a supported source returning no rows. A source that exists
on this OS but failed to open is still an error, not `unsupported()`.

A widget that needs a process list, or any of `/proc/<pid>/stat`, `io`,
`cgroup`, `cmdline` or `fd`, takes it from `tc::procfs` before it opens
`/proc` itself.

`ports` is the worked example: its package contains `parse.rs`, `linux.rs`,
and `macos.rs`. Linux reads `/proc/net/tcp` and `/proc/net/tcp6`; macOS runs
`lsof` (and `ps` / `nettop` for the rest). Both hosts pass that text to
parsers that compile and run their tests on every target. Copy that shape into
the widget's own folder rather than creating a shared platform crate. The
reasoning behind this boundary is recorded in
[OPS-65](https://linear.app/stealth-company/issue/OPS-65/decide-how-platform-specific-code-is-split-and-compiled-in).
This contributor-facing platform contract was added under
[OPS-71](https://linear.app/stealth-company/issue/OPS-71/document-linuxmacos-splits-in-the-widget-creation-wiki).

Two repository checks defend the boundary:

- `parsers_and_their_tests_are_not_gated_by_target_os` rejects platform-gated
  `parse_*` functions and tests.
- `a_proc_reader_has_a_macos_path_or_says_why` rejects a `/proc` reader with
  no `macos.rs`, no `unsupported()` call, and no row on `LINUX_ONLY_UNTIL`.
  Passing is not proof of a reachable unsupported screen: the check looks
  for those three shapes, and an allowlisted widget is still waiting on a
  macOS path.

## Adding one: the complete path

Follow these steps from the repository root. The examples use
`example-widget`; replace it consistently.

### 1. Choose the name and source

Confirm the widget and its decisions are already represented in the
[Linear project](https://linear.app/stealth-company/project/opscope-e829b47d84b8/issues).
Choose a lowercase hyphenated name that does not shadow a normal shell command.
Write down the real source for every figure before drawing it.

### 2. Create the owned folder

Create `widgets/src/widgets/example-widget/` with all five required files:

- `main.rs` — acquisition, state, drawing, input, and local unit tests;
- `help.txt` — the launcher's summary and explanation, plus CLI usage and keys;
- `README.md` — the maintained preview, provenance, controls, and settings;
- `CONFIGURE.md` — safe, plain-Markdown guidance for a person or AI assistant;
- `dependencies.json` — required and recommended external commands, even when
  both lists are empty.

Add `settings.json` only when the widget is configurable. Add `parse.rs`,
`linux.rs`, and `macos.rs` when the platform section above calls for them.
`every_widget_owns_its_complete_folder` checks the five required files, the
Cargo path, the embedded configuration guide, and the settings shape.

In `main.rs`, every widget must expose its two embedded help documents before
starting the terminal:

```rust
use opscope_core as tc;

fn main() {
    tc::maybe_widget_help(
        include_str!("help.txt"),
        include_str!("CONFIGURE.md"),
        false, // true when this widget has settings
    );
    if !tc::dependencies_available(
        "example-widget",
        include_str!("dependencies.json"),
        None, // Some(SETTINGS) when this widget has settings
    ) {
        return;
    }

    tc::setup();
    // Acquire, draw, and answer keys here.
    tc::restore_screen();
}
```

Use `matrix` as the smallest non-configurable example and `ports` as the
worked configurable, platform-split example. A real poller also needs the
failure handling described under [Polling without lying](#polling-without-lying).

Declare external commands in two tiers, with npm-style version ranges:

```json
{
  "required": {
    "curl": {
      "version": ">=8",
      "why": "Every figure comes from the service API over HTTPS."
    },
    "ss": {
      "version": "*",
      "platforms": ["linux"]
    }
  },
  "recommended": {
    "herdr": {
      "version": "^1.2",
      "why": "Herdr can show a desktop notification when work finishes."
    }
  }
}
```

`required` means the widget cannot tell the truth without the command and the
shared warning screen holds until the user reads it. `recommended` means only
that a feature is absent; it never blocks launch. The optional `why` text is
shown on the warning screen and in `opscope doctor`, so write it for the user,
not as an implementation comment. Omit it when the command name is enough.

`"*"` checks presence only. Other ranges use familiar semver comparison,
caret, tilde, and wildcard syntax. Version commands and parsers belong to the
shared tool catalogue; a declaration with a range is rejected until core knows
how that tool reports its version. `platforms` may contain `linux`, `macos`, or
`any`; omitting it means both supported platforms.

Do not call a package manager or `sudo`. Core reads `os-release`, aggregates
package names, and prints a command for the user to review and run. Unknown
Linux families get the missing command names rather than a guessed installer.

### 3. Give the launcher parseable help and a preview

`help.txt` has a maintained shape because the launcher parses it:

```text
One-line summary shown on the launcher row.

One introductory paragraph explaining why the widget exists. The launcher
uses this paragraph as its aside, up to the next blank or indented line.

    example-widget [-n SECONDS]

Keys: up/down select, q quits.
```

Line one and the introductory paragraph must both be non-empty. Put the
indented usage synopsis after that paragraph; do not let `Keys:` enter the
introductory paragraph. The binary returns this whole file for `--help`, and
`every_key_the_help_text_names_is_answered` checks the key phrases it can
recognise against `main.rs`. The sample above is the non-configurable set;
a configurable widget also names comma here (`ports/help.txt` is the shape).
Do not advertise `,` unless the widget actually opens the shared settings
screen.

In `README.md`, make the **first fenced block** a static picture of the widget.
Its first line must begin with `╺━`; an earlier shell or JSON fence makes the
launcher see that instead and reject the page. This is the copyable shape:

````markdown
# `example-widget`

[← all widgets](../../../../docs/README.md)

What this widget answers in one sentence.

```text
╺━ EXAMPLE WIDGET ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━╸
 real-looking layout, clearly maintained as an example
 [q]uit
```
````

The launcher embeds that first preview without starting the data source.
`a_sample_is_a_picture_of_the_widget` checks the `╺━` opening for every
registry entry. Document every footer key in the README; the repository checks
both that a hinted key is handled and that the README names it.

`CONFIGURE.md` must identify the real sources, safe inspection steps, the
owned settings section (or explicitly say there is none), secrets and other
facts that must be asked rather than guessed, and how to verify an honest
answer. It is documentation, not executable authority.

### 4. Choose the settings path

For a **non-configurable** widget, omit `settings.json`, pass `false` to
`maybe_widget_help`, define no `SettingsSpec`, and do not call `run_settings`.
Its README and `CONFIGURE.md` should explicitly say that it has no settings.
`matrix` is the worked example.

For a **configurable** widget, add `settings.json`, pass `true` to
`maybe_widget_help`, and declare the shared screen in `main.rs`:

```rust
const SETTINGS: tc::SettingsSpec = tc::SettingsSpec {
    widget: "example-widget",
    section: "example_widget",
    legacy_section: None,
    schema: include_str!("settings.json"),
    catalogues: &[],
    discover: &[],
};
```

The section is the widget name with `-` changed to `_`; it must also be the
section passed to `load_config()`. `legacy_section` is only for a real renamed
section that existing users may still have—otherwise use `None`. In the normal
navigation match, the literal comma opens core's screen:

```rust
"," => {
    tc::run_settings(&mut keyboard, SETTINGS);
    continue;
}
```

Document the settings key as literal `` `,` `` in `README.md`, mention it in
`help.txt`, and let core draw the screen. A widget must not implement its own
settings UI.

Every non-metadata field in `settings.json` is a real default and needs
field-specific help. The preferred key is `_<field>_comment`; the checker also
accepts the older `_comment_<field>` and `_<field>` forms. `_comment` describes
the whole widget and does not replace per-field help. Put validation-only
rules under the top-level `_schema`, beside the defaults:

```json
{
  "_comment": "What the widget reads and reports.",
  "_schema": {
    "hosts": { "items": "string" },
    "refresh": { "minimum": 1 }
  },
  "_hosts_comment": "Hosts to measure.",
  "hosts": [],
  "_refresh_comment": "Seconds between samples.",
  "refresh": 4.0
}
```

A help text longer than a sentence or two is read as a shape rather than as
one paragraph: each line is wrapped on its own, a blank line stays a gap, and
a `1. ` or `- ` item's wrapped lines hang under its text rather than under its
number. Write a procedure as numbered steps, one step per line, and give a
separate concern (precedence between fields, storage and file permissions, a
caveat) a paragraph of its own. The two Google widgets' `credentials` help is
the worked example, and a text written as one line still reads exactly as it
did before.

Every array must declare `items` (or a picker), including one that already
ships a non-empty default. The settings screen can infer a list editor from
that default, but `every_array_declares_what_it_holds` still requires the
declaration so emptying that default later cannot steal the editor. `_schema`
never appears in `config.example.json`.

`"secret": true` on a field marks a credential. `token`, a name ending in
`_token`, `api_key`, and a name ending in `_api_key` are secret either way.
A key ending in `_env` names a variable and stays visible. A cookie or a
session is marked in this file; core does not keep a list of field names.

A widget that reads a **Google API** signs in through core's `google`
helper rather than its own: `credentials` for the JSON key itself, or
`credentials_file` for a path to it, the scope constants, and one shared
wording for a missing credential and for Google's refusals.
[Building a widget on Google APIs](../docs/google-widgets.md) has the
fields to declare, the calls, and how to test without key material.

Repository checks also require every declared field to be read, every read
field to be declared, code fallbacks to match the declared defaults, token
environment names to match, and dynamic catalogues to name real fields.

### 5. Register and index it

Add one `[[bin]]` to `widgets/Cargo.toml`:

```toml
[[bin]]
name = "example-widget"
path = "src/widgets/example-widget/main.rs"
```

Then add `widget!("example-widget")` to `WIDGETS` in
`widgets/src/launcher/main.rs` **in alphabetical order**. Cargo defines what
ships; `every_binary_is_on_the_menu` and
`every_widget_is_on_the_launcher_menu` enforce that every non-launcher binary
is registered as a widget, while `the_list_is_in_a_settled_order`
enforces the alphabetical launcher order.

#### Other names it answers to: aliases

A widget that is renamed, or that replaces other widgets, keeps the old names
working by declaring them as aliases where it is registered:

```rust
widget!("mux-activity", aliases: ["rex-panes", "herdr-panes", "luvus-panes"]),
widget!("vercel-deployments", aliases: ["deployments"]),
```

`opscope herdr-panes` then starts `mux-activity`, with every argument passed
through, exactly as `opscope mux-activity` would. A widget with no old names
takes no `aliases` at all: `widget!("example-widget")`.

- **Core resolves them, and only core.** `tc::resolve_widget(name, widgets)`
  turns a typed name into a widget - its own name first, then any alias, with
  or without the old `.py` - and the launcher calls nothing else to do it.
  Anything that later needs to answer "which widget does this name mean"
  calls the same function rather than matching names itself.
- **An alias is a name, not a mode.** It starts the widget exactly as its own
  name would. Do not make a widget read which name it was started by: a
  behaviour worth having belongs on a flag the new name can use too. The
  three old pane widgets alias `mux-activity`, which then finds its
  multiplexer from the pane like any other start; `--mux` is how to choose.
- **Collisions fail the build.** `tc::alias_problems` refuses an alias that
  is another widget's name (it would hide that widget), one claimed by two
  widgets, and one that is not lowercase words joined by hyphens.
  `no_alias_hides_a_widget_or_is_claimed_twice` in the launcher's tests runs
  it over `WIDGETS`.
- **Nothing to install.** Only `opscope` is on the PATH in every package -
  npm, Homebrew and Debian put the widget binaries beside it - so an alias
  lives entirely in the launcher. There is no `[[bin]]`, folder or symlink
  for one, and the widget and binary counts do not change.
- **Config moves with the widget, not the alias.** An alias does not make
  the old config section readable. A widget that replaced others reads their
  old sections itself and raises a notice asking for the rename;
  `mux-activity` reads `rex_panes`, `herdr_panes` and `luvus_panes` that way.

When renaming a widget: rename its folder, `[[bin]]`, `widget!` stem, settings
`section` and docs, then add the old name to `aliases`. Keep the alias for as
long as anyone might still type the old name; removing one is a breaking
change and goes in the release notes.

Nothing to bump. `npm/test.js` (`the packer takes every [[bin]], including
opscope`) counts the folders under `widgets/src/widgets` and expects one
`[[bin]]` for each, plus `opscope`. That is still a gate rather than a
reading of the manifest, because the folders are a *different* source from
the manifest the packer itself reads: a widget folder with no `[[bin]]`, or
a `[[bin]]` with no folder, fails and is named. `cargo test` runs it
whenever Node is on PATH, and CI always does.

The sentences that say how many widgets or binaries there are get checked
too, by `every_stated_count_of_widgets_or_binaries_is_the_real_one` in
`check.rs`. It reads the files that make a present-tense claim — this one
among them — with the whitespace flattened first, because those sentences
wrap and a line-by-line reader sees neither half. It matches both the
spelled count and the digits, and fails if the live inventory is past
what it can spell. It deliberately does not read `CHANGELOG.md`,
`check.rs`'s own header or `core/src/settings.rs`, each of which
truthfully describes a past with fewer widgets in it.

Add the widget to the root `README.md` table and to `docs/README.md`. The
repository checks both indexes. Do not add a second copy of the summary or
preview to the launcher: it embeds `help.txt` and `README.md` from the owned
folder. [The launcher documentation](../widgets/src/launcher/README.md)
explains that boundary.

### 6. Implement input, scrolling, and honest failure

Footer hints, README controls, `help.txt`, and key match arms must agree. The
wheel moves the full-widget viewport without changing selection or focus;
`ctrl-y` and `ctrl-e` expose the same movement from the keyboard. Every new
widget handles `wheel-up` and `wheel-down` unless it genuinely has no
scrollable body. That exception requires an explicit, reviewable entry and
reason in `NO_SCROLL` in `widgets/tests/check.rs`; `matrix` is the only current
exception.

Detect external tools at run time with `tc::missing()`. Use the shared
`tc::cannot_start()` / `tc::cannot_start_with_settings()` helpers when a
required tool is absent, `tc::missing_config()` for a configurable input that
is absent, and `tc::cannot_start_because()` with `tc::unsupported()` when the
kernel has no truthful source. Do not copy a one-off failure screen or turn a
failed command into an empty result.

**A warning that explains a missing or partial number stays in the body**,
beside the number. Anything else - an old section name still being read, a
fallback the reader would not guess - is a notice, not a row and not a
clause glued onto the fetch error. Raise it by a stable id, from whichever
thread finds out - that is all a widget does:

```rust
tc::notices::when(on_legacy_section(), || {                 // any thread, every pass
    tc::notices::Notice::info("legacy-config-section", "config: reading the old section")
});
```

Core shows it, in every binary, with nothing wired: `maybe_widget_help`
starts the channel under the binary's name, the `[!]` counter is stamped on
the top row before the version, the 60 s banner goes on the rows under your
frame, and `Keyboard::poll` opens the screen on `!` and on a click on the
counter. The banner's rows come out of the height `tc::size()` returns, so
call it once a frame and hand `draw` the same height: your frame is laid out
exactly as on a pane that much shorter, and the footer you register with
`footer_at` stays where you drew it.

The one thing a widget does say is when a text field has the keyboard - a
filter box, a `/` search, a line editor - so a `!` typed there is text:

```rust
if typing {
    keyboard.typing();                                      // every pass, before poll
}
let mut keys = keyboard.poll();
```

`poll` reads a `!` only once you have acted on every key before it, so
`/a!b` arriving in one read still lands `a!b` in the filter.

If a section is built from the rows left over rather than scrolled, say how
tall the frame's content is with `tc::needs_rows(n)` after `size()`, and the
banner gives way rather than take those rows. A scrolling body needs nothing.

Core raises two kinds for you: `config.json` readable by others, at start
and from `load_config()`, and each missing *recommended* tool, from
`dependencies_available()`. `a_widget_never_wires_notices_itself` fails a
widget that calls `notices::start`, `run`, `hint` or `banner_rows` itself.

### 7. Generate configuration and run the gates

If settings changed, regenerate the checked-in example with the focused test:

```sh
UPDATE_CONFIG_EXAMPLE=1 cargo test -p opscope-widgets --test check \
  generated_config_example_matches_widget_settings
```

`config.example.json` generation is Rust code in `widgets/tests/check.rs`.
There is no `tools/config-example.py`, and **Python 3 is not a build or test
dependency**; the old subprocess was removed because it could fail for a
reason the test was not meant to test.

Run the new binary's focused tests while iterating, then the complete gate:

```sh
cargo test -p opscope-widgets --bin example-widget
cargo test
cargo build --workspace --bins
```

`cargo test` compiles every parser on the current target, runs widget and core
unit tests, runs the source-contract checks below, and runs the npm packaging
tests. CI repeats it on Linux and macOS. `cargo build --workspace --bins`
separately proves all twenty-two executable targets build as binaries.

#### Test a sequence of interactions

Add a test to [headless.rs](../widgets/tests/headless.rs) and run
`cargo test -p opscope-widgets --test headless`. The shared
[Pane](../widgets/tests/support/pane.rs) starts the built binary on a text
pseudo-terminal with a temporary home, analytics off and an empty search
path. Choose a case that works offline without external tools.

```rust
let mut pane = Pane::start(env!("CARGO_BIN_EXE_months"), 100, 24);
pane.wait_for("shortcut", |s| s.contents().contains("[ctrl-k]cmds"));
pane.press("ctrl-k");
pane.wait_for("palette", |s| s.contents().contains("type to filter"));
pane.type_text("q!test");
let screen = pane.wait_for("empty list", |s| s.contents().contains("nothing matches"));
assert!(screen.contents().contains("q!test"));
```

Wait for a visible change after sending input. A fixed sleep can miss a
slow frame on CI. `wait_for` applies incoming output to the same grid
and returns it once the check passes. On timeout it prints the grid.
`resize(cols, rows)` changes the terminal and grid together. For
`screen.cell(row, col)`, `pane.click(row, col)` and
`pane.wheel(row, col, Wheel::Down)`, count from zero at the top left.

Check the screen the reader sees after each step. Core rewrites only changed
rows, so a search through the output stream can find an old title even
after it disappeared. On a short pane, move the selection, scroll it out of
view and back, then check which row is highlighted. Resize the pane and
click a different row at its new position. That checks the handoff from
layout to input that a unit test of either helper alone can miss.

### 8. Smoke-test the built widget

Commands in the repository must use the build-tree launcher; a fresh checkout
does not have `opscope` on `PATH`:

```sh
./target/debug/opscope example-widget
./target/debug/example-widget --help
./target/debug/example-widget --configure-help
```

Manually verify the real source and its honest empty/error states, narrow and
wide resize, a pane short enough to scroll, wheel versus selection behaviour,
every documented key, and the shared settings screen where present. Restart
the process after editing—the running binary still holds the old code.

Measure terminal output across `text`, `kitty`, and `herdr` modes against the
data budget with [`measure-data-usage`](../.agents/skills/measure-data-usage/SKILL.md):

```sh
python3 -I scripts/measure-output.py ./target/debug/example-widget --seconds 60
```

A steady screen stays within a few KB/s and uploads no Kitty images unless its
plotted data changed. Add `--steady` for meter, bar, or table views that must
upload zero images at rest; omit `--steady` for live-updating pixel charts
whose data changes during the window, since any upload fails `--steady`. Python
3 is a tool for this manual smoke test only, never a build or `cargo test`
dependency ([step 7](#7-generate-configuration-and-run-the-gates)).

### 9. Hand it off

Keep the pull request to this one logical widget, use a Conventional Commit
title, and include the focused, full-suite, and manual evidence. The release
and npm publication path is separate from PR merge; it is documented in
[Releasing](../docs/releasing.md).

### What catches a missed step, and what does not

| step | caught by |
|---|---|
| `[[bin]]` name and folder path | `every_widget_owns_its_complete_folder`, then the compiler |
| the four folder files and embedded guide | `every_widget_owns_its_complete_folder` |
| `README.md` row | `every_widget_has_a_readme_row` |
| `docs/README.md` row | `every_documented_widget_is_in_the_docs_index` |
| `config.example.json` | `generated_config_example_matches_widget_settings` |
| the launcher registry entry | `every_widget_is_on_the_launcher_menu` in `widgets/tests/check.rs`, and `every_binary_is_on_the_menu` in `widgets/src/launcher/main.rs` |
| npm packer `[[bin]]` count | `the packer takes every [[bin]]` in `npm/test.js` |
| alphabetical launcher order | `the_list_is_in_a_settled_order` in `widgets/src/launcher/main.rs` |
| first README preview | `a_sample_is_a_picture_of_the_widget` in `widgets/src/launcher/main.rs` |
| `help.txt` summary and paragraph | `every_widget_describes_itself` in `widgets/src/launcher/main.rs` |
| answering the wheel | `every_widget_answers_the_wheel` |
| registering the footer, so its hints are clickable | `every_widget_registers_its_footer` |
| answering a click on a row | `every_widget_with_a_cursor_answers_a_click` |
| a notice id that is a literal or a const, and no Core notice from a widget | `every_notice_has_a_stable_id` |
| leaving the notices channel, its counter, banner and `!` to core | `a_widget_never_wires_notices_itself` |
| no notices screen of a widget's own | `only_core_draws_the_notices_screen` |

`every_widget_is_on_the_launcher_menu` is the repository check: it fails
if a widget folder is missing from the launcher registry.
`every_binary_is_on_the_menu` reads `Cargo.toml` and asserts that every
non-launcher `[[bin]]` appears in `WIDGETS`. Add the registry entry and the
compiler then insists on `help.txt` and `README.md`, because `widget!`
`include_str!`s both. Skip it and `cargo test` fails with the binary name
that is built but missing from the menu.

`widget_names_in_the_launcher_sample_are_current` runs the other way: it
catches a name in the sample listing that is *no longer* a widget — the
thing a rename forgets.

## Polling without lying

Anything slow goes on a thread. **A background thread that dies is invisible**
— the pane shows no data and no error, indistinguishable from a source that
genuinely has none. `vercel-deployments` sat like that for a day.

Every poller records *why* it stopped, and that reason has to reach a row -
a row, not a notice. A dead poller is the missing number, so the reason sits
where the number would have been; it raises nothing on the `!` channel.
`a_poller_that_dies_records_why` flags a caught panic ending in
`unwrap_or_default()` on its own line, because that shape hands the pane an
empty list and draws a source with nothing in it.

**Several panes of one widget ask once between them.** A widget that polls
a service with a rate limit shares what it fetched with its other panes on
the machine through `tc::readings`, in a store file of its own: one pane
fetches each reading and the rest read it, a spent limit stops every pane
until the reset, and the pane says where its numbers came from. A
`share_readings` setting (on by default) turns it off. Read
[docs/shared-readings.md](../docs/shared-readings.md) before wiring it.

Related: **never let a bare catch-all swallow a programming error.**
`discover_teams` turned a type error into "no teams found" and the board
quietly showed 3 projects instead of 21.

## Drawing

`opscope-core` holds the shared kit: `rgb()`, `bg()`, `mix()`, `heat()` /
`health()` and `heat_on()` / `health_on()` — the `_on` pair lift the hot
end for any composed tint (a selected row, and the blocked / finished
tints a widget keeps of its own), and high-is-good values take `health` /
`health_on`; `seg()` to clip a coloured segment to a cell budget and `pad()`
to pad by *plain-text* length; `pack_hints()` for footers; `follow()` for a
window that keeps a cursor in view; `vbars`, `vbars_down`, `stacked_bar`,
`meter`, `skeleton`; `get()`/`post_json()` over `curl`; `run()`/`run_full()`
for bounded commands; `clipboard()` over OSC 52.

Use those shared helpers rather than copying them into one widget;
`shared_helpers_are_not_redefined_by_widgets` enforces the helpers whose
duplication has already caused drift.

Use `seg()` and `pad()` rather than `len()` — `len()` counts escape bytes and
produces ragged borders.

Underlines are opt-in through `marked()` and `Marks`. Pass the marked
foreground as a `seg()` colour prefix, keeping the value in the text half:

```rust
let ink = tc::marked(&tc::rgb(225, 235, 245), tc::Marks {
    stale: true,
    ..tc::Marks::default()
});
let row = tc::seg(&[(&ink, "  35%  ".into())], width);
```

Core negotiates curly underlines for stale readings, dashed underlines for
partial windows, and a coloured underline for a crossed threshold. A terminal
that refuses or misses the probe gets a plain underline. `seg()` marks only
the content: leading and trailing whitespace remains alignment padding, and
the next segment is never underlined by the preceding one. Internal spaces
in a phrase still take the mark. Document the meaning in the widget's README
when opting in. Agent-usage keeps its colour and textual freshness signals
and does not use these helpers.

Braille line charts are **not** in core. `latency` and `link` each keep their
own `braille_canvas` and the two differ: latency's series carries the gaps a
ping can leave, link's is told how many slots the axis holds.

Three rules the tests measure:

- **Spend extra width on more content, not padding.** Add columns as a pane
  grows, drop them as it shrinks. **Never truncate.**
- **Never truncate a key hint.** `pack_hints()` wraps footers without
  splitting one, because `[±]25` teaches a key that does not exist.
- **A letter is not a verb on a screen with a text box.** Binding `d` to drop
  made every model with a `d` in its name unsearchable. Guarding it on an
  *empty* box is not enough either: empty is exactly when somebody types the
  first character of a new entry, so `docs.example.com` deleted something on
  its first keystroke. Where the box composes rather than filters, give the
  rows their own focus — `tab` crosses, typing crosses back, and the caret
  stops blinking on the box that is not listening.
- **Measure contrast, do not eyeball it.** Every text colour must clear WCAG AA
  against the terminal background *and* the selected-row tint. This was prose
  in `CLAUDE.md` and went unmet in four widgets for as long as there were four
  widgets — the failing grey spread from seventeen places to twenty-three
  while the issue sat open. That is what prose costs.

## Keys, scroll and the mouse

`!` joins `,` as a key every widget answers: `,` opens the shared settings
screen and `!` the shared notices screen, both drawn by core and both
borrowing the widget's `Keyboard`. Core answers `!` inside `poll`, before
the widget sees a key, so there is no arm to write and none to bind `!` to
anything else - except a text field, which calls `keyboard.typing()` first.

### Refresh activity in the title

Polling widgets share a `tc::Refresh` between their acquisition workers and
renderer. Hold `let work = refresh.start()` through each read and publication,
then `drop(work)` **before** sleeping or waiting for the next poll. The guard
also clears on an error, early return or panic; overlapping requests are
counted, so one finishing cannot hide another. Do not hold it for an idle event
watcher. A continuously running ping is active acquisition until it exits,
not during its retry delay.

Draw `tc::title_busy(text, w, colour, refresh.tick(tc::animation_tick()))`
on both the list and detail screens. This includes initial reads, manual
refreshes and on-demand detail requests. Static widgets keep `tc::title()`.
The spinner spends two cells of rule fill only when the complete title fits;
the title and core's version stamp always have priority.

The shared spinner uses RGB `(120, 220, 255)`. WCAG contrast is **11.86:1**
against the reference terminal backdrop `(16, 20, 26)`, **9.11:1** against
`(28, 44, 62)`, **7.69:1** against `(38, 56, 76)`, **10.51:1** against
`(46, 26, 30)`, and **9.31:1** against `(22, 46, 34)`. The title does not
use a selected-row tint, but all four current tints are tested as well.
User-chosen terminal backgrounds may differ from the reference backdrop.

**The mouse scrolls the whole widget. Selection is keys.**

The wheel never moves a selection, changes a tab or picks a row — it scrolls
the body, as it would scroll a document. `every_widget_answers_the_wheel` and
`the_wheel_is_turned_off_on_every_way_out` enforce the mechanics, and the
first reads match arms rather than the file, so a comment claiming it scrolls
will not satisfy it.

| key | does |
|---|---|
| `wheel-up` / `wheel-down` | scroll the body one line |
| `click:<col>,<row>` | a left click, where it landed — see below |
| `k` / `j`, `up` / `down` | move the selection where there is one |
| `ctrl-y` / `ctrl-e` | scroll one line without moving a cursor |
| `pgup` / `pgdn` | scroll a screen |
| `home` / `end` | jump to either end |

Two traps, both paid for:

**Turn the mouse off on every way out** — not just `q`, the panic path too.
`Keyboard::restore()` sends `MOUSE_OFF` and `SCREEN_RESTORE` leads with it. A
widget that exits without it leaves the terminal emitting escape noise on
every scroll. Asking for reporting is unconditional (`claim_screen`, and
`the_wheel_is_asked_for_unconditionally` holds it there); turning it off is
not optional either. The two are separate checks because they fail apart.

**Do not let a chart eat the slack.** `link` and `latency` scrolled nowhere
because their charts were sized `h - rows.len() - N`, absorbing every spare
row so the body was always exactly one pane tall. The same bug hid `latency`'s
event log and four of `github`'s sections. If scrolling does nothing, suspect
the chart before the scroll code.

Underneath it: **a pane too short is a pane you scroll, not a pane that hides
things.** A section that is not drawn looks exactly like a section with
nothing in it, and those are opposite readings of the same screen.

### Clicking

**A click is a second route to a key you already answer.** Never a capability
of its own. An action reachable only by clicking has no hint, no `--help`
line and no doc row, so nobody would ever find it — and it is invisible to
the check that fails the build when a hint names a key no match arm answers.
So: a click on a row moves the cursor there, and a click on a hint sends that
hint's key. Both mirror something the keyboard does.

You do not decode anything. `poll()` hands you `click:<col>,<row>`,
zero-based and in your own coordinates — `(0, 0)` is the first cell of
`rows[0]` as you hand it to `draw()`. Only the left button going down gets
that far. The release, a drag, and the middle and right buttons are eaten
rather than acted on: with reporting on, an ordinary drag selects nothing, so
the drag belongs to the host. Give a widget whose values are worth copying an
OSC 52 copy key — eight widgets have one — rather than expecting a reader to
drag.

**The footer is free.** Swap `pack_hints` for `pack_hints_placed`, draw
`.lines` exactly as before, and register where it landed:

```rust
let packed = tc::pack_hints_placed(&hints, w.saturating_sub(2), "  ");
let foot: Vec<String> = packed.lines.iter().map(|l| format!(" {}", l)).collect();
// ... pad, extend, draw ...
let foot_top = body.len();
body.extend(foot);
tc::draw(&body, w, h);
keyboard.footer_at(&packed, foot_top, 1);   // 1 = the indent above
```

Every hint that names exactly one key is now clickable and arrives at the
match arm you already wrote. You register the footer, not the hints, so a
hint added next year is clickable the day it is added. `pack_hints_placed`
draws what `pack_hints` draws — a test asserts it at every width from 1 to
60 — so adopting it changes nothing on screen.

A hint is clickable when it names exactly one key, in a form that is
unambiguous about which characters are the key: `[q]uit`, `[d] cloudflare`,
`[↵] open`, or a bare `↵ → ← ↑ ↓`. `↑↓ select` names two and gets nothing —
there is no honest answer to which one a click sent — and `[±]25` is one
glyph standing for `+` and `-`, so it gets nothing either. Write them as two
hints if you want both clickable.

**A hint can also name its key as its leading token** — `ctrl-u clear`,
`esc cancel`, `tab to add another`. Only the first token is read, so the
words after it stay words and `clear` never becomes a key. Write the key
first, which this tree does everywhere anyway.

That is a fallback and never a tie-breaker: `esc / [,] back` names two keys
for one action, and counting both would make it ambiguous and take away a
spot it already had, so the bracket wins and the synonym is ignored.

**Call `footer_at` every frame**, beside the draw. The footer moves when the
pane resizes and wraps onto a second line when it narrows; a placement kept
from an older frame sends whatever key used to be under the pointer.

**A row costs one hit-test.** Core cannot know which of your rows are
selectable, so it gives you the arithmetic and you do the rest.

**Click a row to select it; click the selected row to open it.** That is the
whole gesture, and you get the second half for nothing: `rows_clicked`
rewrites a click on the already-selected row into the literal key `enter`,
so your own `enter` arm does the opening. It cannot drift from what the
keyboard does, because it *is* what the keyboard does — and if you have no
`enter` arm, a second click correctly does nothing.

```rust
let mut keys = keyboard.poll();
if let Some(at) = tc::rows_clicked(&mut keys, Some(selected), head, scroll, &placed, None) {
    selected = at;
    moved = true;
}
for key in keys { match key.as_str() { /* unchanged */ } }
```

The last argument says what a click that misses every row should become.
Pass `None` unless your selection can be *empty* and your footer says how to
empty it — `latency` passes `Some("esc")` because it hints `[esc] clear
focus`, so clicking away from its host list is a second route to a key it
already names. If your `esc` closes a detail screen or drops a filter, pass
`None`: a click on a chart that shut the screen is a capability nobody asked
for.

Resolve before you match, not in a catch-all arm. The alternative is
comparing `at == selected` yourself and repeating whatever your `enter` arm
does, which is a second copy of it that goes stale the first time you change
one and not the other.

Hit-test against the frame that was on screen when the click happened — the
one you built on the previous pass — so keep the placements across iterations
rather than recomputing them.

**The placements must index the same vec the frame is built from.** This is
the one that bites. If you split one `rows` vec into a pinned head and a
windowed rest, they already do. If you keep the header in a *separate* vec
and build the frame as `head ++ body[window]`, your spans are `body`-relative
and every click lands however many rows the header is tall further down the
list — with the first few entries unreachable entirely. `luvus-panes` shipped
exactly that for an afternoon. Shift by `head.len()` when you record them,
and pass that same length as `head`.

**`placed` is where each item's rows landed**, and `item_at` is what reads a
frame row back into an item. Charts, section headings, blank spacers and
multi-line rows sit between your items, so the nth row of the frame is not the
nth item. You already record this for your cursor,
`cursor = Some(rows.len())`, so extend it to every item:

```rust
for (i, thing) in things.iter().enumerate() {
    let from = rows.len();
    // ... push this item's rows ...
    rows_at.extend((from..rows.len()).map(|row| (row, i)));
}
```

One entry per row an item occupies, taken as a span rather than counted — a
span cannot drift from what was actually drawn, and it is what makes a click
on `latency`'s sparkline pick the row above it. Matching is exact, so a click
on the blank under a short list selects nothing rather than the last item.

**If your sections have separate cursors**, record `(row, slot)` and keep the
`(section, index)` pairs beside it; `item_at` hands back the slot and you look
it up. Clicking into a section focuses it as well as moving its cursor,
because that is what walking into it with the arrows does. If your sections
share one index — `mux-activity` does, under every multiplexer — there is nothing extra.

**A screen that draws without a list of its own must clear the placements**,
the same way a screen with no packed footer calls `forget_footer()`. Otherwise
a click on your detail screen is answered by whichever item was drawn on that
row on the frame behind it.

**A strip of tabs is the same idea sideways.** `agent-usage` draws one row of
labelled columns, so it records `(column, tab)` where a list records
`(row, item)`, and the hit-test compares the column with the row having to
match. Record it where the strip is built, not where the click arrives —
working the widths out a second time is a second copy of the layout, and the
two drift the first time a tab changes shape. Clicking a tab does what
stepping to it with `←`/`→` does, which is the rule again.

**Two checks enforce this** and they are separate, because a widget can
satisfy either without the other: `every_widget_registers_its_footer` and
`every_widget_with_a_cursor_answers_a_click`. A widget with nothing selectable
goes in `NO_CURSOR` with the reason written there; one with no hints at all
goes in `NO_FOOTER`.

**Testing it without a mouse.** You cannot inject a click into your own
terminal, and clicking by hand tests one pane at one width. Drive the binary
under a pty and write the report yourself — this is how the launcher's was
checked:

```python
import os, pty, fcntl, termios, struct
pid, fd = pty.fork()
if pid == 0:
    os.execv("./target/debug/opscope", ["./target/debug/opscope"])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
# ESC [ < button ; column ; row M — one-based, so this is frame row 5.
os.write(fd, b"\x1b[<0;10;6M")
print(os.read(fd, 65536).decode("utf-8", "replace"))
```

Check three things, not one: the row you aimed at, a hint (it should do what
its key does), and the gap between two hints (it should do nothing at all).

## Settings

Every configurable widget answers `,` in its normal navigation state. **The
widget ships data, core owns the screen** — `only_core_draws_the_settings_screen`
enforces that boundary, so a widget cannot grow its own settings UI.

The shared screen shows the current value and declared default, whether the
value is set or inherited, field help from `settings.json`, the resolved
config path `load_config` reads, and a warning when a legacy section is in use.

Arrows and `j`/`k` move the selected field; `ctrl-y`/`ctrl-e` and the wheel
move the viewport without changing what `↵` edits. `↵` edits or toggles, `d`
removes an override, `r` reloads, `a` opens a picker where there is one, and
`esc`, `q` or `,` returns.

**A widget that wrote something restarts itself on the way out.** A widget
reads its config once and builds everything from it — poll intervals, hosts,
which tabs exist — so a value written here cannot reach a process already
running. The screen used to say so and leave it to the reader. `run_settings`
now re-execs the binary when anything reached the file, which is one
behaviour for every widget rather than fourteen half-implementations, and it
happens at the one safe moment: on the way out, with the terminal being
handed back anyway. A widget needs no code for this and should not tell
anyone to restart.

**A token is masked and there is no key to unmask it.** There was one, and
nothing needed it: the value is in the file for anyone who has to read it,
while a settings screen that can put a live credential on a shared terminal
is a screen with a footgun on it. A declared *default* is never masked — it
ships in the repo, and hiding it would make an unset token read as though a
value were already there. A field is secret when its `_schema` entry says
`"secret": true`, or when its name is `token`, ends in `_token`, is
`api_key`, or ends in `_api_key`. A key ending in `_env` stays visible.

**In settings mode the footer shows only settings keys** — the widget's own
keys are not offered there, because a key that does nothing in this mode
teaches a control that does not exist.

The writer re-reads immediately before each mutation, changes only the
selected effective JSON value, validates the result, writes a private
same-directory temporary file with exclusive no-follow creation, then renames
it. Unrelated concurrent edits survive.

That writer is shared: a widget keeping state between runs puts it under
`tc::state_dir()` and writes it with `tc::statefile::write_atomic` (and
`tc::statefile::with_lock` when several panes change the same file), rather
than computing `$XDG_STATE_HOME` by hand.

`config.example.json` is **generated** from every `settings.json`. The exact
fresh-checkout command and the reason it has no Python dependency are in
[step 7 above](#7-generate-configuration-and-run-the-gates).

An optional `_schema` object beside the defaults carries UI-only constraints —
choices, element types, numeric bounds, nesting, units, and `"secret": true`
for a credential. The generator omits it from `config.example.json`; it exists
to stop the settings screen accepting a value the widget would silently ignore.

### A field with a set of answers offers them

Declare `choices` on a single-valued field and `↵` offers them rather than
asking for one to be typed:

```json
"_schema": { "aggregate": { "choices": ["median", "mean", "min", "max", "p95"] } }
```

The set was already worth declaring — `validate_value` refuses anything
outside it — so a field that had one was rejecting wrong answers without ever
saying what a right one looked like. Choosing writes the value and returns,
because there is nothing further to say once one is picked.

An **array** with choices keeps its checklist. Ticking several is a different
act from choosing one, and `clocks.work_days` wants the first.

### A list of strings is filled in one entry at a time

An array of strings is filled in one entry at a time: the box composes an
entry, `↵` adds it, `[d]` on a row removes it. `items: "string"` says so
outright. The screen can also infer that editor from a non-empty default of
strings, but still declare `items` — a default that later becomes `[]` would
otherwise leave the field as a JSON box, which is why the check requires the
declaration even when the shipped default is already a list of strings.

An array of *numbers* keeps the JSON box on purpose. `pomodoro_flash_rgb` is
one colour in three parts, not a list anybody adds a fourth entry to, and
offering to delete a row of it would be offering a two-component colour.

### When the options live in code

Some maps are keyed by something the widget already knows and cannot sensibly
restate in `settings.json` — `agent-usage`'s rate card is sixty-eight models
with their published prices. Copying that into the schema would be two records
of one fact, and the copy would go stale the first time a vendor moved a price.

So the widget hands the table over instead:

```rust
const SETTINGS: tc::SettingsSpec = tc::SettingsSpec {
    ...
    catalogues: &[("rates", LIST_RATES)],
    discover: &[],
};
```

Each entry is `(key, who publishes it, the numbers each field defaults to)`.
The middle field is drawn beside the key and is **carried, not derived** — a
prefix rule reads fine over today's table and mislabels the first entry that
does not follow it. `o3` and `codex-mini-latest` are OpenAI's, and nothing in
either string says so.

`↵` on that field then opens one screen carrying both halves of the job:
the keys the reader has set something on, `tab` for the whole table, and
typing to search all of it. `↵` on a row opens that key's numbers, each with
the widget's own figure as the **default**, and `esc` comes back to the table
with the search still typed.

**Nothing is written until a number is.** There is no membership to keep in
step with the values — a key is the reader's when it holds one — and opening a
row to look at it leaves the file alone.

**Never seed an entry with the values.** Writing today's numbers into
somebody's config pins them there, and the correction the widget ships next
month never reaches them. The value stays absent until they change it, which
is also what makes "using default" on screen true.

That in turn requires the *reader* to merge per key rather than take the
configured object wholesale — `agent-usage` did the latter, so overriding one
price silently deleted the other four and those tokens metered as free.

Two things follow, and both have to be built deliberately:

- **An empty entry must be invisible to the reader.** One can still reach the
  file by hand, and it answers "configured" for a row of shipped defaults, or
  hands a key nobody filled in an empty rate — which prices at zero rather
  than reporting as unpriced. Both are the pane stating something untrue.
- **A widget that refuses to guess must keep refusing.** `agent-usage` names
  models with no published price so prefix matching cannot hand them a
  family's rate. Merging reopened that door: naming the model in config let
  the lookup run, and the substring match found the family behind it. The
  merge has to skip the card entirely for those, not just skip the guard.

A row whose widget has no figure to offer takes a `null` default, and
validation has to read that as "no type declared" rather than "null is the
type wanted" — otherwise the one case config exists for is the one case that
cannot be configured.

### When the options are discovered at run time

Declare a string array in `settings.json` with `items: "string"`. Supply a
function with this signature and register it in the widget's `SettingsSpec`.

```rust
fn discover_properties() -> Result<Vec<tc::Choice>, String> { /* ... */ }
discover: &[("properties", discover_properties)],
```

Read the widget's own settings with `load_config()` inside the function.
Use the widget's existing curl timeout and return an error if listing fails.
Core runs the function in the background and caches the result while the
settings screen is open. The picker accepts typed values while listing or
when there are no results. When choices arrive, it searches both value and
label and writes only the value when a row is ticked. Use `tab` to focus the
list and `r` to list again.

## Config

**Config, never hardcoded.** Hostnames, cities, tokens and account lists live
in `config.json` (git-ignored) via `load_config()`.

Read through `cfg_f64`, `cfg_usize`, `cfg_str`, `cfg_strings` — they take a
default by signature and cannot go wrong. A bare `cfg.get()` with no fallback
in the same statement is flagged: delete that key from `config.json` and the
widget lands on zero, or panics, instead of on its own default.

**Secrets never enter the tree.** This repo is public: no tokens, no internal
hostnames, no LAN addresses — in code, docs *or commit messages*. A secret scan
of the diff cannot see commit messages; scan `git log origin/main..HEAD`
separately.

The subtlest version: **the commit that removes a secret is the likeliest
place to restate it.** "The fixture used `<the actual name>`, which is a
device on this tailnet" is the most natural sentence to write while
documenting the fix, and says *more* than the fixture did. Describe the shape,
never the value.

`CONFIGURE.md` is documentation, not an agent skill and not authorization. It
ships inside the binary (`opscope <name> --configure-help`) and names real
data sources, safe inspection, secrets, and facts that must be asked rather
than guessed. It must never contain a credential, internal hostname, LAN
address, or a fabricated successful reading.

## Say what a number means

Label the window. Note when a counter resets. Never present a partial result
as a total. [Model prices](model-prices.md) is a worked example: an absent
rate and a zero rate are the same number for opposite reasons, and the page
says which is which.

## When a check fires, read the flag before believing it

The hint reader sees `[k]` wherever it falls, with rules keeping `[{}]`,
`[::1]`, `[[bin]]` and `args[0]` out; the glyphs `↵ → ← ↑ ↓`; the names
`esc tab enter backspace pgup pgdn home end`; and, inside a footer, a bare
single letter — which is what catches `or i to close`.

What it cannot see: a key named in prose in a non-footer string, or a key
answered anywhere other than a match arm or a `key ==` comparison. **Both
halves have been wrong before.** Three versions of this check cried wolf in one
day, and a checker that cries wolf gets turned off. When it is quiet, that is
not proof either.

The help reader is cruder and admits it: only a letter right after `press` and
a letter right before a verb count, because reading every letter took the `a`
out of "with a longer" and reported a key called `a`.

## Traps worth knowing before you hit them

- **A grep that finds nothing is as often a wrong pattern as an absent
  thing.** The most repeated mistake of the Rust port: `[a-z0-9]+` could not
  match the uppercase half of `"q" | "Q"` and reported 48 widgets broken; a
  config audit read line-by-line and skipped every multi-line `cfg\n.get(...)`
  chain, which is most of them. **Before believing a zero, run the pattern
  against a case you know it should match.**
- **A new check is green against your working tree, not against the repo.**
  One shipped passing here and failed on a clean checkout of its own commit,
  because the stale line it was written to catch had already been fixed in
  another session's dirty tree. Run it against `HEAD` — stash, or
  `git show HEAD:<path>` the files it reads.
- **A key can be wrong in a way only a real name exposes.** `agent-usage`
  priced Haiku 3.5 under `claude-haiku-3-5` for its whole life; the id is
  `claude-3-5-haiku-20241022`, so it matched nothing and priced nothing — and
  an unpriced model reads on screen as a model nobody used. Assert real
  recorded strings, not the names you assume.
- **Restart the pane after editing.** A running widget keeps the old code;
  compare process start time against file mtime before believing a fix works.
- **Do not edit by string slicing.** `s[:a] + new + s[b:]` has silently
  duplicated whole definitions here more than once.
- **`pgrep -f <pattern>` matches the shell running it** if the pattern appears
  in its own command line — which kills your own session. Use `pgrep -x`.
- **GitHub search returns at most 100 nodes per page.** Anything counting
  records must paginate or ask for `issueCount` aggregates — one rate-limit
  point per *request*, not per alias.

## Before you commit

```sh
cargo test    # from the root: widget tests plus check.rs
```

Then run `opscope` and confirm the new widget is in the menu.

## Where to read next

- [`docs/design.md`](../docs/design.md) — the visual language.
- [`docs/internals.md`](../docs/internals.md) — how core fits together.
- [`docs/port-decisions.md`](../docs/port-decisions.md) — what the port changed
  from the Python and why.
- [`docs/building-herdr-panels.md`](../docs/building-herdr-panels.md) — resize,
  focus, and the layout mistakes worth skipping.
- [`docs/releasing.md`](../docs/releasing.md) — read before touching
  `.github/workflows/`.
