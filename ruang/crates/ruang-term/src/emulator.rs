use std::sync::{Arc, Mutex};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    term::{Config, TermMode},
    vte::ansi::{Processor, Rgb},
};

/// Something the terminal asks of whoever owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    Title(String),
    ResetTitle,
    Bell,
    /// Text a program put on the clipboard with OSC 52.
    Copy(String),
    /// Bytes to write back to the program, such as answers to queries.
    Reply(Vec<u8>),
}

#[derive(Clone, Default)]
pub struct Listener(Arc<Mutex<Vec<TermEvent>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let event = match event {
            Event::Title(title) => TermEvent::Title(title),
            Event::ResetTitle => TermEvent::ResetTitle,
            Event::Bell => TermEvent::Bell,
            Event::ClipboardStore(_, text) => TermEvent::Copy(text),
            Event::PtyWrite(text) => TermEvent::Reply(text.into_bytes()),
            // Programs ask for the background to pick a light or dark theme.
            Event::ColorRequest(index, format) => {
                TermEvent::Reply(format(default_color(index)).into_bytes())
            }
            _ => return,
        };
        self.0.lock().unwrap().push(event);
    }
}

/// The colors reported to programs that ask, matching the app's dark palette.
fn default_color(index: usize) -> Rgb {
    match index {
        // The foreground and cursor, then the background.
        256 | 258 => Rgb { r: 0xd4, g: 0xd4, b: 0xd8 },
        257 => Rgb { r: 0x12, g: 0x12, b: 0x14 },
        _ => Rgb { r: 0x80, g: 0x80, b: 0x80 },
    }
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// A terminal screen with its scrollback.
pub struct Emulator {
    pub term: Term<Listener>,
    parser: Processor,
    listener: Listener,
}

impl Emulator {
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        let listener = Listener::default();
        let config = Config { scrolling_history: scrollback, ..Config::default() };
        let size = Self::size_of(cols, rows);
        Self {
            term: Term::new(config, &size, listener.clone()),
            parser: Processor::new(),
            listener,
        }
    }

    fn size_of(cols: u16, rows: u16) -> Size {
        Size { cols: usize::from(cols.max(2)), rows: usize::from(rows.max(1)) }
    }

    /// Feeds program output, returning what it asked for.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<TermEvent> {
        self.parser.advance(&mut self.term, bytes);
        std::mem::take(&mut *self.listener.0.lock().unwrap())
    }

    /// Shows output a program started as a synchronized update but has not
    /// finished in time, so that a program stopping half way can't freeze the
    /// screen. Returns whether anything changed.
    pub fn flush_expired_sync(&mut self) -> bool {
        let expired = self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|at| at <= std::time::Instant::now());
        if expired {
            self.parser.stop_sync(&mut self.term);
        }
        expired
    }

    /// When output held back for a synchronized update is to be shown anyway.
    pub fn sync_deadline(&self) -> Option<std::time::Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let size = Self::size_of(cols, rows);
        if (size.cols, size.rows) != (self.cols(), self.rows()) {
            self.term.resize(size);
        }
    }

    pub fn cols(&self) -> usize {
        self.term.columns()
    }

    pub fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Scrolls the view, up into the scrollback for a positive number.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// The visible text, one string per row, without trailing blanks.
    pub fn screen_text(&self) -> Vec<String> {
        let mut rows = vec![String::new(); self.rows()];
        let offset = self.term.grid().display_offset() as i32;
        for cell in self.term.grid().display_iter() {
            use alacritty_terminal::term::cell::Flags;
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            if let Some(row) = rows.get_mut((cell.point.line.0 + offset) as usize) {
                row.push(cell.c);
            }
        }
        for row in &mut rows {
            row.truncate(row.trim_end().len());
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_cursor_position_queries() {
        let mut emulator = Emulator::new(80, 24, 100);
        let events = emulator.feed(b"ab\x1b[6n");
        assert_eq!(events, [TermEvent::Reply(b"\x1b[1;3R".to_vec())]);
    }

    #[test]
    fn reports_titles_and_bells() {
        let mut emulator = Emulator::new(80, 24, 100);
        let events = emulator.feed(b"\x1b]0;build\x07\x07");
        assert_eq!(events, [TermEvent::Title("build".into()), TermEvent::Bell]);
    }

    #[test]
    fn reads_the_screen_as_text() {
        let mut emulator = Emulator::new(10, 3, 100);
        emulator.feed("satu\r\ndua 界".as_bytes());
        assert_eq!(emulator.screen_text(), ["satu", "dua 界", ""]);
    }
}
