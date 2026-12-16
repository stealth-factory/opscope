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

//! Drive a real binary on a text terminal and inspect its current cells.
//! See the interactions in `widgets/tests/headless.rs`.

use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub enum Wheel {
    Up,
    Down,
}

pub struct Pane {
    child: Child,
    master: File,
    terminal: vt100::Parser,
    _home: tempfile::TempDir,
}

impl Pane {
    pub fn start(bin: &str, cols: u16, rows: u16) -> Self {
        let terminal = vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 0);
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        fs::create_dir_all(root.join("config/opscope")).unwrap();
        fs::create_dir_all(root.join("state/opscope")).unwrap();
        let config = root.join("config/opscope/config.json");
        fs::write(&config, r#"{"analytics":{"enabled":false}}"#).unwrap();
        fs::set_permissions(&config, Permissions::from_mode(0o600)).unwrap();
        // Consent was already recorded, including the single opt-out event.
        fs::write(root.join("state/opscope/usage.json"), r#"{"decided_at":1}"#).unwrap();

        let (master, slave) = crate::support::pty(cols, rows);
        // pty hands both descriptors to the caller. Drop the slave in this
        // process after spawn so a child exit also closes its end of the PTY.
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        let child = Command::new(bin)
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("PATH", root.join("bin"))
            .env("TERM", "xterm-256color")
            .env("OPSCOPE_GRAPHICS", "text")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .expect("start widget");
        Self {
            child,
            master,
            terminal,
            _home: home,
        }
    }

    pub fn press(&mut self, key: &str) {
        self.type_text(match key {
            "up" => "\x1b[A",
            "down" => "\x1b[B",
            "right" => "\x1b[C",
            "left" => "\x1b[D",
            "enter" => "\r",
            "esc" => "\x1b",
            "tab" => "\t",
            "backspace" => "\x7f",
            "ctrl-k" => "\x0b",
            _ if key.chars().count() == 1 => key,
            _ => panic!("unknown key {key}"),
        });
    }

    pub fn type_text(&mut self, text: &str) {
        self.master.write_all(text.as_bytes()).unwrap();
    }

    /// Zero-based row and column, like screen.cell(row, col).
    pub fn click(&mut self, row: u16, col: u16) {
        let point = format!("{};{}", col + 1, row + 1);
        self.type_text(&format!("\x1b[<0;{point}M\x1b[<0;{point}m"));
    }

    pub fn wheel(&mut self, row: u16, col: u16, direction: Wheel) {
        let button = match direction {
            Wheel::Up => 64,
            Wheel::Down => 65,
        };
        self.type_text(&format!("\x1b[<{button};{};{}M", col + 1, row + 1));
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let size = libc::winsize {
            ws_col: cols,
            ws_row: rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let result = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        assert_eq!(result, 0, "resize: {}", io::Error::last_os_error());
        self.terminal
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
    }

    /// Keep applying incremental redraws to the same grid. Wait for a
    /// visible effect of the input, even when one frame spans many reads.
    pub fn wait_for(
        &mut self,
        expected: &str,
        ready: impl Fn(&vt100::Screen) -> bool,
    ) -> &vt100::Screen {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut bytes = [0; 16384];
        while Instant::now() < deadline {
            match self.master.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => {
                    self.terminal.process(&bytes[..n]);
                    if ready(self.terminal.screen()) {
                        return self.terminal.screen();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                Err(e) => panic!("read widget: {e}"),
            }
        }
        panic!(
            "waiting for {expected}, child status {:?}, screen:\n{}",
            self.child.try_wait(),
            self.terminal.screen().contents()
        );
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
