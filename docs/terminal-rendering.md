# Terminal rendering and Kitty graphics

Tracked in [OPS-32](https://linear.app/stealth-company/issue/OPS-32/kitty-terminal-support-across-the-widgets).

Opscope uses the same binaries in Kitty and ordinary terminals. Core negotiates
graphics and synchronized updates independently after entering cbreak mode.
Until a terminal acknowledges a capability, the existing text path runs. Startup
does not wait for replies. The negotiation window is 800 ms; late replies are
consumed without enabling a capability or becoming shortcut keys.

Synchronized updates bracket each changed frame, allowing a supporting terminal
to present it together. This benefits every widget and the launcher, including
text-only sessions. Unchanged frames write nothing. Existing changed-row drawing
and five-second recovery repaints remain in place.

`latency`, `link` (list and connection details), and `netwatch` (overview,
process, selected host/connection and disk charts) use the shared chart renderer.
It selects antialiased pixels for an acknowledged Kitty graphics session and
Braille otherwise. Samples, gaps, scales, time windows and selection stay the
same. Higher resolution does not imply more samples or faster polling.

`ports` adds pixel traffic bars; `github`, `github-actions`,
`vercel-deployments`, and `linear` add discrete pixel bar charts.
`github` and `agent-usage` use gapless calendar tiles.
`github-prs` adds daily activity charts; `tailnet` adds detail traffic traces.
`google-search-console` adds hourly bars, a daily window-against-window
trace and a page or query's 28-day traces.
`procs` adds a 10-minute load trace, dressed with an area, a heat ramp by
height, the core count as a reference and a dot on the newest point; its
per-core bars stand in tracks and are `as_text()`, since they change every
poll and as an image were a whole upload each time (31 KB/s of raw RGBA at
100 columns with eight cores).
These use shared text fallbacks: block bars, Braille traces and reference marks.

Meters and stacked bars are text in every mode, Kitty included (OPS-203):
`linear`'s progress and milestone meters and state distributions, every
`agent-usage` quota meter, `mux-activity`'s agent-state
distributions under Herdr and Luvus, and `clocks`' countdown and pomodoro bars. See
[Always text](#always-text-meters-and-stacked-bars).

Notifications and text sizing are negotiated in the same window, separately
from graphics. A terminal advertising OSC 99 title and body support gets one
notification per alert, with a stable replacement id. `report` is requested
only when the query listed it, and advertised `focus` is turned off with
`-focus`, so a click report does not also focus the pane. An action the
terminal did not list is left off, because an unknown `a` value can drop the
notification. Every other terminal, including one that only speaks OSC 9
(Ghostty among them), still gets the OSC 9 and OSC 777 bytes clocks has always
sent. A semicolon in that fallback is dropped, because OSC 777 uses it to
split the command, the title and the body. Text sizing is OSC 66, detected by
a cursor-position round trip: the width probe must move two columns and the
scale probe two more. `clocks` and
`months` use it only when a scale from 2× to 4× fits the pane. A block that
does not fit stays the block digits or the ordinary heading. `draw` keeps an
OSC 66 block, and that block occupies scale times the width of its text.
Program status is OSC 7501, the Program Status Protocol: core sends
`OSC 7501 ; ?` in the same window, and a terminal that answers it with `done`
among its states - Rex - gets `tc::program_status` reports. Every other
terminal gets none. `clocks` reports its pomodoro that way (OPS-249).
Core emits the sequences; widgets do not branch on the terminal.

## Leaving the terminal

A session enters the alternate screen (`CSI ? 1049 h`) before drawing, so its
frames never enter the shell's scrollback. Every normal quit, uncaught panic,
fatal signal and child handoff uses core's one `SCREEN_RESTORE` constant:
images and keyboard protocol are released first, then mouse and other reports
are disabled, synchronized updates end, the cursor and SGR state are restored,
and clear plus home precede `CSI ? 1049 l`. Leaving the alternate screen is
last; the clear also covers a terminal that ignores 1049. A panic's reason is
printed only after the main screen has been restored.

The signal handler writes that static constant directly, without allocation or
a lock. `Keyboard::reclaim` re-enters the alternate screen after a child. The
launcher forwards a targeted SIGINT, SIGTERM or SIGHUP to its widget, allows
one second for that widget's own cleanup, then uses SIGKILL before restoring
its interactive screen and passing on the child's status. A closed pty is the
one exception: `leave_after_hangup` writes nothing to a terminal that no longer
exists, releases local resources and exits immediately.

## Choosing a renderer

```sh
OPSCOPE_GRAPHICS=auto opscope latency   # default: negotiate, fall back to text
OPSCOPE_GRAPHICS=text opscope latency   # no graphics query; keep synchronized updates
OPSCOPE_GRAPHICS=kitty opscope latency  # negotiate; explain an unavailable Kitty path
```

The variable is inherited by widgets opened through the launcher. `kitty` does
not bypass detection.

Under Herdr (`HERDR_ENV=1`), `auto` means text. Herdr relays each image to its
own client decoded, so a chart that is a few KB compressed costs the client's
link its raw size, every frame the chart changes. Over SSH that measured 4.9
MB/s for `latency` alone (OPS-199). Set `OPSCOPE_GRAPHICS=kitty` to have pixels
anyway. Since OPS-202 meters, bars and loading placeholders are text in every
mode, a changed chart sends only its changed rectangles, a whole image goes at
most once every two seconds per chart, and the periodic whole frame does not
re-place images under Herdr. See [Pixels under Herdr](#pixels-under-herdr) for
what that measures. Unsupported explicit requests show a notice in the title
row and use text. An image transmission error also disables pixels for the
session and shows why; re-entering the terminal session renegotiates support.

### Pixels under Herdr

`OPSCOPE_GRAPHICS=kitty` under Herdr is an option, not the default. Measured
with a local fake-terminal harness at 57×48 cells (10×20 px), after each
chart had filled its window. "Raw" is the decoded size of what was uploaded
or edited, which is what a relaying host forwards. The harness answers the
frame probe `OK`, as Kitty does; nothing here was watched in a real Herdr.

| widget | before (v2.0.0), raw | after OPS-202, raw | after, written |
| --- | --- | --- | --- |
| `latency` | 2275 KB/s | 138 KB/s | 6.2 KB/s |
| `link` | 632 KB/s | 545 KB/s | 6.4 KB/s |
| `clocks`, `agent-usage` | 115 KB/s, 42 KB/s (Kitty, no Herdr) | 0 | their text-mode rate |

`latency` keeps its axis and its newest bucket moves in small strips; once a
second its time grid steps one slot, which is not a whole number of pixels,
so that step is a large edit capped at one every two seconds. `link` is
barely better: it condenses its history to the chart's width, so every new
sample resamples every point and the whole chart changes each poll. That is
already one change every two seconds, which is what the cap allows. Over SSH,
`latency` alone is still about a megabit a second of relayed image, so text
stays the default under Herdr.

### Force text rendering on Kitty-capable terminals

Set `OPSCOPE_GRAPHICS=text` when starting Opscope to use Braille/text charts even
when the terminal supports Kitty graphics:

```sh
OPSCOPE_GRAPHICS=text opscope latency  # one widget
OPSCOPE_GRAPHICS=text opscope          # launcher and every widget it opens
```

If you start widgets through a local `preview` command, prefix that command too:

```sh
OPSCOPE_GRAPHICS=text preview
```

These prefixes apply only to that command and its children. To keep text mode
for the current shell session, run `export OPSCOPE_GRAPHICS=text` before launching
widgets. Run `unset OPSCOPE_GRAPHICS` and restart them to restore automatic
renderer selection. Text mode retains the same data and controls, and still
uses synchronized updates when supported.

## Image transport and lifecycle

No Kitty executable, image conversion command, shared file or system graphics
library is needed. Line charts and canvases use RGBA (`f=32`). A filled plot uses RGB
(`f=24`, three quarters of the raw size) when every pixel in its visible crop
is opaque. Gaps, fractional edges and the meter inset retain alpha. The direct
path compresses pixels with zlib at level 6 in pure Rust, then base64-encodes
that payload and sends it in chunks of at most
4096 bytes (`t=d`). That path works over SSH.

On Linux and macOS the session also sends one 1×1 shared-memory probe (`t=s`,
`a=q`, reply requested) beside the graphics query. The object is created with
`shm_open`, `ftruncate` and `mmap` from libc, which is already linked. The
name is what the escape carries. The terminal reads the object and unlinks
it. `a=q` does not store the image, so the probe id cannot replace another
image. If the probe is acknowledged, later images of at least 16 KiB
are published as raw RGB or RGBA in shared memory, before any zlib or base64 work.
The terminal maps those pixels directly. Smaller images keep the compressed
direct path: for tiny bars, object creation can cost more than compression.
The probe-result parser is ordinary code, compiled and tested on every
target. Acquisition is limited to Linux and macOS. Anywhere else, and
whenever the probe is rejected, times out, or a later image reports an
error, the session stays on `t=d` and keeps drawing pixels. A shared-memory
failure does not turn graphics off. A cleanup table with no free slot sends
that one image directly and leaves shared memory on. An OS publication failure
or a shared-upload error reported by the terminal returns the session to `t=d`.

Owned image uploads request a reply (`q=0`) and carry a unique placement ID
(`p=`), which the terminal echoes. Replies match that ID rather than queue
position, so a missing, late or out-of-order reply cannot be attributed to a
newer upload. A table of eight owed uploads does not discard one to make
room: that frame is sent directly and shared memory stays available. The cap
removes a slot only when that upload is superseded. Expired keys, and a
reply that arrives after resume has cleared the table, are ignored. `EBADF`
still identifies a shared-memory read failure even when its upload is no
longer in the table, and it does not turn graphics off. Placements and
deletions stay quiet.

An object the terminal does not take is retired, then unlinked once a short
read window has passed, so a replacement that reuses the image id is not
collected by a reply still in flight for the previous object. Darwin reports
the object size rounded up to a page; the escape carries `S=` with the exact
payload length, and the bytes are read by mapping the object. `read` is not
used: Darwin shared-memory descriptors reject it.

Exit and panic unlink from ordinary cleanup, the same path that deletes
placements. A signal handler does not. `shm_unlink` is not async-signal-safe,
so SIGINT, SIGTERM and SIGTSTP only disarm the transport and restore the
terminal; a fatal signal can leave an object behind, as SIGKILL can. Suspend
unlinks on resume, after the handler has returned.

Stable charts reuse terminal images; changed regions replace their
owned image IDs. Scrolling crops the chart instead of changing its axes.
Geometry is worked out on the full chart, then only the visible rows and the
columns that fit the pane are allocated and stroked, coverage buffers included.
Core cleans up on screen handoffs, suspend, exit and panic, and recovers on resize or
resume.

### One new sample

A live line chart that gains samples does not have to be sent again. When
every trace is the old one slid by the same N slots, the scale and the slot
count are unchanged, and that slide is a whole number of pixels, core shifts
the image the terminal already holds and uploads only the new columns. A
trace that matches several shifts counts only when N is one of them.

Kitty refuses to compose a frame onto itself when the rectangles overlap, and
a one-slot shift always overlaps, so the shift is taken from a one-pixel copy
of the root frame and written back onto the root (`a=c`, source offsets `X`/`Y`,
destination offsets `x`/`y`). The copy's replaced pixel sits in the strip the
shift discards. The new columns then replace the right-hand edge of the root
(`a=f` with `r=1`, `x`, `s` and `v`). The join pixel, one left of an N-slot
strip, is part of that upload: the new segment starts there. The oldest
column is uploaded the same way. The segment that just left the chart can
still cover it, and a pure shift would leave that tail behind.

Startup sends a 1×1 probe and a frame compose on it, ahead of the capability
tail. The frame and the compose ask for a reply (`q=0`). They used to carry
`q=1`, which suppresses `OK`, so a terminal that supports frames never said so
and every change stayed a full upload (OPS-205). `OK` enables the path, and an
error from the compose arriving after it turns it off again. `ENOENT` or `EINVAL`, or no answer, leaves it
off, and every tick stays a full `a=T` upload. A later frame error,
including `ENOSPC` when animation storage is exhausted, does the same and
asks the next frame to send the image again. Graphics stay on. An
`ENOENT`, `EINVAL`, or `ENOSPC` that also names a placement (`p=`) is the
image missing or moving, not a frame error, so animation stays on. A
successful placement acknowledgement carries `p=` too, and is not an error.

A cell-size change, a move to another cell,
a slot-count change, a resize, a scroll that changes the crop, or a screen
loss is a full upload too. Changing only whether the image sits under the
text re-places it, and the pixels stay. Text and Braille are unchanged.

### Changed rectangles

Any other change to a line chart or a heatmap that keeps its cell and its
size is compared with the pixels the terminal holds (the cached raster, or
the cached plot rasterised again when it was too large to keep). The rows
that differ are grouped into bands, joined across gaps of up to eight
unchanged rows, and each band is written over the root frame as its own
`a=f,r=1` edit at its `x`, `y`, width and height (`X=1`, no blending). Line
charts change along their strokes, so a chart whose traces sit in a few bands
of its height sends a few strips rather than the whole image. When the bands
add up to more than half the image, it is sent whole instead. An image that
went up as opaque RGB (`f=24`) is not edited in RGBA; it is sent whole. Edits
need the frame probe's `OK` and are not used inside tmux. A refused edit
turns them off and sends the image again, the same as a refused slide.

A canvas uses one bounding rectangle for all changed pixels, including the
place a dot left. The same half-image threshold and upload limit apply.

A whole image for a slot whose size did not change goes at most once every two
seconds. A change that would need another one sooner is held: nothing is
sent, the terminal keeps showing the image it has, and the cache still names
that image, so the first frame after the gap sends the chart as it is then. A
size change, a move, a scroll that changes the crop and a screen loss are
never held. A held chart is at most two seconds behind its numbers, which
stay in text.

`latency` and `link` keep their value axis sticky (`tc::StickyRange`): the
range holds while every sample fits inside it and it is not more than twice
as wide as a fresh fit. Before, the axis followed the lowest and highest
sample, so most samples rescaled the chart and moved every pixel. The axis
labels move only when the range does. Both pass that range with
`Plot::on_axis`, as `netwatch` passes each half's peak, and a change of range
is never held by the two-second cap: the labels are text and move at once, so
the strokes go with them rather than sit under the wrong scale.

The pitch is `(width in pixels − 1) / (slots − 1)`. It is a whole number of
pixels only for some shapes. A netwatch trace on an 80-column pane is 64
cells wide. Its steady window is 128 samples, and 511 is not divisible by
127, so that tick stays a full upload: 3294 bytes for the image command, on
a 4-row one-trace chart at level-6 RGBA. The same width with 74 samples has
pitch 7. There the image command is 2386 bytes and the frame edit is 451,
measured from `compose`. Both figures are the command that carries the
pixels. A full tick also deletes the previous image first; the frame edit
does not.

It is still not a general animation player. Nothing is drawn that the full
raster would not have drawn: after a slide or a rectangle edit the terminal
holds exactly the raster a full upload would have sent.

Level 6 is a measurement, not a guess. Release build, mean of 20 compressions,
on synthetic frames at the sizes the widgets use:

| frame | raw | level 3 | level 6 | level 9 |
| --- | --- | --- | --- | --- |
| 100×10 line, 12 traces | 512000 RGBA | 69770 B, 5.0 ms | 48569 B, 12.8 ms | 44863 B, 39.1 ms |
| same chart, 5 rows visible | 256000 RGBA | 35754 B, 2.5 ms | 25256 B, 7.1 ms | 23560 B, 18.7 ms |
| 80×5 line, 1 trace | 204800 RGBA | 1871 B, 0.49 ms | 1942 B, 0.65 ms | 1359 B, 1.5 ms |
| 40×4 bars | 81920 RGBA | 1366 B, 0.25 ms | 564 B, 0.30 ms | 457 B, 0.37 ms |
| 26×7 heatmap with gaps | 93184 RGBA | 1253 B, 0.24 ms | 470 B, 0.26 ms | 463 B, 0.47 ms |
| 26×7 solid heatmap | 69888 RGB | 95 B, 0.14 ms | 95 B, 0.14 ms | 95 B, 0.14 ms |
| 24-cell meter | 12288 RGBA | 141 B, 0.04 ms | 152 B, 0.08 ms | 117 B, 0.10 ms |

On the 12-trace chart, level 6 removes about 30% of the bytes versus level 3.
Level 9 saves little more and triples the time. A one-trace chart and the meter
are a few dozen bytes larger at level 6 than at level 3; the filled plots more
than make that up.

A captured latency chart from actual localhost ping measurements (568×64
RGBA pixels, 145,408 raw bytes) also checks the direct-path choice. In this
release build, 20 compressions averaged 0.680 ms / 896 bytes at level 3,
0.690 ms / 743 bytes at level 6, and 1.078 ms / 744 bytes at level 9. That
frame saves 17% at level 6 for similar time. The multi-trace table above
shows the larger CPU tradeoff; these results do not promise the same saving
for every chart. Shared-memory uploads bypass compression entirely.

Charts rasterise at the terminal's reported cell size. During the 800 ms
negotiation core sends `CSI 16 t` and reads `CSI 6 ; height ; width t`. A
resize (`SIGWINCH`, including a Kitty font change) only records that the
next frame should ask again. That frame sends `CSI 16 t` on the normal
output path, before its image bytes, and only while this process owns the
terminal, so the query cannot split a Kitty chunk or land in a child's
session. `restore_screen` drops a pending query before the handoff. Until
that reply, and when the numbers are missing, zero, or not a
character cell (outside 4×8..=48×96, or an aspect outside 5:4..=3:1), core
uses the pixel fields of `TIOCGWINSZ` divided by the column and row counts.
If those are missing, zero, or not a character cell either, the raster is
8×16 rather than the size from before the resize. That is what Braille's
2×4 dots are compared with and what every in-process test measures. A
reply that already matched this resize is left as reported. The terminal
still places the image in the same cell box; only the raster is finer, so
a HiDPI cell is not an 8×16 image scaled up after the stroke was drawn. A
reply answers the latest query only while it is the only one in flight.
If none arrives for a second and a half, that count is dropped so a lost
reply cannot reject the next one.

A larger cell lowers the per-plot cell cap. At 8×16 a plot may be 20,000
cells (10,240,000 uncompressed RGBA bytes). At 20×40 the cap is 3,200 cells
and the byte product is the same. Thirty-two plots at that cap (327,680,000 raw RGBA bytes) is the frame
ceiling, unchanged from the fixed raster. Bigger or extra plots stay text.
Cell layout is unchanged. It is a raster chart renderer, not a general
replacement for terminal text or native scaled fonts. Frame edits apply only
to the sample slides and changed rectangles described above, using the
current reported cell size.

## Widget API

Widget authors do not branch on Kitty. Build a `LineChart` with `Trace`s and
register its body rectangle as a `Plot`. Reserve that rectangle in the text
layout; core fills it in either mode. Labels, legends and axes remain text.

```rust,ignore
let chart = tc::LineChart {
    slots: samples.len(),
    traces: vec![tc::Trace {
        // Fractions measured from the bottom; None means a missing sample.
        values: samples.iter().map(|value| value.map(|v| v / axis_max)).collect(),
        positions: None, // evenly spaced samples; see timed traces below
        colour: tc::rgb(50, 220, 170),
        baseline: None,
    }],
    focus: None,
};
let plot = tc::Plot::new(chart_x, chart_y, chart_width, chart_height, chart).under_text();
let plots: Vec<_> = plot.in_viewport(scroll, pinned_rows, body_room)
    .into_iter().collect();
tc::draw_plots(&text_rows, width, height, &plots);
```

Inside tmux (`$TMUX` set and non-empty), core does not send XTVERSION.
tmux already asked, and a second answer through the passthrough is delivered
to whichever pane is focused, as keystrokes. Detection reads
`tmux display -p '#{client_termtype}'`, tmux's stored copy of the outer
terminal's XTVERSION. Placeholders are used when that string names Kitty
0.28.0 or newer, Ghostty, or another name on the allowlist, and
`allow-passthrough` is `on` or `all`. If either command fails, the name is
unknown, or passthrough is `off` or unreadable, charts stay on Braille. A
command that has not answered after 250 ms is killed and counts as
unreadable. Both reads run once, at startup. A later reattach from a
different outer terminal, or `allow-passthrough` changing after that, is
not noticed until the widget is started again. With several
clients attached, tmux picks one `client_termtype`. A graphics OK does not decide
this. `a=q` is try-to-load, and `U` has no meaning on that command, so an
old Kitty, WezTerm or Konsole can answer OK and then draw the placeholder
character as tofu. A cursor placement does not survive the multiplexer
either. Herdr (`HERDR_ENV=1`) is not wrapped. Nothing in Herdr's own
behaviour shows that it forwards a tmux DCS passthrough, so Herdr stays on
the direct path.

The upload uses `q=2,U=1`, the quiet mode Kitty specifies for placeholders,
and is written before the placeholder cells. There is no APC reply to read.
Each cell is U+10EEEE with the row and column diacritics and the image id in
the foreground colour. A non-zero high byte of the id, which these ids have,
is a third diacritic. Inside tmux there is no heal and no `a=p`
query. Stock tmux does not forward an APC reply, and its key parser would
type a `q=1` error into the focused pane. The periodic whole frame, every
5 seconds, sends the same `q=2,U=1` upload again. A static chart whose image was dropped
stays blank until that upload fires. A frame that is not a whole frame
leaves an unchanged chart alone. tmux has to allow the passthrough:

```
set -g allow-passthrough on
```

Use `all` instead of `on` for a pane that is not visible. Outside tmux, or
when `client_termtype` does not name a terminal with placeholders, behaviour
stays as it is today.
The cells are ordinary text, so a scroll or a pane move is expected to keep
the image. That was not checked by eye.

`Plot::under_text()` applies to line charts and canvases. On a direct Kitty session the
image is placed at `z=-1`: under the glyphs, and above cells that have a
background colour. A lower z, below `-1073741824`, would also sit under that
background, so an opaque selected-row tint would cover the stroke. The widget
draws labels and the current value in the chart cells. The row a label shares
with the stroke is `line_row`: the pixel y the chart rounds against, then the
cell that pixel falls in. Rounding against the cell count instead lands the
label on a different row. Pixel mode leaves the labels there. Inside tmux
those labels stay too. A placeholder cell cannot also hold a glyph, so the
blank cells of the rectangle become the placeholders and the reading is left
where the widget drew it. An uncoloured glyph after a placeholder is reset,
because the placeholder's foreground is the image id. There is still no
`a=p` inside tmux. Braille and text mode still replace those cells with the
chart, so the fallback layout does not move. `under_text()` does nothing for bars, heatmaps,
meters or stacked bars: text over a solid fill does not stay readable, and it
would fail the contrast rule.

The upload itself carries `z=-1` (OPS-205), so the chart is never shown over
its labels and no second placement follows it. It used to be uploaded at the
default z and then placed again with `a=p`, which a relaying host forwarded as
the image a second time. Terminals without Kitty graphics never see the
command, and the cells are drawn as Braille exactly as before.

This was checked by the PTY fixture, which asserts `z=-1` on the upload and
that the label cell is not blanked. Kitty, Ghostty and WezTerm were not
available in the build environment, so the z-index under a tinted cell was
not watched on a real terminal.

### Canvas

Use `tc::Plot::canvas(x, y, width, height, canvas)` for sparse drawings such
as maps. Give `tc::Canvas` fractional cell coordinates relative to the top
left of the plot. Right is positive x and down is positive y. A point at
`(0.5, 0.5)` sits in the centre of the first cell. Pass colours as `tc::rgb`
strings. Choose a dim colour for the backdrop.

| Layer in drawing order | Kitty pixels | Text |
| --- | --- | --- |
| `backdrop` and then `segments` (each a list of `tc::Segment`) | Antialiased one-pixel lines | Braille dots in the colour of the last segment to touch the cell |
| `dots` (a list of `tc::Dot`) | Filled disc, ring or diamond with radius one quarter of the cell height | `●`, `○` or `◆` replaces the cell, last dot wins |

Use `tc::DotStyle::{Solid, Hollow, Diamond}` to distinguish points even
without colour. Keep labels and exact values in ordinary rows. Change dots
and segments only when their source data changes. Redrawing a moving picture
on every frame costs bandwidth even with changed rectangles.

### Dressing a line chart

A line chart can carry more than its strokes. Each is a builder on the
`Plot`, does nothing to a filled plot, and draws only what the samples and
the axis already say:

```rust,ignore
let plot = tc::Plot::new(x, y, cols, rows, chart)
    .under_text()
    .on_axis(0.0, hi)
    // Everything under each line, down to the floor of the chart.
    .area()
    // Colour by height, not by trace: (fraction of the axis, colour) stops.
    .ramp(vec![(0.0, tc::heat_on(0.0, false)), (1.0, tc::heat_on(1.0, false))])
    // A capacity or limit the axis labels name, as a fraction of the axis.
    .reference(cores / hi, &tc::ink(tc::Role::Muted))
    // A dot on each trace's newest point (pixels only).
    .end_dot();
```

| | Kitty pixels | Braille / text |
| --- | --- | --- |
| `area()` | the trace's colour under the line, opacity fixed by height (stronger at the top of the chart, faint at its floor) plus a lit edge six pixels deep just under the line | every dot under the line set |
| `ramp(stops)` | each pixel takes the colour of its height, mixed between stops | each row of cells takes the colour at its middle dot |
| `reference(at, colour)` | a dashed line, four pixels on and three off, over the area and under the strokes | a dot in each empty cell of that dot row; inside the area, the same dots cut out |
| `end_dot()` | a disc on the newest point, its centre lifted toward white | nothing: the widget's reading already sits at the line's end |

Any of the four makes a chart dressed: in pixels its stroke is then 1.5
pixels wide with a two-pixel glow, whichever of them it has. Braille
strokes are unchanged.

A gap stays empty in both: there is nothing under a sample nobody took. A
ramp colours a level, not a sample, so a warning colour marks where on the
axis it begins. A stop that is not truecolour (under `NO_COLOR`, say) keeps
the chart in Braille, with that stop's colour as it is.

Every colour is a function of height or of the trace, never of the column,
so the area does not move the bytes much: a new sample changes the pixels
near where the line was and where it is, which the changed-rectangle edit
sends as a few rows. A whole-pixel slide still works for an area, a ramp
and a dot - the strip it uploads is widened to cover where the old dot
lands, and the left edge to four pixels for the wider stroke's tail - but
not for a reference, whose dashes belong to the chart and would slide with
the samples. A change of look is never a slide.

Bars that change every poll can stand in tracks, the full height of the
scale drawn behind each bar, so an idle bar still shows how tall it could
be:

```rust,ignore
// None is a gap between groups, with no track behind it.
let cores = tc::Plot::bars_on_track(x, y, &columns, 3, 100.0, &tc::ink(tc::Role::Dim)).as_text();
```

In text a bar's partial cell is an eighth block with the track as its
background, as a stacked bar shares a cell, and the next cell clears it.
Under `NO_COLOR` the track is left out: a background there is drawn as
reverse video and would read as the bar.

For discrete data, use the other `Plot` constructors with the same viewport and
drawing path:

```rust,ignore
// One column per bucket; an explicit peak keeps paired charts on one scale.
let upward = tc::Plot::bars(x, y, &columns, 3, peak, false);
let downward = tc::Plot::bars(x, y + 4, &other_columns, 3, peak, true);
// Each day is Some((truecolor, level)) or None. Levels: 0 zero, 1..=4 activity.
let calendar = tc::Plot::heatmap_levels(x, y, &days, &missing_colour);
// Fractions, with an optional elapsed-window marker. Keep exact values in text.
let quota = tc::Plot::meter(x, y, width, used, elapsed, &fill, &track, &marker);
// Measured category shares; keep their counts and legend in ordinary text.
let states = tc::Plot::stacked_bar(x, y, width, &shares);
// Smooth horizontal fills, keeping the same fractions and marker geometry.
let smooth_quota = tc::Plot::gradient_meter(x, y, width, used, elapsed, &fill, &track, &marker);
let smooth_states = tc::Plot::gradient_stacked_bar(x, y, width, &shares);
// Columns of stacked parts on one scale, with marks: a hollow `·` for a slot
// nobody measured, a `┆` above a top that is only a lower bound, a `│` divider.
let cycles = tc::Plot::stacked_columns(x, y, &[
    tc::Column::Stack { parts: vec![(100.0, used), (40.0, past_one)], open: None },
    tc::Column::Hollow(dim.clone()),
    tc::Column::Divider(grid.clone()),
    // A second figure on its own floor: `base` below `from`, the band above.
    tc::Column::Band { base: Box::new(tc::Column::Hollow(dim.clone())), from: 150.0, height: 20.0, colour: spend },
], height, peak);
```

`stacked_columns` is agent-usage's utilisation history (OPS-306). In text a cell
two parts fill between them is the lower one's eighth block on the upper one's
colour as a background, as a stacked bar shares a cell; pixels draw each part at
its exact height. A cell the parts leave partly empty, a cell three or more
parts share, and any shared cell under `NO_COLOR` or with an upper colour that
is not truecolour are drawn in one colour - the part holding most of the cell -
as an eighth block of the height they reach together, so text never shows more
of a cell filled than the pixels do. Callers must not rely on two parts being
told apart by colour in text; the widget's lines carry what each part was. A
`Band` draws a second figure from a floor of its own (`from`) rather than on top
of the stack, so a cycle's spend reads against the money row's label whatever
the cycle used; the column under it is cut at `from`. The marks are glyphs in text and small strokes in pixels, and the
widget states every one of them in its text lines too.

Bars do not interpolate between buckets. GitHub contributions and agent-usage's
Claude, Codex and Grok calendars all use the same gapless core heatmap renderer:
solid tiles fill each entire cell (8×16 pixels only when neither a cell-size
reply nor valid window pixel fields supply a size), matching the solid text blocks.
Measured zeroes use a dark fill;
missing days are blank. No outlines or dithering are used. Widgets own their colour ramps and activity scales;
core owns the shapes, spacing and both fallbacks. `Plot::heatmap` remains a
colour-only convenience wrapper using the same renderer with solid tiles.
Meters clamp the drawn fill to 0–100%, while
the widget's numeric label can still report an overage. Reference marks do not
change the measured fill. `Plot::ramped_meter` takes a colour per filled
cell. `gradient_meter` and `gradient_stacked_bar` instead
let core own the ramp: one colour per text cell, with readable colour stops.
Stacked gradients restart inside each category and retain the measured
boundaries. The original `meter` and `stacked_bar` remain solid for widgets
that need that treatment.

### Always text: meters and stacked bars

`Plot::meter`, `ramped_meter`, `gradient_meter`, `gradient_meter_between`,
`stacked_bar` and `gradient_stacked_bar` never become Kitty images. They are
drawn with eighth-cell block characters (`▏▎▍▌▋▊▉█`) and their colours in
every mode, and inside tmux they are not placeholders either. A one-row bar
gains nothing visible from pixels, and these are the plots that change most:
`agent-usage`'s pace marker follows the clock, so its quota meters re-uploaded
an image every frame, and `clocks`' countdown meters moved every second. That
was about 37 KB/s and 115 KB/s of raw image for a relay to forward.

A meter is whole cells, then one partial cell rounded to the nearest eighth,
then the track. The marker is one `┃` cell, with its background surround
cleared on the next cell. A stacked bar rounds each category's edge to an
eighth; a cell two categories share is the left one's partial block on the
right one's colour as a background, so the cell stays solid, and the next cell
clears that background (`CSI 49 m`). Without a truecolour pair the larger
share takes the whole cell, and a cell three or more categories share goes
whole to the largest of them. A category smaller than a cell can still lose its
sliver to its neighbours, as it did in whole cells. Fill colours are the same
ones the widget passed, so the contrast rule on the selected-row tint is
unchanged.

`Plot::sky` is the one picture that does become an image: a one-cell weather
drawing in the cell the glyph already occupies. Text mode, and any terminal
that has not accepted graphics, keeps that glyph. The row does not grow.

No image is animated either (OPS-204). `Plot::as_text()` makes any filled plot
text in every mode, and `is_text()` reports it. `github` and `linear` use it
for their flow charts while the bars dance on a `dance` placeholder and while
they settle onto the real values. An image of those bars was two uploads a
frame for as long as the figures were loading. Once the chart is still it is
pixels again.
`Plot::text_row(0)` exposes the exact fallback cells for composing labels or
alert frames without duplicating gradient or marker logic. No primitive
animates a value between API polls.

Collect plots in the same coordinate system as the body, then call
`in_viewport` after the scroll offset is clamped. Clip to the body room above
the footer. If a guarded body fails, discard its pending plots together with
its rows, so graphics cannot cover the error message.
For nested sections, `append_plot_rows(&mut rows, &mut plots, |local_plots| ...)`
appends returned text and offsets section-local plots by the existing row count.
It publishes neither if the section panics. Apply the viewport transform once,
after all sections are assembled. Stacked bars take normalized fractions that
sum to one; they are always text, with each category's edge rounded to an
eighth of a cell (see "Always text" above).

The widget owns its axis transform, sample aggregation, labels and colors.
For timed traces, set `Trace::positions` to horizontal fractions in `0..=1`,
one per value. Positions with no observation are omitted; an explicit `None`
value is a discontinuity. The shared geometry applies this distinction in
both Kitty pixels and Braille. Equal positions can draw a vertical segment.

Latency uses sparse bucket positions: reply-time jitter can leave an arrival
bucket empty without losing a ping, so an empty bucket does not break the line.
Each populated bucket aggregates its successful replies, even if it also contains
losses. A bucket containing only losses leaves a gap. Loss counts and events still
include every recorded loss; the bucket width and numeric statistics are unchanged.

All widget chart paths were reviewed for this distinction. `link` and `netwatch`
use ordered sample traces; `ports` and `tailnet` use ordered traffic samples.
GitHub, Actions, PRs, Linear and Vercel activity buckets represent event counts,
where empty buckets are legitimate zeroes. Calendar missing-day markers remain
explicit, and the other widgets do not bucket measured line traces. No global
interpolation or fill-forward rule is applied to these different data types.
The chart owns right alignment, line interpolation between adjacent measurements,
gap preservation, focused-trace priority and both rasterizers. `baseline` omits
idle runs, while preserving transitions to/from activity; netwatch uses this for
zero traffic. Do not use interpolation to manufacture operational readings.

`Plot::in_viewport` takes the same scroll offset and pinned header height as the
text body; its `room` argument excludes the header and footer. It returns no plot
when the region is offscreen. A plot wholly inside the pinned rows is returned
unchanged at every scroll, so a widget that pins a panel of charts above a
scrolling list (`procs`) passes its whole head height as `top` and the charts
stay with their text. Core rejects plots on the title row and still
sanitizes all widget text. Never embed graphics escapes in row strings or write
around `draw_plots`. `draw` remains the text-only API and clears former images
when a settings screen or other view takes over.

For animation, `animation_tick()` advances from monotonic elapsed time at 100 ms
intervals. Use it for spinners and loading decoration; source polling remains
independent. `FramePacer` provides deadline-based pacing for continuously animated
views. Matrix uses about 30 frames/second and elapsed-time movement; pauses do not
cause a burst of catch-up frames. API dashboards retain their existing loop and
poll rates, so this change does not promise 30 fps for those views.

## Widget review

All entries below receive capability-gated synchronized updates. Pixel charts
are implemented where useful below. The remaining column records validation
and intentional text presentation, not unimplemented widget migrations.

| Widget | Implemented in this change | Further useful visual work / reason to retain text |
| --- | --- | --- |
| `latency` | Shared pixel/Braille traces; logarithmic scale, gaps and focus preserved. The focused target's last plotted bucket, or the only target's, sits at the end of its line in pixel mode | Measure real-terminal readability with many overlapping targets |
| `link` | Shared pixel/Braille charts in list and detail; young-session alignment preserved | Validate dense connections and selected-trace contrast in real Kitty |
| `netwatch` | Shared bidirectional pixel/Braille charts in overview and details, including disk I/O; idle runs stay blank. The newest sample's rate sits at the end of each line in pixel mode | Profile busy process views with several changing plots |
| `matrix` | Deadline-paced ~30 fps; elapsed-time falling speed and glyph mutation | Keep glyphs as text; rasterizing the entire rain would add bandwidth and lose font rendering |
| `github` | Pixel PR-flow bars on board and account details once still; text while they dance or settle; contribution heatmap | Keep discrete day buckets and side-by-side figures; validate dense account boards |
| `linear` | Pixel created/completed bars and cycle burnup; board/detail progress and milestone meters and state distributions in eighth-cell text | Preserve exact scope/percentage labels; validate dense project details |
| `github-prs` | Pixel opened/merged daily charts and PR-state distribution; elapsed-time loading indicators | Keep review text, counts and tables selectable; unavailable series remain placeholders |
| `github-actions` | Pixel activity and recent-duration bars; elapsed-time running/loading indicators | Retain outcome colours, exact durations and status text |
| `vercel-deployments` | Pixel deployment activity and recent-build-duration bars; elapsed-time build indicators | Preserve scrolling and text logs; a spinner does not imply measured build progress |
| `agent-usage` | Eighth-cell text quota meters on summary and all vendor detail quota views; Claude/Codex/Grok gapless daily heatmaps | Preserve missing days, freshness, overages and pace labels; unmeasured allowances remain text |
| `mux-activity` | Measured agent-state distribution bar; elapsed-time working indicators, under every multiplexer | Keep status, selection and navigation as text; no invented progress. Under Luvus, retain coordination/evidence tables as text |
| `clocks` | Eighth-cell text countdown and pomodoro progress/overtime bars; OSC 66 clock face when the block fits | Block digits stay the fallback. A pane too narrow or too short for 2× keeps them, and the time is never cut to make a larger size fit |
| `months` | Synchronized text presentation; OSC 66 month headings when every heading in the band fits | Date cells stay text. One scale for the band, so a long name such as September keeps the row at ordinary size rather than overlapping the next month |
| `ports` | Pixel traffic bars in list and port detail, with independent up/down scales and held-history labels. An active list sparkline is a one-row line chart under the row text; quiet rows stay a dash and unmeasured cells stay dots | Keep the server table and unmeasured-history dots as text |
| `tailnet` | Shared pixel/Braille receive/send history in machine details. Board sparklines that are moving are one-row line charts under the row; a silent direction stays dotted, and the current rates stay beside the traces | Exact current rates stay beside traces |
| `disk` | One shared pixel/Braille read-up, write-down I/O chart under the disk table: the total of every disk until the disk section has focus, then the selected disk; each half keeps its own peak. macOS draws one combined trace. Filesystem fill meters are eighth-cell text | Keep the filesystem and disk tables as text; a narrow pane stacks each mount point above its figures rather than cutting the path |
| `procs` | Pixel/Braille load trace with an area, a heat ramp by height relative to the core count, the core count as a dashed reference and a dot on the newest point. Per-core bars stand in tracks as eighth-cell text in every mode; memory and swap bars are eighth-cell text, swap coloured by how full it is | Per-core bars stay text: as an image they re-uploaded every poll |
| Launcher | Synchronized updates; session renegotiation after child return | Retain text previews and keyboard navigation |

## OSC 8 hyperlinks

`tc::link(url, text)` wraps a title when `url` is an `https://` target with
no spaces and no controls. Any other target leaves the sanitized title
unlinked.

Clickable titles have a dashed underline when styled underline support has
been negotiated, or a plain underline otherwise, in both text and Kitty
mode. The mark ends before alignment padding and adjacent columns. A clip
closes both the underline and hyperlink so neither reaches the next column.

External build output is not widget markup. Vercel passes log lines and log
errors through `tc::source_text()` before wrapping: all terminal escapes,
including source-provided OSC 8 targets, are removed. Tabs become spaces.
`link()` sanitizes its visible label the same way, then adds the widget-owned
target. The final row sanitizer also closes any dangling link before the next
row, since an SGR reset alone does not end OSC 8.

All JSON API responses in the five linked widgets use `parse_source_json()`
at acquisition. It removes terminal escapes recursively from string values
before either main or detail views receive them, including commit subjects,
PR titles, issue names and API error messages. Source line breaks and tabs
are retained so first-line selection and text parsing keep their meaning.
HTTP refusal text is sanitized too. This boundary covers raw fields rendered
without `link()`, rather than relying on the detail-label helper alone.

`link()` prefixes the opener with a private per-process capability marker
generated from 128 bits of operating-system entropy. `inert()` accepts an
HTTPS opener only immediately after that marker; source-provided OSC 8 is
stripped in every widget, including copied agent-pane output. A marker is
retained through internal row sanitization and clipping, then removed by
`put_line()` before any bytes reach the terminal. Captured terminal output
therefore has no capability to replay. If entropy acquisition fails, `link()`
returns plain text. The helper's result must be rendered through core, not
printed directly.

The empty OSC 8 closer remains safe to retain. OSC 8 with another scheme,
and every other source OSC, is stripped with the rest of the non-colour
escapes. The sequence is zero width in `display_width`, `pad` and
`seg`. A clip that cuts the visible text appends the closer, so the next
column is not part of the target.

Widgets call `link` only in detail views where a key already copies that same
URL. Main dashboards and lists keep their titles as plain text. In Herdr,
Ctrl + left-click activates a link; regular clicks keep widget behaviour.
Widgets do not probe for OSC 8 and they do not branch on Kitty. A terminal that ignores
the sequence shows the same text; that is the defined fallback, so there is
nothing to negotiate first. Kitty, Ghostty, WezTerm, iTerm2, Konsole and
tmux 3.4+ are the protocol's audience. This workspace has no attached
graphical terminal. The PTY check reads the bytes on the label row, and
where a link sits in a real pane stays a release check, the same limit as
the graphics path above.

## Verification and compatibility limits

Run:

```sh
cargo test --workspace --all-targets
cargo build -p opscope-core --example terminal_probe
python3 core/tests/terminal_protocol.py
```

Set `OPSCOPE_PROBE_ARTIFACTS` to a directory to keep the decoded images the
PTY checks receive, for looking at by eye. RGBA is saved as `.rgba`. An
opaque `f=24` image is saved as `.rgb`, unchanged from the bytes that were
sent, and its `.size` line names that format after the width and height.

The protocol fixture is explicitly synthetic test data, not a widget. The PTY
tests emulate acknowledged/rejected graphics, synchronized-only and silent
terminals, fragmented/late replies, image errors, a shared-memory probe that
fails (the following image stays `t=d`) and one that succeeds (the following
image is `t=s`, and the object is gone after quit and panic; a fatal signal
does not unlink, because that call is not async-signal-safe), cached
frames, scrolling, resize, screen changes, suspend/resume, quit, panic and
signal cleanup. They also answer the keyboard-protocol query and check that
flag 1 is pushed on start, popped on exit, suspend, panic and a typed Ctrl-C,
Ctrl-Z or Ctrl-\, and pushed again after resume. They also emulate an OSC 99
answer and the three cursor reports of the text-sizing probe: a repeat
notification reuses one id, a terminal that did not answer still receives
OSC 9 and OSC 777, and a resize that makes the scaled sample wider than the
pane drops OSC 66. Cell-size checks verify reported dimensions,
window-pixel fallback, invalid/zero reports and a barren resize returning to
8×16; cell queries stay outside image chunks. They also check that HTTPS OSC 8 links are kept while HTTP OSC 8 and OSC 52 are stripped. Unit tests

cover shared geometry, gap/idle semantics, fractional bar heights, missing-day
markers, quota references, cropping, compression/chunking and input isolation,
plus the cell-size parser and the byte cap.
The fixture's `g` key shows synthetic bars, a calendar, a quota meter and a state distribution; the
PTY checks exercise both its pixel and text paths, and that the meter and the distribution stay text
in both. These tests verify emitted
bytes and state, not a terminal
emulator's implementation of them.

An outer Kitty terminal does not establish support inside Herdr, Luvus or tmux.
Inside tmux, detection reads `client_termtype` once at startup rather than
sending XTVERSION. A later reattach or a later change to `allow-passthrough`
is not noticed until the widget starts again. A hung read is abandoned after
250 ms. Placeholders are used when that string names Kitty 0.28.0 or newer,
Ghostty, or another allowlisted name, and `allow-passthrough` is `on` or
`all`. If either command fails, the name is unknown, or passthrough is `off`
or unreadable, charts stay on Braille. With several clients attached, tmux picks one. Herdr
is not wrapped. tmux needs `allow-passthrough on`, or `all` for a pane that
is not visible. Outside tmux the graphics query is not wrapped. A positive
reply still needs real visual checks for placement and pane clipping. Direct
Kitty, actual SSH, Herdr, Luvus and tmux visual validation remains a release
check; the managed test workspace has no attached graphical terminal. A
scroll or a pane move is expected to keep a placeholder image, and that was
not checked by eye. A static chart whose image was dropped stays blank until
the whole-frame upload fires, every 5 seconds. That upload is not a heal.

## Notices: the counter and the banner

Core draws a raised notice in every binary, `matrix` included, and no widget
places any of it (OPS-243). There are two pieces, and each goes where core
already owns the screen rather than where a widget would have to leave room.

**The counter goes on the top row**, after the title's `╸` and before the
version: `╺━ CLOCKS ━━━━╸ [!] 1 warning v2.2.0`. `draw` already cuts that
row short and appends the version after a reset, so nothing a widget hands
it can cover the counter either, and `title()` is already built short by
what `draw` will append - it now leaves room for both. The counter shortens
to `[!] 3 notices` and then `[!] 3` rather than overflow, and the shortest
always goes down: on a pane too narrow for both, the version stands down
first, the way it already does below about twenty-two columns, because the
counter is the one of the two a reader can act on. It is in the worst
level's colour, and a click on its cells opens the notices screen as `!`
does, so it is clickable in every widget without one of them registering
it - and, unlike a typed `!`, from inside a text field too, because a click
is never typing. A full-screen
animation keeps it too: `matrix` has no title, and its top row of rain is
cut for the counter exactly as for the version.

**The banner goes under the widget's frame**, on the bottom rows of the
pane. `size()` decides it once a frame - at most a quarter of the pane, and
nothing at all on a pane under ten rows - and returns the pane *less those
rows*. The widget lays itself out in what it was handed, exactly as on a
pane that much shorter: its body scrolls, its footer is pinned to the bottom
of its frame, and the rows it registers with `footer_at` are rows of that
frame. `draw` then appends the banner below. Why under rather than above the
footer, which is where widgets used to put it:

- **The footer and its click placements do not move.** Above the footer, the
  banner would have to be inserted at a row only the widget knows, and every
  hint the widget registered would shift by the banner's height under the
  pointer - the bug `footer_at` exists to prevent. Under it, the frame the
  widget drew is the top of the screen row for row, so a click lands on the
  hint the widget put there. No coordinate is translated anywhere.
- **A short pane scrolls rather than hides.** The widget never sees the
  banner's rows, so it cannot draw into them or under them; it sees a
  shorter pane and does what it already does at every height. The budget
  and the floor mean the banner stands down before content does: below ten
  rows it is not drawn, and the counter still says the notice is there.
  A widget that builds a section from the rows left over rather than
  scrolling it - `clocks`' world clock - calls `tc::needs_rows(n)` after
  `size()` with the height its content needs, and the banner takes only
  the rows above that. It is spent by the next `size()`, like `typing`.
- **Nothing is truncated.** Each notice is its title alone, wrapped whole by
  `error_rows()`; one that does not fit whole in the budget is left to the
  counter rather than cut.
- **It holds for widgets that never thought about it.** Detail screens,
  overlays, loading screens, the settings screen and `cannot_start` all get
  their height from `size()`, so all of them carry the banner. The OPS-195
  and OPS-212 reviews found five widgets whose detail screens had no
  banner or counter; that class of finding is gone.

`draw` adds the banner only when it is handed the height `size()` returned,
so a frame drawn at any other height is drawn without it, never over it.
`matrix` keeps falling through a banner arriving or leaving: it reseeds its
drops on a width change only, and a height change grows or shrinks the
field at the bottom. While the notices screen is up nothing is reserved or
stamped; it is the list they would repeat.

**`!` is answered in `Keyboard::poll`**, before the widget sees the key, and
the widget's next frame paints over the screen when it closes. A text field
- a filter box, a `/` search, the settings editor - calls
`keyboard.typing()` before `poll` on each pass it has the keyboard, and that
poll hands `!` back as a character. The flag is spent by the poll that reads
it, so a widget that closes its field without saying so cannot leave `!`
dead for the session.

Whether a `!` is text depends on the keys before it, and one read can hold
`/a!b`: the `/` opens the filter that makes the `!` a character. So `poll`
hands keys back only up to the next `!` or counter click and holds the rest
for the next poll, by which time the widget has acted on the `/` and said
`typing()`. Held keys make `wait` return at once, so the delay is one pass
of the loop.

Measured with the OPS-201 harness at 57x40 for 60 s after 6 s warm-up, the
counter and the banner change nothing a frame sends once they are on
screen: they are rows that do not change, and only rows that change are
sent.

## Keyboard protocol

Core asks `CSI ? u` in the same negotiation as graphics and synchronized
updates, before the primary device-attributes query, and it does this in text
mode too. A reply of `CSI ? <flags> u` inside the 800 ms window means the
terminal speaks the [Kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/).
Those flags are the mode currently in force, which is 0 until something
pushes, so any well-formed reply is enough. The two replies are independent:
device attributes do not answer the keyboard query, and a flags reply that
arrives after them, still inside the window, is support. Core then pushes
disambiguation only (`CSI > 1 u`, flag 1). A late reply, or a window that
ends with no keyboard reply, leaves the legacy decoder in place. Widgets
do not branch on this.

Flag 1 sends the Escape key as `CSI 27 u`. That sequence is finished, so the
key is delivered in the same poll instead of waiting to see whether a bare
ESC was the start of something else. A bare ESC is still held for one poll:
it is how every other sequence begins, and a torn arrow has to stay an arrow.
Ctrl, Alt and the editing keys are decoded from `CSI … u` into the names the
legacy bytes already produce — `esc`, `enter`, `tab`, `backspace`, `ctrl-y`,
`ctrl-e`, `ctrl-u`, and the character a legacy ESC prefix already yielded for
Alt. That includes a printable non-ASCII key: Alt+é is `é`, the same name as
ESC followed by é. Alt+`[` arrives as `[` instead of sitting in the buffer as
an unfinished control sequence. Keypad enter, digits and navigation use those
same legacy names (`enter`, `0`-`9`, the arrows, `home`, `end`, `pgup`,
`pgdn`). Release events are ignored, and so are functional keys this program
does not bind. Match arms in the widgets are unchanged, and so are text and
Braille.

Flag 1 reports Ctrl chords as `CSI … u` instead of the bytes the terminal
driver would have interpreted. Interrupt, quit and suspend follow the termios
saved when the keyboard was taken: they raise SIGINT, SIGQUIT and SIGTSTP
only when `ISIG` is set and the reconstructed byte is `VINTR`, `VQUIT` or
`VSUSP`. A disabled character (`_POSIX_VDISABLE`) or a remap such as
`intr = ^X` is honoured. With the usual defaults that is still Ctrl-C,
Ctrl-\ and Ctrl-Z (`CSI 99;5u`, `CSI 92;5u`, `CSI 122;5u`). SIGQUIT uses the
same restore path as SIGINT. The handler then calls `_exit(128 + SIGQUIT)`,
status 131. That is a normal exit, not a death by signal: a waiter does not
see `WIFSIGNALED`.

Software flow control follows that same saved termios. When `IXON` is set, a
report whose byte is `VSTOP` or `VSTART` is not handed to the widget as a key.
Core holds frames instead of stopping the tty: `draw` returns without writing,
and the same thread keeps reading. `VSTART` releases the hold and the next
draw paints the current frame. `VINTR` still raises SIGINT while output is
held. `tcflow` is not used. It would block the next redraw on this thread, and
on Linux a typed start character does not undo a programmatic stop. `IXON` is
checked before `ISIG`, which is the order the line discipline uses when one
byte is configured as both. With the usual defaults those keys are Ctrl-S and
Ctrl-Q. When `IXON` is clear, the same reports are ordinary keys.

`CSI < u` pops the mode on the same paths that already delete images: normal
exit, panic (dropping `Keyboard`), handing the terminal to another program,
and suspend (`SIGTSTP`). Resume queries again and pushes only if the terminal
answers again. A signal that exits pops as well, so the shell is not left
disambiguating. The push, the pop and the flag that records them are one
transition on the calling thread. `pthread_sigmask` blocks the signals that
pop until the flag and the bytes have both been updated. It does not block
those signals in any other thread.

The PTY fixture answers the query and checks the push and the pop. It does
not stand in for a real Kitty, Ghostty, WezTerm, iTerm2, foot, Alacritty or
Windows Terminal, which are the terminals that implement this flag. Text
sizing is negotiated in the same window and is covered below.

## Underlines

Tracked in [OPS-151](https://linear.app/stealth-company/issue/OPS-151/use-styled-and-coloured-underlines-to-mark-stale-partial-and-over), part of [OPS-147](https://linear.app/stealth-company/issue/OPS-147/build-the-next-round-of-kitty-terminal-improvements).

A value can carry an underline as a second signal beside its colour. Widgets call `tc::marked` and do not write the SGR themselves.

| Mark | Meaning | When the terminal acknowledges it |
|---|---|---|
| curly | the last poll is older than its interval | `CSI 4:3` |
| dashed | a window that has not completed, or a figure carried forward | `CSI 4:5` |
| coloured | a threshold this value has crossed | `CSI 58;2;255;214;140` on top of the underline |

`(255, 214, 140)` clears WCAG AA 4.5 against black and against the selected-row tints. The digits and labels do not change.

Startup sends an XTGETTCAP query for `Smulx` and `Setulc` with the graphics and synchronized-update queries. The same 800 ms window applies, and a late reply does not enable the styles. Until the terminal answers, the text stays as it was. A refusal, or a window that closes with no answer, falls back to a plain underline (`CSI 4`), which is what a terminal without underline styles already draws and which stays legible. Underline colour is sent only after `Setulc` is acknowledged; otherwise the plain underline keeps the existing foreground.

`latency`, `link` and `github-actions` use the marks. Each widget's README says which of its numbers takes which one. Agent-usage keeps its colour and textual freshness signals and does not use underlines in text or Kitty mode. The reusable `marked()` / `Marks` API is opt-in for future widgets; the contributor guide shows how to use it.

`seg()` underlines the content of a marked segment, leaving its leading and trailing whitespace unmarked without removing any alignment cells. For ` -35% `, only `-35%` takes the mark. Internal spaces in a phrase remain underlined, and the following segment never inherits the mark. The core regression test checks the SGR state at each character, including clipped values, all-padding segments and Unicode whitespace.

The PTY fixture checks the query, a positive reply (curly, dashed, and the coloured underline around the same three words) and a negative reply (a plain underline, same words). That is a byte check, not a Kitty window. Visual confirmation in Kitty, SSH, Herdr, Luvus and tmux is still outstanding.

Text sizing is enabled only after the cursor-position probe, and only for the
clock face and month headings. Legacy keyboard bindings remain the input
contract. These PTY checks verify emitted bytes, not a live Kitty drawing of
the scaled glyphs.

The sizing probe begins with a carriage return: column reports must be
1, 3, 5, so a buffered report beginning elsewhere cannot enable it.
OSC 99 is enabled only when our query identifier is echoed and the terminal
advertises both `title` and `body` payloads. A title-only or incomplete reply
keeps OSC 9/777 delivery. `a=report,-focus` is sent only for the actions
that reply listed, so an unadvertised `report` is not requested and
advertised focus is turned off.

Core-generated OSC 66 blocks carry the same private provenance marker as
core links; the marker is stripped before output. Raw or replayed source
sizing is discarded. Clipping counts the entire scaled block atomically,
and a block that extends beyond the frame width or height falls back to plain
text so it cannot wrap or scroll the pinned title.

Cell size is the xterm `CSI 16 t` report. It is separate from the keyboard
protocol above and from font sizing. Legacy keyboard bindings remain the
input contract. A HiDPI Kitty display has not been checked by eye; the PTY
fixture checks the bytes, not placement on a real screen.

### Input responsiveness

Interactive widget loops use `Keyboard::wait(timeout)` between frames. It waits
on terminal input and wakes immediately without consuming keys or capability
replies. The timeout retains the idle refresh cadence, but input no longer waits
behind an unconditional 200–400 ms sleep. Settings uses the same helper; matrix
retains its animation pacing. Buffered partial escapes use a short bounded wait.
Unchanged Kitty plots remain cached when only the selected row changes.

Cell-size replies carry no request ID. Resume keeps unread queries accounted
for. A missing or ambiguous reply triggers a retry; after expired accounting,
the first apparent response is quarantined and a follow-up query confirms the
current dimensions. Until then, charts use the window pixel fields or the
8×16 fallback rather than accepting a delayed old report. Silent terminals
retry at the 1.5-second query timeout, without blocking input or drawing.
