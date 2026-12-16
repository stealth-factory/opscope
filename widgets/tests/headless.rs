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

//! Interaction tests against the cells a reader sees after each redraw.

#[path = "support/pane.rs"]
mod pane;
mod support;

use pane::{Pane, Wheel};
use vt100::Screen;

fn row(screen: &Screen, at: usize) -> String {
    screen.rows(0, screen.size().1.get()).nth(at).unwrap()
}

#[test]
fn launcher_keeps_the_selection_through_scrolling_and_uses_the_resized_layout_for_clicks() {
    let mut pane = Pane::start(env!("CARGO_BIN_EXE_opscope"), 80, 12);
    let screen = pane.wait_for("launcher menu", |s| row(s, 11).contains("[q]uit"));
    assert!(row(screen, 0).contains("OPSCOPE"));
    assert!(row(screen, 3).contains('▸'));
    let second = row(screen, 4).split_whitespace().next().unwrap().to_owned();
    let third = row(screen, 5).split_whitespace().next().unwrap().to_owned();
    let selected = screen.cell(3, 3).unwrap().bgcolor();
    let ordinary = screen.cell(4, 3).unwrap().bgcolor();
    assert_ne!(selected, ordinary);

    pane.press("down");
    let screen = pane.wait_for("second widget selected", |s| {
        row(s, 4).contains(&format!("▸ {second}"))
    });
    assert_eq!(screen.cell(3, 3).unwrap().bgcolor(), ordinary);
    assert_eq!(screen.cell(4, 3).unwrap().bgcolor(), selected);

    // Scroll past the selected row. A subsequent wheel step brings the
    // same widget back into view at a different position on screen.
    for _ in 0..4 {
        pane.wheel(4, 3, Wheel::Down);
    }
    let screen = pane.wait_for("third widget at the top", |s| {
        row(s, 1).trim_start().starts_with(&third)
    });
    assert!(row(screen, 0).contains("OPSCOPE"));
    pane.wheel(1, 3, Wheel::Up);
    pane.wait_for("selection returns with the second widget", |s| {
        row(s, 1).contains(&format!("▸ {second}"))
    });

    pane.resize(40, 8);
    let screen = pane.wait_for("resized menu", |s| row(s, 7).contains("[q]uit"));
    assert!(row(screen, 0).contains("OPSCOPE"));
    assert!(row(screen, 2).contains(&third));
    pane.click(2, 3);
    let screen = pane.wait_for("third widget selected", |s| {
        row(s, 2).contains(&format!("▸ {third}"))
    });
    assert_eq!(screen.cell(1, 3).unwrap().bgcolor(), ordinary);
    assert_eq!(screen.cell(2, 3).unwrap().bgcolor(), selected);
}

#[test]
fn months_command_palette_treats_shortcuts_as_text_and_leaves_no_overlay_behind() {
    let mut pane = Pane::start(env!("CARGO_BIN_EXE_months"), 100, 24);
    pane.wait_for("command shortcut", |s| {
        s.contents().contains("[ctrl-k]cmds")
    });
    pane.press("ctrl-k");
    pane.wait_for("command palette", |s| {
        s.contents().contains("type to filter")
    });
    pane.type_text("q!test");
    pane.wait_for("typed text and no matches", |s| {
        let visible = s.contents();
        visible.contains("q!test▏") && visible.contains("nothing matches")
    });
    pane.press("esc");
    pane.wait_for("return to calendar", |s| {
        let visible = s.contents();
        row(s, 0).contains("MONTHS")
            && !visible.contains("◆ Commands")
            && !visible.contains("q!test")
            && !visible.contains("nothing matches")
    });
}
