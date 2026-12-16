//! Shared chart geometry and optional inline Kitty images. Widgets never emit
//! protocol bytes and the same normalized measurements drive both backends.
use base64::Engine;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

mod canvas;
pub use canvas::{Canvas, Dot, DotStyle, Segment};

#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    /// Bottom-to-top fractions, already transformed to the widget's axis.
    /// None is a missing measurement: never join a line across it.
    pub values: Vec<Option<f64>>,
    /// Optional explicit horizontal fractions. Unobserved time positions
    /// need not be inserted as fake missing samples; None values still break
    /// the line. Both pixel and Braille renderers use these same positions.
    pub positions: Option<Vec<f64>>,
    pub colour: String,
    /// Omit idle runs at this normalized value (e.g. zero network traffic).
    /// Edges into/out of activity still reach the baseline.
    pub baseline: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineChart {
    pub traces: Vec<Trace>,
    /// Number of time slots across the axis; shorter traces align right.
    pub slots: usize,
    /// This trace wins overlapping text cells and is painted last in pixels.
    pub focus: Option<usize>,
}

impl LineChart {
    pub fn cells(&self, cols: usize, rows: usize) -> Vec<Vec<(String, u8)>> {
        self.cells_with(cols, rows, false)
    }

    /// The Braille cells, with every dot under each line set when `area`.
    fn cells_with(&self, cols: usize, rows: usize, area: bool) -> Vec<Vec<(String, u8)>> {
        let layers: Vec<_> = self
            .traces
            .iter()
            .map(|t| {
                let mut grid = braille_with_baseline(
                    &t.values,
                    self.slots,
                    cols,
                    rows,
                    t.baseline,
                    t.positions.as_deref(),
                );
                if area {
                    fill_below(&mut grid, cols, rows);
                }
                (t.colour.clone(), grid)
            })
            .collect();
        let mut cells = super::overlay(&layers, cols, rows);
        if let Some((colour, canvas)) = self.focus.and_then(|i| layers.get(i)) {
            for (y, row) in canvas.iter().enumerate() {
                for (x, mask) in row.iter().enumerate() {
                    if *mask != 0 {
                        cells[y][x] = (colour.clone(), *mask);
                    }
                }
            }
        }
        cells
    }
}

/// A value axis that holds still between samples.
///
/// A chart scaled to exactly what it shows rescales whenever its highest or
/// lowest sample changes, which on a live chart is most samples. Every
/// rescale moves every pixel, so Kitty mode sent the whole image again each
/// time, and the axis labels flickered. `hold` keeps the last range while
/// the data still fits inside it and it is not more than twice as wide as a
/// fresh fit would be, so a spike that has scrolled away lets the axis
/// tighten again. Units are whatever the widget plots in: latency and link
/// pass log₁₀ milliseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StickyRange {
    held: Option<(f64, f64)>,
}

impl StickyRange {
    /// `data` is the lowest and highest value that must be on the axis;
    /// `fresh` is the range the widget would choose for it from nothing,
    /// headroom included. Returns the range to draw.
    pub fn hold(&mut self, data: (f64, f64), fresh: (f64, f64)) -> (f64, f64) {
        let usable = |(lo, hi): (f64, f64)| lo.is_finite() && hi.is_finite() && hi > lo;
        if let Some(held) = self.held.filter(|held| usable(*held) && usable(fresh)) {
            let inside = held.0 <= data.0 && data.1 <= held.1;
            let tight = held.1 - held.0 <= 2.0 * (fresh.1 - fresh.0);
            if inside && tight {
                return held;
            }
        }
        self.held = usable(fresh).then_some(fresh);
        fresh
    }
}

/// A one-cell weather picture. Text mode keeps the glyph the widget named;
/// a terminal that accepted graphics draws this in that same cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sky {
    Clear,
    Partly,
    Overcast,
    Fog,
    Rain,
    Snow,
    Storm,
    Unknown,
}

/// A chart region in body coordinates. Use `in_viewport` after scrolling the
/// text body; it crops graphics without changing the plotted time/value range.
#[derive(Clone, Debug, PartialEq)]
pub struct Plot {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub chart: LineChart,
    fill: Option<Fill>,
    canvas: Option<Box<Canvas>>,
    first_row: usize,
    visible_rows: usize,
    /// Place the image under terminal text. Sparse plots only: a solid fill
    /// would hide the glyphs and fail the contrast rule.
    under_text: bool,
    /// The value range the widget's axis labels name, when it set one.
    axis: Option<(f64, f64)>,
    /// A weather picture for this cell. Absent on every other plot.
    sky: Option<Sky>,
    /// How a line chart is dressed beyond its strokes. Default: plain.
    look: Look,
}

/// A line chart's dressing: an area under each trace, a colour ramp by
/// height, a reference level and a mark on the newest point. Every one of
/// them is a function of the same samples and the same axis; none adds a
/// reading. Text and Braille draw the area, the ramp and the reference;
/// the mark is pixels only, since the widget's own label already sits at
/// the line's end in text.
#[derive(Clone, Debug, Default, PartialEq)]
struct Look {
    area: bool,
    /// (fraction of the axis, colour), ascending. Empty: trace colours.
    ramp: Vec<(f64, String)>,
    reference: Option<(f64, String)>,
    end_dot: bool,
}

impl Look {
    fn plain(&self) -> bool {
        *self == Look::default()
    }

    /// The ramp's colour at `value`, a fraction of the axis, or `fallback`
    /// when there is no ramp or a stop is not truecolour.
    fn rgb_at(&self, value: f64, fallback: [u8; 3]) -> [u8; 3] {
        let stops: Vec<(f64, [u8; 3])> = self
            .ramp
            .iter()
            .filter_map(|(at, c)| Some((*at, rgb(c)?)))
            .collect();
        if stops.is_empty() || stops.len() != self.ramp.len() {
            return fallback;
        }
        let v = finite_fraction(value);
        if v <= stops[0].0 {
            return stops[0].1;
        }
        for pair in stops.windows(2) {
            let ((a, ca), (b, cb)) = (pair[0], pair[1]);
            if v <= b {
                let t = if b > a { (v - a) / (b - a) } else { 1.0 };
                return mix_rgb(ca, cb, t);
            }
        }
        stops[stops.len() - 1].1
    }

    /// The ramp's colour at `value` as an escape; `fallback` when there is
    /// no ramp. A stop that is not truecolour (no colour at all, say) is
    /// used as it is, the nearest one below `value`.
    fn ink_at(&self, value: f64, fallback: &str) -> String {
        if self.ramp.is_empty() {
            return fallback.to_string();
        }
        if self.ramp.iter().all(|(_, c)| rgb(c).is_some()) {
            let [r, g, b] = self.rgb_at(value, [0; 3]);
            return super::rgb(r, g, b);
        }
        self.ramp
            .iter()
            .rev()
            .find(|(at, _)| *at <= value)
            .or(self.ramp.first())
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| fallback.to_string())
    }

    fn colours(&self) -> impl Iterator<Item = &String> {
        self.ramp.iter().map(|(_, c)| c).chain(self.reference.as_ref().map(|(_, c)| c))
    }
}

/// Radius, in pixels, of the mark `Plot::end_dot` puts on the newest point.
const DOT_RADIUS: f64 = 3.5;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rect {
    // Coordinates in terminal cells, with fractional edges.
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    colour: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Fill {
    rects: Vec<Rect>,
    text: Vec<Vec<(String, String)>>,
    // Rectangle index and its bright end. Ordinary fills remain solid;
    // gradient fills interpolate at pixel resolution inside that rectangle.
    gradients: Vec<(usize, [u8; 3])>,
    /// Drawn as eighth-cell text in every mode, never as an image. A
    /// one-row bar gains nothing visible from pixels, and meters are the
    /// plots that change most often: a pace marker follows the clock.
    always_text: bool,
}

impl Fill {
    fn row(&self, row: usize, cols: usize) -> String {
        let parts: Vec<_> = self.text[row]
            .iter()
            .map(|(c, t)| (c.as_str(), t.clone()))
            .collect();
        let mut text = super::seg(&parts, cols);
        if let Some((colour, trailer)) = self.text[row].last().filter(|(_, t)| t.is_empty()) {
            // seg clips at the cell budget, including zero-width resets.
            // A marker on the last cell must still reset before the label.
            text.push_str(colour);
            debug_assert!(trailer.is_empty());
        }
        text
    }
}

impl Plot {
    pub fn new(x: usize, y: usize, width: usize, height: usize, chart: LineChart) -> Self {
        Self {
            x,
            y,
            width,
            height,
            chart,
            fill: None,
            canvas: None,
            first_row: 0,
            visible_rows: height,
            under_text: false,
            axis: None,
            sky: None,
            look: Look::default(),
        }
    }

    /// One weather picture, in the cell the glyph already occupies.
    ///
    /// `glyph` is what text mode draws, in `ink`. Pixel mode replaces those
    /// cells with the picture and leaves the rest of the row alone, so the
    /// list does not grow when graphics are on.
    pub fn sky(x: usize, y: usize, sky: Sky, glyph: &str, ink: &str) -> Self {
        let width = super::display_width(glyph).max(1);
        let mut plot = Self::filled(
            x,
            y,
            width,
            1,
            Vec::new(),
            vec![vec![(ink.to_string(), glyph.to_string())]],
        );
        plot.sky = Some(sky);
        plot
    }

    /// Draw a line chart or canvas under the cell text instead of blanking it.
    ///
    /// Pixel mode keeps the glyphs and the selected-row tint. Inside tmux
    /// the blank cells of that rectangle are Unicode placeholders, so the
    /// image stays anchored to the text and the reading stays put. Braille
    /// and text mode still paint the chart the way they do today. Solid fills
    /// ignore it: text over a heatmap or a meter does not stay readable.
    pub fn under_text(mut self) -> Self {
        if self.fill.is_none() {
            self.under_text = true;
        }
        self
    }

    /// The value range this chart is scaled to, which the widget's axis
    /// labels name. A change of range is never held by the upload cap: the
    /// labels are text and change at once, so the strokes go with them.
    pub fn on_axis(mut self, lo: f64, hi: f64) -> Self {
        self.axis = Some((lo, hi));
        self
    }

    /// Fill under each trace down to the floor of the chart. In pixels the
    /// fill is the trace's colour fading from the top of the chart toward
    /// the floor, so a high reading carries a denser fill than a low one;
    /// in Braille every dot under the line is set. A gap stays empty in
    /// both: there is nothing under a sample nobody took.
    pub fn area(mut self) -> Self {
        if self.fill.is_none() {
            self.look.area = true;
        }
        self
    }

    /// Colour the strokes, and the area, by the height they are drawn at
    /// instead of by trace: `stops` are (fraction of the axis, colour),
    /// ascending, and the colour between two stops is mixed. A level means
    /// one colour wherever the chart reaches it, so a warning colour marks
    /// where on the axis it begins, not a guess about any one sample. In
    /// Braille each row of cells takes the colour at its middle.
    pub fn ramp(mut self, stops: Vec<(f64, String)>) -> Self {
        if self.fill.is_none() {
            let mut stops: Vec<_> = stops
                .into_iter()
                .filter(|(at, _)| at.is_finite())
                .map(|(at, c)| (at.clamp(0.0, 1.0), c))
                .collect();
            stops.sort_by(|a, b| a.0.total_cmp(&b.0));
            self.look.ramp = stops;
        }
        self
    }

    /// A horizontal reference at `at`, a fraction of the axis: a capacity,
    /// a limit, a target the widget labels on its axis. A thin line in
    /// pixels, drawn over the area and under the strokes; a dotted row of
    /// Braille in text, cut into the area where the area covers it.
    pub fn reference(mut self, at: f64, colour: &str) -> Self {
        if self.fill.is_none() && at.is_finite() {
            self.look.reference = Some((at.clamp(0.0, 1.0), colour.to_string()));
        }
        self
    }

    /// A dot on each trace's newest point, in pixels. Text has the widget's
    /// own reading at the end of the line already, so Braille is unchanged.
    pub fn end_dot(mut self) -> Self {
        if self.fill.is_none() {
            self.look.end_dot = true;
        }
        self
    }

    /// Discrete columns, one terminal cell per bucket. Both renderers share
    /// the same scale; downward bars retain fractional heights in pixels.
    pub fn bars(
        x: usize,
        y: usize,
        columns: &[(f64, String)],
        height: usize,
        peak: f64,
        down: bool,
    ) -> Self {
        let columns: Vec<_> = columns
            .iter()
            .map(|(v, c)| (if v.is_finite() { v.max(0.0) } else { 0.0 }, c.clone()))
            .collect();
        let peak = if peak.is_finite() && peak > 0.0 {
            peak
        } else {
            columns
                .iter()
                .map(|(v, _)| *v)
                .fold(0.0, f64::max)
                .max(f64::MIN_POSITIVE)
        };
        let text = if down {
            super::vbars_down(&columns, height, peak)
        } else {
            super::vbars(&columns, height, peak)
        };
        let rects = columns
            .iter()
            .enumerate()
            .filter(|(_, (v, _))| *v > 0.0)
            .map(|(i, (v, colour))| {
                let h = (v / peak).min(1.0) * height as f64;
                Rect {
                    x: i as f64,
                    y: if down { 0.0 } else { height as f64 - h },
                    width: 1.0,
                    height: h,
                    colour: colour.clone(),
                }
            })
            .collect();
        Self::filled(x, y, columns.len(), height, rects, text)
    }

    /// Upward bars, each standing in its own track: the full height of the
    /// scale drawn behind the bar in `track`, so an empty bar still shows
    /// how tall it could be. `None` is a gap between groups, with no
    /// track. In text the bar's partial cell is an eighth block on the
    /// track as its background, the way a stacked bar shares a cell; with
    /// no colour at all (`NO_COLOR`) the track is left out, since a
    /// background there would be drawn as reverse video and read as the
    /// bar. Not drawn as an image when `as_text` says so.
    pub fn bars_on_track(
        x: usize,
        y: usize,
        columns: &[Option<(f64, String)>],
        height: usize,
        peak: f64,
        track: &str,
    ) -> Self {
        let peak = if peak.is_finite() && peak > 0.0 { peak } else { 1.0 };
        let clean = |v: f64| if v.is_finite() { v.clamp(0.0, peak) } else { 0.0 };
        let behind = rgb(track).filter(|_| !super::theme::no_color());
        let mut rects = Vec::new();
        for (i, column) in columns.iter().enumerate() {
            let Some((v, colour)) = column else { continue };
            if behind.is_some() {
                rects.push(Rect { x: i as f64, y: 0.0, width: 1.0, height: height as f64, colour: track.to_string() });
            }
            let h = clean(*v) / peak * height as f64;
            if h > 0.0 {
                rects.push(Rect { x: i as f64, y: height as f64 - h, width: 1.0, height: h, colour: colour.clone() });
            }
        }
        let text = (0..height)
            .map(|r| {
                let top = peak * (height - r) as f64 / height as f64;
                let bottom = peak * (height - r - 1) as f64 / height as f64;
                // Each cell's ink and glyph; a run of cells with the same
                // ink is one segment, so a wide bar costs one escape a row.
                let mut line: Vec<(String, String)> = Vec::new();
                let mut background = false;
                for column in columns {
                    let (ink, ch) = match column {
                        None => (String::new(), ' '),
                        Some((v, colour)) => {
                            let v = clean(*v);
                            let ch = if v >= top {
                                '█'
                            } else if v <= bottom {
                                ' '
                            } else {
                                let step = ((v - bottom) / (top - bottom) * 8.0) as usize;
                                super::EIGHTHS[step.clamp(1, 8)]
                            };
                            match behind.filter(|_| ch != '█') {
                                Some([r, g, b]) => (format!("{colour}\x1b[48;2;{r};{g};{b}m"), ch),
                                None => (colour.clone(), ch),
                            }
                        }
                    };
                    let painted = ink.contains("\x1b[48;");
                    match line.last_mut() {
                        Some((last, text)) if last.trim_start_matches(super::NOBG) == ink => text.push(ch),
                        _ => {
                            let reset = if background && !painted { super::NOBG } else { "" };
                            line.push((format!("{reset}{ink}"), ch.to_string()));
                        }
                    }
                    background = painted;
                }
                if background {
                    line.push((super::NOBG.to_string(), String::new()));
                }
                line
            })
            .collect();
        Self::filled(x, y, columns.len(), height, rects, text)
    }

    /// Columns of stacked parts on one scale, one cell each: a utilisation
    /// history's bars, where a cycle is its use of the allowance, then what
    /// it used past one allowance, then the spend past that, each in its own
    /// colour. See [`Column`] for the marks a column can carry instead.
    ///
    /// In text a cell the stack passes through whole is `█`; the cell the
    /// top lands in is an eighth block; a cell two parts share is the lower
    /// one's eighth block on the upper one's colour as a background, the
    /// way a stacked bar shares a cell, with the background cleared after
    /// it. Without a truecolour pair the larger share takes the whole cell.
    /// Pixels draw the same parts at their exact heights.
    pub fn stacked_columns(x: usize, y: usize, columns: &[Column], height: usize, peak: f64) -> Self {
        let peak = if peak.is_finite() && peak > 0.0 { peak } else { 1.0 };
        let mut rects = Vec::new();
        let h = height as f64;
        // `clip` is where the column is cut: the plot's top, or a band's
        // floor for the column under it. Heights are always on `peak`.
        fn rects_of(column: &Column, x: f64, h: f64, peak: f64, clip: f64, rects: &mut Vec<Rect>) {
            let clean = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
            match column {
                Column::Gap => {}
                Column::Hollow(c) => rects.push(Rect { x: x + 0.35, y: h - 0.3, width: 0.3, height: 0.2, colour: c.clone() }),
                Column::Divider(c) => rects.push(Rect { x: x + 0.45, y: 0.0, width: 0.1, height: h, colour: c.clone() }),
                Column::Stack { parts, open } => {
                    let mut base = 0.0f64;
                    for (v, c) in parts {
                        let lo = base.min(clip);
                        base += clean(*v);
                        let hi = base.min(clip);
                        if hi > lo {
                            rects.push(Rect { x, y: h - hi / peak * h, width: 1.0, height: (hi - lo) / peak * h, colour: c.clone() });
                        }
                    }
                    if let Some(c) = open {
                        let top = base.min(clip) / peak * h;
                        if top < h {
                            let bottom = (h - top - 0.15).max(0.0);
                            let tall = 0.45f64.min(bottom);
                            rects.push(Rect { x: x + 0.4, y: bottom - tall, width: 0.2, height: tall, colour: c.clone() });
                        }
                    }
                }
                Column::Band { base, from, height, colour } => {
                    let from = from.clamp(0.0, clip);
                    rects_of(base, x, h, peak, from, rects);
                    let hi = (from + clean(*height)).min(clip);
                    if hi > from {
                        rects.push(Rect { x, y: h - hi / peak * h, width: 1.0, height: (hi - from) / peak * h, colour: colour.clone() });
                    }
                }
            }
        }
        for (i, column) in columns.iter().enumerate() {
            rects_of(column, i as f64, h, peak, peak, &mut rects);
        }
        let no_colour = super::theme::no_color();
        let text = (0..height)
            .map(|r| {
                let top = peak * (height - r) as f64 / h;
                let bottom = peak * (height - r - 1) as f64 / h;
                let mut line: Vec<(String, String)> = Vec::new();
                let mut background = false;
                for column in columns {
                    let (ink, ch) = column_cell(column, top, bottom, peak, r + 1 == height, no_colour);
                    let painted = ink.contains("\x1b[48;");
                    match line.last_mut() {
                        Some((last, text)) if !painted && !background && *last == ink => text.push(ch),
                        _ => {
                            let reset = if background && !painted { super::NOBG } else { "" };
                            line.push((format!("{reset}{ink}"), ch.to_string()));
                        }
                    }
                    background = painted;
                }
                if background {
                    line.push((super::NOBG.to_string(), String::new()));
                }
                line
            })
            .collect();
        Self::filled(x, y, columns.len(), height, rects, text)
    }

    /// A discrete calendar grid. `None` stays a blank missing-data cell, distinct
    /// from a measured zero (which the caller supplies with its zero colour).
    pub fn heatmap(
        x: usize,
        y: usize,
        cells: &[Vec<Option<String>>],
        missing_colour: &str,
    ) -> Self {
        let levels: Vec<_> = cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.as_ref().map(|colour| (colour.clone(), 4)))
                    .collect()
            })
            .collect();
        Self::heatmap_levels(x, y, &levels, missing_colour)
    }

    /// Calendar activity levels: 0 is measured zero, 1..=4 increasing
    /// activity. Callers supply the corresponding colour ramp. Solid tiles
    /// avoid font-dependent shading and tiny stipple patterns; None is blank.
    pub fn heatmap_levels(
        x: usize,
        y: usize,
        cells: &[Vec<Option<(String, u8)>>],
        missing_colour: &str,
    ) -> Self {
        let width = cells.iter().map(Vec::len).max().unwrap_or(0);
        let mut fill = Fill {
            rects: Vec::new(),
            text: Vec::new(),
            gradients: Vec::new(),
            always_text: false,
        };
        for (r, row) in cells.iter().enumerate() {
            let mut line = Vec::new();
            for c in 0..width {
                let Some((colour, _level)) = row.get(c).and_then(Option::as_ref) else {
                    line.push((missing_colour.into(), " ".into()));

                    continue;
                };
                line.push((colour.clone(), "█".into()));
                // Fill the entire cell, matching the gapless text blocks.
                fill.rects.push(Rect {
                    x: c as f64,
                    y: r as f64,
                    width: 1.0,
                    height: 1.0,
                    colour: colour.clone(),
                });
            }
            fill.text.push(line);
        }
        Self::filled(x, y, width, cells.len(), fill.rects, fill.text)
    }

    /// Adjacent measured fractions on one shared scale, with fractional
    /// pixel boundaries and the existing block-character fallback.
    pub fn stacked_bar(x: usize, y: usize, width: usize, parts: &[(f64, String)]) -> Self {
        let mut left = 0.0;
        let mut rects = Vec::new();
        for (i, (fraction, colour)) in parts.iter().enumerate() {
            let fraction = if fraction.is_finite() {
                fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let right = if i + 1 == parts.len() {
                1.0
            } else {
                (left + fraction).min(1.0)
            };
            if right > left {
                rects.push(Rect {
                    x: left * width as f64,
                    y: 0.0,
                    width: (right - left) * width as f64,
                    height: 1.0,
                    colour: colour.clone(),
                });
            }
            left = right;
        }
        let colours: Vec<_> = parts.iter().map(|(_, colour)| colour.clone()).collect();
        let text = stacked_cells(parts, width, |part, _, _| colours[part].clone());
        let mut plot = Self::filled(x, y, width, 1, rects, vec![text]);
        plot.fill.as_mut().unwrap().always_text = true;
        plot
    }

    /// `meter`, with a colour per filled cell: `cells[i]` paints cell `i`
    /// of the fill, so a ramp the text bar draws is drawn in pixels too.
    /// A slice shorter than the fill repeats its last colour; an empty one
    /// is the track. Text fallback is the same cells.
    /// A truecolour background followed by a truecolour foreground in `mark`
    /// gives the reference a dark surround in pixels and a background in text.
    pub fn ramped_meter(
        x: usize,
        y: usize,
        width: usize,
        fraction: f64,
        marker: Option<f64>,
        cells: &[String],
        track: &str,
        mark: &str,
    ) -> Self {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let marker = marker.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
        let cell = |i: usize| cells.get(i).or_else(|| cells.last());
        let mut rects = vec![Rect {
            x: 0.0,
            y: 0.0625,
            width: width as f64,
            height: 0.875,
            colour: track.into(),
        }];
        let filled_px = width as f64 * fraction;
        for i in 0..filled_px.ceil() as usize {
            let Some(colour) = cell(i) else { break };
            rects.push(Rect {
                x: i as f64,
                y: 0.0625,
                width: (filled_px - i as f64).min(1.0),
                height: 0.875,
                colour: colour.clone(),
            });
        }
        let mut marker_has_background = false;
        if let Some(at) = marker {
            let x = (at * width as f64).min((width as f64 - 0.25).max(0.0));
            // Keep the marker's position and width; paint its background on
            // either side, clipped to the bar. Do not send background SGR to
            // the foreground-only rasterizer or it falls back to text.
            let mut foreground = mark;
            if let Some((background, ink)) = mark.strip_prefix("\x1b[48;2;").and_then(|s| s.split_once('m')) {
                let background = format!("\x1b[38;2;{background}m");
                if rgb(&background).is_some() && rgb(ink).is_some() {
                    marker_has_background = true;
                    let left = (x - 0.25).max(0.0);
                    rects.push(Rect {
                        x: left,
                        y: 0.0625,
                        width: (x + 0.5).min(width as f64) - left,
                        height: 0.875,
                        colour: background,
                    });
                    foreground = ink;
                }
            }
            rects.push(Rect {
                x,
                y: 0.0625,
                width: 0.25,
                height: 0.875,
                colour: foreground.into(),
            });
        }
        // Whole cells, then one partial cell to the nearest eighth.
        let eighths = (fraction * width as f64 * 8.0).round() as usize;
        let (whole, part) = (eighths / 8, eighths % 8);
        let at = marker.map(|v| ((v * width as f64).round() as usize).min(width.saturating_sub(1)));
        let text = (0..width)
            .map(|i| {
                let reset = if marker_has_background && at.is_some_and(|at| i == at + 1) {
                    super::NOBG
                } else {
                    ""
                };
                let filled = |glyph: char| match cell(i) {
                    Some(colour) => (format!("{reset}{colour}"), glyph.to_string()),
                    None => (format!("{reset}{track}"), "░".into()),
                };
                if Some(i) == at {
                    (mark.into(), "┃".into())
                } else if i < whole {
                    filled('█')
                } else if i == whole && part > 0 {
                    filled(LEFT_EIGHTHS[part])
                } else {
                    (format!("{reset}{track}"), "░".into())
                }
            })
            .collect();
        let mut plot = Self::filled(x, y, width, 1, rects, vec![text]);
        plot.fill.as_mut().unwrap().always_text = true;
        plot
    }

    /// A measured fraction plus an optional reference position (e.g. elapsed
    /// quota window). Labels and percentages remain ordinary terminal text.
    /// A truecolour background followed by a truecolour foreground in `mark`
    /// gives the reference a dark surround in pixels and a background in text.
    pub fn meter(
        x: usize,
        y: usize,
        width: usize,
        fraction: f64,
        marker: Option<f64>,
        colour: &str,
        track: &str,
        mark: &str,
    ) -> Self {
        Self::ramped_meter(
            x,
            y,
            width,
            fraction,
            marker,
            &vec![colour.to_string(); width],
            track,
            mark,
        )
    }

    /// A smooth horizontal fill in its own hue. Core chooses readable
    /// colour stops and samples them per text cell or per Kitty pixel.
    /// Progress and marker geometry are the same as `meter`.
    pub fn gradient_meter(
        x: usize,
        y: usize,
        width: usize,
        fraction: f64,
        marker: Option<f64>,
        colour: &str,
        track: &str,
        mark: &str,
    ) -> Self {
        let (start, end) = gradient_stops(rgb(colour).unwrap_or([180, 200, 220]));
        Self::gradient_meter_between(x, y, width, fraction, marker, start, end, track, mark)
    }

    /// `gradient_meter` between two stops the caller chooses, for a hue the
    /// shared ramp would wash toward white. Each stop is still lifted to AA
    /// on the selected-row tint when it falls short, so a dark brand colour
    /// cannot make a bar unreadable where `gradient_meter`'s would not be.
    #[allow(clippy::too_many_arguments)]
    pub fn gradient_meter_between(
        x: usize,
        y: usize,
        width: usize,
        fraction: f64,
        marker: Option<f64>,
        start: [u8; 3],
        end: [u8; 3],
        track: &str,
        mark: &str,
    ) -> Self {
        let fraction = finite_fraction(fraction);
        let (start, end) = (readable_on_tint(start, 0.0), readable_on_tint(end, 0.0));
        // Every cell the fill touches, the partial one included.
        let filled = ((fraction * width as f64 * 8.0).round() as usize).div_ceil(8).max(usize::from(fraction > 0.0)).min(width);
        let cells: Vec<_> = (0..filled)
            .map(|i| colour_at(start, end, i as f64 / filled.saturating_sub(1).max(1) as f64))
            .collect();
        let mut plot = Self::ramped_meter(x, y, width, fraction, marker, &cells, track, mark);
        if width > 0 && marker.is_some_and(|v| v.is_finite()) && mark.starts_with("\x1b[48;2;") {
            // The marker can occupy the last cell, with labels immediately
            // after the bar. End its surround even when no next cell did.
            plot.fill.as_mut().unwrap().text[0].push((super::NOBG.into(), String::new()));
        }
        if width > 0 && fraction > 0.0 {
            let fill = plot.fill.as_mut().unwrap();
            let count = (fraction * width as f64).ceil() as usize;
            // Replace cell-sized fill rectangles with one measured region.
            // Marker rectangles stay after the fill and paint over it.
            fill.rects.drain(1..1 + count);
            fill.rects.insert(1, Rect {
                x: 0.0,
                y: 0.0625,
                width: width as f64 * fraction,
                height: 0.875,
                colour: colour_at(start, end, 0.0),
            });
            fill.gradients.push((1, end));
        }
        plot
    }

    /// Smooth within each measured category, keeping its own hue and the
    /// fractional boundaries of `stacked_bar`. The last category takes the
    /// rounding remainder in text, so the bar always occupies its width.
    pub fn gradient_stacked_bar(x: usize, y: usize, width: usize, parts: &[(f64, String)]) -> Self {
        let mut plot = Self::stacked_bar(x, y, width, parts);
        let fill = plot.fill.as_mut().unwrap();
        for (i, rect) in fill.rects.iter_mut().enumerate() {
            let (start, end) = gradient_stops(rgb(&rect.colour).unwrap_or([180, 200, 220]));
            rect.colour = colour_at(start, end, 0.0);
            fill.gradients.push((i, end));
        }
        let stops: Vec<_> = parts
            .iter()
            .map(|(_, colour)| gradient_stops(rgb(colour).unwrap_or([180, 200, 220])))
            .collect();
        fill.text[0] = stacked_cells(parts, width, |part, i, count| {
            let (start, end) = stops[part];
            colour_at(start, end, i as f64 / count.saturating_sub(1).max(1) as f64)
        });
        plot
    }

    /// A horizontal divider across `width` cells of one row.
    ///
    /// In Kitty it is a hairline `weight` of a cell tall through the row's
    /// middle, on a transparent ground, so it sits on whatever the pane
    /// shows behind it. Everywhere else it is `glyph` repeated in `colour`,
    /// which is why the two read as the same divider: `─` for a rule that
    /// heads something, `┈` for a lighter one between items. Decoration
    /// only - it carries no value - so it never needs a label.
    pub fn rule(x: usize, y: usize, width: usize, colour: &str, glyph: &str, weight: f64) -> Self {
        let weight = weight.clamp(0.02, 1.0);
        Self::filled(
            x,
            y,
            width,
            1,
            vec![Self::rect(0.0, 0.5 - weight / 2.0, width as f64, weight, colour)],
            vec![vec![(colour.to_string(), glyph.repeat(width))]],
        )
    }

    /// Draw this filled plot as text in every mode, never as an image.
    ///
    /// For values that move every frame, such as a `dance` placeholder or
    /// bars easing onto their real values: an image would be re-sent whole
    /// on each of those frames. Meters and stacked bars are always text
    /// already. A line chart ignores it.
    pub fn as_text(mut self) -> Self {
        if let Some(fill) = self.fill.as_mut() {
            fill.always_text = true;
        }
        self
    }

    /// Whether this plot is drawn as text in every mode.
    pub fn is_text(&self) -> bool {
        self.fill.as_ref().is_some_and(|fill| fill.always_text)
    }

    /// The same fallback cells `draw_plots` uses. A widget can compose
    /// labels or an alert frame without reimplementing the bar's colours,
    /// marker or background resets. Line charts have no stored text row.
    pub fn text_row(&self, row: usize) -> &[(String, String)] {
        self.fill.as_ref().and_then(|fill| fill.text.get(row))
            .map(Vec::as_slice).unwrap_or(&[])
    }

    pub(crate) fn filled(
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        rects: Vec<Rect>,
        text: Vec<Vec<(String, String)>>,
    ) -> Self {
        let mut plot = Self::new(
            x,
            y,
            width,
            height,
            LineChart {
                traces: Vec::new(),
                slots: 0,
                focus: None,
            },
        );
        plot.fill = Some(Fill { rects, text, gradients: Vec::new(), always_text: false });
        plot
    }

    /// A solid rectangle for a filled plot, in cells from the plot's top-left
    /// corner, fractional edges allowed: how core draws chrome - the theme
    /// picker's frame and shadow - as pixels in Kitty.
    pub(crate) fn rect(x: f64, y: f64, width: f64, height: f64, colour: &str) -> Rect {
        Rect { x, y, width, height, colour: colour.to_string() }
    }

    /// Every colour this plot carries, passed through `f`: how a chart built
    /// in one theme is drawn in another (`theme::recolour`).
    pub fn recoloured(mut self, f: &dyn Fn(&str) -> String) -> Plot {
        if let Some(canvas) = &mut self.canvas {
            for line in canvas.backdrop.iter_mut().chain(&mut canvas.segments) {
                line.colour = f(&line.colour);
            }
            for dot in &mut canvas.dots {
                dot.colour = f(&dot.colour);
            }
        }
        for trace in &mut self.chart.traces {
            trace.colour = f(&trace.colour);
        }
        for (_, colour) in &mut self.look.ramp {
            *colour = f(colour);
        }
        if let Some((_, colour)) = &mut self.look.reference {
            *colour = f(colour);
        }
        if let Some(fill) = &mut self.fill {
            for rect in &mut fill.rects {
                rect.colour = f(&rect.colour);
            }
            for row in &mut fill.text {
                for (colour, _) in row.iter_mut() {
                    *colour = f(colour);
                }
            }
        }
        self
    }

    /// `top` is the pinned header height; `room` excludes the footer.
    ///
    /// A plot wholly inside the pinned rows is pinned with them: it keeps
    /// its row and all of its height whatever the scroll, the way the text
    /// beside it does. A widget that pins a panel above a scrolling list
    /// would otherwise lose the panel's charts the moment it pinned them.
    pub fn in_viewport(mut self, scroll: usize, top: usize, room: usize) -> Option<Self> {
        if self.height > 0 && self.y.saturating_add(self.height) <= top {
            self.first_row = 0;
            self.visible_rows = self.height;
            return Some(self);
        }
        let start = top.saturating_add(scroll);
        let end = start.saturating_add(room);
        let first = self.y.max(start);
        let last = self.y.saturating_add(self.height).min(end);
        if first >= last {
            return None;
        }
        self.first_row = first - self.y;
        self.visible_rows = last - first;
        self.y = top + first - start;
        Some(self)
    }
}

/// Left-aligned partial blocks, in eighths of a cell: index 8 is a full cell.
const LEFT_EIGHTHS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];

/// The text cells of a stacked bar, to the nearest eighth of a cell.
///
/// Each category's edge is rounded to an eighth. A cell two categories
/// share is the left one's partial block on the right one's colour as a
/// background, so the cell stays solid and the boundary lands where the
/// share puts it; the next cell clears that background. A cell three or
/// more categories share goes whole to the largest of them. A category
/// smaller than a cell can lose its sliver to its neighbours, as in whole
/// cells.
/// `colour(part, i, count)` is category `part`'s colour for its `i`th of
/// `count` cells, so a gradient can restart inside each category.
fn stacked_cells(
    parts: &[(f64, String)],
    width: usize,
    colour: impl Fn(usize, usize, usize) -> String,
) -> Vec<(String, String)> {
    let total = width * 8;
    let mut edges = Vec::with_capacity(parts.len());
    let mut left = 0.0;
    for (i, (fraction, _)) in parts.iter().enumerate() {
        let fraction = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        left = if i + 1 == parts.len() { 1.0 } else { (left + fraction).min(1.0) };
        edges.push(((left * total as f64).round() as usize).min(total));
    }
    // The category covering eighth `e`.
    let at = |e: usize| edges.iter().position(|edge| e < *edge);
    // Cells a category touches, for its gradient.
    let span = |part: usize| {
        let start = if part == 0 { 0 } else { edges[part - 1] };
        let end = edges[part];
        if end <= start { (0, 0) } else { (start / 8, (end - 1) / 8 + 1) }
    };
    let mut out = Vec::with_capacity(width + 1);
    let mut background = false;
    for cell in 0..width {
        let reset = if background { super::NOBG } else { "" };
        background = false;
        let (Some(first), Some(last)) = (at(cell * 8), at(cell * 8 + 7)) else {
            out.push((reset.to_string(), " ".to_string()));
            continue;
        };
        let ink = |part: usize| {
            let (start, end) = span(part);
            colour(part, cell.saturating_sub(start), end - start)
        };
        if first == last {
            out.push((format!("{reset}{}", ink(first)), "█".into()));
            continue;
        }
        // Three or more categories in one cell: one partial block can only
        // show two, so the largest overlap takes the whole cell. A zero
        // share between two others occupies nothing and does not count.
        if (first + 1..last).any(|part| edges[part] > edges[part - 1]) {
            let overlap = |part: usize| {
                let start = if part == 0 { 0 } else { edges[part - 1] };
                edges[part].min(cell * 8 + 8).saturating_sub(start.max(cell * 8))
            };
            let widest = (first..=last).rev().max_by_key(|&part| overlap(part)).unwrap_or(first);
            out.push((format!("{reset}{}", ink(widest)), "█".into()));
            continue;
        }
        let share = edges[first] - cell * 8;
        let (fg, bg) = (ink(first), ink(last));
        match rgb(&bg) {
            Some([r, g, b]) => {
                background = true;
                out.push((format!("{reset}{fg}\x1b[48;2;{r};{g};{b}m"), LEFT_EIGHTHS[share].to_string()));
            }
            // No truecolour to paint behind it: the larger share takes the cell.
            None => out.push((format!("{reset}{}", if share >= 4 { fg } else { bg }), "█".into())),
        }
    }
    if background {
        out.push((super::NOBG.into(), String::new()));
    }
    out
}

/// Shared Braille rasterizer, also useful to widgets drawing small sparklines.
pub fn braille(values: &[Option<f64>], slots: usize, cols: usize, rows: usize) -> Vec<Vec<u8>> {
    braille_with_baseline(values, slots, cols, rows, None, None)
}

fn braille_with_baseline(
    values: &[Option<f64>],
    slots: usize,
    cols: usize,
    rows: usize,
    baseline: Option<f64>,
    positions: Option<&[f64]>,
) -> Vec<Vec<u8>> {
    let mut grid = vec![vec![0; cols]; rows];
    segments(
        values,
        slots,
        cols * 2,
        rows * 4,
        baseline,
        positions,
        |a, b| {
            raster(a, b, |x, y| {
                if x < cols * 2 && y < rows * 4 {
                    grid[y / 4][x / 2] |= super::BRAILLE[y % 4][x % 2];
                }
            });
        },
    );
    grid
}

/// Every Braille dot under the topmost dot of its dot column: the area
/// under a line. A column with no dot stays empty.
fn fill_below(grid: &mut [Vec<u8>], cols: usize, rows: usize) {
    for x in 0..cols * 2 {
        let bit = |y: usize| super::BRAILLE[y % 4][x % 2];
        let Some(top) = (0..rows * 4).find(|&y| grid[y / 4][x / 2] & bit(y) != 0) else {
            continue;
        };
        for y in top + 1..rows * 4 {
            grid[y / 4][x / 2] |= bit(y);
        }
    }
}

impl Plot {
    /// A line chart's Braille cells with its look applied: the area, the
    /// ramp by row and the reference row.
    fn line_cells(&self) -> Vec<Vec<(String, u8)>> {
        let (cols, rows) = (self.width, self.height);
        let look = &self.look;
        let mut cells = self.chart.cells_with(cols, rows, look.area);
        if look.plain() || rows == 0 {
            return cells;
        }
        if !look.ramp.is_empty() {
            let dots = (rows * 4 - 1).max(1) as f64;
            for (y, row) in cells.iter_mut().enumerate() {
                // The colour at the row's middle dot.
                let middle = 1.0 - (y as f64 * 4.0 + 1.5) / dots;
                let mut ink = None;
                for cell in row.iter_mut().filter(|cell| cell.1 != 0) {
                    cell.0 = ink.get_or_insert_with(|| look.ink_at(middle, &cell.0)).clone();
                }
            }
        }
        if let Some((at, colour)) = &look.reference {
            let dy = pixel_y(*at, rows * 4);
            let (row, bit) = (dy / 4, dy % 4);
            let dot = super::BRAILLE[bit][0];
            for x in 0..cols {
                // The dot above this one, to tell the area's inside from
                // the line along its top.
                let above = match bit {
                    0 => row > 0 && cells[row - 1][x].1 & super::BRAILLE[3][0] != 0,
                    _ => cells[row][x].1 & super::BRAILLE[bit - 1][0] != 0,
                };
                let cell = &mut cells[row][x];
                if cell.1 == 0 {
                    *cell = (colour.clone(), dot);
                } else if look.area && above && cell.1 & dot != 0 {
                    // Under the line: a dotted cut through the area.
                    cell.1 &= !dot;
                }
            }
        }
        cells
    }
}

/// Pixel row of a bottom-to-top chart fraction inside a bitmap `height` pixels tall.
///
/// Both renderers round against this height minus one. A label that rounds
/// against the cell count instead misses the stroke.
fn pixel_y(value: f64, height: usize) -> usize {
    ((1.0 - value.clamp(0.0, 1.0)) * (height - 1) as f64).round() as usize
}

/// Terminal row of a bottom-to-top chart fraction.
///
/// The stroke is placed in a bitmap `rows * cell_h` pixels tall, where
/// `cell_h` is the terminal's cell height, and that pixel falls into a
/// cell. A four-row chart at 20% of peak ends on row 3 when the cell is
/// 16 pixels; rounding against `rows - 1` puts a label on row 2.
pub fn line_row(value: f64, rows: usize) -> usize {
    if rows == 0 {
        return 0;
    }
    let (_, cell_h) = super::terminal::cell_size();
    let cell_h = cell_h.max(1);
    pixel_y(value, rows.saturating_mul(cell_h)) / cell_h
}

/// Terminal column of a left-to-right chart fraction.
///
/// The stroke rounds against `cols * cell_w - 1` pixels, the same width the
/// line raster uses, and that pixel falls into a cell. A label that assumes
/// the point is the rightmost cell sits past the stroke when later buckets
/// are gaps.
pub fn line_col(position: f64, cols: usize) -> usize {
    if cols == 0 {
        return 0;
    }
    let (cell_w, _) = super::terminal::cell_size();
    let cell_w = cell_w.max(1);
    let width = cols.saturating_mul(cell_w);
    let x = (position.clamp(0.0, 1.0) * width.saturating_sub(1) as f64).round() as usize;
    x / cell_w
}

fn segments(
    values: &[Option<f64>],
    slots: usize,
    w: usize,
    h: usize,
    baseline: Option<f64>,
    positions: Option<&[f64]>,
    mut emit: impl FnMut((usize, usize), (usize, usize)),
) {
    if w == 0 || h == 0 || slots == 0 {
        return;
    }
    let start = if positions.is_some() {
        0
    } else {
        values.len().saturating_sub(slots)
    };
    let values = &values[start..];
    let mut previous = None;
    for (i, value) in values.iter().enumerate() {
        let point = value.filter(|v| v.is_finite()).and_then(|v| {
            let age = values.len() - 1 - i;
            let x = if let Some(positions) = positions {
                let x = *positions.get(start + i)?;
                if !x.is_finite() || !(0.0..=1.0).contains(&x) {
                    return None;
                }
                (x * (w - 1) as f64).round() as usize
            } else {
                w - 1
                    - ((age as f64 * (w - 1) as f64) / slots.saturating_sub(1).max(1) as f64)
                        .round() as usize
            };
            let y = pixel_y(v, h);
            Some((x, y))
        });
        let idle = baseline.is_some()
            && *value == baseline
            && (previous.is_none() || i.checked_sub(1).is_some_and(|i| values[i] == baseline));
        if !idle {
            if let Some(p) = point {
                emit(previous.unwrap_or(p), p);
            }
        }
        previous = point;
    }
}

fn raster(a: (usize, usize), b: (usize, usize), mut dot: impl FnMut(usize, usize)) {
    let (mut x, mut y) = (a.0 as i64, a.1 as i64);
    let (x1, y1) = (b.0 as i64, b.1 as i64);
    let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
    let (sx, sy) = (if x < x1 { 1 } else { -1 }, if y < y1 { 1 } else { -1 });
    let mut err = dx + dy;
    loop {
        dot(x as usize, y as usize);
        if (x, y) == (x1, y1) {
            break;
        }
        let twice = err * 2;
        if twice >= dy {
            err += dy;
            x += sx;
        }
        if twice <= dx {
            err += dx;
            y += sy;
        }
    }
}

pub(crate) const MAX_PLOTS: usize = 32;
#[cfg(test)]
const CELL_W: usize = super::terminal::FALLBACK_CELL_W;
#[cfg(test)]
const CELL_H: usize = super::terminal::FALLBACK_CELL_H;
static LIVE: AtomicU32 = AtomicU32::new(0);
// Tests run in parallel in one process. A process-wide cache makes an
// unchanged chart look new because another test cleared it.
#[cfg(not(test))]
static CACHE: Mutex<Vec<CachedPlot>> = Mutex::new(Vec::new());
#[cfg(test)]
std::thread_local! {
    static CACHE: std::cell::RefCell<Vec<CachedPlot>> = const { std::cell::RefCell::new(Vec::new()) };
}
// At most 8 MiB across all slots. Larger crops compare by re-rasterizing
// the old plot rather than retaining another large pixel buffer.
const MAX_CACHED_RGBA: usize = 256 * 1024;

struct CachedPlot {
    plot: Plot,
    cols: usize,
    cell_size: (usize, usize),
    rgba: Option<Vec<u8>>,
    /// When this slot last sent its whole image or a large edit. Another
    /// large change waits until `FULL_UPLOAD_GAP` has passed.
    uploaded: Instant,
}

/// The least time between two whole-image uploads of one slot whose size
/// did not change. A chart that rescales or slides on every sample sent its
/// whole raster on every frame; a relay that forwards images decoded paid
/// that raw size each time. Changes in between are held, not dropped: the
/// first frame after the gap sends the chart as it is then.
const FULL_UPLOAD_GAP: Duration = Duration::from_secs(2);

#[cfg(not(test))]
fn full_upload_gap() -> Duration {
    FULL_UPLOAD_GAP
}

// Tests of the upload paths other than the cap send one change after
// another; the cap's own test turns it on.
#[cfg(test)]
thread_local! {
    static GAP: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

#[cfg(test)]
fn full_upload_gap() -> Duration {
    GAP.with(|gap| gap.get())
}

/// A changed rectangle is sent as a frame edit only while it is at most this
/// share of the image. Past that the whole image costs about the same and
/// replaces every pixel the terminal holds.
const EDIT_SHARE: f64 = 0.5;

/// An edit up to this share of the image is small and always goes: a sample
/// that moved at the end of a line. A larger one, such as a line chart sliding
/// by a slot whose pitch is not a whole number of pixels, counts against the
/// same gap as a whole image, or the strips sent every sample add up to more
/// than the capped whole images would have.
const SMALL_SHARE: f64 = 0.125;

impl CachedPlot {
    fn same_region(&self, plot: &Plot, cols: usize, cell_size: (usize, usize)) -> bool {
        self.plot.x == plot.x
            && self.plot.y == plot.y
            && self.cols == cols
            && self.cell_size == cell_size
            && self.plot.first_row == plot.first_row
            && self.plot.visible_rows == plot.visible_rows
    }

    #[cfg(test)]
    fn same_pixels(&self, plot: &Plot, cols: usize, cell_size: (usize, usize), rgba: &[u8]) -> bool {
        self.same_region(plot, cols, cell_size) && *self.held_pixels() == *rgba
    }

    /// The pixels the terminal holds for this slot: the retained buffer,
    /// or the cached plot rasterised again when it was too large to keep.
    fn held_pixels(&self) -> std::borrow::Cow<'_, [u8]> {
        match &self.rgba {
            Some(previous) => std::borrow::Cow::Borrowed(previous),
            None => std::borrow::Cow::Owned(raster_pixels(&self.plot, self.cols, self.cell_size.0, self.cell_size.1)),
        }
    }
}

/// Whether a host between this process and the terminal relays images to a
/// client of its own (Herdr). It forwards each placement and upload decoded,
/// so a re-place that a terminal does for free costs that client the image.
#[cfg(not(test))]
fn host_relays_images() -> bool {
    static RELAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RELAYS.get_or_init(|| super::shm::host_relays_images(|key| std::env::var(key).ok()))
}

#[cfg(test)]
thread_local! {
    static RELAYS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn host_relays_images() -> bool {
    RELAYS.with(|cell| cell.get())
}

/// Unchanged rows between two changed bands that still join them into one
/// rectangle. Each rectangle is its own command, so a sliver of rows is not
/// worth a second header and a second deflate stream.
const BAND_GAP: usize = 8;

/// The rectangles holding every pixel that differs, as `(x, y, w, h)` in the
/// image: one per band of changed rows, each as wide as its own changes.
/// Line charts change along their strokes, so a chart whose traces sit in a
/// few bands of its height changes in a few rectangles rather than one that
/// spans them all. Empty when the two are identical or not the same size.
fn changed_rects(old: &[u8], new: &[u8], img_w: usize, band_gap: usize) -> Vec<(usize, usize, usize, usize)> {
    if old.len() != new.len() || img_w == 0 || new.len() % (img_w * 4) != 0 {
        return Vec::new();
    }
    let img_h = new.len() / (img_w * 4);
    let mut rects: Vec<(usize, usize, usize, usize)> = Vec::new();
    // The band being grown: first row, last row, leftmost and rightmost pixel.
    let mut band: Option<(usize, usize, usize, usize)> = None;
    for y in 0..img_h {
        let row = y * img_w * 4..(y + 1) * img_w * 4;
        let (a, b) = (&old[row.clone()], &new[row]);
        if a == b {
            continue;
        }
        let differs = |(p, q): (&[u8], &[u8])| p != q;
        let first = a.chunks_exact(4).zip(b.chunks_exact(4)).position(differs).unwrap_or(0);
        let last = img_w - 1 - a.chunks_exact(4).rev().zip(b.chunks_exact(4).rev()).position(differs).unwrap_or(0);
        band = Some(match band {
            Some((top, bottom, left, right)) if y - bottom <= band_gap => (top, y, left.min(first), right.max(last)),
            Some((top, bottom, left, right)) => {
                rects.push((left, top, right + 1 - left, bottom + 1 - top));
                (y, y, first, last)
            }
            None => (y, y, first, last),
        });
    }
    if let Some((top, bottom, left, right)) = band {
        rects.push((left, top, right + 1 - left, bottom + 1 - top));
    }
    rects
}

/// The changed rectangles of a held image and the share of it they cover,
/// when together they are a small enough part of the image to edit.
fn edit_rects(old: &[u8], new: &[u8], img_w: usize, band_gap: usize) -> Option<(Vec<(usize, usize, usize, usize)>, f64)> {
    let rects = changed_rects(old, new, img_w, band_gap);
    let img_h = new.len() / (img_w * 4).max(1);
    let area: usize = rects.iter().map(|(_, _, w, h)| w * h).sum();
    let share = area as f64 / (img_w * img_h).max(1) as f64;
    (!rects.is_empty() && share <= EDIT_SHARE).then_some((rects, share))
}

/// The changed rectangles of a held image as edits of its root frame, when
/// together they are a small enough part of the image to be worth it.
/// Also returns the share of the image the edit covers.
#[cfg(test)]
fn rect_edit(old: &[u8], new: &[u8], img_w: usize, slot: usize) -> Option<(String, f64)> {
    edit_rects(old, new, img_w, BAND_GAP).map(|(rects, share)| (rect_payload(&rects, new, img_w, slot), share))
}

/// Frame edits writing `rects` of `new` over the held root frame.
fn rect_payload(rects: &[(usize, usize, usize, usize)], new: &[u8], img_w: usize, slot: usize) -> String {
    let mut out = String::new();
    for &(x, y, w, h) in rects {
        let mut raw = Vec::with_capacity(w * h * 4);
        for row in y..y + h {
            let start = (row * img_w + x) * 4;
            raw.extend_from_slice(&new[start..start + w * 4]);
        }
        out.push_str(&frame_payload(image_id(slot), x, y, w, h, &raw));
    }
    out
}

fn with_cache<R>(f: impl FnOnce(&mut Vec<CachedPlot>) -> R) -> R {
    #[cfg(test)]
    {
        CACHE.with(|cache| f(&mut cache.borrow_mut()))
    }
    #[cfg(not(test))]
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut cache)
    }
}

static PLACEMENT_SEQ: AtomicU32 = AtomicU32::new(1);
static PLACEMENTS: [AtomicU32; MAX_PLOTS] = [const { AtomicU32::new(1) }; MAX_PLOTS];
/// Set once a passthrough query is answered. Signal cleanup has to wrap
/// deletes the same way, and it cannot take a lock to find that out.
static PASSTHROUGH: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_passthrough(on: bool) {
    PASSTHROUGH.store(on, Ordering::Release);
}

fn passthrough_enabled() -> bool {
    PASSTHROUGH.load(Ordering::Acquire)
}

/// 0 unknown, 1 the terminal accepted a frame compose, 2 it refused.
static ANIMATION: AtomicU8 = AtomicU8::new(0);
/// Slots whose latest transmission was a frame edit. An error for one of
/// those is the frame op failing, which drops back to full uploads.
static FRAME_SLOTS: AtomicU32 = AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    static FRAMES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn image_id(slot: usize) -> u32 {
    // Five slot bits support a dense quota overview. A separate prefix
    // keeps these IDs clear of older 16-slot widgets in the same mux.
    0x60000000 | (((unsafe { libc::getpid() } as u32) & 0x1fffff) << 5) | slot as u32
}

/// Not a chart slot. A frame op on this image is the animation probe.
pub(crate) fn probe_id() -> u32 {
    0x20000000 | ((unsafe { libc::getpid() } as u32) & 0x0fff_ffff)
}

pub(crate) fn reset_animation() {
    ANIMATION.store(0, Ordering::Release);
}

pub(crate) fn set_animation(yes: bool) {
    ANIMATION.store(if yes { 1 } else { 2 }, Ordering::Release);
}

pub(crate) fn animation_ready() -> bool {
    ANIMATION.load(Ordering::Acquire) == 1
}

fn frames_ready() -> bool {
    #[cfg(test)]
    {
        return FRAMES.with(|cell| cell.get());
    }
    #[cfg(not(test))]
    {
        animation_ready()
    }
}

fn note_frame(slot: usize) {
    FRAME_SLOTS.fetch_or(1u32 << slot, Ordering::Release);
}

fn note_full(slot: usize) {
    FRAME_SLOTS.fetch_and(!(1u32 << slot), Ordering::Release);
}

pub(crate) fn frame_edit_pending(id: u32) -> bool {
    let slots = FRAME_SLOTS.load(Ordering::Acquire);
    (0..MAX_PLOTS).any(|slot| image_id(slot) == id && slots & (1u32 << slot) != 0)
}

#[cfg(test)]
pub(crate) fn clear_frame_edits() {
    FRAME_SLOTS.store(0, Ordering::Release);
}

/// `compose` and the frame-error replies share `FRAME_SLOTS`. Tests that
/// touch either hold this for the whole test.
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn testing_mark_frame(slot: usize) {
    note_frame(slot);
}

/// One-pixel image, a second frame copied from it, then a compose of that
/// frame onto the root. Terminals without animation answer ENOENT or EINVAL.
///
/// The frame and the compose ask for a reply (`q=0`). They used to carry
/// `q=1`, which suppresses `OK`, so a terminal that supports frames never
/// said so and every change stayed a whole upload. An `OK` turns edits on;
/// an error from either, arriving after it, turns them off again.
pub(crate) fn animation_probe() -> String {
    let id = probe_id();
    format!(
        "\x1b_Ga=t,f=24,t=d,s=1,v=1,i={id},q=1;AAAA\x1b\\\
         \x1b_Ga=f,f=24,t=d,s=1,v=1,i={id},c=1,X=1,z=-1,q=0;AAAA\x1b\\\
         \x1b_Ga=c,i={id},r=2,c=1,w=1,h=1,C=1,q=0\x1b\\"
    )
}

pub(crate) fn discard_probe() -> String {
    format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", probe_id())
}

pub(crate) fn owns_image(id: u32) -> bool {
    (0..MAX_PLOTS).any(|slot| image_id(slot) == id)
}

fn delete(slot: usize) -> String {
    format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", image_id(slot))
}

/// One placement only, keeping the image data. Each upload gets a fresh
/// placement id, and not every terminal drops the old placement when the
/// image id is re-transmitted, so the replaced frame would stay underneath.
fn delete_placement(slot: usize, placement: u32) -> String {
    format!("\x1b_Ga=d,d=i,i={},p={placement},q=2\x1b\\", image_id(slot))
}

/// Also called by the signal handler: only atomics and write(2), no locks,
/// formatting, allocation or shared references to a mutating image cache.
/// Shared memory is not unlinked here. `shm_unlink` is not async-signal-safe;
/// `cleanup` collects those objects on the ordinary path.
pub(crate) fn cleanup_signal() {
    let live = LIVE.swap(0, Ordering::AcqRel);
    let wrap = PASSTHROUGH.load(Ordering::Acquire);
    for slot in 0..MAX_PLOTS {
        if live & (1 << slot) == 0 {
            continue;
        }
        let mut raw = [0u8; 40];
        let prefix = b"\x1b_Ga=d,d=I,i=";
        raw[..prefix.len()].copy_from_slice(prefix);
        let mut pos = prefix.len();
        let id = image_id(slot);
        let mut divisor = 1_000_000_000;
        while divisor > 1 && id / divisor == 0 {
            divisor /= 10;
        }
        loop {
            raw[pos] = b'0' + ((id / divisor) % 10) as u8;
            pos += 1;
            if divisor == 1 {
                break;
            }
            divisor /= 10;
        }
        let suffix = b",q=2\x1b\\";
        raw[pos..pos + suffix.len()].copy_from_slice(suffix);
        pos += suffix.len();
        let mut out = [0u8; 80];
        let n = if wrap {
            wrap_graphics(&raw[..pos], &mut out)
        } else {
            out[..pos].copy_from_slice(&raw[..pos]);
            pos
        };
        unsafe {
            libc::write(libc::STDOUT_FILENO, out.as_ptr().cast(), n);
        }
    }
}

/// Double every ESC and surround the sequence with tmux's DCS passthrough.
/// The header ends at `tmux;`. Stack only: this runs from the signal handler.
fn wrap_graphics(raw: &[u8], out: &mut [u8]) -> usize {
    let header = b"\x1bPtmux;";
    out[..header.len()].copy_from_slice(header);
    let mut pos = header.len();
    for &byte in raw {
        if byte == 0x1b {
            out[pos] = 0x1b;
            pos += 1;
        }
        out[pos] = byte;
        pos += 1;
    }
    out[pos] = 0x1b;
    out[pos + 1] = b'\\';
    pos + 2
}

pub(crate) fn cleanup() {
    super::shm::release();
    cleanup_signal();
    with_cache(|cache| cache.clear());
}

/// Compose chart regions through core, preserving the sanitizer and header.
/// Returns text plus image deletion/transmission bytes for a single frame.
pub(crate) fn compose(
    rows: &[String],
    plots: &[Plot],
    w: usize,
    h: usize,
    kitty: bool,
    placeholders: bool,
    lost: bool,
    heal: bool,
) -> (Vec<String>, String, String) {
    let mut text = rows.to_vec();
    text.resize(h, String::new());
    let mut images = Vec::new();
    for plot in plots {
        if plot.y == 0
            || plot.x >= w
            || plot.y >= h
            || plot.width == 0
            || plot.height == 0
            || plot.width.saturating_mul(plot.height) > 1_000_000
        {
            continue;
        }
        let mut plot = plot.clone();
        plot.visible_rows = plot
            .visible_rows
            .min(h - plot.y)
            .min(plot.height.saturating_sub(plot.first_row));
        if plot.visible_rows == 0 {
            continue;
        }
        let cols = plot.width.min(w - plot.x);
        let fits_placeholder = !placeholders || (cols <= super::placeholder::LIMIT
            && plot.visible_rows <= super::placeholder::LIMIT);
        let use_pixels = kitty
            && plot.fill.as_ref().is_none_or(|f| !f.always_text)
            && fits_placeholder
            && images.len() < MAX_PLOTS
            && plot.width.saturating_mul(plot.height) <= super::terminal::max_plot_cells()
            && plot
                .fill
                .as_ref()
                .is_none_or(|f| f.rects.iter().all(|r| rgb(&r.colour).is_some()))
            && plot.chart.traces.iter().all(|t| rgb(&t.colour).is_some())
            && plot.canvas.as_ref().is_none_or(|canvas| canvas.has_rgb())
            && plot.look.colours().all(|c| rgb(c).is_some());
        let canvas_rows = plot.canvas.as_ref().filter(|_| !use_pixels)
            .map(|canvas| canvas.text(&plot, cols));
        let cells = if use_pixels || plot.fill.is_some() || canvas_rows.is_some() {
            Vec::new()
        } else {
            plot.line_cells()
        };
        // A line chart under the text keeps whatever the widget drew there:
        // an axis value, a rate, the tint. Blanking those cells is what
        // puts the image in a hole beside the label. Direct Kitty leaves
        // the cells alone and places the image at z=-1. A placeholder cell
        // cannot also hold a glyph, so the blanks become placeholders and
        // the glyphs stay. Braille and solid fills still replace the cells.
        let slot = images.len();
        let keep_text = use_pixels && plot.under_text && !placeholders;
        let overlay = use_pixels && plot.under_text && placeholders;
        for row in 0..plot.visible_rows {
            if keep_text {
                continue;
            }
            let content = if overlay {
                placeholders_keeping_text(&text[plot.y + row], plot.x, cols, image_id(slot), row)
            } else if use_pixels && placeholders {
                super::placeholder::placeholder_run(image_id(slot), row, cols)
            } else if use_pixels {
                " ".repeat(cols)
            } else if let Some(fill) = &plot.fill {
                fill.row(row + plot.first_row, cols)
            } else if let Some(rows) = &canvas_rows {
                rows[row].clone()
            } else {
                // A colour is written where it changes, not on every cell:
                // a filled or ramped chart is one colour a row, and the
                // escape is six times the size of the glyph it colours.
                let mut out = String::new();
                let mut last: Option<&str> = None;
                for (c, mask) in cells[row + plot.first_row].iter().take(cols) {
                    if last != Some(c.as_str()) && !(c.is_empty() && last.is_some()) {
                        out.push_str(c);
                        last = Some(c.as_str());
                    }
                    out.push(char::from_u32(0x2800 + *mask as u32).unwrap_or(' '));
                }
                out
            };
            text[plot.y + row] = replace_cells(&text[plot.y + row], plot.x, cols, &content);
        }
        if use_pixels {
            // Source width is kept for geometry; rasterization clips the crop.
            images.push(plot);
        }
    }
    let (before, after) = with_cache(|cache| {
    let wrap = placeholders || passthrough_enabled();
    // A host that relays images forwards a re-place as the image again, so
    // the periodic whole frame does not re-place there. A dropped image is
    // put back by `lost`, which resends it.
    let replace_on_heal = heal && !host_relays_images();
    let now = Instant::now();
    let mut before = String::new();
    let mut after = String::new();
    // One read for the frame: cache comparison, rasterization and upload
    // geometry must agree, including when a font-size change arrives.
    let (cell_w, cell_h) = super::terminal::cell_size();
    for slot in 0..cache.len().max(images.len()) {
        let plot = images.get(slot);
        let cols = plot.map_or(0, |p| p.width.min(w - p.x));
        if !lost && cache.get(slot).is_some_and(|c| {
            Some(&c.plot) == plot && c.cols == cols && c.cell_size == (cell_w, cell_h)
        }) {
            // The periodic whole frame repairs text another process may
            // have scrolled or covered. The terminal still holds the image,
            // so only its placement is put back, not the pixels.
            if let Some(plot) = images.get(slot).filter(|_| heal) {
                    if placeholders {
                        let rgba = raster_pixels(plot, cols, cell_w, cell_h);
                        before.push_str(&emit_graphics(&placeholder_transmit(plot, slot, w, cell_w, cell_h, &rgba), wrap));
                    } else if replace_on_heal {
                        after.push_str(&place(plot, slot, w));
                    }
            }
            continue;
        }
        let rgba = plot.map(|p| raster_pixels(p, cols, cell_w, cell_h));
        // What the terminal holds for this slot, when it is the same region:
        // every edit below is measured against it.
        let held = match (lost, cache.get(slot), plot) {
            (false, Some(cached), Some(next)) if cached.same_region(next, cols, (cell_w, cell_h)) =>
                Some(cached.held_pixels().into_owned()),
            _ => None,
        };
        if let (Some(cached), Some(plot), Some(rgba), Some(held)) =
            (cache.get_mut(slot), plot, rgba.as_deref(), held.as_deref())
        {
            // Time-dependent values can change without changing a pixel.
            // Upload acknowledgements must not start a redraw/upload loop.
            if held == rgba {
                // Pixels do not record z. Turning under_text on or off
                // has to re-place this id, or the stroke stays over the
                // label until the next heal.
                let z_changed = cached.plot.under_text != plot.under_text;
                cached.plot = plot.clone();
                if placeholders && heal {
                    before.push_str(&emit_graphics(&placeholder_transmit(plot, slot, w, cell_w, cell_h, rgba), wrap));
                } else if !placeholders && (replace_on_heal || z_changed) {
                    after.push_str(&place(plot, slot, w));
                }
                continue;
            }
        }
        // A one-sample slide edits the held image. Identical pixels already
        // returned above, so this only runs when the raster changed. Failing
        // that, the rectangle that changed is written over the held root
        // frame, when it is a small part of the image and the z is the same.
        // Whether this slot sent a large change less than a gap ago. Only
        // a change in the same region can be held: the terminal must still
        // be showing the image the cache names. A new axis range is not
        // held either, or the old strokes sit under the new labels.
        let recent = held.is_some()
            && cache.get(slot).is_some_and(|c| {
                plot.is_some_and(|p| p.axis == c.plot.axis)
                    && now.duration_since(c.uploaded) < full_upload_gap()
            });
        let edit = if !lost && frames_ready() {
            match (cache.get(slot), plot, rgba.as_deref()) {
                (Some(cached), Some(next), Some(bytes))
                    if cached.same_region(next, cols, (cell_w, cell_h)) =>
                    match frame_edit(&cached.plot, next, slot, w, (cell_w, cell_h), bytes) {
                        // A slide sends its new columns, never the image.
                        Some(slide) => Some((slide, false)),
                        None => {
                            let img_w = crop_px(next, cols, cell_w, cell_h).2;
                            // An opaque fill went up as RGB; a frame edit is
                            // RGBA, and that pairing was not seen to work, so
                            // it is uploaded whole instead.
                            let opaque = |p: &Plot, px: &[u8]| p.fill.is_some()
                                && !px.is_empty()
                                && px.chunks_exact(4).all(|px| px[3] == 255);
                            held.as_deref()
                                .filter(|old| !placeholders
                                    && cached.plot.under_text == next.under_text
                                    && !opaque(&cached.plot, old))
                                .and_then(|old| {
                                    // A canvas gets one rectangle spanning both
                                    // the old and new positions of a marker.
                                    let gap = if next.canvas.is_some() { usize::MAX } else { BAND_GAP };
                                    edit_rects(old, bytes, img_w, gap)
                                })
                                .map(|(rects, share)| {
                                    let large = share > SMALL_SHARE;
                                    // A large edit the cap holds is never
                                    // sent, so it is not compressed either.
                                    let edit = if recent && large {
                                        String::new()
                                    } else {
                                        rect_payload(&rects, bytes, img_w, slot)
                                    };
                                    (edit, large)
                                })
                        }
                    },
                _ => None,
            }
        } else {
            None
        };
        // A large change, edit or whole image, goes at most once per gap per
        // slot; until then the terminal keeps showing the image it holds, and
        // the cache still names that one, so the next frame compares against
        // what is really on screen. A small edit always goes.
        if recent && edit.as_ref().is_none_or(|(_, large)| *large) {
            if let Some(plot) = plot.filter(|_| replace_on_heal && !placeholders) {
                after.push_str(&place(plot, slot, w));
            }
            continue;
        }
        if let Some((edit, large)) = edit {
            note_frame(slot);
            after.push_str(&edit);
            if let Some(next) = plot {
                if replace_on_heal {
                    after.push_str(&place(next, slot, w));
                }
                if let Some(previous) = cache.get_mut(slot) {
                    previous.plot = next.clone();
                    previous.cols = cols;
                    previous.cell_size = (cell_w, cell_h);
                    if let Some(bytes) = rgba {
                        previous.rgba = (bytes.len() <= MAX_CACHED_RGBA).then_some(bytes);
                    }
                    if large {
                        previous.uploaded = now;
                    }
                }
            }
            continue;
        }
        note_full(slot);
        let mut replaced = None;
        if let Some(cached) = cache.get(slot) {
            // Clear the old region before text is repainted when scrolling
            // moves/crops it. Some multiplexers retain old placements on a=T.
            // Updates inside the same region still replace without a blank
            // interval, and identical pixels never reach this path.
            if lost || plot.is_none_or(|p| !cached.same_region(p, cols, (cell_w, cell_h))) {
                before.push_str(&emit_graphics(&delete(slot), wrap));
            } else if !placeholders {
                replaced = Some(PLACEMENTS[slot].load(Ordering::Acquire));
            }
            super::shm::retire_id(image_id(slot));
        }
        if let (Some(plot), Some(rgba)) = (plot, rgba) {
            // Set before writing: a signal during transmission must clean it up.
            LIVE.fetch_or(1 << slot, Ordering::Release);
            if placeholders {
                before.push_str(&emit_graphics(&placeholder_transmit(plot, slot, w, cell_w, cell_h, &rgba), wrap));
            } else {
                // An under-text chart carries z=-1 on its own upload, so it
                // never sits over its labels and needs no second placement.
                after.push_str(&emit_graphics(&image_rgba(plot, slot, w, cell_w, cell_h, &rgba), wrap));
            }
            if let Some(old) = replaced {
                after.push_str(&delete_placement(slot, old));
            }
            let cached = CachedPlot {
                plot: plot.clone(),
                cols,
                cell_size: (cell_w, cell_h),
                rgba: (rgba.len() <= MAX_CACHED_RGBA).then_some(rgba),
                uploaded: now,
            };
            if let Some(previous) = cache.get_mut(slot) {
                *previous = cached;
            } else {
                cache.push(cached);
            }
        } else {
            LIVE.fetch_and(!(1 << slot), Ordering::Release);
        }
    }
    cache.truncate(images.len());
    (before, after)
    });
    (text, before, after)
}

/// Placeholder cells for the blanks in an under-text plot. The widget's
/// glyphs stay, with the colour that applied to them. A placeholder paints
/// the image id as the foreground, so the next glyph re-applies its own
/// colour, or a reset when it never had one.
fn placeholders_keeping_text(row: &str, x: usize, cols: usize, id: u32, image_row: usize) -> String {
    let row = super::inert(row);
    let mut out = String::new();
    let mut column = 0usize;
    let mut active = String::new();
    let mut dirty = false;
    let mut after_placeholder = false;
    let mut chars = row.chars().peekable();
    while column < x + cols {
        let Some(c) = chars.next() else {
            break;
        };
        if c == '\x1b' {
            let mut seq = String::from("\x1b");
            for c in chars.by_ref() {
                seq.push(c);
                if c == 'm' {
                    break;
                }
            }
            active.push_str(&seq);
            dirty = true;
            continue;
        }
        let source_placeholder = c == super::placeholder::PLACEHOLDER;
        if source_placeholder {
            while chars
                .peek()
                .copied()
                .is_some_and(super::placeholder::is_placeholder_diacritic)
            {
                chars.next();
            }
        }
        let width = if source_placeholder {
            1
        } else {
            unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
        };
        if width == 0 {
            if (x..x + cols).contains(&column.saturating_sub(1)) && !after_placeholder {
                out.push(c);
            }
            continue;
        }
        if column < x + cols && column + width > x {
            let blank = c == ' ' || source_placeholder;
            // A wide glyph that starts outside the rectangle, or hangs past
            // it, is not one cell we can keep. Those columns become
            // placeholders so the row stays `cols` wide.
            let fits = column >= x && column + width <= x + cols;
            if blank || !fits {
                let start = column.max(x);
                let end = (column + width).min(x + cols);
                for col in start..end {
                    out.push_str(&super::placeholder::placeholder_cell(id, image_row, col - x));
                }
                after_placeholder = true;
                dirty = true;
            } else if dirty {
                if active.is_empty() {
                    if after_placeholder {
                        out.push_str(super::RST);
                    }
                } else {
                    out.push_str(&active);
                }
                dirty = false;
                after_placeholder = false;
                out.push(c);
            } else {
                after_placeholder = false;
                out.push(c);
            }
        }
        column += width;
    }
    while column < x + cols {
        if column >= x {
            out.push_str(&super::placeholder::placeholder_cell(id, image_row, column - x));
        }
        column += 1;
    }
    out
}

fn replace_cells(row: &str, x: usize, width: usize, replacement: &str) -> String {
    let row = super::inert(row);
    let mut out = String::new();
    let mut column = 0;
    let mut inserted = false;
    let mut rest = row.as_str();
    while !rest.is_empty() {
        if rest.as_bytes()[0] == 0x1b {
            // An https OSC 8 has no `m` of its own; stopping at the first
            // one cuts the URL and counts the rest as columns. `markup_len`
            // is the same scan `inert` uses, and it consumes the whole
            // sequence.
            let n = super::markup_len(rest).unwrap_or(1);
            out.push_str(&rest[..n]);
            rest = &rest[n..];
            continue;
        }
        let c = rest.chars().next().unwrap();
        rest = &rest[c.len_utf8()..];
        // A placeholder cell is one column whatever unicode-width says of
        // U+10EEEE, and the diacritics after it are part of that cell.
        let placeholder = c == super::placeholder::PLACEHOLDER;
        let size = if placeholder {
            1
        } else {
            unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
        };
        if column >= x && !inserted {
            out.push_str(replacement);
            out.push_str(super::RST);
            inserted = true;
        }
        let keep = column < x || column >= x + width;
        if keep {
            out.push(c);
        }
        if placeholder {
            while let Some(mark) = rest
                .chars()
                .next()
                .filter(|m| super::placeholder::is_placeholder_diacritic(*m))
            {
                rest = &rest[mark.len_utf8()..];
                if keep {
                    out.push(mark);
                }
            }
        }
        column += size;
    }
    if !inserted {
        out.push_str(&" ".repeat(x.saturating_sub(column)));
        out.push_str(replacement);
        out.push_str(super::RST);
    }
    out
}

/// One column of [`Plot::stacked_columns`].
#[derive(Clone, Debug, PartialEq)]
pub enum Column {
    /// Parts stacked from the floor, each (height on the plot's scale,
    /// colour). `open` marks the top as a lower bound - the figure is at
    /// least this - with a short dashed stroke above it in that colour:
    /// `┆` in text.
    Stack { parts: Vec<(f64, String)>, open: Option<String> },
    /// A slot with nothing measured in it: a dot on the floor, `·`.
    Hollow(String),
    /// A thin rule the full height of the plot, `│`: a boundary between two
    /// runs of columns, such as a change of plan.
    Divider(String),
    /// Nothing at all.
    Gap,
    /// `base` below `from` on the scale, and above it a band of its own: one
    /// part of `height` in `colour`, standing on `from` rather than on the
    /// top of `base`. A second figure on a scale of its own - a cycle's
    /// spend over its use of the allowance - so equal amounts stand equally
    /// tall whatever is under them, and a hollow `base` keeps its `·`.
    /// `base` is cut at `from`; its open mark gives way to a band that is
    /// drawn in the same cell.
    Band { base: Box<Column>, from: f64, height: f64, colour: String },
}

/// One text cell of a [`Column`] between `bottom` and `top` on the scale:
/// its ink (with a background where two parts share it) and its glyph.
fn column_cell(column: &Column, top: f64, bottom: f64, peak: f64, floor: bool, no_colour: bool) -> (String, char) {
    match column {
        Column::Band { base, from, height, colour } => {
            let from = from.clamp(0.0, peak);
            let hi = (from + height.max(0.0)).min(peak);
            if hi > bottom && from < top && hi > from {
                // A band starting inside this cell on a base that reaches
                // it is one stack here: the base's parts cut at `from`,
                // and the band on top, so the base keeps its share.
                if let (Column::Stack { parts, .. }, true) = (base.as_ref(), from > bottom) {
                    let mut cut = Vec::new();
                    let mut reach = 0.0f64;
                    for (v, c) in parts {
                        let v = if v.is_finite() { v.max(0.0) } else { 0.0 };
                        let v = v.min(from - reach);
                        if v > 0.0 {
                            cut.push((v, c.clone()));
                            reach += v;
                        }
                    }
                    if reach >= from {
                        cut.push((hi - from, colour.clone()));
                        let joined = Column::Stack { parts: cut, open: None };
                        return column_cell(&joined, top, bottom, hi, floor, no_colour);
                    }
                }
                // Where the band ends in this cell, as a stack's top shows.
                let k = (((hi.min(top) - bottom) / (top - bottom) * 8.0).round() as usize).clamp(1, 8);
                return (colour.clone(), super::EIGHTHS[k]);
            }
            column_cell(base, top, bottom, from, floor, no_colour)
        }
        Column::Gap => (String::new(), ' '),
        Column::Hollow(c) => (c.clone(), if floor { '·' } else { ' ' }),
        Column::Divider(c) => (c.clone(), '│'),
        Column::Stack { parts, open } => {
            // (lower edge, upper edge, colour) of each part, on the scale.
            let mut spans = Vec::new();
            let mut base = 0.0f64;
            for (v, c) in parts {
                let v = if v.is_finite() { v.max(0.0) } else { 0.0 };
                if v > 0.0 {
                    spans.push((base.min(peak), (base + v).min(peak), c.as_str()));
                }
                base += v;
            }
            let total = base.min(peak);
            let cell = top - bottom;
            if total <= bottom {
                // The open mark sits in the first empty cell above the top.
                return match open.as_ref().filter(|_| total > bottom - cell) {
                    Some(c) => (c.clone(), '┆'),
                    None => (String::new(), ' '),
                };
            }
            let inside: Vec<(f64, f64, &str)> = spans
                .iter()
                .filter(|(lo, hi, _)| *hi > bottom && *lo < top)
                .map(|(lo, hi, c)| (lo.max(bottom), hi.min(top), *c))
                .collect();
            let eighths = |v: f64| ((v / cell * 8.0).round() as usize).min(8);
            match inside.as_slice() {
                [] => (String::new(), ' '),
                [(_, hi, c)] => (c.to_string(), super::EIGHTHS[eighths(hi - bottom).max(1)]),
                many => {
                    // How high the parts reach in this cell, together.
                    let filled = eighths(many.iter().map(|(_, hi, _)| *hi).fold(bottom, f64::max) - bottom).max(1);
                    let two_full = match many {
                        [(_, lower_hi, lower), (_, _, upper)] => {
                            let k = eighths(lower_hi - bottom);
                            rgb(upper)
                                .filter(|_| !no_colour && filled == 8 && (1..8).contains(&k))
                                .map(|[r, g, b]| (format!("{lower}\x1b[48;2;{r};{g};{b}m"), super::EIGHTHS[k]))
                        }
                        _ => None,
                    };
                    // Two parts filling the cell: the lower one's block on
                    // the upper one's colour. Otherwise - a cell they leave
                    // partly empty, three or more parts, or no truecolour -
                    // the whole height they reach, in the colour of the part
                    // that holds most of it, so text never shows more of the
                    // cell filled than the pixels do.
                    two_full.unwrap_or_else(|| {
                        let dominant = many
                            .iter()
                            .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
                            .map_or("", |(_, _, c)| c);
                        (dominant.to_string(), super::EIGHTHS[filled])
                    })
                }
            }
        }
    }
}

fn rgb(colour: &str) -> Option<[u8; 3]> {
    let s = colour.strip_prefix("\x1b[38;2;")?.strip_suffix('m')?;
    let mut values = s.split(';').map(str::parse::<u8>);
    let colour = [
        values.next()?.ok()?,
        values.next()?.ok()?,
        values.next()?.ok()?,
    ];
    values.next().is_none().then_some(colour)
}

fn finite_fraction(fraction: f64) -> f64 {
    if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 }
}

fn mix_rgb(start: [u8; 3], end: [u8; 3], t: f64) -> [u8; 3] {
    std::array::from_fn(|i| (start[i] as f64 + (end[i] as f64 - start[i] as f64) * t.clamp(0.0, 1.0)).round() as u8)
}

fn colour_at(start: [u8; 3], end: [u8; 3], t: f64) -> String {
    let [r, g, b] = mix_rgb(start, end, t);
    super::rgb(r, g, b)
}

fn luminance(colour: [u8; 3]) -> f64 {
    colour.into_iter().zip([0.2126, 0.7152, 0.0722]).map(|(c, weight)| {
        let c = c as f64 / 255.0;
        weight * if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }).sum()
}

fn gradient_stops(hue: [u8; 3]) -> ([u8; 3], [u8; 3]) {
    // Clocks' brighter ramp, shared by every horizontal bar. Lift a darker
    // provider/category hue just enough for AA on the selected-row tint;
    // the terminal background is darker and clears the same threshold.
    let t = lift_for_tint(hue, 0.15);
    (mix_rgb(hue, [255; 3], t), mix_rgb(hue, [255; 3], (t + 0.45).min(1.0)))
}

/// How far toward white `hue` has to go, starting from `from`, to reach AA
/// on the selected-row tint.
fn lift_for_tint(hue: [u8; 3], from: f64) -> f64 {
    let minimum = 4.5 * (luminance([38, 56, 76]) + 0.05) - 0.05;
    let mut t = from;
    while t < 1.0 && luminance(mix_rgb(hue, [255; 3], t)) < minimum {
        t = (t + 0.01_f64).min(1.0);
    }
    t
}

/// `hue` itself when it already reads on the tint, otherwise lifted only as
/// far as it must be.
fn readable_on_tint(hue: [u8; 3], from: f64) -> [u8; 3] {
    mix_rgb(hue, [255; 3], lift_for_tint(hue, from))
}

#[cfg(test)]
thread_local! {
    static ALLOCATED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn alloc_bytes(n: usize) -> Vec<u8> {
    #[cfg(test)]
    ALLOCATED.with(|cell| cell.set(cell.get().saturating_add(n)));
    vec![0u8; n]
}

/// Pixel origin and size of the visible crop. Geometry stays in the full
/// chart; only this rectangle is allocated and stroked. Columns are the
/// left-hand pane clip, rows the scrolled window.
fn crop_px(
    plot: &Plot,
    cols: usize,
    cell_w: usize,
    cell_h: usize,
) -> (usize, usize, usize, usize) {
    let cols = cols.min(plot.width);
    let row0 = plot.first_row.min(plot.height);
    let rows = plot.visible_rows.min(plot.height - row0);
    (0, row0 * cell_h, cols * cell_w, rows * cell_h)
}

const SUN: [u8; 3] = [255, 196, 64];
const CLOUD: [u8; 3] = [206, 220, 234];
const RAIN: [u8; 3] = [110, 176, 230];
const SNOW: [u8; 3] = [236, 244, 255];
const BOLT: [u8; 3] = [255, 214, 80];
const FOG: [u8; 3] = [176, 192, 206];

/// A weather picture at the crop's pixel size. Shapes are fractions of the
/// cell, so a taller cell stays a picture rather than a stretched stamp.
fn paint_sky(buf: &mut [u8], w: usize, h: usize, sky: Sky) {
    match sky {
        Sky::Clear => sun(buf, w, h, 0.50, 0.50, 0.30),
        Sky::Partly => {
            sun(buf, w, h, 0.34, 0.36, 0.22);
            cloud(buf, w, h, 0.60, 0.64, 0.78);
        }
        Sky::Overcast => cloud(buf, w, h, 0.50, 0.50, 0.90),
        Sky::Fog => {
            for (y, width) in [(0.32, 0.78), (0.52, 0.62), (0.72, 0.74)] {
                capsule(buf, w, h, 0.5 - width / 2.0, y, 0.5 + width / 2.0, y, 0.07, FOG);
            }
        }
        Sky::Rain => {
            cloud(buf, w, h, 0.50, 0.36, 0.86);
            for x in [0.32, 0.50, 0.68] {
                capsule(buf, w, h, x, 0.62, x, 0.86, 0.045, RAIN);
            }
        }
        Sky::Snow => {
            cloud(buf, w, h, 0.50, 0.36, 0.86);
            for (x, y) in [(0.30, 0.70), (0.50, 0.82), (0.70, 0.68), (0.58, 0.58)] {
                disc(buf, w, h, x, y, 0.055, SNOW);
            }
        }
        Sky::Storm => {
            cloud(buf, w, h, 0.50, 0.34, 0.88);
            bolt(buf, w, h);
        }
        Sky::Unknown => disc(buf, w, h, 0.50, 0.50, 0.10, FOG),
    }
}

fn sun(buf: &mut [u8], w: usize, h: usize, cx: f64, cy: f64, radius: f64) {
    disc(buf, w, h, cx, cy, radius, SUN);
    for step in 0..8 {
        let angle = step as f64 * std::f64::consts::FRAC_PI_4;
        let (s, c) = angle.sin_cos();
        capsule(
            buf, w, h,
            cx + c * (radius + 0.06), cy + s * (radius + 0.06),
            cx + c * (radius + 0.20), cy + s * (radius + 0.20),
            0.035, SUN,
        );
    }
}

fn cloud(buf: &mut [u8], w: usize, h: usize, cx: f64, cy: f64, span: f64) {
    disc(buf, w, h, cx - span * 0.22, cy + 0.04, span * 0.22, CLOUD);
    disc(buf, w, h, cx, cy - 0.06, span * 0.28, CLOUD);
    disc(buf, w, h, cx + span * 0.22, cy + 0.05, span * 0.20, CLOUD);
}

fn bolt(buf: &mut [u8], w: usize, h: usize) {
    capsule(buf, w, h, 0.58, 0.46, 0.42, 0.66, 0.055, BOLT);
    capsule(buf, w, h, 0.42, 0.66, 0.56, 0.66, 0.055, BOLT);
    capsule(buf, w, h, 0.56, 0.66, 0.40, 0.90, 0.055, BOLT);
}

fn disc(buf: &mut [u8], w: usize, h: usize, cx: f64, cy: f64, radius: f64, colour: [u8; 3]) {
    stamp(buf, w, h, cx, cy, cx, cy, radius, colour);
}

fn capsule(
    buf: &mut [u8], w: usize, h: usize,
    x0: f64, y0: f64, x1: f64, y1: f64, radius: f64, colour: [u8; 3],
) {
    stamp(buf, w, h, x0, y0, x1, y1, radius, colour);
}

/// `radius` is a fraction of the shorter side. Ends and the segment between
/// them are the same thickness, with a one-pixel soft edge.
fn stamp(
    buf: &mut [u8], w: usize, h: usize,
    x0: f64, y0: f64, x1: f64, y1: f64, radius: f64, colour: [u8; 3],
) {
    let scale = w.min(h) as f64;
    let (ax, ay) = (x0 * w as f64, y0 * h as f64);
    let (bx, by) = (x1 * w as f64, y1 * h as f64);
    let r = radius * scale;
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    for y in 0..h {
        for x in 0..w {
            let px = x as f64 + 0.5;
            let py = y as f64 + 0.5;
            let t = if len2 == 0.0 {
                0.0
            } else {
                (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
            };
            let dist = ((px - (ax + t * dx)).powi(2) + (py - (ay + t * dy)).powi(2)).sqrt();
            let alpha = ((r + 0.75 - dist) * 255.0).clamp(0.0, 255.0) as u32;
            let i = (y * w + x) * 4;
            blend(&mut buf[i..i + 4], colour, alpha);
        }
    }
}

#[cfg(test)]
fn pixels(plot: &Plot) -> Vec<u8> {
    raster_pixels(plot, plot.width, CELL_W, CELL_H)
}

fn raster_pixels(plot: &Plot, cols: usize, cell_w: usize, cell_h: usize) -> Vec<u8> {
    let (x0, y0, w, h) = crop_px(plot, cols, cell_w, cell_h);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let full_w = plot.width * cell_w;
    let full_h = plot.height * cell_h;
    let mut pixels = alloc_bytes(w * h * 4);
    if let Some(canvas) = &plot.canvas {
        canvas.paint(plot, &mut pixels, w, h, cell_w, cell_h);
        return pixels;
    }
    if let Some(sky) = plot.sky {
        paint_sky(&mut pixels, w, h, sky);
        return pixels;
    }
    if let Some(fill) = &plot.fill {
        for (index, rect) in fill.rects.iter().enumerate() {
            let colour = rgb(&rect.colour).unwrap_or([180, 200, 220]);
            let end = fill.gradients.iter().find(|(i, _)| *i == index).map(|(_, end)| *end);
            let left = rect.x * cell_w as f64;
            let top = rect.y * cell_h as f64;
            let right = left + rect.width * cell_w as f64;
            let bottom = top + rect.height * cell_h as f64;
            let y_start = (top.floor().max(0.0) as usize).max(y0);
            let y_end = (bottom.ceil() as usize).min(full_h).min(y0 + h);
            let x_start = (left.floor().max(0.0) as usize).max(x0);
            let x_end = (right.ceil() as usize).min(full_w).min(x0 + w);
            for y in y_start..y_end {
                for x in x_start..x_end {
                    let area = (right.min(x as f64 + 1.0) - left.max(x as f64)).max(0.0)
                        * (bottom.min(y as f64 + 1.0) - top.max(y as f64)).max(0.0);
                    let at = ((y - y0) * w + (x - x0)) * 4;
                    let colour = end.map(|end| mix_rgb(colour, end,
                        (x as f64 - left) / (right - left - 1.0).max(1.0)))
                        .unwrap_or(colour);
                    blend(
                        &mut pixels[at..at + 4],
                        colour,
                        (area * 255.0).round() as u32,
                    );
                }
            }
        }
        return pixels;
    }
    if !plot.look.plain() {
        raster_look(plot, &mut pixels, (x0, y0, w, h), (full_w, full_h));
        return pixels;
    }
    let order = (0..plot.chart.traces.len())
        .filter(|i| Some(*i) != plot.chart.focus)
        .chain(plot.chart.focus.filter(|i| *i < plot.chart.traces.len()));
    let y_end = y0 + h;
    let x_end = x0 + w;
    for i in order {
        let trace = &plot.chart.traces[i];
        let colour = rgb(&trace.colour).unwrap_or([180, 200, 220]);
        let mut coverage = alloc_bytes(w * h * 4);
        segments(
            &trace.values,
            plot.chart.slots,
            full_w,
            full_h,
            trace.baseline,
            trace.positions.as_deref(),
            |a, b| {
                // Endpoints are full-chart pixels. A segment that stays
                // outside the crop cannot stamp a subpixel inside it.
                if a.1.max(b.1) < y0 || a.1.min(b.1) >= y_end || a.0.min(b.0) >= x_end {
                    return;
                }
                // One-pixel stroke at 2x resolution, then downsample. The
                // stamp can land one subpixel across a crop edge, so the
                // walk stays on the full segment and only the covered
                // subpixels are stored.
                raster((a.0 * 2, a.1 * 2), (b.0 * 2, b.1 * 2), |x, y| {
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let sx = x + dx;
                            let sy = y + dy;
                            if sx >= x0 * 2
                                && sx < x_end * 2
                                && sy >= y0 * 2
                                && sy < y_end * 2
                                && sx < full_w * 2
                                && sy < full_h * 2
                            {
                                let lx = sx - x0 * 2;
                                let ly = sy - y0 * 2;
                                coverage[ly * w * 2 + lx] = 1;
                            }
                        }
                    }
                });
            },
        );
        for y in 0..h {
            for x in 0..w {
                let at = y * 2 * w * 2 + x * 2;
                let count = coverage[at]
                    + coverage[at + 1]
                    + coverage[at + w * 2]
                    + coverage[at + w * 2 + 1];
                if count == 0 {
                    continue;
                }
                let alpha = count as u32 * 255 / 4;
                let p = (y * w + x) * 4;
                let old = pixels[p + 3] as u32 * (255 - alpha) / 255;
                let total = alpha + old;
                for c in 0..3 {
                    pixels[p + c] =
                        ((colour[c] as u32 * alpha + pixels[p + c] as u32 * old) / total) as u8;
                }
                pixels[p + 3] = total as u8;
            }
        }
    }
    pixels
}

/// The area's opacity at the top of the chart and at its floor. Fixed by
/// height, not by the line, so a sample that moves the line changes only
/// the pixels near where it was and where it is: a few rows of edit, not
/// the whole image.
const AREA_TOP: f64 = 0.62;
const AREA_FLOOR: f64 = 0.12;
/// A lit edge just under the line, added to the area's opacity and gone
/// `AREA_EDGE_PX` pixels down. Local to the line, so it moves the same few
/// rows the line does.
const AREA_EDGE: f64 = 0.25;
const AREA_EDGE_PX: f64 = 6.0;
/// The soft light either side of a dressed stroke, at its brightest.
const GLOW: f64 = 0.22;
/// Where the glow reaches from a stroke pixel, and how strongly, in 256ths:
/// `1 - distance / 3`, out to two pixels.
const GLOW_REACH: [(i64, i64, u32); 25] = {
    let mut out = [(0, 0, 0); 25];
    let mut k = 0;
    while k < 25 {
        let (dx, dy) = ((k % 5) as i64 - 2, (k / 5) as i64 - 2);
        // sqrt is not const: the six distances that occur, by hand.
        let weight = match dx * dx + dy * dy {
            0 => 256,
            1 => 171, // 1
            2 => 135, // 1.41
            4 => 85,  // 2
            5 => 65,  // 2.24
            _ => 14,  // 2.83
        };
        out[k] = (dx, dy, weight);
        k += 1;
    }
    out
};

/// A line chart with a look: the areas, then the reference, then a glow
/// and a stroke 1.5 pixels wide, then the dots. Every colour is a function
/// of height (the ramp) or of the trace; nothing depends on the column, so
/// a whole-pixel slide of the samples is a slide of the image.
fn raster_look(
    plot: &Plot,
    pixels: &mut [u8],
    (x0, y0, w, h): (usize, usize, usize, usize),
    (full_w, full_h): (usize, usize),
) {
    let look = &plot.look;
    let (x_end, y_end) = (x0 + w, y0 + h);
    let span = full_h.saturating_sub(1).max(1) as f64;
    let value_at = |y: usize| 1.0 - y as f64 / span;
    let order: Vec<usize> = (0..plot.chart.traces.len())
        .filter(|i| Some(*i) != plot.chart.focus)
        .chain(plot.chart.focus.filter(|i| *i < plot.chart.traces.len()))
        .collect();
    let base = |i: usize| rgb(&plot.chart.traces[i].colour).unwrap_or([180, 200, 220]);
    // Every colour is a function of height: one per visible row and trace.
    let shades: Vec<Vec<[u8; 3]>> = (0..plot.chart.traces.len())
        .map(|i| (y0..y_end).map(|y| look.rgb_at(value_at(y), base(i))).collect())
        .collect();
    let walk = |i: usize, emit: &mut dyn FnMut((usize, usize), (usize, usize))| {
        let trace = &plot.chart.traces[i];
        segments(
            &trace.values,
            plot.chart.slots,
            full_w,
            full_h,
            trace.baseline,
            trace.positions.as_deref(),
            |a, b| emit(a, b),
        );
    };
    if look.area {
        for &i in &order {
            // The highest pixel each column's line reaches; the area is
            // everything under it.
            let mut top = vec![usize::MAX; w];
            walk(i, &mut |a, b| {
                raster(a, b, |x, y| {
                    if (x0..x_end).contains(&x) {
                        let t = &mut top[x - x0];
                        *t = (*t).min(y);
                    }
                });
            });
            for (cx, top) in top.into_iter().enumerate() {
                if top == usize::MAX {
                    continue;
                }
                for y in (top + 1).max(y0)..y_end {
                    let down = y as f64 / span;
                    let edge = (1.0 - (y - top) as f64 / AREA_EDGE_PX).max(0.0);
                    let alpha = (AREA_TOP + (AREA_FLOOR - AREA_TOP) * down + AREA_EDGE * edge).min(1.0);
                    let at = ((y - y0) * w + cx) * 4;
                    blend(&mut pixels[at..at + 4], shades[i][y - y0], (alpha * 255.0).round() as u32);
                }
            }
        }
    }
    if let Some((at, colour)) = &look.reference {
        let y = pixel_y(*at, full_h);
        if let (true, Some(colour)) = ((y0..y_end).contains(&y), rgb(colour)) {
            // Dashed, anchored to the chart rather than the samples: four
            // pixels on, three off.
            for x in (0..w).filter(|x| (x + x0) % 7 < 4) {
                let at = ((y - y0) * w + x) * 4;
                blend(&mut pixels[at..at + 4], colour, 230);
            }
        }
    }
    for &i in &order {
        // Coverage at twice the resolution, a three-subpixel stamp: a
        // stroke one and a half pixels wide, its edges antialiased.
        let (sw, sh) = (w * 2, h * 2);
        let mut coverage = alloc_bytes(sw * sh);
        walk(i, &mut |a, b| {
            if a.1.max(b.1) + 1 < y0 || a.1.min(b.1) > y_end || a.0.min(b.0) > x_end {
                return;
            }
            raster((a.0 * 2, a.1 * 2), (b.0 * 2, b.1 * 2), |x, y| {
                for dy in 0..3 {
                    for dx in 0..3 {
                        let (sx, sy) = ((x + dx).wrapping_sub(1), (y + dy).wrapping_sub(1));
                        if (x0 * 2..x_end * 2).contains(&sx)
                            && (y0 * 2..y_end * 2).contains(&sy)
                            && sx < full_w * 2
                            && sy < full_h * 2
                        {
                            coverage[(sy - y0 * 2) * sw + (sx - x0 * 2)] = 1;
                        }
                    }
                }
            });
        });
        let mut alpha = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let at = y * 2 * sw + x * 2;
                let count = coverage[at] + coverage[at + 1] + coverage[at + sw] + coverage[at + sw + 1];
                alpha[y * w + x] = count as u32 * 255 / 4;
            }
        }
        // The glow: each pixel takes the strongest stroke within two
        // pixels, weakened by distance. Spread from the stroke's own
        // pixels, which are a few a column, rather than gathered at every
        // pixel of the image.
        let mut glow = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let a = alpha[y * w + x];
                if a == 0 {
                    continue;
                }
                for (dx, dy, weight) in GLOW_REACH {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let g = &mut glow[ny as usize * w + nx as usize];
                    *g = (*g).max(a * weight / 256);
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let (g, a) = (glow[y * w + x], alpha[y * w + x]);
                let at = (y * w + x) * 4;
                if g > 0 {
                    blend(&mut pixels[at..at + 4], shades[i][y], (g as f64 * GLOW).round() as u32);
                }
                if a > 0 {
                    blend(&mut pixels[at..at + 4], shades[i][y], a);
                }
            }
        }
    }
    if look.end_dot {
        for &i in &order {
            let trace = &plot.chart.traces[i];
            let xs = point_xs(trace, plot.chart.slots, full_w);
            let start = if trace.positions.is_some() {
                0
            } else {
                trace.values.len().saturating_sub(plot.chart.slots)
            };
            let newest = xs.iter().enumerate().rev().find_map(|(k, x)| {
                let v = trace.values[start + k]?;
                Some(((*x)?, v))
            });
            let Some((cx, v)) = newest else { continue };
            let cy = pixel_y(v, full_h);
            let core = look.rgb_at(v, base(i));
            // A bright centre on the trace's own colour.
            let centre = mix_rgb(core, [255; 3], 0.35);
            let reach = DOT_RADIUS.ceil() as i64 + 1;
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let (x, y) = (cx as i64 + dx, cy as i64 + dy);
                    if x < x0 as i64 || y < y0 as i64 || x >= x_end as i64 || y >= y_end as i64 {
                        continue;
                    }
                    let d = ((dx * dx + dy * dy) as f64).sqrt();
                    let cover = (DOT_RADIUS + 0.5 - d).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        let at = ((y as usize - y0) * w + (x as usize - x0)) * 4;
                        let ink = if d <= DOT_RADIUS - 1.5 { centre } else { core };
                        blend(&mut pixels[at..at + 4], ink, (cover * 255.0).round() as u32);
                    }
                }
            }
        }
    }
}

fn blend(pixel: &mut [u8], colour: [u8; 3], alpha: u32) {
    if alpha == 0 {
        return;
    }
    let old = pixel[3] as u32 * (255 - alpha) / 255;
    let total = alpha + old;
    for c in 0..3 {
        pixel[c] = ((colour[c] as u32 * alpha + pixel[c] as u32 * old) / total) as u8;
    }
    pixel[3] = total as u8;
}

/// Re-place an image the terminal already holds, at the same cell and size.
/// Same placement id, so it replaces the old placement rather than adding one.
fn place(plot: &Plot, slot: usize, pane_width: usize) -> String {
    // z=-1 is under the glyphs and above cells that have a background.
    // Anything below -1073741824 is also under that background, so an
    // opaque selected-row tint would cover the stroke.
    let z = if plot.under_text { ",z=-1" } else { "" };
    format!(
        "\x1b[{};{}H\x1b_Ga=p,i={},p={},c={},r={},C=1,q=1{z}\x1b\\",
        plot.y + 1,
        plot.x + 1,
        image_id(slot),
        PLACEMENTS[slot].load(Ordering::Acquire),
        plot.width.min(pane_width - plot.x),
        plot.visible_rows,
        z = z,
    )
}

/// zlib level for chart payloads. Level 6 is the measured point: on a
/// scrolled 12-trace chart it is about 30% smaller than level 3, and level
/// 9 saves little more at triple the time. See `docs/terminal-rendering.md`.
const ZLIB_LEVEL: u8 = 6;

fn graphics_key(bytes: &str, key: &str) -> bool {
    bytes.split("\x1b_G").skip(1).any(|chunk| {
        chunk
            .split(';')
            .next()
            .is_some_and(|keys| keys.split(',').any(|item| item == key))
    })
}

fn is_frame_edit(bytes: &str) -> bool {
    graphics_key(bytes, "a=f") || graphics_key(bytes, "a=a") || graphics_key(bytes, "a=c")
}

fn emit_graphics(bytes: &str, wrap: bool) -> String {
    // A shared-memory transmission names a filesystem path. Wrapping it
    // would hand that path to the outer terminal. The direct path may
    // still send `t=s` unwrapped. The rewrite that emits `t=s` on the
    // shared-memory branch runs after compose, so this guard does not see
    // that command. Re-checking it on the rebase is still outstanding.
    let wrap = wrap || (is_frame_edit(bytes) && passthrough_enabled());
    if graphics_key(bytes, "t=s") {
        return if wrap { String::new() } else { bytes.to_string() };
    }
    // Frame edits have to be wrapped while placeholders are on, even when
    // the caller forgot: tmux would otherwise swallow them.
    if wrap {
        super::terminal::tmux_passthrough(bytes)
    } else {
        bytes.to_string()
    }
}

/// A slide of the same chart: same scale, same slot count, N new samples on
/// the right. `None` keeps today's full upload.
fn frame_edit(
    prev: &Plot, next: &Plot, slot: usize, pane_width: usize,
    cell_size: (usize, usize), rgba: &[u8],
) -> Option<String> {
    if prev.fill.is_some()
        || next.fill.is_some()
        || prev.canvas.is_some()
        || next.canvas.is_some()
        || prev.x != next.x
        || prev.y != next.y
        || prev.width != next.width
        || prev.height != next.height
        || prev.first_row != next.first_row
        || prev.visible_rows != next.visible_rows
        || prev.under_text != next.under_text
        || prev.chart.slots != next.chart.slots
        || prev.chart.focus != next.chart.focus
        || prev.chart.traces.len() != next.chart.traces.len()
        || prev.look != next.look
    {
        return None;
    }
    // The dot is on the newest point, which a slide does not move: the old
    // dot is carried left with the image. Positioned traces can end
    // anywhere, so they are sent another way. A reference's dashes belong
    // to the chart, not the samples, so a slide would move them.
    if next.look.reference.is_some()
        || (next.look.end_dot && next.chart.traces.iter().any(|t| t.positions.is_some()))
    {
        return None;
    }
    let cols = next.width.min(pane_width.saturating_sub(next.x));
    // A pane that clips the right edge is a different image width. The new
    // samples sit on the full chart, so a shift of the crop is not one column.
    if cols == 0 || cols != next.width || prev.width != next.width {
        return None;
    }
    let slots = next.chart.slots;
    let (cell_w, cell_h) = cell_size;
    let pixel_w = next.width * cell_w;
    let n = shared_slide(&prev.chart.traces, &next.chart.traces, slots)?;
    let dx = slide_dx(&prev.chart.traces, &next.chart.traces, slots, pixel_w, n)?;
    let img_w = pixel_w;
    let img_h = next.visible_rows * cell_h;
    // The join pixel sits one left of a dx-wide strip. Uploading dx columns
    // would leave that pixel as the old endpoint, missing the new segment.
    // With a dot on the newest point, the strip also covers where the old
    // dot lands after the shift, so the new raster paints over it. Any
    // dressed stroke is wider and glows two pixels out, so a steep new
    // segment paints left of the join even with no dot.
    let pad = if next.look.end_dot {
        DOT_RADIUS.ceil() as usize + 2
    } else if !next.look.plain() {
        2
    } else {
        0
    };
    let col_w = dx.checked_add(1 + pad)?;
    if col_w >= img_w || img_h == 0 || dx == 0 {
        return None;
    }
    let col_x = img_w - col_w;
    if rgba.len() != img_w * img_h * 4 {
        return None;
    }
    let column = column_rgba(&rgba, img_w, col_x, col_w);
    // The sample that just became oldest keeps the tail of the segment that
    // fell off the left. That stroke stays inside the sample's own column, so
    // one pixel there, taken from the new raster, makes the shift match.
    // A dressed stroke is wider and glows two pixels out, so its tail
    // reaches further into the image.
    let edge_w = if next.look.plain() { 1 } else { 4 };
    if edge_w + col_w >= img_w {
        return None;
    }
    let edge = column_rgba(&rgba, img_w, 0, edge_w);
    let id = image_id(slot);
    let mut out = format!("\x1b_Ga=d,d=f,i={id},r=2,q=2\x1b\\");
    // Kitty returns EINVAL when a frame is composed onto itself and the
    // rectangles overlap, which a one-slot shift always does. The source is
    // a copy of the root. Its single replaced pixel is in the strip the
    // shift discards, so the copy matches the root where it is read.
    out.push_str(&format!(
        "\x1b_Ga=f,f=32,t=d,s=1,v=1,x=0,y=0,i={id},r=2,c=1,X=1,z=-1,q=1,m=0;AAAAAA==\x1b\\"
    ));
    let copied = img_w - dx;
    out.push_str(&format!(
        "\x1b_Ga=c,i={id},r=2,c=1,X={dx},Y=0,x=0,y=0,w={copied},h={img_h},C=1,q=1\x1b\\"
    ));
    out.push_str(&frame_payload(id, 0, 0, edge_w, img_h, &edge));
    out.push_str(&frame_payload(id, col_x, 0, col_w, img_h, &column));
    Some(out)
}

enum Slide {
    No,
    Unique(usize),
    /// Every shift that matches. A repeated series has more than one.
    Any(Vec<usize>),
}

fn shared_slide(old: &[Trace], new: &[Trace], slots: usize) -> Option<usize> {
    if old.is_empty() || slots < 2 {
        return None;
    }
    let mut unique = None;
    // Shifts a repeated trace actually matches. The unique shift is used
    // only when it is one of them; otherwise the chart is uploaded whole.
    let mut ambiguous = Vec::new();
    for (prev, next) in old.iter().zip(new) {
        if prev.colour != next.colour || prev.baseline != next.baseline {
            return None;
        }
        if prev.positions.is_some() != next.positions.is_some() {
            return None;
        }
        // Explicit positions plot every sample, not the last `slots`.
        let window = if prev.positions.is_some() {
            prev.values.len().max(next.values.len()).max(slots)
        } else {
            slots
        };
        if !note_slide(
            &mut unique,
            &mut ambiguous,
            value_slide(&prev.values, &next.values, window),
        ) {
            return None;
        }
        if let (Some(old_at), Some(new_at)) = (&prev.positions, &next.positions) {
            let window = old_at.len().max(new_at.len()).max(slots);
            if !note_slide(
                &mut unique,
                &mut ambiguous,
                value_slide_f64(old_at, new_at, window),
            ) {
                return None;
            }
        }
    }
    let n = unique?;
    if ambiguous.iter().any(|candidates| !candidates.contains(&n)) {
        return None;
    }
    Some(n)
}

fn note_slide(unique: &mut Option<usize>, ambiguous: &mut Vec<Vec<usize>>, slide: Slide) -> bool {
    match slide {
        Slide::No => false,
        Slide::Unique(n) => {
            if unique.unwrap_or(n) != n {
                return false;
            }
            *unique = Some(n);
            true
        }
        Slide::Any(candidates) => {
            ambiguous.push(candidates);
            true
        }
    }
}

fn value_slide(old: &[Option<f64>], new: &[Option<f64>], slots: usize) -> Slide {
    let old = &old[old.len().saturating_sub(slots)..];
    let new = &new[new.len().saturating_sub(slots)..];
    if old.is_empty() || new.is_empty() {
        return Slide::No;
    }
    if new.len() > old.len() && new.len() <= slots && old == &new[..old.len()] {
        return Slide::Unique(new.len() - old.len());
    }
    if new.len() != old.len() {
        return Slide::No;
    }
    let found: Vec<usize> = (1..old.len())
        .filter(|&n| new[..old.len() - n] == old[n..])
        .collect();
    match found.as_slice() {
        [] => Slide::No,
        [n] => Slide::Unique(*n),
        _ => Slide::Any(found),
    }
}

fn value_slide_f64(old: &[f64], new: &[f64], slots: usize) -> Slide {
    let old: Vec<_> = old.iter().map(|v| v.is_finite().then_some(*v)).collect();
    let new: Vec<_> = new.iter().map(|v| v.is_finite().then_some(*v)).collect();
    value_slide(&old, &new, slots)
}

fn slide_dx(old: &[Trace], new: &[Trace], slots: usize, pixel_w: usize, n: usize) -> Option<usize> {
    if n == 0 || pixel_w < 2 {
        return None;
    }
    if old.iter().all(|t| t.positions.is_none()) {
        let steps = slots - 1;
        let span = pixel_w - 1;
        if steps == 0 || span % steps != 0 {
            return None;
        }
        return Some(n * (span / steps));
    }
    let mut dx = None;
    for (prev, next) in old.iter().zip(new) {
        let d = if prev.positions.is_none() {
            let steps = slots - 1;
            let span = pixel_w - 1;
            if steps == 0 || span % steps != 0 {
                return None;
            }
            n * (span / steps)
        } else {
            position_dx(prev, next, slots, pixel_w, n)?
        };
        if dx.unwrap_or(d) != d {
            return None;
        }
        dx = Some(d);
    }
    dx.filter(|d| *d > 0)
}

fn position_dx(old: &Trace, new: &Trace, slots: usize, pixel_w: usize, n: usize) -> Option<usize> {
    let old_x = point_xs(old, slots, pixel_w);
    let new_x = point_xs(new, slots, pixel_w);
    if old_x.len() != new_x.len() || n >= old_x.len() {
        return None;
    }
    let mut dx = None;
    for (left, right) in new_x[..old_x.len() - n].iter().zip(&old_x[n..]) {
        match (left, right) {
            (None, None) => {}
            (Some(left), Some(right)) => {
                let d = right.checked_sub(*left)?;
                if d == 0 {
                    return None;
                }
                if *dx.get_or_insert(d) != d {
                    return None;
                }
            }
            _ => return None,
        }
    }
    let dx = dx?;
    let origin = pixel_w.checked_sub(dx + 1)?;
    for x in new_x[old_x.len() - n..].iter().flatten() {
        if *x < origin {
            return None;
        }
    }
    Some(dx)
}

fn point_xs(trace: &Trace, slots: usize, pixel_w: usize) -> Vec<Option<usize>> {
    if slots == 0 || pixel_w == 0 {
        return Vec::new();
    }
    let start = if trace.positions.is_some() {
        0
    } else {
        trace.values.len().saturating_sub(slots)
    };
    let values = &trace.values[start..];
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            value.filter(|v| v.is_finite()).and_then(|_| {
                if let Some(positions) = &trace.positions {
                    let x = *positions.get(start + i)?;
                    if !x.is_finite() || !(0.0..=1.0).contains(&x) {
                        return None;
                    }
                    Some((x * (pixel_w - 1) as f64).round() as usize)
                } else {
                    let age = values.len() - 1 - i;
                    Some(
                        pixel_w
                            - 1
                            - ((age as f64 * (pixel_w - 1) as f64)
                                / slots.saturating_sub(1).max(1) as f64)
                                .round() as usize,
                    )
                }
            })
        })
        .collect()
}

fn column_rgba(rgba: &[u8], img_w: usize, col_x: usize, col_w: usize) -> Vec<u8> {
    let row = img_w * 4;
    let h = rgba.len() / row;
    let mut out = Vec::with_capacity(col_w * h * 4);
    for y in 0..h {
        let start = y * row + col_x * 4;
        out.extend_from_slice(&rgba[start..start + col_w * 4]);
    }
    out
}

fn frame_payload(id: u32, x: usize, y: usize, w: usize, h: usize, raw: &[u8]) -> String {
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(raw, ZLIB_LEVEL);
    let payload = base64::engine::general_purpose::STANDARD.encode(compressed);
    let chunks: Vec<_> = payload.as_bytes().chunks(4096).collect();
    let mut out = String::new();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = usize::from(i + 1 < chunks.len());
        if i == 0 {
            out.push_str(&format!(
                "\x1b_Ga=f,f=32,t=d,o=z,s={w},v={h},x={x},y={y},i={id},r=1,X=1,q=1,m={more};"
            ));
        } else {
            // Later chunks of a frame still name the action.
            out.push_str(&format!("\x1b_Ga=f,m={more};"));
        }
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        out.push_str("\x1b\\");
    }
    out
}

fn image_rgba(
    plot: &Plot,
    slot: usize,
    pane_width: usize,
    cell_w: usize,
    cell_h: usize,
    rgba: &[u8],
) -> String {
    let cols = plot.width.min(pane_width.saturating_sub(plot.x));
    let (_, _, w, h) = crop_px(plot, cols, cell_w, cell_h);
    // Filled plots are RGB only when the crop is fully opaque. Gaps,
    // fractional edges and the meter inset need alpha, and line charts
    // always do: their strokes are partial coverage.
    let opaque =
        plot.fill.is_some() && !rgba.is_empty() && rgba.chunks_exact(4).all(|px| px[3] == 255);
    let (format, raw) = if opaque {
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect();
        (24, Some(rgb))
    } else {
        (32, None)
    };
    let id = image_id(slot);
    let rows = h / cell_h;
    let placement = loop {
        let n = PLACEMENT_SEQ.fetch_add(1, Ordering::Relaxed);
        if n != 0 {
            break n;
        }
    };
    PLACEMENTS[slot].store(placement, Ordering::Release);
    let mut out = format!("\x1b[{};{}H", plot.y + 1, plot.x + 1);
    // z=-1 is under the glyphs and above cells that have a background, the
    // same z `place` gives an under-text chart. On the upload itself, so the
    // chart never shows over its labels and needs no second placement.
    let z = if plot.under_text { ",z=-1" } else { "" };
    let keys = format!(
        "s={w},v={h},i={id},p={placement},c={cols},r={rows},C=1,q=0{z}"
    );
    out.push_str(&transmit_pixels(
        raw.as_deref().unwrap_or(rgba),
        format,
        &keys,
        id,
        placement,
    ));
    out
}

/// Quiet placeholder upload. A virtual placement is not displayed here, so
/// the cursor stays put: moving it would move the outer terminal once tmux
/// passes the sequence through. The bytes stay `t=d`. Shared memory is
/// chosen inside `transmit_pixels`, and wrapping that command is not this path.
fn placeholder_transmit(plot: &Plot, slot: usize, pane_width: usize, cell_w: usize, cell_h: usize, rgba: &[u8]) -> String {
    let cols = plot.width.min(pane_width.saturating_sub(plot.x));
    let (_, _, w, h) = crop_px(plot, cols, cell_w, cell_h);
    let opaque =
        plot.fill.is_some() && !rgba.is_empty() && rgba.chunks_exact(4).all(|px| px[3] == 255);
    let (format, raw) = if opaque {
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect();
        (24, rgb)
    } else {
        (32, rgba.to_vec())
    };
    let id = image_id(slot);
    let rows = h / cell_h;
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw, ZLIB_LEVEL);
    let payload = base64::engine::general_purpose::STANDARD.encode(compressed);
    let mut out = String::new();
    let chunks: Vec<_> = payload.as_bytes().chunks(4096).collect();
    // q=2 suppresses the response a multiplexer would have to ignore.
    // U=1 is the virtual placement the placeholder cells refer to.
    for (i, chunk) in chunks.iter().enumerate() {
        let more = usize::from(i + 1 < chunks.len());
        if i == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f={format},t=d,o=z,s={w},v={h},i={id},p=1,c={cols},r={rows},C=1,q=2,U=1,m={more};",
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        out.push_str("\x1b\\");
    }
    out
}

// Below 16 KiB, object creation can cost more than compression. Larger
// images avoid zlib/base64 work on both sides when the local probe succeeded.
const MIN_SHARED_BYTES: usize = 16 * 1024;

pub(crate) fn transmit_pixels(pixels: &[u8], format: u8, keys: &str, id: u32, placement: u32) -> String {
    // A local terminal can map these pixels directly. Choose the transport
    // before compression and base64 framing, rather than decoding a direct
    // escape back into another buffer only to put it in shared memory.
    if pixels.len() >= MIN_SHARED_BYTES {
        if let Some(command) = super::shm::publish_pixels(keys, pixels, id, placement, format) {
            return command;
        }
    }
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(pixels, ZLIB_LEVEL);
    let payload = base64::engine::general_purpose::STANDARD.encode(compressed);
    super::shm::mark_direct(id, placement);
    let mut out = String::new();
    let chunks: Vec<_> = payload.as_bytes().chunks(4096).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = usize::from(i + 1 < chunks.len());
        if i == 0 {
            out.push_str(&format!("\x1b_Ga=T,f={format},t=d,o=z,{keys},m={more};"));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        out.push_str("\x1b\\");
    }
    out
}

/// Direct Kitty transmission. Production draws through `image_rgba`; tests
/// keep this name for the path that places at the cursor.
#[cfg(test)]
fn image(plot: &Plot, slot: usize, pane_width: usize, cell_w: usize, cell_h: usize) -> String {
    let cols = plot.width.min(pane_width.saturating_sub(plot.x));
    image_rgba(plot, slot, pane_width, cell_w, cell_h, &raster_pixels(plot, cols, cell_w, cell_h))
}

/// Render the same chart through either transport for pixel and CPU checks.
#[cfg(test)]
pub(crate) fn direct_chart_command(cols: usize, rows: usize) -> String {
    let values: Vec<_> = (0..48).map(|i| Some(i as f64 / 47.0)).collect();
    let chart = LineChart {
        slots: values.len(),
        traces: vec![Trace {
            positions: None,
            values,
            colour: super::rgb(50, 220, 170),
            baseline: None,
        }],
        focus: None,
    };
    image(&Plot::new(2, 1, cols, rows, chart), 3, cols + 4, CELL_W, CELL_H)
}

#[cfg(test)]
pub(crate) fn cropped_chart_command(plot: &Plot, pane_width: usize) -> String {
    image(plot, 3, pane_width, CELL_W, CELL_H)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(px: &[u8], w: usize, x: usize, y: usize) -> u8 {
        px[(y * w + x) * 4 + 3]
    }

    #[test]
    fn a_clear_sky_is_a_picture_in_its_cell_and_the_glyph_when_it_is_not() {
        let plot = Plot::sky(2, 4, Sky::Clear, "☀", "ink");
        assert_eq!((plot.x, plot.y, plot.width, plot.height), (2, 4, 1, 1));
        assert!(!plot.is_text());
        assert!(plot.fill.as_ref().unwrap().row(0, 8).contains('☀'));
        let wide = Plot::sky(0, 1, Sky::Storm, "⚡", "ink");
        assert_eq!(wide.width, 2);
        let px = raster_pixels(&plot, 1, 24, 24);
        assert!(alpha_at(&px, 24, 12, 12) > 200);
        assert_eq!(alpha_at(&px, 24, 0, 0), 0);
        let partly = raster_pixels(&Plot::sky(0, 1, Sky::Partly, "◑", "ink"), 1, 24, 24);
        let overcast = raster_pixels(&Plot::sky(0, 1, Sky::Overcast, "☁", "ink"), 1, 24, 24);
        let rain = raster_pixels(&Plot::sky(0, 1, Sky::Rain, "☂", "ink"), 1, 24, 24);
        assert_ne!(px, partly);
        assert_ne!(partly, overcast);
        assert_ne!(overcast, rain);
        // Drops sit under the cloud, and the corner of a rain cell stays open.
        assert!(alpha_at(&rain, 24, 12, 20) > 80);
        assert_eq!(alpha_at(&rain, 24, 0, 23), 0);
    }

    #[test]
    fn a_meter_between_chosen_stops_keeps_them_unless_they_would_not_read() {
        let floor = 4.5 * (luminance([38, 56, 76]) + 0.05) - 0.05;
        // Readable already: kept exactly, not washed toward white.
        assert_eq!(readable_on_tint([60, 180, 166], 0.0), [60, 180, 166]);
        // Perplexity's own brand teal is too dark for the tint: lifted to it.
        let lifted = readable_on_tint([32, 128, 141], 0.0);
        assert_ne!(lifted, [32, 128, 141]);
        assert!(luminance(lifted) >= floor, "{lifted:?}");
        let plot = Plot::gradient_meter_between(0, 0, 10, 0.5, None, [32, 128, 141], [112, 214, 198], "", "");
        let fill = plot.fill.as_ref().unwrap();
        assert_eq!(fill.gradients, vec![(1, [112, 214, 198])]);
    }
    fn chart(values: Vec<Option<f64>>) -> LineChart {
        LineChart {
            slots: values.len(),
            traces: vec![Trace {
                positions: None,
                values,
                colour: super::super::rgb(30, 220, 180),
                baseline: None,
            }],
            focus: None,
        }
    }

    fn dressed(values: Vec<Option<f64>>, cols: usize, rows: usize) -> Plot {
        Plot::new(0, 1, cols, rows, chart(values))
    }

    #[test]
    fn an_area_fills_under_the_line_in_both_renderers_and_a_gap_stays_empty() {
        let flat = dressed(vec![Some(0.5); 4], 4, 2).area();
        let cells = flat.line_cells();
        // The line is the top dot row of the lower cells; under it, every dot.
        assert!(cells[0].iter().all(|c| c.1 == 0), "{cells:?}");
        assert!(cells[1].iter().all(|c| c.1 == 0xFF), "{cells:?}");
        let plain = dressed(vec![Some(0.5); 4], 4, 2);
        assert!(plain.line_cells()[1].iter().all(|c| c.1 != 0xFF));
        let w = 4 * CELL_W;
        let px = pixels(&flat);
        assert_eq!(alpha_at(&px, w, 10, 2), 0, "nothing above the line");
        assert!(alpha_at(&px, w, 10, 2 * CELL_H - 1) > 0, "the floor is filled");
        // A run with no samples has nothing under it either.
        let gappy = dressed(vec![Some(0.5), Some(0.5), None, None, Some(0.5), Some(0.5)], 6, 2).area();
        let px = pixels(&gappy);
        let w = 6 * CELL_W;
        assert_eq!(alpha_at(&px, w, w / 2, 2 * CELL_H - 1), 0);
        assert!(alpha_at(&px, w, 1, 2 * CELL_H - 1) > 0);
        let cells = gappy.line_cells();
        assert_eq!(cells[1][2].1 | cells[1][3].1, 0, "{cells:?}");
    }

    #[test]
    fn a_ramp_colours_by_height_whatever_the_sample() {
        let low = super::super::rgb(200, 40, 40);
        let high = super::super::rgb(40, 40, 200);
        let stops = vec![(0.0, low.clone()), (1.0, high.clone())];
        let look = Look { ramp: stops.clone(), ..Look::default() };
        assert_eq!(look.rgb_at(0.5, [0; 3]), [120, 40, 120]);
        assert_eq!(look.rgb_at(-1.0, [0; 3]), [200, 40, 40]);
        assert_eq!(look.ink_at(1.0, "x"), high);
        // A rising line: its top row and its bottom row differ in colour,
        // and neither is the trace's own.
        let rising = dressed((0..8).map(|i| Some(i as f64 / 7.0)).collect(), 8, 2)
            .area()
            .ramp(stops.clone());
        let cells = rising.line_cells();
        let top = &cells[0].iter().find(|c| c.1 != 0).unwrap().0;
        let bottom = &cells[1].iter().find(|c| c.1 != 0).unwrap().0;
        assert_ne!(top, bottom);
        assert_ne!(*top, chart(vec![]).traces[0].colour);
        // Pixels: the same height is the same colour in two charts.
        let other = dressed(vec![Some(0.9); 8], 8, 2).area().ramp(stops);
        let (a, b) = (pixels(&rising), pixels(&other));
        let w = 8 * CELL_W;
        let at = ((2 * CELL_H - 2) * w + w - 2) * 4;
        assert_eq!(a[at..at + 3], b[at..at + 3]);
        // Not truecolour: the stop as it is, and no image.
        let mono = dressed(vec![Some(0.5); 4], 4, 2).ramp(vec![(0.0, String::new())]);
        assert!(mono.line_cells()[1].iter().all(|c| c.0.is_empty()));
        assert!(mono.look.colours().any(|c| rgb(c).is_none()));
    }

    #[test]
    fn a_reference_is_a_dotted_row_cut_into_the_area_and_dashed_in_pixels() {
        let mark = super::super::rgb(120, 120, 120);
        // Above the line: a dot in each empty cell, in the reference colour.
        let low = dressed(vec![Some(0.1); 4], 4, 2).reference(0.75, &mark);
        let dy = pixel_y(0.75, 8);
        let cells = low.line_cells();
        for cell in &cells[dy / 4] {
            assert_eq!(*cell, (mark.clone(), super::super::BRAILLE[dy % 4][0]));
        }
        // Under the line, inside the area: that dot is cut out.
        let high = dressed(vec![Some(0.9); 4], 4, 2).area().reference(0.25, &mark);
        let dy = pixel_y(0.25, 8);
        for cell in &high.line_cells()[dy / 4] {
            assert_eq!(cell.1, 0xFF & !super::super::BRAILLE[dy % 4][0]);
        }
        let px = pixels(&low);
        let w = 4 * CELL_W;
        let y = pixel_y(0.75, 2 * CELL_H);
        assert!(alpha_at(&px, w, 0, y) > 200);
        assert_eq!(alpha_at(&px, w, 5, y), 0, "dashed: four on, three off");
        assert!(alpha_at(&px, w, 7, y) > 200);
    }

    #[test]
    fn a_dot_marks_the_newest_point_in_pixels_only() {
        let plain = dressed(vec![Some(0.5); 4], 4, 2);
        let dotted = plain.clone().end_dot();
        assert_eq!(plain.line_cells(), dotted.line_cells());
        let w = 4 * CELL_W;
        let y = pixel_y(0.5, 2 * CELL_H);
        let above = y - 3;
        assert_eq!(alpha_at(&pixels(&plain), w, w - 1, above), 0);
        assert!(alpha_at(&pixels(&dotted), w, w - 1, above) > 200);
        // Elsewhere on the line, three pixels up is only the stroke's glow.
        assert!(alpha_at(&pixels(&dotted), w, 0, above) < 64, "only the newest point");
    }

    #[test]
    fn a_dressed_slide_matches_the_full_raster_and_a_reference_is_never_slid() {
        let stops = vec![(0.0, super::super::rgb(90, 200, 120)), (1.0, super::super::rgb(220, 90, 80))];
        let dotted = |p: Plot| p.area().ramp(stops.clone()).end_dot();
        let undotted = |p: Plot| p.area().ramp(stops.clone());
        let cell = (8, 16);
        // The strip right of the join: the dot's reach with a dot, the
        // glow's two pixels without one. The undotted case ends on a steep
        // segment, whose glow paints left of the join.
        let dot_pad = DOT_RADIUS.ceil() as usize + 2;
        for (dress, last, pad) in [(&dotted as &dyn Fn(Plot) -> Plot, 0.9, dot_pad), (&undotted, 0.05, 2)] {
            let old = dress(Plot::new(2, 1, 8, 3, chart(vec![Some(0.2), Some(0.6), Some(0.3), Some(0.95)])));
            let new = dress(Plot::new(2, 1, 8, 3, chart(vec![Some(0.6), Some(0.3), Some(0.95), Some(last)])));
            let w = new.width * cell.0;
            let before = raster_pixels(&old, old.width, cell.0, cell.1);
            let after = raster_pixels(&new, new.width, cell.0, cell.1);
            let dx = (w - 1) / 3;
            let edit = frame_edit(&old, &new, 0, 40, cell, &after).expect("whole-pixel slide");
            let (edge_w, col_w) = (4, dx + 1 + pad);
            let col_x = w - col_w;
            assert_eq!(frame_column(&edit, 0), column_rgba(&after, w, 0, edge_w));
            assert_eq!(frame_column(&edit, col_x), column_rgba(&after, w, col_x, col_w));
            // What the terminal holds after the shift and the two strips.
            let row = w * 4;
            let mut held = vec![0u8; after.len()];
            for y in 0..after.len() / row {
                for x in 0..w {
                    let from = if x < edge_w || x >= col_x { (&after, x) } else { (&before, x + dx) };
                    let (src, dst) = ((y * w + from.1) * 4, (y * w + x) * 4);
                    held[dst..dst + 4].copy_from_slice(&from.0[src..src + 4]);
                }
            }
            assert!(held == after, "pad {pad}: a slide leaves exactly the full raster");
        }
        let old = dotted(Plot::new(2, 1, 8, 3, chart(vec![Some(0.2), Some(0.6), Some(0.3), Some(0.5)])));
        let new = dotted(Plot::new(2, 1, 8, 3, chart(vec![Some(0.6), Some(0.3), Some(0.5), Some(0.9)])));
        let after = raster_pixels(&new, new.width, cell.0, cell.1);
        let marked = |p: &Plot| p.clone().reference(0.5, &super::super::rgb(120, 120, 120));
        assert!(frame_edit(&marked(&old), &marked(&new), 0, 40, cell, &after).is_none());
        assert!(frame_edit(&old, &new.clone().area(), 0, 40, cell, &after).is_some());
        let restyled = new.clone().ramp(vec![(0.0, super::super::rgb(1, 2, 3))]);
        assert!(frame_edit(&old, &restyled, 0, 40, cell, &after).is_none());
    }

    #[test]
    fn bars_stand_in_tracks_and_a_gap_has_none() {
        let hot = super::super::rgb(220, 90, 80);
        let track = super::super::rgb(60, 66, 76);
        let bg = "\x1b[48;2;60;66;76m";
        let columns = vec![Some((50.0, hot.clone())), None, Some((100.0, hot.clone())), Some((0.0, hot.clone()))];
        let bars = Plot::bars_on_track(1, 2, &columns, 2, 100.0, &track).as_text();
        assert!(bars.is_text());
        assert_eq!((bars.width, bars.height), (4, 2));
        // Half full: the top cell is all track, the bottom all bar. The gap
        // carries no track, a full cell needs none, and an idle bar still
        // shows its own.
        let top = bars.text_row(0);
        let want = vec![
            (format!("{hot}{bg}"), " ".to_string()),
            (format!("{}", super::super::NOBG), " ".to_string()),
            (hot.clone(), "█".to_string()),
            (format!("{hot}{bg}"), " ".to_string()),
            (super::super::NOBG.to_string(), String::new()),
        ];
        assert_eq!(top, want.as_slice());
        let bottom = bars.text_row(1);
        assert_eq!(bottom[0], (hot.clone(), "█".to_string()));
        // Cells with the same ink are one segment.
        let wide = Plot::bars_on_track(0, 1, &[Some((30.0, hot.clone())), Some((30.0, hot.clone())), None], 1, 100.0, &track);
        assert_eq!(wide.text_row(0)[0], (format!("{hot}{bg}"), "▂▂".to_string()));
        assert_eq!(wide.text_row(0)[1], (super::super::NOBG.to_string(), " ".to_string()));
        // Partial cells are eighths, on the track.
        let partial = Plot::bars_on_track(0, 1, &[Some((25.0, hot.clone()))], 2, 100.0, &track);
        assert_eq!(partial.text_row(1)[0], (format!("{hot}{bg}"), "▄".to_string()));
        // Pixels: the track is under the bar, full height.
        let px = pixels(&Plot::bars_on_track(0, 1, &columns, 2, 100.0, &track));
        let w = 4 * CELL_W;
        assert_eq!(alpha_at(&px, w, 2, 0), 255);
        assert_eq!(alpha_at(&px, w, CELL_W + 2, 0), 0);
        assert_eq!(&px[0..3], &[60, 66, 76]);
        assert_eq!(&px[((2 * CELL_H - 1) * w) * 4..((2 * CELL_H - 1) * w) * 4 + 3], &[220, 90, 80]);
        // A track that is no truecolour is left out.
        let bare = Plot::bars_on_track(0, 1, &columns, 2, 100.0, "");
        assert!(bare.text_row(0).iter().all(|(ink, _)| !ink.contains("48;2")));
    }

    #[test]
    fn stacked_columns_share_a_cell_and_carry_their_marks() {
        let low = super::super::rgb(220, 90, 80);
        let high = super::super::rgb(240, 200, 60);
        let dim = super::super::rgb(120, 120, 120);
        let columns = vec![
            // 0-100 then 100-150 on a 0-200 scale, four rows of 50.
            Column::Stack { parts: vec![(100.0, low.clone()), (50.0, high.clone())], open: None },
            // A part boundary inside a cell: 0-75 low, 75-100 high.
            Column::Stack { parts: vec![(75.0, low.clone()), (25.0, high.clone())], open: None },
            // "At least 60": the mark in the first empty cell above it.
            Column::Stack { parts: vec![(60.0, low.clone())], open: Some(dim.clone()) },
            Column::Hollow(dim.clone()),
            Column::Divider(dim.clone()),
            Column::Gap,
        ];
        let plot = Plot::stacked_columns(2, 1, &columns, 4, 200.0);
        assert_eq!((plot.x, plot.y, plot.width, plot.height), (2, 1, 6, 4));
        let cells = |r: usize| -> String { plot.text_row(r).iter().map(|(_, t)| t.as_str()).collect() };
        assert_eq!(cells(0), "    │ ");
        assert_eq!(cells(1), "█ ┆ │ ");
        assert_eq!(cells(2), "█▄▂ │ ");
        assert_eq!(cells(3), "███·│ ");
        // Row 1 (100-150) is the upper part whole; row 2 (50-100) of the
        // second column is the lower part's half block on the upper part.
        assert_eq!(plot.text_row(1)[0], (high.clone(), "█".to_string()));
        let shared = &plot.text_row(2)[1];
        assert!(shared.0.starts_with(&low) && shared.0.contains("\x1b[48;2;240;200;60m"), "{shared:?}");
        assert_eq!(shared.1, "▄");
        // The background is cleared on the next cell.
        assert!(plot.text_row(2)[2].0.starts_with(super::super::NOBG));
        // Pixels: the parts at their exact heights.
        let px = pixels(&plot);
        let w = 6 * CELL_W;
        let at = |x: usize, y: usize| &px[(y * w + x) * 4..(y * w + x) * 4 + 3];
        assert_eq!(at(2, 4 * CELL_H - 1), &[220, 90, 80]);
        assert_eq!(at(2, CELL_H + 2), &[240, 200, 60]);
        assert_eq!(alpha_at(&px, w, 2, 2), 0, "nothing above 150");
    }

    #[test]
    fn a_band_stands_on_its_own_floor_whatever_is_under_it() {
        let low = super::super::rgb(220, 90, 80);
        let money = super::super::rgb(60, 160, 240);
        let dim = super::super::rgb(120, 120, 120);
        // 0-150 in three rows of 50, and a band from 100 to 150: the same
        // 25 over a column of 90 and over a hollow one reaches 125 in both.
        let band = |base: Column| Column::Band { base: Box::new(base), from: 100.0, height: 25.0, colour: money.clone() };
        let columns = vec![
            band(Column::Stack { parts: vec![(90.0, low.clone())], open: None }),
            band(Column::Hollow(dim.clone())),
            band(Column::Stack { parts: vec![(30.0, low.clone())], open: None }),
        ];
        let plot = Plot::stacked_columns(0, 0, &columns, 3, 150.0);
        let cells = |r: usize| -> String { plot.text_row(r).iter().map(|(_, t)| t.as_str()).collect() };
        assert_eq!(cells(0), "▄▄▄");
        assert_eq!(cells(1), "▆  ");
        assert_eq!(cells(2), "█·▅");
        let px = pixels(&plot);
        let w = 3 * CELL_W;
        // The band's pixels are the same height in every column.
        let top_of = |col: usize| (0..3 * CELL_H).find(|y| alpha_at(&px, w, col * CELL_W + CELL_W / 2, *y) != 0);
        assert_eq!(top_of(0), top_of(1));
        assert_eq!(top_of(1), top_of(2));
    }

    #[test]
    fn a_band_starting_inside_a_cell_keeps_the_base_below_it() {
        let low = super::super::rgb(220, 90, 80);
        let money = super::super::rgb(60, 160, 240);
        // CodeRabbit's case: 0-100 in two rows, a base of 75 and a band
        // from 75 to 100. The upper cell is the base's lower half on the
        // band's colour, not a full cell of band.
        let columns = vec![Column::Band {
            base: Box::new(Column::Stack { parts: vec![(75.0, low.clone())], open: None }),
            from: 75.0,
            height: 25.0,
            colour: money.clone(),
        }];
        let plot = Plot::stacked_columns(0, 0, &columns, 2, 100.0);
        let top = &plot.text_row(0)[0];
        assert_eq!(top.1, "▄");
        assert!(top.0.starts_with(&low) && top.0.contains("48;2;60;160;240"), "{top:?}");
        assert_eq!(plot.text_row(1)[0], (low.clone(), "█".to_string()));
    }

    #[test]
    fn a_shared_text_cell_shows_the_height_the_parts_reach_in_the_colour_holding_most() {
        let a = super::super::rgb(220, 90, 80);
        let b = super::super::rgb(240, 200, 60);
        let c = super::super::rgb(60, 160, 240);
        // One row, 0-8 on the scale. CodeRabbit's cases: three parts of
        // 1/8, 1/8 and 6/8 - the third holds most and the cell is full; and
        // a lower half under an upper quarter, which must read as three
        // quarters, not as a full cell painted with a background.
        let columns = vec![
            Column::Stack { parts: vec![(1.0, a.clone()), (1.0, b.clone()), (6.0, c.clone())], open: None },
            Column::Stack { parts: vec![(4.0, a.clone()), (2.0, b.clone())], open: None },
        ];
        let plot = Plot::stacked_columns(0, 1, &columns, 1, 8.0);
        let row = plot.text_row(0);
        assert_eq!(row[0], (c.clone(), "█".to_string()));
        assert!(!row[1].0.contains("48;2"), "no background on a cell left partly empty: {:?}", row[1]);
        assert_eq!(row[1].1, "▆");
    }

    #[test]
    fn a_braille_row_writes_its_colour_once_per_run() {
        let rows = vec!["title".to_string(), String::new(), String::new()];
        let chart = dressed(vec![Some(0.9); 12], 12, 2).area().ramp(vec![(0.0, super::super::rgb(1, 2, 3))]);
        let plot = Plot { y: 1, ..chart };
        let (text, _, _) = compose(&rows, &[plot], 20, 3, false, false, false, false);
        assert_eq!(text[2].matches("\x1b[38;2;1;2;3m").count(), 1, "{:?}", text[2]);
    }

    #[test]
    fn sparse_time_positions_connect_in_both_renderers_but_losses_break() {
        let mut c = chart(vec![Some(0.5), Some(0.5)]);
        c.traces[0].positions = Some(vec![0.1, 0.9]);
        let grid = c.cells(10, 4);
        assert!(grid[1..3].iter().any(|row| row[5].1 != 0));
        let bytes = pixels(&Plot::new(0, 1, 10, 4, c.clone()));
        assert!((0..64).any(|y| bytes[(y * 80 + 40) * 4 + 3] != 0));
        c.traces[0].values = vec![Some(0.5), None, Some(0.5)];
        c.traces[0].positions = Some(vec![0.1, 0.5, 0.9]);
        // Explicit positions are not truncated to the regular-slot count.
        let grid = c.cells(10, 4);
        assert!(grid.iter().all(|row| row[5].1 == 0));
        assert!(grid.iter().any(|row| row[1].1 != 0));
        let bytes = pixels(&Plot::new(0, 1, 10, 4, c));
        assert!((0..64).all(|y| bytes[(y * 80 + 40) * 4 + 3] == 0));
    }

    #[test]
    fn identical_time_positions_draw_vertical_segments_in_both_renderers() {
        let mut c = chart(vec![Some(0.0), Some(1.0)]);
        c.traces[0].positions = Some(vec![0.5, 0.5]);
        assert!(c.cells(10, 8).iter().all(|row| row[5].1 != 0));
        let bytes = pixels(&Plot::new(0, 1, 10, 8, c));
        assert!((0..128).all(|y| bytes[(y * 80 + 40) * 4 + 3] != 0));
    }

    #[test]
    fn discrete_bars_preserve_scale_direction_and_empty_buckets() {
        let colour = super::super::rgb(30, 220, 180);
        let cols = vec![
            (0.0, colour.clone()),
            (0.1, colour.clone()),
            (1.0, colour.clone()),
        ];
        let up = Plot::bars(0, 1, &cols, 3, 1.0, false);
        let down = Plot::bars(0, 1, &cols, 3, 1.0, true);
        let a = pixels(&up);
        let b = pixels(&down);
        for y in 0..48 {
            for x in 0..24 {
                assert_eq!(a[(y * 24 + x) * 4 + 3], b[((47 - y) * 24 + x) * 4 + 3]);
                if x < 8 {
                    assert_eq!(a[(y * 24 + x) * 4 + 3], 0);
                }
            }
        }
        // A tenth-height bar reaches 4.8 pixels; it must not round up to
        // the text backend's half-cell step or disappear below that step.
        assert_eq!(b[(4 * 24 + 8) * 4 + 3], 204);
        assert_eq!(b[(5 * 24 + 8) * 4 + 3], 0);
        let subsecond = Plot::bars(0, 1, &[(0.2, colour)], 1, 0.0, false);
        assert!(pixels(&subsecond).chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn heatmaps_distinguish_missing_days_from_measured_zeroes() {
        let zero = super::super::rgb(120, 145, 170);
        let p = Plot::heatmap(5, 2, &[vec![None, Some(zero.clone())]], &zero);
        let bytes = pixels(&p);
        let area = |col: usize| {
            (0..16)
                .flat_map(|y| (col * 8..(col + 1) * 8).map(move |x| (y * 16 + x) * 4 + 3))
                .filter(|i| bytes[*i] == 255)
                .count()
        };
        assert_eq!(area(0), 0);
        assert_eq!(area(1), 128);
        let text = p.fill.as_ref().unwrap().row(0, 2);
        assert!(text.contains(' ') && text.contains('█'));
        // Measured cells include their edges; only missing days are blank.
        for y in 0..16 {
            assert_eq!(bytes[(y * 16 + 8) * 4 + 3], 255);
        }
    }

    #[test]
    fn calendar_tiles_are_gapless_with_blank_missing_days() {
        let colour = super::super::rgb(90, 210, 140);
        let row = std::iter::once(None)
            .chain((0..=4).map(|level| Some((colour.clone(), level))))
            .collect::<Vec<_>>();
        let plot = Plot::heatmap_levels(0, 0, &[row.clone(), row], &colour);
        let text = plot.fill.as_ref().unwrap().row(0, 6);
        assert_eq!(text.matches('█').count(), 5);
        assert!(text.contains(' '));
        let bytes = pixels(&plot);
        let areas: Vec<_> = (0..6)
            .map(|col| {
                (0..16)
                    .flat_map(|y| (0..8).map(move |x| (y * 48 + col * 8 + x) * 4 + 3))
                    .filter(|i| bytes[*i] == 255)
                    .count()
            })
            .collect();
        assert_eq!(areas, vec![0, 128, 128, 128, 128, 128]);
        // Both row and column boundaries remain opaque between measured days.
        for y in 0..32 {
            for x in 0..48 {
                assert_eq!(bytes[(y * 48 + x) * 4 + 3], if x < 8 { 0 } else { 255 });
            }
        }
    }

    #[test]
    fn stacked_bars_preserve_subcell_shares_and_labels_when_cropped() {
        let red = super::super::rgb(240, 0, 0);
        let blue = super::super::rgb(0, 0, 240);
        let plot = Plot::stacked_bar(1, 2, 2, &[(0.2, red), (0.8, blue)]);
        let bytes = pixels(&plot);
        // 20% of 16 pixels is 3.2: a boundary pixel contains both shares.
        assert_eq!(&bytes[0..4], &[240, 0, 0, 255]);
        assert!(bytes[12] > 0 && bytes[14] > 0);
        assert_eq!(&bytes[16..20], &[0, 0, 240, 255]);
        let text = replace_cells(
            " XX exact counts",
            plot.x,
            plot.width,
            &plot.fill.as_ref().unwrap().row(0, plot.width),
        );
        assert!(text.ends_with(" exact counts"));
        let clipped = plot.in_viewport(1, 1, 1).unwrap();
        assert_eq!(clipped.y, 1);
        assert_eq!(pixels(&clipped), bytes);
    }

    fn rows_of(full: &[u8], plot: &Plot, cropped: &Plot) -> Vec<u8> {
        let row = plot.width * CELL_W * 4;
        let y0 = cropped.first_row * CELL_H;
        let y1 = y0 + cropped.visible_rows * CELL_H;
        (y0..y1)
            .flat_map(|y| full[y * row..(y + 1) * row].iter().copied())
            .collect()
    }

    #[test]
    fn meter_marker_background_separates_pixels_without_moving_the_mark() {
        let fill = super::super::rgb(30, 220, 180);
        let track = super::super::rgb(80, 100, 120);
        let mark = format!("{}{}", super::super::bg(10, 12, 18), super::super::rgb(238, 244, 252));
        for width in [0, 1, 2, 10] {
            for fraction in [0.0, 0.5, 1.0] {
                for marker in [None, Some(0.0), Some(0.25), Some(0.5), Some(0.75), Some(1.0)] {
                    let plot = Plot::meter(0, 1, width, fraction, marker, &fill, &track, &mark);
                    assert!(plot.fill.as_ref().unwrap().rects.iter().all(|r| rgb(&r.colour).is_some()));
                    let bytes = pixels(&plot);
                    let bare = pixels(&Plot::meter(0, 1, width, fraction, None, &fill, &track, &mark));
                    let start = marker.map(|m| ((m * width as f64).min((width as f64 - 0.25).max(0.0)) * 8.0) as usize);
                    for x in 0..width * 8 {
                        let at = (8 * width * 8 + x) * 4;
                        let pixel = &bytes[at..at + 4];
                        match start {
                            Some(s) if x >= s && x < s + 2 => assert_eq!(pixel, &[238, 244, 252, 255]),
                            Some(s) if x >= s.saturating_sub(2) && x < s + 4 => assert_eq!(pixel, &[10, 12, 18, 255]),
                            _ => assert_eq!(pixel, &bare[at..at + 4]),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn meter_text_marker_background_is_confined_to_one_cell() {
        let fill = super::super::rgb(30, 220, 180);
        let track = super::super::rgb(80, 100, 120);
        let mark = format!("{}{}", super::super::bg(10, 12, 18), super::super::rgb(238, 244, 252));
        for width in [0, 1, 2, 10] {
            for marker in [None, Some(0.0), Some(0.5), Some(1.0)] {
                let plot = Plot::meter(0, 1, width, 0.5, marker, &fill, &track, &mark);
                let fill = plot.fill.as_ref().unwrap();
                assert_eq!(fill.text[0].iter().map(|(_, t)| super::super::display_width(t)).sum::<usize>(), width);
                let row = replace_cells(&format!("{} label", " ".repeat(width)), 0, width, &fill.row(0, width));
                if width > 0 && marker.is_some() {
                    let tail = row.split_once(&format!("{mark}┃")).unwrap().1;
                    assert!(tail.starts_with(super::super::NOBG) || tail.starts_with(super::super::RST), "{row:?}");
                } else {
                    assert!(!row.contains('┃'));
                }
                assert!(row.ends_with(" label"));
            }
        }
    }

    #[test]
    fn unmarked_and_foreground_only_meters_preserve_inherited_backgrounds() {
        let fill = super::super::rgb(30, 220, 180);
        let track = super::super::rgb(80, 100, 120);
        let ink = super::super::rgb(238, 244, 252);
        let backed = format!("{}{}", super::super::bg(10, 12, 18), ink);
        for (marker, mark) in [(None, &ink), (None, &backed), (Some(0.5), &ink)] {
            let plot = Plot::meter(0, 1, 10, 0.5, marker, &fill, &track, mark);
            let row = plot.fill.as_ref().unwrap().row(0, 10);
            // A selected row's inherited tint must survive across the meter.
            assert!(!row.contains("\x1b[49m"));
            assert!(!row.contains("\x1b[48;"));
            assert!(!row.contains(super::super::RST));
        }
        let plot = Plot::meter(0, 1, 10, 0.5, Some(0.5), &fill, &track, &backed);
        let row = plot.fill.as_ref().unwrap().row(0, 10);
        assert!(!row[..row.find('┃').unwrap()].contains(super::super::NOBG));
        assert_eq!(row.matches(super::super::NOBG).count(), 1);
    }

    #[test]
    fn meter_reference_does_not_change_measured_fill() {
        let fill = super::super::rgb(30, 220, 180);
        let track = super::super::rgb(80, 100, 120);
        let mark = super::super::rgb(240, 245, 250);
        let p = Plot::meter(2, 1, 10, 0.25, Some(0.75), &fill, &track, &mark);
        let bytes = pixels(&p);
        let at = |x: usize, y: usize| &bytes[(y * 80 + x) * 4..(y * 80 + x + 1) * 4];
        assert_eq!(at(19, 8), &[30, 220, 180, 255]);
        assert_eq!(at(20, 8), &[80, 100, 120, 255]);
        assert_eq!(at(60, 8), &[240, 245, 250, 255]);
        assert_eq!(at(20, 0)[3], 0);
        assert_eq!(at(19, 1), &[30, 220, 180, 255]);
        assert_eq!(at(19, 14), &[30, 220, 180, 255]);
        assert_eq!(at(20, 1), &[80, 100, 120, 255]);
        assert_eq!(at(20, 14), &[80, 100, 120, 255]);
        assert_eq!(at(19, 15)[3], 0);
    }

    #[test]
    fn gradient_meters_are_smooth_at_pixel_resolution_and_share_text_stops() {
        let hue = super::super::rgb(120, 196, 250);
        let track = super::super::rgb(60, 70, 80);
        let plot = Plot::gradient_meter(0, 1, 10, 0.5, None, &hue, &track, &hue);
        let bytes = pixels(&plot);
        let pixel = |x: usize| &bytes[(8 * 80 + x) * 4..(8 * 80 + x + 1) * 4];
        let text = plot.text_row(0);
        assert_eq!(&pixel(0)[..3], rgb(&text[0].0).unwrap());
        assert_eq!(&pixel(39)[..3], rgb(&text[4].0).unwrap());
        assert_eq!(pixel(40), &[60, 70, 80, 255]);
        // Pixels inside one text cell change too: Kitty is not painting
        // a column of identical pixels for each terminal character.
        assert_ne!(pixel(0), pixel(3));
        for x in 1..40 {
            for c in 0..3 { assert!(pixel(x)[c] >= pixel(x - 1)[c]); }
        }
        let solid = Plot::meter(0, 1, 10, 0.5, None, &hue, &track, &hue);
        let bytes = pixels(&solid);
        assert!(bytes.chunks_exact(4).filter(|p| p[3] == 255)
            .all(|p| p[..3] == [120, 196, 250] || p[..3] == [60, 70, 80]));
    }

    #[test]
    fn gradient_meters_preserve_fractional_fill_empty_tracks_and_markers() {
        let hue = super::super::rgb(175, 130, 255);
        let track = super::super::rgb(60, 70, 80);
        let mark = format!("{}{}", super::super::bg(10, 12, 18), super::super::rgb(238, 244, 252));
        for width in [0, 1, 8] {
            for fraction in [-1.0, 0.0, 0.01, 0.5, 1.0, 2.0, f64::NAN, f64::INFINITY] {
                let plot = Plot::gradient_meter(0, 1, width, fraction, None, &hue, &track, &mark);
                let text = plot.text_row(0);
                assert_eq!(text.iter().map(|(_, t)| t.chars().count()).sum::<usize>(), width);
                let eighths = (finite_fraction(fraction) * width as f64 * 8.0).round() as usize;
                assert_eq!(text.iter().filter(|(_, t)| t == "█").count(), eighths / 8);
                assert_eq!(
                    text.iter().filter(|(_, t)| LEFT_EIGHTHS[1..8].iter().any(|g| t == &g.to_string())).count(),
                    usize::from(eighths % 8 > 0),
                );
                let bytes = pixels(&plot);
                assert_eq!(bytes.len(), width * CELL_W * CELL_H * 4);
                if width > 0 && fraction == 0.01 {
                    let blank = pixels(&Plot::gradient_meter(0, 1, width, 0.0, None, &hue, &track, &mark));
                    assert_ne!(bytes, blank, "lost a measured sub-cell fill");
                }
            }
        }
        let plot = Plot::gradient_meter(0, 1, 8, 1.0, Some(1.0), &hue, &track, &mark);
        assert_eq!(plot.text_row(0)[7], (mark, "┃".into()));
        let row = plot.fill.as_ref().unwrap().row(0, 8);
        assert!(row.ends_with(super::super::NOBG), "last-cell marker leaked a background");
        let bytes = pixels(&plot);
        assert_eq!(&bytes[(8 * 64 + 62) * 4..(8 * 64 + 63) * 4], &[238, 244, 252, 255]);
    }

    #[test]
    fn stacked_gradients_preserve_categories_and_their_measured_boundaries() {
        let parts = [(0.3, super::super::rgb(126, 208, 176)), (0.7, super::super::rgb(127, 147, 172))];
        let solid = Plot::stacked_bar(0, 1, 10, &parts);
        let gradient = Plot::gradient_stacked_bar(0, 1, 10, &parts);
        let a = solid.fill.as_ref().unwrap();
        let b = gradient.fill.as_ref().unwrap();
        assert_eq!(b.text[0].len(), 10);
        for (left, right) in a.rects.iter().zip(&b.rects) {
            assert_eq!((left.x, left.width), (right.x, right.width));
        }
        let text = gradient.text_row(0);
        assert_ne!(text[0].0, text[2].0);
        assert_ne!(text[3].0, text[9].0);
        let bytes = pixels(&gradient);
        assert_eq!(&bytes[(8 * 80 + 23) * 4..(8 * 80 + 23) * 4 + 3], &rgb(&text[2].0).unwrap());
        assert_eq!(&bytes[(8 * 80 + 24) * 4..(8 * 80 + 24) * 4 + 3], &rgb(&text[3].0).unwrap());
    }

    #[test]
    fn gradient_fill_colours_clear_aa_for_every_provider_and_countdown_hue() {
        for hue in [[90,220,255], [255,200,90], [175,130,255], [255,130,120], [120,235,170],
            [160,172,190], [240,132,84], [206,214,228], [126,208,176], [120,196,250],
            [186,166,255], [232,158,200], [255,112,72], [232,226,212], [148,214,255],
            [196,214,140], [127,147,172], [0,0,0]] {
            let (start, end) = gradient_stops(hue);
            for i in 0..=1000 {
                let colour = mix_rgb(start, end, i as f64 / 1000.0);
                for background in [[0,0,0], [18,24,34], [38,56,76]] {
                    let ratio = (luminance(colour) + 0.05) / (luminance(background) + 0.05);
                    assert!(ratio >= 4.5, "{hue:?} on {background:?}: {ratio:.2}");
                }
            }
        }
    }

    #[test]
    fn a_ramped_meter_paints_each_filled_cell_its_own_colour() {
        let a = super::super::rgb(10, 20, 30);
        let b = super::super::rgb(200, 210, 220);
        let track = super::super::rgb(80, 100, 120);
        let mark = super::super::rgb(240, 245, 250);
        let p = Plot::ramped_meter(0, 0, 4, 0.5, None, &[a.clone(), b.clone()], &track, &mark);
        let bytes = pixels(&p);
        let at = |x: usize, y: usize| &bytes[(y * 32 + x) * 4..(y * 32 + x + 1) * 4];
        assert_eq!(at(4, 8), &[10, 20, 30, 255]);
        assert_eq!(at(12, 8), &[200, 210, 220, 255]);
        assert_eq!(at(20, 8), &[80, 100, 120, 255]);
        assert_eq!(at(28, 8), &[80, 100, 120, 255]);
        // A fill longer than the slice repeats the last colour, and a
        // single-entry ramp is a plain `meter` cell for cell.
        let ramped = pixels(&Plot::ramped_meter(0, 0, 4, 1.0, None, &[a.clone()], &track, &mark));
        let plain = pixels(&Plot::meter(0, 0, 4, 1.0, None, &a, &track, &mark));
        assert_eq!(ramped, plain);
        // Text fallback mirrors the cells: two filled, one track, one mark.
        let p = Plot::ramped_meter(0, 0, 4, 0.5, Some(0.75), &[a.clone(), b.clone()], &track, &mark);
        assert_eq!(
            p.fill.as_ref().unwrap().row(0, 4),
            format!("{a}█{b}█{track}░{mark}┃")
        );
    }

    #[test]
    fn a_ramped_meter_keeps_the_padded_marker_and_resets_its_text_background() {
        let cells = (0..4)
            .map(|i| super::super::rgb(20 + i * 40, 30, 50))
            .collect::<Vec<_>>();
        let track = super::super::rgb(80, 100, 120);
        let ink = super::super::rgb(238, 244, 252);
        let mark = format!("{}{ink}", super::super::bg(10, 12, 18));
        let plot = Plot::ramped_meter(0, 0, 4, 1.0, Some(0.5), &cells, &track, &mark);
        let bytes = pixels(&plot);
        let bare = pixels(&Plot::ramped_meter(0, 0, 4, 1.0, None, &cells, &track, &mark));
        for x in 0..32 {
            let offset = (8 * 32 + x) * 4;
            let pixel = &bytes[offset..offset + 4];
            match x {
                16..=17 => assert_eq!(pixel, &[238, 244, 252, 255]),
                14..=15 | 18..=19 => assert_eq!(pixel, &[10, 12, 18, 255]),
                _ => assert_eq!(pixel, &bare[offset..offset + 4]),
            }
        }
        let row = plot.fill.as_ref().unwrap().row(0, 4);
        assert_eq!(row, format!("{}█{}█{mark}┃{}{}█", cells[0], cells[1], super::super::NOBG, cells[3]));
    }

    #[test]
    fn meters_and_stacked_bars_are_text_in_kitty_mode() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let hue = super::super::rgb(120, 196, 250);
        let other = super::super::rgb(250, 180, 90);
        let track = super::super::rgb(60, 70, 80);
        let mark = format!("{}{}", super::super::bg(10, 12, 18), super::super::rgb(238, 244, 252));
        let parts = [(0.3, hue.clone()), (0.7, other.clone())];
        let plots = [
            Plot::meter(1, 1, 20, 0.43, Some(0.6), &hue, &track, &mark),
            Plot::ramped_meter(1, 2, 20, 0.43, Some(0.6), &[hue.clone(), other.clone()], &track, &mark),
            Plot::gradient_meter(1, 3, 20, 0.43, Some(0.6), &hue, &track, &mark),
            Plot::gradient_meter_between(1, 4, 20, 0.43, None, [40, 90, 200], [120, 200, 255], &track, &mark),
            Plot::stacked_bar(1, 5, 20, &parts),
            Plot::gradient_stacked_bar(1, 6, 20, &parts),
        ];
        let rows = vec![String::new(); 8];
        for plot in &plots {
            for (lost, heal) in [(true, false), (false, false), (false, true)] {
                let (text, before, after) =
                    compose(&rows, std::slice::from_ref(plot), 30, 8, true, false, lost, heal);
                assert!(!before.contains("\x1b_G") && !after.contains("\x1b_G"), "{plot:?}");
                let (plain, _, _) = compose(&rows, std::slice::from_ref(plot), 30, 8, false, false, false, false);
                assert_eq!(text, plain, "Kitty and text mode draw the same cells");
            }
            // Inside tmux too: no placeholder cells for a bar.
            let (text, before, after) =
                compose(&rows, std::slice::from_ref(plot), 30, 8, true, true, true, true);
            assert!(!before.contains("\x1b_G") && !after.contains("\x1b_G"));
            assert!(!text.concat().contains('\u{10EEEE}'));
        }
        // 43% of twenty cells is 8.6: eight whole cells and five eighths.
        let row: String = plots[0].text_row(0).iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(row, "████████▋░░░┃░░░░░░░");
        // 30% of twenty is six cells exactly; the boundary is one colour each.
        let row: String = plots[4].text_row(0).iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(row, "█".repeat(20));
        assert_eq!(plots[4].text_row(0)[5].0, hue);
        assert_eq!(plots[4].text_row(0)[6].0, other);
    }

    #[test]
    fn a_sticky_range_holds_until_the_data_leaves_it_or_it_is_twice_too_wide() {
        let mut range = StickyRange::default();
        assert_eq!(range.hold((1.0, 2.0), (0.9, 2.1)), (0.9, 2.1));
        // Jitter inside the held range keeps it, though a fresh fit moved.
        assert_eq!(range.hold((1.05, 1.95), (0.95, 2.05)), (0.9, 2.1));
        assert_eq!(range.hold((0.9, 2.1), (0.8, 2.2)), (0.9, 2.1));
        // A sample past the edge takes the fresh range.
        assert_eq!(range.hold((0.9, 2.3), (0.8, 2.4)), (0.8, 2.4));
        // A spike that left the window lets the axis tighten once the held
        // range is more than twice the fresh one.
        assert_eq!(range.hold((1.0, 1.5), (0.95, 1.55)), (0.95, 1.55));
        // Nonsense never sticks.
        assert_eq!(range.hold((1.0, 1.0), (f64::NAN, 1.0)).0.is_nan(), true);
        assert_eq!(range.hold((1.0, 1.2), (0.9, 1.3)), (0.9, 1.3));
    }

    #[test]
    fn a_dancing_placeholder_is_text_in_kitty_mode() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let colour = super::super::rgb(120, 196, 250);
        let rows = vec![String::new(); 10];
        for tick in 0..4 {
            let columns: Vec<_> = super::super::dance(12, tick, 0.0)
                .into_iter().map(|v| (v, colour.clone())).collect();
            let plots = [
                Plot::bars(1, 1, &columns, 3, 1.0, false).as_text(),
                Plot::bars(1, 5, &columns, 3, 1.0, true).as_text(),
            ];
            assert!(plots.iter().all(Plot::is_text));
            let (text, before, after) = compose(&rows, &plots, 20, 10, true, false, tick == 0, false);
            assert!(!before.contains("\x1b_G") && !after.contains("\x1b_G"), "tick {tick}");
            let (plain, _, _) = compose(&rows, &plots, 20, 10, false, false, false, false);
            assert_eq!(text, plain);
        }
        // The same bars without it are still pixels.
        let columns = vec![(0.5, colour.clone()); 12];
        let plot = Plot::bars(1, 1, &columns, 3, 1.0, false);
        assert!(!plot.is_text());
        let (_, _, after) = compose(&rows, &[plot], 20, 10, true, false, true, false);
        assert!(after.contains("a=T"));
        cleanup();
    }

    #[test]
    fn a_stacked_boundary_inside_a_cell_is_the_left_share_on_the_right_colour() {
        let a = super::super::rgb(120, 196, 250);
        let b = super::super::rgb(250, 180, 90);
        // 0.33 of ten cells is 3.3: three cells, then two eighths of a.
        let plot = Plot::stacked_bar(0, 1, 10, &[(0.33, a.clone()), (0.67, b.clone())]);
        let cells = plot.text_row(0);
        let glyphs: String = cells.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(glyphs, "███▎██████");
        assert_eq!(cells[3].0, format!("{a}{}", super::super::bg(250, 180, 90)));
        assert!(cells[4].0.starts_with(super::super::NOBG), "the next cell clears the background");
        assert_eq!(plot.fill.as_ref().unwrap().row(0, 10).matches(super::super::NOBG).count(), 1);
        // A boundary in the last cell still ends its background before any label.
        let plot = Plot::stacked_bar(0, 1, 10, &[(0.95, a.clone()), (0.05, b.clone())]);
        assert!(plot.fill.as_ref().unwrap().row(0, 10).ends_with(super::super::NOBG));
        // Colours that are not truecolour cannot be painted behind: the larger share wins.
        let plot = Plot::stacked_bar(0, 1, 10, &[(0.33, "\x1b[31m".into()), (0.67, "\x1b[32m".into())]);
        assert_eq!(plot.text_row(0)[3], ("\x1b[32m".to_string(), "█".to_string()));
        // Three categories in one cell: the middle, largest one takes it,
        // rather than the outer two splitting it between them.
        let c = super::super::rgb(90, 120, 250);
        let plot = Plot::stacked_bar(0, 1, 1, &[(0.125, a.clone()), (0.75, b.clone()), (0.125, c.clone())]);
        assert_eq!(plot.text_row(0)[0], (b.clone(), "█".to_string()));
        // An empty category between two others is not a third share: the
        // cell is still three eighths of a on c.
        let plot = Plot::stacked_bar(0, 1, 1, &[(0.375, a.clone()), (0.0, b.clone()), (0.625, c)]);
        assert_eq!(plot.text_row(0)[0], (format!("{a}{}", super::super::bg(90, 120, 250)), "▍".to_string()));
    }

    #[test]
    fn a_sub_cell_fill_needs_a_colour_or_the_pixel_bar_stays_empty() {
        let fill = super::super::rgb(10, 20, 30);
        let track = super::super::rgb(80, 100, 120);
        let mark = super::super::rgb(240, 245, 250);
        // 1% of eight cells is about two thirds of an eighth, so the text
        // bar paints one eighth when it has a colour and stays an empty
        // track when the ramp is empty.
        let sliver = Plot::ramped_meter(0, 0, 8, 0.01, None, &[fill], &track, &mark);
        let blank = Plot::ramped_meter(0, 0, 8, 0.01, None, &[], &track, &mark);
        assert_ne!(pixels(&sliver), pixels(&blank));
        let row = sliver.fill.as_ref().unwrap().row(0, 8);
        assert!(!row.contains('█') && row.contains('▏'), "{row:?}");
        assert_eq!(row.matches('░').count(), 7, "{row:?}");
        let row = blank.fill.as_ref().unwrap().row(0, 8);
        assert!(!row.contains('█') && !row.contains('▏'), "{row:?}");
        assert_eq!(row.matches('░').count(), 8, "{row:?}");
    }

    #[test]
    fn filled_plots_crop_without_changing_values_or_labels() {
        let colour = super::super::rgb(80, 220, 170);
        let p = Plot::bars(4, 3, &[(0.2, colour.clone()), (1.0, colour)], 4, 1.0, false);
        let clipped = p.clone().in_viewport(4, 1, 2).unwrap();
        let full = pixels(&p);
        let cropped = pixels(&clipped);
        assert_eq!(cropped, rows_of(&full, &p, &clipped));
        assert_eq!(cropped.len() * p.height, full.len() * clipped.visible_rows);
        assert_eq!(
            (clipped.y, clipped.first_row, clipped.visible_rows),
            (1, 2, 2)
        );
        let rows: Vec<String> = vec!["title".into(), "axis.. units".into(), "axis.. units".into()];
        // Render text directly here to avoid sharing the image cache with
        // lifecycle tests running in parallel.
        let fill = clipped.fill.as_ref().unwrap();
        for (i, row) in rows.iter().skip(1).enumerate() {
            let text = replace_cells(row, 4, 2, &fill.row(i + clipped.first_row, 2));
            assert!(text.starts_with("axis") && text.ends_with(" units"));
        }
    }

    #[test]
    fn missing_measurements_are_gaps_at_both_resolutions() {
        let c = chart(vec![Some(0.5), None, None, Some(0.5)]);
        let grid = c.cells(8, 2);
        assert!(grid.iter().all(|r| r[3].1 == 0 && r[4].1 == 0));
        let p = Plot::new(0, 1, 8, 2, c);
        let bytes = pixels(&p);
        for y in 0..32 {
            assert_eq!(bytes[(y * 64 + 32) * 4 + 3], 0);
        }
    }

    #[test]
    fn scrolling_crops_without_rescaling_and_protects_the_header() {
        let p = Plot::new(8, 4, 20, 8, chart(vec![Some(0.2)]));
        let visible = p.clone().in_viewport(5, 1, 4).unwrap();
        assert_eq!(
            (
                visible.y,
                visible.height,
                visible.first_row,
                visible.visible_rows
            ),
            (1, 8, 2, 4)
        );
        assert!(p.in_viewport(20, 1, 4).is_none());
    }

    #[test]
    fn a_plot_in_the_pinned_head_stays_put_at_every_scroll() {
        // Rows 0..6 pinned: a chart on rows 2..5 is part of the head.
        let p = Plot::new(8, 2, 20, 3, chart(vec![Some(0.2)]));
        for scroll in [0, 1, 7, 40] {
            let kept = p.clone().in_viewport(scroll, 6, 10).unwrap();
            assert_eq!(
                (kept.y, kept.first_row, kept.visible_rows),
                (2, 0, 3),
                "scroll {scroll}"
            );
        }
        // The same chart under a one-row head scrolls and crops as before.
        let moved = p.clone().in_viewport(1, 1, 10).unwrap();
        assert_eq!((moved.y, moved.first_row, moved.visible_rows), (1, 0, 3));
        let cut = p.clone().in_viewport(2, 1, 10).unwrap();
        assert_eq!((cut.y, cut.first_row, cut.visible_rows), (1, 1, 2));
        assert!(p.in_viewport(4, 1, 10).is_none());
    }

    #[test]
    fn inline_images_are_compressed_chunked_and_do_not_move_the_cursor() {
        let _transport = super::super::shm::guard();
        let p = Plot::new(8, 1, 20, 5, chart(vec![Some(0.0), Some(1.0)]));
        let command = image(&p, 0, 80, CELL_W, CELL_H);
        assert!(command.contains("f=32,t=d,o=z,s=160,v=80"));
        assert!(command.contains("c=20,r=5,C=1,q=0"));
        let payload = command.split_once(';').unwrap().1;
        // Locate the graphics header (the cursor sequence also has a semicolon).
        let payload = payload
            .split_once(";")
            .unwrap()
            .1
            .trim_end_matches("\x1b\\");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        let decoded = miniz_oxide::inflate::decompress_to_vec_zlib(&bytes).unwrap();
        assert_eq!(decoded, pixels(&p));
        assert!(command.len() < decoded.len() / 4);
    }

    #[test]
    fn replacement_keeps_axis_and_footer_text_and_removes_widget_escapes() {
        let row = format!("{}axis│....│unit\x1b[2J", super::super::rgb(100, 200, 200));
        let replaced = replace_cells(&row, 5, 4, "plot");
        assert!(replaced.contains("axis│plot"));
        assert!(replaced.ends_with("│unit"));
        assert!(!replaced.contains("\x1b[2J"));
    }

    #[test]
    fn an_https_link_does_not_move_the_cells_a_plot_replaces() {
        // The URL contains `m`. A scan that stops there treats the rest of
        // the target as columns, so the plot lands early and splits the
        // escape. The four dots are still the cells that get replaced.
        let visible = "axis│....│unit";
        let linked = super::super::link("https://example.com/opscope", visible);
        let replaced = replace_cells(&linked, 5, 4, "plot");
        assert_eq!(super::super::strip_escapes(&replaced), "axis│plot│unit");
        assert!(
            replaced.contains("\x1b]8;;https://example.com/opscope\x1b\\"),
            "the opener was split: {replaced:?}"
        );
        assert!(replaced.contains("\x1b]8;;\x1b\\"), "{replaced:?}");
    }

    #[test]
    fn an_idle_run_stays_blank_but_activity_reaches_the_baseline() {
        let mut c = chart(vec![Some(0.0); 5]);
        c.traces[0].baseline = Some(0.0);
        assert!(c.cells(10, 3).iter().flatten().all(|(_, mask)| *mask == 0));
        assert!(
            pixels(&Plot::new(0, 1, 10, 3, c.clone()))
                .iter()
                .all(|b| *b == 0)
        );
        c.traces[0].values[2] = Some(1.0);
        assert!(c.cells(10, 3)[0].iter().any(|(_, mask)| *mask != 0));
        assert!(c.cells(10, 3)[2].iter().any(|(_, mask)| *mask != 0));
    }

    #[test]
    fn image_cache_ignores_subpixel_changes_but_updates_visible_changes() {
        let _transport = super::super::shm::guard();
        let rows = vec!["title".into()];
        for width in [57, 120] {
            let meter = |level| Plot::new(3, 2, width - 6, 3, chart(vec![Some(0.4), Some(level)]));
            let first = meter(0.501);
            let next = meter(0.501 + 1e-12);
            assert_ne!(first, next);
            assert_eq!(raster_pixels(&first, width - 6, CELL_W, CELL_H), raster_pixels(&next, width - 6, CELL_W, CELL_H));
            let (_, _, after) = compose(&rows, &[first], width, 8, true, false, true, false);
            assert!(after.contains("a=T"));
            let placement = PLACEMENTS[0].load(Ordering::Acquire);
            let (_, before, after) =
                compose(&rows, std::slice::from_ref(&next), width, 8, true, false, false, false);
            assert!(before.is_empty() && after.is_empty());
            assert_eq!(PLACEMENTS[0].load(Ordering::Acquire), placement);
            let (_, before, after) = compose(&rows, &[meter(0.501 + 2e-12)], width, 8, true, false, false, true);
            assert!(before.is_empty() && after.contains("a=p") && !after.contains("a=T"));
            let (_, before, after) = compose(&rows, &[meter(0.75)], width, 8, true, false, false, false);
            assert!(before.is_empty() && after.contains("a=T"));
            assert_ne!(PLACEMENTS[0].load(Ordering::Acquire), placement);
            let mut moved = meter(0.75);
            moved.x += 1;
            let (_, before, after) = compose(&rows, &[moved], width, 8, true, false, false, false);
            assert!(before.contains("a=d") && after.contains("a=T"));
            let (text, _, _) = compose(&rows, &[next], width, 8, false, false, false, false);
            let (same_text, _, _) = compose(&rows, &[meter(0.501)], width, 8, false, false, false, false);
            assert_eq!(text, same_text);
        }
        cleanup();
    }

    #[test]
    fn image_scroll_crops_clear_the_previous_region_before_replacement() {
        let _transport = super::super::shm::guard();
        let base = Plot::new(2, 3, 12, 8, chart(vec![Some(0.2), Some(0.8)]));
        let rows = vec!["protected title".into()];
        for scroll in [0, 1, 3, 4, 6, 0] {
            let original = base.clone().in_viewport(0, 1, 10).unwrap();
            compose(&rows, &[original], 40, 12, true, false, true, false);
            let next = base.clone().in_viewport(scroll, 1, 10).unwrap();
            let (_, before, after) = compose(&rows, std::slice::from_ref(&next), 40, 12, true, false, false, false);
            if scroll == 0 {
                assert!(before.is_empty() && after.is_empty());
            } else {
                assert!(before.contains("a=d,d=I"), "scroll {scroll} left the old region alive");
                assert!(after.contains("a=T"));
            }
            // A steady frame does not delete or upload anything.
            let (_, before, after) = compose(&rows, &[next], 40, 12, true, false, false, false);
            assert!(before.is_empty() && after.is_empty());
        }
        cleanup();
    }

    #[test]
    fn a_changed_chart_removes_the_placement_it_replaced() {
        // Every upload gets a fresh placement id, so a terminal that keeps
        // placements across a re-transmit showed each earlier frame through
        // the transparent part of the new one (OPS-168).
        let _transport = super::super::shm::guard();
        let colour = super::super::rgb(240, 160, 110);
        let rows = vec!["title".into()];
        let bars = |v: f64| Plot::bars(2, 1, &[(v, colour.clone()), (1.0, colour.clone())], 3, 1.0, false);
        let (_, _, after) = compose(&rows, &[bars(0.9)], 40, 8, true, false, true, false);
        assert!(after.contains("a=T") && !after.contains("a=d"));
        let first = PLACEMENTS[0].load(Ordering::Acquire);
        let (_, before, after) = compose(&rows, &[bars(0.2)], 40, 8, true, false, false, false);
        let second = PLACEMENTS[0].load(Ordering::Acquire);
        assert_ne!(first, second);
        // The new frame goes up before the old one comes down, so nothing
        // blinks, and only that one placement goes: the image stays.
        assert!(before.is_empty());
        let removal = delete_placement(0, first);
        let upload = after.find("a=T").unwrap();
        assert!(removal.contains(",d=i,") && removal.contains(&format!(",p={first},")));
        assert!(after.find(&removal).is_some_and(|at| at > upload));
        assert!(!after.contains(&format!(",p={second},q=2")));
        // A moved chart leaves nothing at its old place either.
        let mut moved = bars(0.2);
        moved.y += 1;
        let (_, before, after) = compose(&rows, &[moved], 40, 8, true, false, false, false);
        assert!(before.contains(&delete(0)));
        assert!(after.contains("a=T"));
        cleanup();
    }

    #[test]
    fn pixel_cache_compares_line_crops_even_without_a_retained_buffer() {
        let p = Plot::new(2, 1, 12, 4, chart(vec![Some(0.2), Some(0.8)]));
        let mut next = p.clone();
        next.chart.traces[0].values[0] = Some(0.2 + 1e-12);
        let rgba = raster_pixels(&p, 12, CELL_W, CELL_H);
        let next_rgba = raster_pixels(&next, 12, CELL_W, CELL_H);
        assert_ne!(p, next);
        for buffer in [Some(rgba), None] {
            let cached = CachedPlot { plot: p.clone(), cols: 12, cell_size: (CELL_W, CELL_H), rgba: buffer, uploaded: Instant::now() };
            assert!(cached.same_pixels(&next, 12, (CELL_W, CELL_H), &next_rgba));
            assert!(!cached.same_pixels(&next, 11, (CELL_W, CELL_H), &next_rgba));
            assert!(!cached.same_pixels(&next, 12, (20, 40), &next_rgba));
            let mut moved = next.clone();
            moved.y += 1;
            assert!(!cached.same_pixels(&moved, 12, (CELL_W, CELL_H), &next_rgba));
        }
    }

    #[test]
    fn image_cache_reuses_unchanged_plots_and_deletes_on_fallback_or_screen_change() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let p = Plot::new(2, 1, 10, 3, chart(vec![Some(0.2), Some(0.8)]));
        let rows = vec!["protected title".into(), "axis".into()];
        let (_, _, bytes) = compose(&rows, &[p.clone()], 40, 8, true, false, true, false);
        assert!(bytes.contains("a=T"));
        let (_, before, after) = compose(&rows, &[p.clone()], 40, 8, true, false, false, false);
        assert!(before.is_empty() && after.is_empty());
        // The periodic whole frame re-places the held image, never resends it.
        let (_, before, after) = compose(&rows, &[p.clone()], 40, 8, true, false, false, true);
        assert!(before.is_empty() && after.contains("a=p") && !after.contains("a=T"));
        let (_, before, after) = compose(&rows, &[p.clone()], 40, 8, true, false, true, false);
        assert!(before.contains("a=d") && after.contains("a=T"));
        let (text, before, after) = compose(&rows, &[p.clone()], 40, 8, false, false, false, false);
        assert!(before.contains("a=d") && after.is_empty());
        assert!(
            text.iter()
                .any(|row| row.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)))
        );
        let mut header_plot = p.clone();
        header_plot.y = 0;
        let (text, _, after) = compose(&rows, &[header_plot], 40, 8, true, false, false, false);
        assert_eq!(text[0], rows[0]);
        assert!(after.is_empty());
        compose(&rows, &[p], 40, 8, true, false, false, false);
        let (_, before, after) = compose(&rows, &[], 40, 8, true, false, false, false);
        assert!(before.contains("a=d") && after.is_empty());
        // A quota overview can have more than sixteen visible bars. Keep
        // every one in Kitty and clean up the highest slot as well.
        let colour = super::super::rgb(120, 196, 250);
        let plots: Vec<_> = (0..32).map(|i| Plot::heatmap_levels(
            2, i + 1, &[vec![Some((colour.clone(), 4)); 4]], &colour,
        )).collect();
        let rows = vec!["          ".into(); 34];
        let (text, _, after) = compose(&rows, &plots, 10, 34, true, false, true, false);
        assert_eq!(after.matches("a=T").count(), 32);
        assert!(!text.iter().any(|row| row.contains('█') || row.contains('░')));
        let ids: std::collections::HashSet<_> = (0..32).map(image_id).collect();
        assert_eq!(ids.len(), 32);
        assert_eq!(LIVE.load(Ordering::Acquire), u32::MAX);
        let (_, before, after) = compose(&rows, &[], 10, 34, true, false, false, false);
        assert_eq!(before.matches("a=d").count(), 32);
        assert!(after.is_empty());
        assert_eq!(LIVE.load(Ordering::Acquire), 0);
    }

    #[test]
    fn an_under_text_change_replaces_the_placement_without_resending() {
        let _transport = super::super::shm::guard();
        let rows = vec!["title".into(), "keep".into()];
        let plain = Plot::new(2, 1, 8, 2, chart(vec![Some(0.2), Some(0.8)]));
        let (_, _, first) = compose(&rows, &[plain.clone()], 40, 6, true, false, true, false);
        assert!(first.contains("a=T"));
        assert!(graphics_keys(&first).iter().all(|keys| !keys.contains("z=")));
        let over = plain.clone().under_text();
        let (_, _, placed) = compose(&rows, &[over.clone()], 40, 6, true, false, false, false);
        assert!(!placed.contains("a=T"), "{placed}");
        assert!(placed.contains("a=p") && placed.contains("z=-1"), "{placed}");
        let (_, _, quiet) = compose(&rows, &[over.clone()], 40, 6, true, false, false, false);
        assert!(quiet.is_empty(), "{quiet}");
        let (_, _, back) = compose(&rows, &[plain], 40, 6, true, false, false, false);
        assert!(!back.contains("a=T"), "{back}");
        assert!(back.contains("a=p") && !back.contains("z="), "{back}");
        let (_, before, after) = compose(&rows, &[], 40, 6, true, false, false, false);
        assert!(before.contains("a=d") && after.is_empty());
    }

    #[test]
    fn multi_chunk_images_round_trip_with_exact_cropped_pixels() {
        let _transport = super::super::shm::guard();
        let mut c = chart(Vec::new());
        c.slots = 120;
        let mut seed = 7u32;
        c.traces = (0..12)
            .map(|i| Trace {
                positions: None,
                values: (0..120)
                    .map(|_| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        Some(seed as f64 / u32::MAX as f64)
                    })
                    .collect(),
                colour: super::super::rgb(30 + i * 15, 220 - i * 10, 170),
                baseline: None,
            })
            .collect();
        let base = Plot::new(3, 2, 100, 10, c);
        let p = base.clone().in_viewport(3, 1, 5).unwrap();
        let command = image(&p, 0, 70, CELL_W, CELL_H);
        let chunks: Vec<_> = command.split("\x1b_G").skip(1).collect();
        assert!(chunks.len() > 1);
        let mut payload = String::new();
        for (i, chunk) in chunks.iter().enumerate() {
            let (keys, data) = chunk.split_once(';').unwrap();
            let data = data.trim_end_matches("\x1b\\");
            assert!(data.len() <= 4096);
            assert_eq!(data.len() % 4, 0);
            assert!(keys.contains(if i + 1 == chunks.len() { "m=0" } else { "m=1" }));
            payload.push_str(data);
        }
        let encoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        let decoded = miniz_oxide::inflate::decompress_to_vec_zlib(&encoded).unwrap();
        let full = pixels(&base);
        let visible = rows_of(&full, &base, &p);
        assert_eq!(pixels(&p), visible);
        let expected: Vec<_> = visible
            .chunks(base.width * CELL_W * 4)
            .flat_map(|row| row[..67 * CELL_W * 4].iter().copied())
            .collect();
        assert_eq!(decoded, expected);
        assert!(command.contains("f=32,"));
        assert!(command.contains(&format!("v={}", p.visible_rows * CELL_H)));
    }

    #[test]
    fn a_scrolled_chart_allocates_the_visible_rows() {
        let mut c = chart(Vec::new());
        c.slots = 100;
        c.traces = (0..12)
            .map(|i| Trace {
                positions: None,
                values: (0..100)
                    .map(|n| Some(((n * (i + 3)) % 17) as f64 / 16.0))
                    .collect(),
                colour: super::super::rgb(40 + (i as u8) * 12, 80 + (i as u8) * 8, 160),
                baseline: None,
            })
            .collect();
        let p = Plot::new(0, 0, 100, 10, c);
        ALLOCATED.with(|cell| cell.set(0));
        let full = pixels(&p);
        let full_bytes = ALLOCATED.with(|cell| cell.get());
        let scrolled = p.clone().in_viewport(5, 0, 5).unwrap();
        assert_eq!((scrolled.height, scrolled.visible_rows), (10, 5));
        ALLOCATED.with(|cell| cell.set(0));
        let cropped = pixels(&scrolled);
        let cropped_bytes = ALLOCATED.with(|cell| cell.get());
        assert_eq!(cropped, rows_of(&full, &p, &scrolled));
        assert_eq!(cropped.len() * 2, full.len());
        // One raster plus one coverage buffer per trace, both the crop.
        assert_eq!(cropped_bytes * p.height, full_bytes * scrolled.visible_rows);
        assert_eq!(cropped_bytes, cropped.len() * (1 + p.chart.traces.len()));
        let pane = raster_pixels(&scrolled, 40, CELL_W, CELL_H);
        assert_eq!(pane.len(), scrolled.visible_rows * CELL_H * 40 * CELL_W * 4);
        let row = 100 * CELL_W * 4;
        let cols = 40 * CELL_W * 4;
        let expected: Vec<u8> = cropped
            .chunks(row)
            .flat_map(|line| line[..cols].iter().copied())
            .collect();
        assert_eq!(pane, expected);
    }

    #[test]
    fn opaque_fills_are_rgb_and_anything_with_a_gap_stays_rgba() {
        let _transport = super::super::shm::guard();
        let colour = super::super::rgb(90, 210, 140);
        let solid = Plot::heatmap_levels(0, 0, &[vec![Some((colour.clone(), 4)); 4]], &colour);
        let command = image(&solid, 0, 80, CELL_W, CELL_H);
        assert!(command.contains("f=24,t=d,o=z,s=32,v=16"));
        let (format, decoded) = decode_image(&command);
        assert_eq!(format, 24);
        let rgba = pixels(&solid);
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|px| {
                assert_eq!(px[3], 255);
                px[..3].iter().copied()
            })
            .collect();
        assert_eq!(decoded, rgb);
        let gapped = Plot::heatmap(0, 0, &[vec![None, Some(colour.clone())]], &colour);
        let command = image(&gapped, 0, 80, CELL_W, CELL_H);
        assert!(command.contains("f=32,"));
        let (_, decoded) = decode_image(&command);
        assert_eq!(decoded, pixels(&gapped));
        let line = Plot::new(0, 0, 8, 2, chart(vec![Some(0.2), Some(0.8)]));
        assert!(image(&line, 0, 80, CELL_W, CELL_H).contains("f=32,"));
    }

    #[test]
    fn line_row_is_the_terminal_row_of_the_stroke() {
        // 20% of a four-row chart. Cell rounding lands on row 2.
        assert_eq!(((1.0 - 0.2) * 3.0_f64).round() as usize, 2);
        assert_eq!(line_row(0.2, 4), 3);
        assert_eq!(inked_rows(&chart(vec![Some(0.2); 4]), 4), vec![3]);
        // Inverted 20% is the fraction 0.8, and cell rounding lands on row 1.
        assert_eq!((0.2_f64 * 3.0).round() as usize, 1);
        assert_eq!(line_row(0.8, 4), 0);
        assert_eq!(inked_rows(&chart(vec![Some(0.8); 4]), 4), vec![0]);
        assert_eq!(line_row(0.5, 1), 0);
        assert_eq!(line_row(0.5, 0), 0);
        assert_eq!(line_col(0.0, 4), 0);
        assert_eq!(line_col(1.0, 4), 3);
        assert_eq!(line_col(0.5, 0), 0);
        let (cell_w, _) = super::super::terminal::cell_size();
        let width = 4 * cell_w.max(1);
        let x = (0.2_f64 * (width - 1) as f64).round() as usize;
        assert_eq!(line_col(0.2, 4), x / cell_w.max(1));
    }

    fn inked_rows(chart: &LineChart, rows: usize) -> Vec<usize> {
        let plot = Plot::new(0, 0, 4, rows, chart.clone());
        let bytes = pixels(&plot);
        let w = 4 * CELL_W;
        let mut hit = Vec::new();
        for row in 0..rows {
            let ink = (0..CELL_H).any(|y| {
                (0..w).any(|x| bytes[((row * CELL_H + y) * w + x) * 4 + 3] != 0)
            });
            if ink {
                hit.push(row);
            }
        }
        hit
    }

    #[test]
    fn under_text_keeps_cell_text_in_pixel_mode_and_matches_braille() {
        // compose() writes the shared image cache. Without the guard this
        // races the other cache tests and fails most of the time.
        let _transport = super::super::shm::guard();
        let rows = vec![
            "title".into(),
            "ab12.3ms later".into(),
            "abaxis values".into(),
        ];
        let chart = chart(vec![Some(0.2), Some(0.8)]);
        let plain = Plot::new(2, 1, 8, 2, chart);
        let over = plain.clone().under_text();
        assert!(over.under_text);
        let (braille, _, _) = compose(&rows, &[plain], 40, 6, false, false, true, false);
        let (same, _, quiet) = compose(&rows, &[over.clone()], 40, 6, false, false, true, false);
        assert_eq!(braille, same);
        assert!(quiet.is_empty());
        assert!(braille.iter().any(|row| row.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))));
        assert!(!braille[1].contains("12.3ms"));
        let (text, _, after) = compose(&rows, &[over], 40, 6, true, false, true, false);
        assert!(text[1].contains("12.3ms"), "{:?}", text[1]);
        assert!(text[2].contains("axis"));
        assert!(after.contains("a=T"));
        assert!(graphics_keys(&after).iter().any(|keys| keys.contains("z=-1")));
        let colour = super::super::rgb(30, 220, 180);
        let cols = vec![(1.0, colour)];
        let bars = Plot::bars(0, 1, &cols, 1, 1.0, false).under_text();
        assert!(!bars.under_text, "a solid bar is not a line chart");
        let bar_rows = vec![String::new(), "keep".into()];
        let (text, _, after) = compose(&bar_rows, &[bars], 20, 4, true, false, true, false);
        assert!(!text[1].contains("keep"));
        assert!(graphics_keys(&after).iter().all(|keys| !keys.contains("z=")));
        compose(&rows, &[], 40, 6, true, false, true, false);
    }

    #[test]
    fn placeholders_keep_under_text_readings() {
        let _transport = super::super::shm::guard();
        // Four blanks, then the reading. The plot starts on the blanks.
        let plain = "ab    12.3ms later".to_string();
        let rows = vec!["title".into(), plain.clone(), "abaxis values".into()];
        let chart = chart(vec![Some(0.2), Some(0.8)]);
        let over = Plot::new(2, 1, 10, 2, chart.clone()).under_text();
        compose(&rows, &[], 40, 6, true, true, true, false);
        let (text, before, after) = compose(&rows, &[over], 40, 6, true, true, true, false);
        assert!(text[1].contains("12.3ms"), "{:?}", text[1]);
        assert!(text[1].contains('\u{10EEEE}'), "{:?}", text[1]);
        assert!(text[2].contains("axis") && text[2].contains("value"), "{:?}", text[2]);
        let reading = text[1].find("12.3ms").unwrap();
        let cell = text[1][..reading].rfind('\u{10EEEE}').unwrap();
        let reset = text[1][..reading].rfind("\x1b[0m").unwrap();
        assert!(cell < reset && reset < reading, "{:?}", text[1]);
        assert_eq!(super::super::display_width(&text[1]), plain.chars().count());
        assert!(before.contains("q=2,U=1"), "{before:?}");
        assert!(!before.contains("a=p") && !after.contains("a=p"), "{before:?} {after:?}");
        // The reading's own colour is put back after the image-id colour.
        // Row 0 is the pinned title; a plot there is not drawn.
        let colour = super::super::rgb(30, 220, 180);
        let coloured = format!("ab    {colour}12.3ms");
        let rows = vec!["title".into(), coloured];
        let over = Plot::new(2, 1, 10, 1, chart.clone()).under_text();
        compose(&rows, &[], 40, 4, true, true, true, false);
        let (text, _, _) = compose(&rows, &[over], 40, 4, true, true, true, false);
        let reading = text[1].find("12.3ms").unwrap();
        let paint = text[1][..reading].rfind(&colour).unwrap();
        let cell = text[1][..reading].rfind('\u{10EEEE}').unwrap();
        assert!(cell < paint && paint < reading, "{:?}", text[1]);
        // A chart that did not ask to keep its text still becomes placeholders.
        let bare = Plot::new(2, 1, 10, 1, chart);
        compose(&rows, &[], 40, 4, true, true, true, false);
        let (text, _, _) = compose(&rows, &[bare], 40, 4, true, true, true, false);
        assert!(!text[1].contains("12.3ms"), "{:?}", text[1]);
        compose(&rows, &[], 40, 4, true, true, true, false);
    }

    fn graphics_keys(bytes: &str) -> Vec<&str> {
        bytes
            .split("\x1b_G")
            .skip(1)
            .filter_map(|chunk| chunk.split(';').next())
            .collect()
    }

    #[test]
    fn placeholders_are_one_cell_and_direct_placement_stays() {
        let _transport = super::super::shm::guard();
        let rows = vec![
            "title".into(),
            "ab12.3ms later".into(),
            "abaxis values".into(),
        ];
        let plot = Plot::new(2, 1, 8, 2, chart(vec![Some(0.2), Some(0.8)]));
        compose(&rows, &[], 40, 6, true, true, true, false);
        let (text, before, after) = compose(&rows, &[plot.clone()], 40, 6, true, true, true, false);
        assert!(text[1].contains('\u{10EEEE}'), "{:?}", text[1]);
        assert!(before.contains("q=2,U=1"), "{before:?}");
        assert!(before.contains("a=T"), "{before:?}");
        assert!(before.contains("\x1bPtmux;"));
        assert!(!before.contains("a=p"), "{before:?}");
        assert!(
            !before.contains("\x1b[2;3H"),
            "a virtual placement must not move the cursor: {before:?}"
        );
        assert!(!after.contains("a=T"), "{after:?}");
        let frame = format!("{before}{}{after}", text.concat());
        let upload = frame.find("q=2,U=1").expect("upload");
        let cell = frame.find('\u{10EEEE}').expect("placeholder");
        assert!(upload < cell, "the virtual placement must precede its cells");
        // A second transmission deletes the previous image before the new one.
        let (text, before, after) = compose(&rows, &[plot.clone()], 40, 6, true, true, true, false);
        let frame = format!("{before}{}{after}", text.concat());
        let delete_at = frame.find("a=d").expect("delete");
        let upload = frame.find("q=2,U=1").expect("upload");
        let cell = frame.find('\u{10EEEE}').expect("placeholder");
        assert!(delete_at < upload && upload < cell, "{frame:?}");
        let cell = crate::placeholder::placeholder_cell(42, 0, 0);
        let mixed = format!("ab{cell}cd");
        assert_eq!(super::super::display_width(&mixed), 5);
        let replaced = replace_cells(&mixed, 2, 1, "Z");
        let z = replaced.find('Z').expect("replacement");
        let tail = replaced.find("cd").expect("tail");
        assert!(z < tail, "{replaced:?}");
        assert!(!replaced.contains('\u{10EEEE}'), "{replaced:?}");
        assert_eq!(super::super::display_width(&replaced), 5);
        // The whole frame resends the quiet upload. A q=1 probe would be
        // typed into the pane when tmux does not forward the APC reply.
        let (text, before, again) = compose(&rows, &[plot.clone()], 40, 6, true, true, false, true);
        assert!(before.contains("q=2,U=1") && before.contains("a=T"), "{before:?}");
        assert!(!before.contains("a=p") && !again.contains("a=p"), "{before:?} {again:?}");
        assert!(!before.contains("q=1") && !again.contains("q=1"), "{before:?} {again:?}");
        let frame = format!("{before}{}{again}", text.concat());
        let upload = frame.find("q=2,U=1").expect("whole-frame upload");
        let cell = frame.find('\u{10EEEE}').expect("placeholder");
        assert!(upload < cell, "the resent image must precede its cells");
        // A frame that is not the whole frame does not resend a static chart.
        let (_, quiet, still) = compose(&rows, &[plot.clone()], 40, 6, true, true, false, false);
        assert!(quiet.is_empty() && still.is_empty(), "{quiet:?} {still:?}");
        let (direct, _, placed) = compose(&rows, &[plot], 40, 6, true, false, true, false);
        assert!(!direct.iter().any(|row| row.contains('\u{10EEEE}')));
        assert!(placed.contains("a=T"));
        assert!(!placed.contains("U=1"));
        compose(&rows, &[], 40, 6, true, false, true, false);
    }

    #[test]
    fn passthrough_wraps_frame_edits_and_leaves_shared_memory_unwrapped() {
        let _transport = super::super::shm::guard();
        struct ResetPassthrough;
        impl Drop for ResetPassthrough {
            fn drop(&mut self) {
                set_passthrough(false);
            }
        }
        let _reset = ResetPassthrough;
        set_passthrough(false);
        let direct = emit_graphics("\x1b_Ga=T,t=d,i=1,q=1\x1b\\", false);
        assert_eq!(direct, "\x1b_Ga=T,t=d,i=1,q=1\x1b\\");
        let shared = emit_graphics("\x1b_Ga=T,t=s,i=1,q=1\x1b\\", false);
        assert_eq!(shared, "\x1b_Ga=T,t=s,i=1,q=1\x1b\\");
        assert!(emit_graphics("\x1b_Ga=T,t=s,i=1,q=1\x1b\\", true).is_empty());
        // The payload can contain the letters of a key. Only the keys count.
        let payload = emit_graphics("\x1b_Ga=T,t=d,q=1;abcd t=s xyz\x1b\\", true);
        assert!(payload.starts_with("\x1bPtmux;"), "{payload:?}");
        assert!(payload.contains("t=s"));
        set_passthrough(true);
        for action in ["a=f", "a=a", "a=c"] {
            let raw = format!("\x1b_G{action},i=1,q=1\x1b\\");
            let wrapped = emit_graphics(&raw, false);
            assert!(wrapped.starts_with("\x1bPtmux;"), "{action}: {wrapped:?}");
            assert!(wrapped.contains(action), "{action}: {wrapped:?}");
        }
        let shared = emit_graphics("\x1b_Ga=T,t=s,i=1,q=1\x1b\\", false);
        assert_eq!(shared, "\x1b_Ga=T,t=s,i=1,q=1\x1b\\");
        assert!(emit_graphics("\x1b_Ga=T,t=s,i=1,q=1\x1b\\", true).is_empty());
        let upload = emit_graphics("\x1b_Ga=T,t=d,i=1,q=1\x1b\\", true);
        assert!(upload.starts_with("\x1bPtmux;"), "{upload:?}");
        set_passthrough(false);
    }

    #[test]
    fn signal_cleanup_wraps_deletes_the_same_way_as_the_query() {
        let raw = b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\";
        let mut out = [0u8; 80];
        let n = wrap_graphics(raw, &mut out);
        let wrapped = super::super::terminal::tmux_passthrough(std::str::from_utf8(raw).unwrap());
        assert_eq!(&out[..n], wrapped.as_bytes());
    }

    fn decode_image(command: &str) -> (u8, Vec<u8>) {
        let format = if command.contains("f=24,") { 24 } else { 32 };
        let mut payload = String::new();
        for chunk in command.split("\x1b_G").skip(1) {
            let (_, data) = chunk.split_once(';').unwrap();
            payload.push_str(data.trim_end_matches("\x1b\\"));
        }
        let encoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        (
            format,
            miniz_oxide::inflate::decompress_to_vec_zlib(&encoded).unwrap(),
        )
    }

    #[test]
    #[ignore = "requires an OPSCOPE_CAPTURED_IMAGE fixture from a live widget"]
    fn measure_captured_compression_levels() {
        let path = std::env::var("OPSCOPE_CAPTURED_IMAGE").expect("captured image JSON path");
        let sample: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let pixels = base64::engine::general_purpose::STANDARD
            .decode(sample["rgba"].as_str().unwrap()).unwrap();
        let w = sample["width"].as_u64().unwrap();
        let h = sample["height"].as_u64().unwrap();
        assert_eq!(pixels.len() as u64, w * h * 4);
        for level in [3, 6, 9] {
            let started = std::time::Instant::now();
            let mut bytes = 0;
            for _ in 0..20 {
                let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&pixels, level);
                bytes = compressed.len();
                std::hint::black_box(compressed);
            }
            eprintln!("captured {w}x{h} RGBA raw={} level={level} bytes={bytes} mean={:?}",
                pixels.len(), started.elapsed() / 20);
        }
    }

    /// `compose` keeps one process-wide image cache. Tests that drive it
    /// hold this for the whole test so a parallel run cannot swap the cache
    /// between two of their calls.
    fn compose_lock() -> std::sync::MutexGuard<'static, ()> {
        super::test_lock()
    }

    /// Turns frames on for this thread and off again, including on panic.
    struct FramesOn;
    impl FramesOn {
        fn new() -> Self {
            FRAMES.with(|cell| cell.set(true));
            Self
        }
    }
    impl Drop for FramesOn {
        fn drop(&mut self) {
            FRAMES.with(|cell| cell.set(false));
        }
    }

    fn slide(values: Vec<Option<f64>>, extra: Option<f64>) -> (Plot, Plot) {
        let old = Plot::new(2, 1, 8, 3, chart(values.clone()));
        let mut next = values;
        next.remove(0);
        next.push(extra);
        let new = Plot::new(2, 1, 8, 3, chart(next));
        (old, new)
    }

    fn assert_pixels_match(got: &[u8], want: &[u8]) {
        assert_eq!(got.len(), want.len());
        let row = 64 * 4;
        for (i, (a, b)) in got.iter().zip(want).enumerate() {
            if a != b {
                panic!(
                    "pixel mismatch at x={} y={} byte {}: got {a} want {b}",
                    (i % row) / 4,
                    i / row,
                    i % 4
                );
            }
        }
    }

    fn spliced(old: &[u8], new: &[u8], img_w: usize, dx: usize) -> Vec<u8> {
        let col_w = dx + 1;
        let col_x = img_w - col_w;
        let row = img_w * 4;
        let h = new.len() / row;
        let mut out = vec![0u8; new.len()];
        for y in 0..h {
            let row_at = y * row;
            out[row_at..row_at + 4].copy_from_slice(&new[row_at..row_at + 4]);
            for x in 1..col_x {
                let src = (y * img_w + x + dx) * 4;
                let dst = (y * img_w + x) * 4;
                out[dst..dst + 4].copy_from_slice(&old[src..src + 4]);
            }
            let at = (y * img_w + col_x) * 4;
            out[at..at + col_w * 4].copy_from_slice(&new[at..at + col_w * 4]);
        }
        out
    }

    fn trace_of(values: &[f64]) -> Trace {
        Trace {
            positions: None,
            values: values.iter().copied().map(Some).collect(),
            colour: super::super::rgb(30, 220, 180),
            baseline: None,
        }
    }

    #[test]
    fn an_ambiguous_trace_does_not_borrow_another_traces_shift() {
        // Eight slots. The repeated trace matches shifts of two, four and
        // six samples, not one. A sibling that uniquely slid by one must
        // not drag it along: a nine-pixel shift is not that trace.
        let repeating = [0.2, 0.8, 0.2, 0.8, 0.2, 0.8, 0.2, 0.8];
        let repeating_next = [0.2, 0.8, 0.2, 0.8, 0.2, 0.8, 0.3, 0.4];
        let unique: Vec<f64> = (1..=8).map(|i| i as f64 / 10.0).collect();
        let mut unique_next = unique[1..].to_vec();
        unique_next.push(0.9);
        assert_eq!(
            shared_slide(
                &[trace_of(&repeating), trace_of(&unique)],
                &[trace_of(&repeating_next), trace_of(&unique_next)],
                8,
            ),
            None
        );
        let old = Plot::new(2, 1, 8, 3, chart(repeating.into_iter().map(Some).collect()));
        let new = Plot::new(
            2,
            1,
            8,
            3,
            chart(repeating_next.into_iter().map(Some).collect()),
        );
        assert!(spliced(&pixels(&old), &pixels(&new), 64, 9) != pixels(&new));

        // [0, 1, 0, 1, 0, 1] → [0, 1, 0, 1, 0.2, 0.3] matches two and four, not three.
        let periodic = [0.0, 1.0, 0.0, 1.0, 0.0, 1.0];
        let periodic_next = [0.0, 1.0, 0.0, 1.0, 0.2, 0.3];
        let six: Vec<f64> = (1..=6).map(|i| i as f64 / 10.0).collect();
        let six_next = vec![0.4, 0.5, 0.6, 0.7, 0.8, 0.9];
        assert_eq!(
            shared_slide(
                &[trace_of(&periodic), trace_of(&six)],
                &[trace_of(&periodic_next), trace_of(&six_next)],
                6,
            ),
            None
        );

        // A constant series matches every shift, including the unique one.
        let flat = [0.5; 8];
        assert_eq!(
            shared_slide(
                &[trace_of(&flat), trace_of(&unique)],
                &[trace_of(&flat), trace_of(&unique_next)],
                8,
            ),
            Some(1)
        );

        // Positions keep their own candidate shifts. These match two and
        // four, while the values uniquely match one.
        let mut old_pos = trace_of(&unique);
        let mut new_pos = trace_of(&unique_next);
        old_pos.positions = Some(repeating.to_vec());
        new_pos.positions = Some(repeating_next.to_vec());
        assert_eq!(shared_slide(&[old_pos], &[new_pos], 8), None);
    }

    #[test]
    fn an_ambiguous_chart_is_uploaded_whole_and_a_constant_trace_may_slide() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let _frames = FramesOn::new();
        let rows = vec!["protected title".into(), "axis".into()];
        let repeating = [0.2, 0.8, 0.2, 0.8, 0.2, 0.8, 0.2, 0.8];
        let repeating_next = [0.2, 0.8, 0.2, 0.8, 0.2, 0.8, 0.3, 0.4];
        let unique: Vec<f64> = (1..=8).map(|i| i as f64 / 10.0).collect();
        let mut unique_next = unique[1..].to_vec();
        unique_next.push(0.9);
        let old = Plot::new(2, 1, 8, 3, chart_of(&[&repeating[..], &unique]));
        let new = Plot::new(
            2,
            1,
            8,
            3,
            chart_of(&[&repeating_next[..], unique_next.as_slice()]),
        );
        compose(&rows, &[old], 40, 8, true, false, true, false);
        let (_, _, bytes) = compose(&rows, &[new], 40, 8, true, false, false, false);
        assert!(bytes.contains("a=T") && !bytes.contains("a=c"));
        compose(&rows, &[], 40, 8, true, false, false, false);

        let flat = [0.5; 8];
        let old = Plot::new(2, 1, 8, 3, chart_of(&[&flat[..], &unique]));
        let new = Plot::new(2, 1, 8, 3, chart_of(&[&flat[..], unique_next.as_slice()]));
        compose(&rows, &[old], 40, 8, true, false, true, false);
        let (_, before, after) = compose(&rows, &[new], 40, 8, true, false, false, false);
        assert!(
            before.is_empty()
                && after.contains("a=c")
                && after.contains("a=f")
                && !after.contains("a=T")
        );
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    fn chart_of(traces: &[&[f64]]) -> LineChart {
        let mut chart = chart(traces[0].iter().copied().map(Some).collect());
        for values in &traces[1..] {
            chart.traces.push(trace_of(values));
        }
        chart
    }

    #[test]
    fn a_one_sample_shift_matches_a_full_raster() {
        // 8 cells, 8 slots: (64 - 1) / 7 = 9, a whole number of pixels.
        let samples = vec![
            Some(0.2),
            Some(0.5),
            None,
            Some(0.8),
            Some(0.15),
            Some(0.6),
            Some(0.35),
            Some(0.9),
        ];
        let (old, new) = slide(samples, Some(0.4));
        let dx = slide_dx(&old.chart.traces, &new.chart.traces, 8, 64, 1).unwrap();
        assert_eq!(dx, 9);
        assert_pixels_match(
            &spliced(&pixels(&old), &pixels(&new), 64, dx),
            &pixels(&new),
        );

        let mut flat = chart(vec![Some(0.5); 8]);
        flat.traces[0].baseline = Some(0.0);
        let old = Plot::new(0, 1, 8, 3, flat.clone());
        let mut next = flat;
        next.traces[0].values.remove(0);
        next.traces[0].values.push(Some(0.7));
        let new = Plot::new(0, 1, 8, 3, next);
        let dx = slide_dx(&old.chart.traces, &new.chart.traces, 8, 64, 1).unwrap();
        assert_eq!(dx, 9);
        assert_pixels_match(
            &spliced(&pixels(&old), &pixels(&new), 64, dx),
            &pixels(&new),
        );
    }

    #[test]
    fn frame_edits_match_full_rasters_at_reported_cell_sizes() {
        let old = Plot::new(2, 1, 8, 3, chart(vec![Some(0.2), Some(0.6), Some(0.3), Some(0.5)]));
        let new = Plot::new(2, 1, 8, 3, chart(vec![Some(0.6), Some(0.3), Some(0.5), Some(0.9)]));
        for cell in [(8, 16), (20, 40)] {
            let w = new.width * cell.0;
            let h = new.visible_rows * cell.1;
            let before = raster_pixels(&old, old.width, cell.0, cell.1);
            let after = raster_pixels(&new, new.width, cell.0, cell.1);
            let dx = (w - 1) / 3;
            let edit = frame_edit(&old, &new, 0, 40, cell, &after).expect("whole-pixel slide");
            assert!(edit.contains(&format!("w={},h={h}", w - dx)));
            assert_eq!(frame_column(&edit, 0), column_rgba(&after, w, 0, 1));
            assert_eq!(frame_column(&edit, w - dx - 1), column_rgba(&after, w, w - dx - 1, dx + 1));
            assert_eq!(spliced(&before, &after, w, dx), after);
        }
        let mut moved = new.clone();
        moved.y += 1;
        assert!(frame_edit(&old, &moved, 0, 40, (8, 16), &pixels(&moved)).is_none());
        assert!(frame_edit(&old, &new.clone().under_text(), 0, 40, (8, 16), &pixels(&new)).is_none());
    }

    #[test]
    fn a_sample_tick_sends_a_frame_edit_and_a_rescale_sends_the_image() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let _frames = FramesOn::new();
        let rows = vec!["protected title".into(), "axis".into()];
        let (old, new) = slide(
            vec![
                Some(0.2),
                Some(0.5),
                Some(0.1),
                Some(0.8),
                Some(0.4),
                Some(0.6),
                Some(0.3),
                Some(0.9),
            ],
            Some(0.15),
        );
        // Until the probe succeeds, a tick is still a full upload.
        FRAMES.with(|cell| cell.set(false));
        let (_, _, bytes) = compose(&rows, &[old.clone()], 40, 8, true, false, true, false);
        assert!(bytes.contains("a=T") && !bytes.contains("a=c"));
        let (_, _, bytes) = compose(&rows, &[new.clone()], 40, 8, true, false, false, false);
        assert!(bytes.contains("a=T") && !bytes.contains("a=c"));
        compose(&rows, &[], 40, 8, true, false, false, false);

        FRAMES.with(|cell| cell.set(true));
        let (_, _, bytes) = compose(&rows, &[old.clone()], 40, 8, true, false, true, false);
        assert!(bytes.contains("a=T"));
        let (_, before, after) = compose(&rows, &[new.clone()], 40, 8, true, false, false, false);
        assert!(
            before.is_empty()
                && after.contains("a=c")
                && after.contains("a=f")
                && !after.contains("a=T"),
            "tick should edit the held image"
        );
        assert!(after.contains("r=1"), "the column edits the root frame");
        let rgba = pixels(&new);
        assert_eq!(frame_column(&after, 0), column_rgba(&rgba, 64, 0, 1));
        assert_eq!(frame_column(&after, 54), column_rgba(&rgba, 64, 54, 10));

        // One sample that changed in place is a small rectangle of the root.
        let mut nudged = new.clone();
        nudged.chart.traces[0].values[7] = Some(0.05);
        let (_, before, after) = compose(&rows, std::slice::from_ref(&nudged), 40, 8, true, false, false, false);
        assert!(
            before.is_empty() && after.contains("a=f") && !after.contains("a=c") && !after.contains("a=T"),
            "a changed sample edits its rectangle: {after:?}"
        );
        let mut scaled = nudged.clone();
        for value in scaled.chart.traces[0].values.iter_mut() {
            *value = value.map(|v| v * 0.5);
        }
        let (_, before, after) = compose(&rows, &[scaled], 40, 8, true, false, false, false);
        // A replacement upload does not delete the image first. That gap is
        // what an acknowledgement would paint over while the new pixels arrive.
        assert!(before.is_empty() && after.contains("a=T") && !after.contains("a=c"));

        let (old, new) = slide(
            vec![
                Some(0.2),
                Some(0.5),
                Some(0.1),
                Some(0.8),
                Some(0.4),
                Some(0.6),
                Some(0.3),
                Some(0.9),
            ],
            Some(0.15),
        );
        compose(&rows, &[old], 40, 8, true, false, true, false);
        let (_, before, after) = compose(&rows, &[new], 40, 8, true, false, true, false);
        assert!(before.contains("a=d") && after.contains("a=T") && !after.contains("a=c"));
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    /// Apply every root-frame edit (`a=f,r=1`, any x/y) in `bytes` to a held
    /// RGBA image. Returns how many rectangles there were.
    fn apply_rect(held: &mut [u8], img_w: usize, bytes: &str) -> usize {
        let mut edits: Vec<(String, String)> = Vec::new();
        for chunk in bytes.split("\x1b_G").skip(1) {
            let chunk = chunk.trim_end_matches("\x1b\\");
            let (keys, data) = chunk.split_once(';').unwrap_or((chunk, ""));
            if keys.contains("a=f") && keys.contains("r=1") {
                edits.push((keys.to_string(), data.to_string()));
            } else if keys.starts_with("a=f,m=") {
                edits.last_mut().unwrap().1.push_str(data);
            }
        }
        for (keys, data) in &edits {
            let key = |k: &str| keys.split(',').find_map(|kv| kv.strip_prefix(k)).unwrap().parse::<usize>().unwrap();
            let (x, y, w, h) = (key("x="), key("y="), key("s="), key("v="));
            let encoded = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
            let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&encoded).unwrap();
            assert_eq!(raw.len(), w * h * 4);
            for row in 0..h {
                let at = ((y + row) * img_w + x) * 4;
                held[at..at + w * 4].copy_from_slice(&raw[row * w * 4..(row + 1) * w * 4]);
            }
        }
        edits.len()
    }

    #[test]
    fn a_canvas_beside_a_line_chart_edits_one_rectangle_in_its_own_slot() {
        let _transport = crate::shm::guard();
        let _cache = compose_lock();
        let _frames = FramesOn::new();
        let line = Plot::new(0, 1, 8, 3, chart(vec![Some(0.2), Some(0.8)]));
        let plots = |y| {
            let canvas = Canvas {
                dots: vec![Dot {
                    x: 3.5, y, colour: crate::rgb(80, 220, 155), style: DotStyle::Hollow,
                }],
                ..Canvas::default()
            };
            [line.clone(), Plot::canvas(9, 1, 24, 6, canvas).under_text()]
        };
        let old = plots(1.5);
        let new = plots(4.5);
        let rows = vec!["         label".to_string(); 8];
        let (text, _, first) = compose(&rows, &old, 40, 8, true, false, true, false);
        assert!(text[1].contains("label"));
        assert_eq!(first.matches("a=T").count(), 2);
        assert!(first.contains("z=-1"));
        let (_, before, after) = compose(&rows, &old, 40, 8, true, false, false, false);
        assert!(before.is_empty() && after.is_empty());
        let (_, before, edit) = compose(&rows, &new, 40, 8, true, false, false, false);
        assert!(before.is_empty());
        assert!(edit.contains(&format!("i={},", image_id(1))));
        assert!(!edit.contains("a=T") && !edit.contains("a=p"));
        let mut held = pixels(&old[1]);
        assert_eq!(apply_rect(&mut held, 24 * CELL_W, &edit), 1);
        assert_eq!(held, pixels(&new[1]));
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    #[test]
    fn a_changed_rectangle_edits_the_root_frame_and_matches_a_full_raster() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let _frames = FramesOn::new();
        let rows = vec!["title".into(); 10];
        // A line chart whose newest sample moves, and a calendar where one
        // day lands: both change a corner of the image, not all of it.
        let values: Vec<_> = (0..24).map(|i| Some(0.2 + 0.02 * i as f64)).collect();
        let line = Plot::new(2, 1, 12, 4, chart(values.clone()));
        let mut moved = values;
        *moved.last_mut().unwrap() = Some(0.9);
        let line_next = Plot::new(2, 1, 12, 4, chart(moved));
        let green = super::super::rgb(80, 215, 130);
        let mut days = vec![vec![Some((green.clone(), 2)); 10]; 3];
        days[2][9] = None; // a missing day keeps alpha, so the image is RGBA
        let calendar = Plot::heatmap_levels(2, 6, &days, &green);
        days[1][4] = Some((super::super::rgb(60, 130, 95), 1));
        let calendar_next = Plot::heatmap_levels(2, 6, &days, &green);
        for (old, new) in [(line, line_next), (calendar, calendar_next)] {
            compose(&rows, std::slice::from_ref(&old), 40, 10, true, false, true, false);
            let (_, before, after) = compose(&rows, std::slice::from_ref(&new), 40, 10, true, false, false, false);
            assert!(before.is_empty(), "{before:?}");
            assert!(after.contains("a=f") && after.contains("r=1"), "{after:?}");
            assert!(!after.contains("a=T") && !after.contains("a=d") && !after.contains("a=c"));
            let img_w = new.width * CELL_W;
            let mut held = pixels(&old);
            apply_rect(&mut held, img_w, &after);
            assert_eq!(held, pixels(&new), "the edit leaves exactly the new raster");
            let rects = changed_rects(&pixels(&old), &pixels(&new), img_w, BAND_GAP);
            let area: usize = rects.iter().map(|(_, _, w, h)| w * h).sum();
            assert!(area * 4 < img_w * new.height * CELL_H, "only the changed part: {rects:?}");
            compose(&rows, &[], 40, 10, true, false, false, false);
        }
        // An opaque calendar went up as RGB and is not edited in RGBA.
        let solid = Plot::heatmap_levels(2, 6, &vec![vec![Some((green.clone(), 2)); 10]; 3], &green);
        let mut cells = vec![vec![Some((green.clone(), 2)); 10]; 3];
        cells[0][0] = Some((super::super::rgb(60, 130, 95), 1));
        let solid_next = Plot::heatmap_levels(2, 6, &cells, &green);
        compose(&rows, &[solid], 40, 10, true, false, true, false);
        let (_, _, after) = compose(&rows, &[solid_next], 40, 10, true, false, false, false);
        assert!(after.contains("a=T") && !after.contains("a=f"));
        compose(&rows, &[], 40, 10, true, false, false, false);
    }

    #[test]
    fn changes_in_separate_bands_are_separate_rectangles() {
        let img_w = 20;
        let old = vec![0u8; img_w * 40 * 4];
        let mut new = old.clone();
        let mut ink = |x: usize, y: usize| new[(y * img_w + x) * 4 + 3] = 255;
        // Two strokes far apart, and two rows close enough to share a band.
        ink(3, 2);
        ink(5, 4);
        ink(15, 30);
        ink(12, 30 + BAND_GAP);
        assert_eq!(
            changed_rects(&old, &new, img_w, BAND_GAP),
            vec![(3, 2, 3, 3), (12, 30, 4, BAND_GAP + 1)],
        );
        assert!(changed_rects(&old, &old, img_w, BAND_GAP).is_empty());
        assert!(changed_rects(&old, &new[4..], img_w, BAND_GAP).is_empty(), "a size change is no edit");
        // Spread across the image, the bands add up past the share: no edit.
        let mut busy = old.clone();
        for y in (0..40).step_by(2) {
            for x in 0..img_w {
                busy[(y * img_w + x) * 4 + 3] = 255;
            }
        }
        assert!(rect_edit(&old, &busy, img_w, 0).is_none());
        let mut held = old.clone();
        let (edit, share) = rect_edit(&old, &new, img_w, 0).unwrap();
        assert_eq!(share, (9 + 4 * (BAND_GAP + 1)) as f64 / (img_w * 40) as f64);
        assert_eq!(apply_rect(&mut held, img_w, &edit), 2);
        assert_eq!(held, new);
    }

    #[test]
    fn a_slot_sends_its_whole_image_at_most_once_per_gap() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        GAP.with(|gap| gap.set(FULL_UPLOAD_GAP));
        let rows = vec!["title".into(); 8];
        let at = |level: f64| Plot::new(2, 1, 12, 4, chart(vec![Some(level), Some(1.0 - level)]));
        let (_, _, after) = compose(&rows, &[at(0.2)], 40, 8, true, false, true, false);
        assert!(after.contains("a=T"));
        // A rescale moments later is held: nothing is sent and the terminal
        // keeps the image it has.
        let (_, before, after) = compose(&rows, &[at(0.4)], 40, 8, true, false, false, false);
        assert!(before.is_empty() && after.is_empty(), "{after:?}");
        let (_, before, after) = compose(&rows, &[at(0.5)], 40, 8, true, false, false, false);
        assert!(before.is_empty() && after.is_empty());
        // The cache still names what is on screen, so a return to it is a no-op.
        with_cache(|cache| assert_eq!(cache[0].plot, at(0.2)));
        // Once the gap has passed, the next frame sends the chart as it is then.
        with_cache(|cache| cache[0].uploaded -= FULL_UPLOAD_GAP);
        let (_, _, after) = compose(&rows, &[at(0.5)], 40, 8, true, false, false, false);
        assert!(after.contains("a=T"));
        assert_eq!(uploaded_pixels(&after), pixels(&at(0.5)));
        // A size change or a lost screen is never held.
        let mut wider = at(0.6);
        wider.width += 2;
        let (_, before, after) = compose(&rows, &[wider], 40, 8, true, false, false, false);
        assert!(before.contains("a=d") && after.contains("a=T"));
        let (_, _, after) = compose(&rows, &[at(0.7)], 40, 8, true, false, true, false);
        assert!(after.contains("a=T"));
        GAP.with(|gap| gap.set(Duration::ZERO));
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    #[test]
    fn a_new_axis_range_is_never_held_by_the_gap() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        GAP.with(|gap| gap.set(FULL_UPLOAD_GAP));
        let rows = vec!["title".into(); 8];
        let at = |level: f64, hi: f64| {
            Plot::new(2, 1, 12, 4, chart(vec![Some(level), Some(1.0 - level)])).on_axis(0.0, hi)
        };
        let (_, _, after) = compose(&rows, &[at(0.2, 1.0)], 40, 8, true, false, true, false);
        assert!(after.contains("a=T"));
        // Same axis: the change waits, as any large change does.
        let (_, before, after) = compose(&rows, &[at(0.4, 1.0)], 40, 8, true, false, false, false);
        assert!(before.is_empty() && after.is_empty(), "{after:?}");
        // The axis moved, so its labels already name the new range: the
        // strokes go now rather than sit under the wrong scale.
        let (_, _, after) = compose(&rows, &[at(0.4, 2.0)], 40, 8, true, false, false, false);
        assert!(after.contains("a=T"), "{after:?}");
        assert_eq!(uploaded_pixels(&after), pixels(&at(0.4, 2.0)));
        GAP.with(|gap| gap.set(Duration::ZERO));
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    #[test]
    fn a_small_edit_always_goes_and_a_large_one_waits_for_the_gap() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let _frames = FramesOn::new();
        GAP.with(|gap| gap.set(FULL_UPLOAD_GAP));
        let rows = vec!["title".into(); 10];
        let line = |values: Vec<Option<f64>>| Plot::new(2, 1, 24, 6, chart(values));
        let mut values: Vec<_> = (0..48).map(|i| Some(0.5 + 0.004 * i as f64)).collect();
        let (_, _, after) = compose(&rows, &[line(values.clone())], 40, 10, true, false, true, false);
        assert!(after.contains("a=T"));
        // The newest sample moves: a strip at the right edge, sent at once.
        *values.last_mut().unwrap() = Some(0.9);
        let (_, _, after) = compose(&rows, &[line(values.clone())], 40, 10, true, false, false, false);
        assert!(after.contains("a=f") && !after.contains("a=T"), "{after:?}");
        // Half the chart moves: more than a small edit, so it waits.
        for v in values.iter_mut().skip(24) {
            *v = v.map(|v| v - 0.3);
        }
        let (_, before, after) = compose(&rows, &[line(values.clone())], 40, 10, true, false, false, false);
        assert!(before.is_empty() && after.is_empty(), "{after:?}");
        with_cache(|cache| cache[0].uploaded -= FULL_UPLOAD_GAP);
        let (_, _, after) = compose(&rows, &[line(values.clone())], 40, 10, true, false, false, false);
        assert!(after.contains("a=f") || after.contains("a=T"), "{after:?}");
        GAP.with(|gap| gap.set(Duration::ZERO));
        compose(&rows, &[], 40, 10, true, false, false, false);
    }

    /// The pixels of the first `a=T` in `bytes`, continuation chunks included.
    fn uploaded_pixels(bytes: &str) -> Vec<u8> {
        let start = bytes.find("\x1b_Ga=T").unwrap();
        let mut command = String::new();
        for chunk in bytes[start..].split_inclusive("\x1b\\") {
            command.push_str(chunk);
            if chunk.contains("m=0;") {
                break;
            }
        }
        decode_image(&command).1
    }

    #[test]
    fn an_under_text_chart_carries_its_z_on_the_upload() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let rows = vec!["title".into(), "label".into()];
        let plot = Plot::new(2, 1, 8, 2, chart(vec![Some(0.2), Some(0.8)])).under_text();
        let (_, _, after) = compose(&rows, &[plot], 40, 8, true, false, true, false);
        let upload = graphics_keys(&after).into_iter().find(|keys| keys.contains("a=T")).unwrap();
        assert!(upload.split(',').any(|key| key == "z=-1"), "{upload}");
        assert!(!after.contains("a=p"), "no second placement: {after:?}");
        let plain = Plot::new(2, 1, 8, 2, chart(vec![Some(0.2), Some(0.8)]));
        let (_, _, after) = compose(&rows, &[plain], 40, 8, true, false, true, false);
        assert!(!after.contains("z=-1"));
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    #[test]
    fn the_periodic_whole_frame_does_not_re_place_under_a_relaying_host() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let rows = vec!["title".into(), "axis".into()];
        let plot = Plot::new(2, 1, 8, 2, chart(vec![Some(0.2), Some(0.8)]));
        compose(&rows, std::slice::from_ref(&plot), 40, 8, true, false, true, false);
        let (_, _, after) = compose(&rows, std::slice::from_ref(&plot), 40, 8, true, false, false, true);
        assert!(after.contains("a=p"), "a terminal gets the re-place");
        RELAYS.with(|relays| relays.set(true));
        let (_, before, after) = compose(&rows, std::slice::from_ref(&plot), 40, 8, true, false, false, true);
        assert!(before.is_empty() && after.is_empty(), "{after:?}");
        // A lost screen still sends the image again.
        let (_, _, after) = compose(&rows, std::slice::from_ref(&plot), 40, 8, true, false, true, false);
        assert!(after.contains("a=T"));
        RELAYS.with(|relays| relays.set(false));
        compose(&rows, &[], 40, 8, true, false, false, false);
    }

    #[test]
    fn the_animation_probe_asks_for_the_ok_it_waits_for() {
        let probe = animation_probe();
        for action in ["a=f", "a=c"] {
            let keys = graphics_keys(&probe).into_iter().find(|keys| keys.contains(action)).unwrap();
            assert!(keys.split(',').any(|key| key.trim_end_matches("\x1b\\") == "q=0"), "{keys}");
        }
    }

    #[test]
    fn netwatch_bytes_drop_only_when_the_slot_pitch_is_whole_pixels() {
        let _transport = super::super::shm::guard();
        let _cache = compose_lock();
        let _frames = FramesOn::new();
        let rows = vec!["title".into()];
        // 64 cells is one netwatch trace on an 80-column pane. A full window
        // is two samples per cell, and (512 - 1) is not divisible by 127.
        let steady = netwatch_plot(64, 4, 128);
        let steady_next = slid_plot(&steady);
        compose(&rows, &[steady], 80, 12, true, false, true, false);
        let (_, _, today) = compose(&rows, &[steady_next], 80, 12, true, false, false, false);
        assert!(today.contains("a=T") && !today.contains("a=c"));
        compose(&rows, &[], 80, 12, true, false, false, false);

        // 74 samples on that same width: (512 - 1) / 73 = 7.
        let early = netwatch_plot(64, 4, 74);
        let early_next = slid_plot(&early);
        let (_, _, full) = compose(&rows, &[early], 80, 12, true, false, true, false);
        let full_bytes = full.len();
        let (_, _, edit) = compose(&rows, &[early_next], 80, 12, true, false, false, false);
        assert!(edit.contains("a=c") && edit.contains("a=f") && !edit.contains("a=T"));
        assert!(edit.len() < full_bytes);
        compose(&rows, &[], 80, 12, true, false, false, false);
    }

    fn netwatch_plot(width: usize, height: usize, slots: usize) -> Plot {
        // Prime modulus wider than the window, so the one-sample slide is the
        // only match. A short period also matches a longer shift and the
        // frame path refuses to guess.
        let values: Vec<_> = (0..slots)
            .map(|i| Some((i as f64 * 37.0 % 251.0) / 250.0))
            .collect();
        let mut plot = chart(values);
        plot.traces[0].baseline = Some(0.0);
        Plot::new(12, 2, width, height, plot)
    }

    fn slid_plot(plot: &Plot) -> Plot {
        let mut next = plot.clone();
        next.chart.traces[0].values.remove(0);
        next.chart.traces[0].values.push(Some(0.42));
        next
    }

    fn frame_column(command: &str, x: usize) -> Vec<u8> {
        let mut payload = String::new();
        let mut taking = false;
        let origin = format!("x={x}");
        for chunk in command.split("\x1b_G").skip(1) {
            let (keys, data) = chunk
                .split_once(';')
                .unwrap_or((chunk.trim_end_matches("\x1b\\"), ""));
            let data = data.trim_end_matches("\x1b\\");
            if keys.contains("a=f")
                && keys.contains("r=1")
                && keys.split(',').any(|key| key == origin)
            {
                taking = true;
            } else if taking && !keys.contains("a=f") {
                break;
            }
            if taking {
                payload.push_str(data);
                if keys.contains("m=0") {
                    break;
                }
            }
        }
        let encoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        miniz_oxide::inflate::decompress_to_vec_zlib(&encoded).unwrap()
    }
}
