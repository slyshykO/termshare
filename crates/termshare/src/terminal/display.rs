//! Only the virtual screen's formatted contents reach the host terminal.
use std::time::{Duration, Instant};
use vt100::{Callbacks, Parser, Screen};

pub struct Grid {
    parser: Parser<Queries>,
    #[cfg(windows)]
    startup: crate::pty::StartupQuery,
    #[cfg(windows)]
    opened: Instant,
}

struct Queries {
    serial: bool,
    startup: bool,
    window: Instant,
    count: u8,
    replies: Vec<u8>,
}

impl Callbacks for Queries {
    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if first.is_some() || second.is_some() || command != 'n' || params != [&[6u16][..]] {
            return;
        }
        if !std::mem::take(&mut self.startup) && self.serial {
            return;
        }
        if self.window.elapsed() >= Duration::from_secs(1) {
            self.window = Instant::now();
            self.count = 0;
        }
        if self.count < 8 {
            self.count += 1;
            let (row, col) = screen.cursor_position();
            let col = (col + 1).min(screen.size().1.get());
            self.replies
                .extend_from_slice(format!("\x1b[{};{col}R", row + 1).as_bytes());
        }
    }
}

impl Grid {
    pub fn new(cols: u16, rows: u16, serial: bool) -> Self {
        let queries = Queries {
            serial,
            startup: false,
            window: Instant::now(),
            count: 0,
            replies: Vec::new(),
        };
        Self {
            parser: Parser::new_with_callbacks(
                rows.try_into().unwrap(),
                cols.try_into().unwrap(),
                0,
                queries,
            ),
            #[cfg(windows)]
            startup: Default::default(),
            #[cfg(windows)]
            opened: Instant::now(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        #[cfg(windows)]
        {
            self.parser.callbacks_mut().startup =
                self.opened.elapsed() < Duration::from_secs(2) && self.startup.consume(bytes);
        }
        self.parser.process(bytes);
        std::mem::take(&mut self.parser.callbacks_mut().replies)
    }

    pub fn screen(&self) -> &Screen {
        self.parser.screen()
    }

    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.screen().size();
        (cols.get(), rows.get())
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.parser
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
    }
}

/// A smaller viewer gets a private crop. Never resize the shared grid or
/// replay raw history, title, clipboard, resize or mode-setting requests.
pub struct Snapshot {
    pub screen: Screen,
    pub revision: u64,
    pub end: String,
    pub exit: Option<(Option<i32>, bool)>,
}

impl Snapshot {
    pub fn crop(&mut self, cols: u16, rows: u16) {
        let (height, width) = self.screen.size();
        self.screen.set_size(
            height.min(rows.try_into().unwrap()),
            width.min(cols.try_into().unwrap()),
        );
    }

    pub fn render(&self, previous: Option<&Self>) -> (Option<String>, String) {
        if let Some(prev) = previous
            && prev.screen.size() == self.screen.size()
            && prev.screen.alternate_screen() == self.screen.alternate_screen()
        {
            (
                Some(prev.revision.to_string()),
                self.screen.contents_diff(&prev.screen),
            )
        } else {
            (None, self.screen.contents_formatted())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reattach_through_split_sequences_and_change_screens() {
        let mut grid = Grid::new(80, 24, false);
        grid.feed(b"normal\x1b[?104");
        let snapshot = |grid: &Grid, revision| Snapshot {
            revision,
            screen: grid.screen().clone(),
            end: "0".into(),
            exit: None,
        };
        let normal = snapshot(&grid, 1);
        grid.feed(b"9h\x1b[Hsplit \xf0\x9f");
        let alternate = snapshot(&grid, 2);
        assert!(alternate.render(Some(&normal)).0.is_none());
        let mut view = Grid::new(80, 24, false);
        view.feed(alternate.render(None).1.as_bytes());
        grid.feed(b"\xa6\x80\x1b[3");
        grid.feed(b"1m!\x1b[m");
        let updated = snapshot(&grid, 3);
        let (base, diff) = updated.render(Some(&alternate));
        assert_eq!(base.as_deref(), Some("2"));
        view.feed(diff.as_bytes());
        assert!(view.screen().contents().contains("split 🦀!"));
        assert_eq!(view.screen().contents(), grid.screen().contents());
        grid.feed(b"\x1b[?1049l");
        assert_eq!(grid.screen().contents(), "normal");
        let mut small = snapshot(&grid, 4);
        small.crop(4, 3);
        assert_eq!(small.screen.contents(), "norm");
        assert_eq!(grid.size(), (80, 24));
    }

    #[test]
    fn split_queries_and_untrusted_output() {
        let mut grid = Grid::new(80, 24, false);
        assert!(grid.feed(b"abc\x1b[").is_empty());
        assert_eq!(grid.feed(b"6n"), b"\x1b[1;4R");
        assert_eq!(grid.feed(&b"\x1b[6n".repeat(12)).len(), 7 * 6);
        grid.feed(b"\x1b]52;c;c2VjcmV0\x07\x1b]2;title\x07\x1b[8;30;20t\x1b[?1h\x1b[?2004h");
        let text = grid.screen().contents_formatted();
        assert!(text.contains("abc") && !text.contains("title") && !text.contains("c2VjcmV0"));
        assert!(!text.contains("\x1b]") && !text.contains("2004") && !text.contains("30;20"));
        assert!(grid.screen().application_cursor() && grid.screen().bracketed_paste());
        let mut serial = Grid::new(80, 24, true);
        assert!(serial.feed(b"boot\x1b[6n").is_empty());
    }
}
