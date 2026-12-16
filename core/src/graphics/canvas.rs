use super::{blend, raster, rgb, LineChart, Plot};

/// A sparse drawing in fractional cells from the top left, with y increasing
/// downwards. Supply the backdrop in a dimmer colour than the foreground.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Canvas {
    pub backdrop: Vec<Segment>,
    pub segments: Vec<Segment>,
    pub dots: Vec<Dot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub from: (f64, f64),
    pub to: (f64, f64),
    pub colour: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dot {
    pub x: f64,
    pub y: f64,
    pub colour: String,
    pub style: DotStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotStyle {
    Solid,
    Hollow,
    Diamond,
}

impl Plot {
    /// Draw the backdrop first, then the foreground segments and finally the
    /// markers. In text, the last marker in a cell replaces its Braille dots.
    pub fn canvas(x: usize, y: usize, width: usize, height: usize, canvas: Canvas) -> Self {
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
        plot.canvas = Some(Box::new(canvas));
        plot
    }
}

impl Segment {
    /// Clip in cell space before converting to unsigned coordinates. Clip to
    /// the full drawing, so a scroll preserves the phase of a diagonal.
    fn walk(&self, plot: &Plot, sx: usize, sy: usize, visit: impl FnMut(usize, usize)) {
        let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
        let (x, y) = self.from;
        let (dx, dy) = (self.to.0 - x, self.to.1 - y);
        for (start, delta, limit) in [(x, dx, plot.width as f64), (y, dy, plot.height as f64)] {
            if !start.is_finite() || !delta.is_finite() {
                return;
            }
            if delta == 0.0 {
                if start < 0.0 || start >= limit {
                    return;
                }
            } else {
                let a = -start / delta;
                let b = (limit - start) / delta;
                enter = enter.max(a.min(b));
                leave = leave.min(a.max(b));
            }
        }
        if enter <= leave {
            let point = |t| {
                (
                    (((x + t * dx) * sx as f64) as usize).min(plot.width * sx - 1),
                    (((y + t * dy) * sy as f64) as usize).min(plot.height * sy - 1),
                )
            };
            raster(point(enter), point(leave), visit);
        }
    }
}

impl Canvas {
    fn lines(&self) -> impl Iterator<Item = &Segment> {
        self.backdrop.iter().chain(&self.segments)
    }

    pub(super) fn has_rgb(&self) -> bool {
        self.lines().all(|line| rgb(&line.colour).is_some())
            && self.dots.iter().all(|dot| rgb(&dot.colour).is_some())
    }

    pub(super) fn text(&self, plot: &Plot, cols: usize) -> Vec<String> {
        let mut cells = vec![("", 0u8, None); cols * plot.visible_rows];
        let rows = plot.first_row..plot.first_row + plot.visible_rows;
        for line in self.lines() {
            line.walk(plot, 2, 4, |x, y| {
                if x / 2 < cols && rows.contains(&(y / 4)) {
                    let cell = &mut cells[(y / 4 - plot.first_row) * cols + x / 2];
                    cell.0 = &line.colour;
                    cell.1 |= crate::BRAILLE[y % 4][x % 2];
                }
            });
        }
        for dot in &self.dots {
            if !(0.0..cols as f64).contains(&dot.x)
                || !(rows.start as f64..rows.end as f64).contains(&dot.y)
            {
                continue;
            }
            let index = (dot.y as usize - plot.first_row) * cols + dot.x as usize;
            let glyph = match dot.style {
                DotStyle::Solid => '●',
                DotStyle::Hollow => '○',
                DotStyle::Diamond => '◆',
            };
            cells[index] = (&dot.colour, 0, Some(glyph));
        }
        cells
            .chunks(cols)
            .map(|row| {
                let mut out = String::new();
                let mut last = "";
                for &(ink, mask, glyph) in row {
                    if !ink.is_empty() && ink != last {
                        out.push_str(ink);
                        last = ink;
                    }
                    out.push(glyph.unwrap_or_else(|| {
                        if mask == 0 {
                            ' '
                        } else {
                            char::from_u32(0x2800 + u32::from(mask)).unwrap()
                        }
                    }));
                }
                out
            })
            .collect()
    }

    pub(super) fn paint(
        &self,
        plot: &Plot,
        pixels: &mut [u8],
        w: usize,
        h: usize,
        cw: usize,
        ch: usize,
    ) {
        let top = plot.first_row * ch;
        // Four bits per pixel record its covered subpixels. Only revisit
        // pixels touched by this stroke, even on a map with many short lines.
        let mut coverage = vec![0u8; w * h];
        let mut touched = Vec::new();
        for line in self.lines() {
            let Some(ink) = rgb(&line.colour) else {
                continue;
            };
            line.walk(plot, cw * 2, ch * 2, |x, y| {
                for sy in y..=y + 1 {
                    for sx in x..=x + 1 {
                        if sx / 2 >= w || !(top..top + h).contains(&(sy / 2)) {
                            continue;
                        }
                        let i = (sy / 2 - top) * w + sx / 2;
                        if coverage[i] == 0 {
                            touched.push(i);
                        }
                        coverage[i] |= 1 << ((sy % 2) * 2 + sx % 2);
                    }
                }
            });
            for i in touched.drain(..) {
                let alpha = std::mem::take(&mut coverage[i]).count_ones() * 255 / 4;
                blend(&mut pixels[4 * i..][..4], ink, alpha);
            }
        }
        let radius = ch as f64 / 4.0;
        for dot in &self.dots {
            let Some(ink) = rgb(&dot.colour) else {
                continue;
            };
            let cx = dot.x * cw as f64;
            let cy = dot.y * ch as f64 - top as f64;
            if !cx.is_finite() || !cy.is_finite() {
                continue;
            }
            for y in (cy - radius) as usize..((cy + radius).ceil() as usize).min(h) {
                for x in (cx - radius) as usize..((cx + radius).ceil() as usize).min(w) {
                    let mut count = 0;
                    for sy in [0.25, 0.75] {
                        for sx in [0.25, 0.75] {
                            let dx = (x as f64 + sx - cx).abs();
                            let dy = (y as f64 + sy - cy).abs();
                            let distance = dx * dx + dy * dy;
                            let inside = match dot.style {
                                DotStyle::Solid => distance <= radius * radius,
                                DotStyle::Hollow => {
                                    distance <= radius * radius
                                        && distance >= (radius - 1.0).max(0.0).powi(2)
                                }
                                DotStyle::Diamond => dx + dy <= radius,
                            };
                            count += u32::from(inside);
                        }
                    }
                    let i = (y * w + x) * 4;
                    blend(&mut pixels[i..i + 4], ink, count * 255 / 4);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::raster_pixels;

    fn marker(x: f64, y: f64, style: DotStyle) -> Dot {
        Dot {
            x,
            y,
            style,
            colour: crate::rgb(110, 210, 160),
        }
    }

    #[test]
    fn braille_layers_share_dots_and_the_last_marker_wins() {
        let line = crate::rgb(100, 190, 255);
        let marker_ink = crate::rgb(110, 210, 160);
        let canvas = Canvas {
            backdrop: vec![Segment {
                from: (-0.5, 0.0),
                to: (0.5, 0.0),
                colour: crate::rgb(140, 150, 165),
            }],
            segments: vec![Segment {
                from: (0.0, 0.0),
                to: (3.5, 1.75),
                colour: line.clone(),
            }],
            dots: vec![
                marker(2.1, 1.2, DotStyle::Solid),
                marker(2.8, 1.5, DotStyle::Diamond),
            ],
        };
        let plot = Plot::canvas(1, 1, 4, 2, canvas);
        let canvas = plot.canvas.as_ref().unwrap();
        // (0,0) and (1,1) form ⠑, plus (1,0) from the backdrop. The next
        // cell contains (0,2) and (1,3), then the same diagonal repeats.
        assert_eq!(
            canvas.text(&plot, 4),
            [format!("{line}⠙⢄  "), format!("  {marker_ink}◆{line}⢄"),]
        );
        let crop = plot.in_viewport(1, 1, 1).unwrap();
        assert_eq!(
            crop.canvas.as_ref().unwrap().text(&crop, 3),
            [format!("  {marker_ink}◆")]
        );
    }

    #[test]
    fn marker_pixels_are_symmetric_with_transparent_edges() {
        for style in [DotStyle::Solid, DotStyle::Hollow, DotStyle::Diamond] {
            let canvas = Canvas {
                dots: vec![marker(1.0, 0.5, style)],
                ..Canvas::default()
            };
            let plot = Plot::canvas(0, 1, 2, 1, canvas);
            let pixels = raster_pixels(&plot, 2, 8, 16);
            let alpha = |x: usize, y: usize| pixels[(y * 16 + x) * 4 + 3];
            assert_eq!(alpha(0, 0), 0);
            assert_eq!(alpha(8, 8), if style == DotStyle::Hollow { 0 } else { 255 });
            assert!(pixels.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255));
            for y in 0..16 {
                for x in 0..16 {
                    assert_eq!(alpha(x, y), alpha(15 - x, y));
                    assert_eq!(alpha(x, y), alpha(x, 15 - y));
                }
            }
        }
    }

    #[test]
    fn a_scroll_and_right_clip_match_the_full_raster() {
        let canvas = Canvas {
            backdrop: vec![Segment {
                from: (0.2, 0.3),
                to: (4.7, 3.8),
                colour: crate::rgb(180, 170, 160),
            }],
            segments: vec![Segment {
                from: (4.5, -1.0),
                to: (0.0, 5.0),
                colour: crate::rgb(180, 200, 255),
            }],
            dots: vec![
                marker(2.9, 1.0, DotStyle::Hollow),
                marker(1.1, 3.0, DotStyle::Diamond),
            ],
        };
        let plot = Plot::canvas(0, 1, 5, 4, canvas);
        let full = raster_pixels(&plot, 5, 9, 17);
        let crop = plot.in_viewport(1, 1, 2).unwrap();
        let visible = raster_pixels(&crop, 3, 9, 17);
        assert_eq!(visible.len(), 3 * 9 * 2 * 17 * 4);
        for (row, original) in visible
            .chunks_exact(3 * 9 * 4)
            .zip(full.chunks_exact(5 * 9 * 4).skip(17))
        {
            assert_eq!(row, &original[..row.len()]);
        }
    }
}
