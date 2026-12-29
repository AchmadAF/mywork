//! Writes a terminal's contents as the escape sequences that recreate it.

use std::fmt::Write as _;

use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line},
    term::{
        TermMode,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, CursorShape, NamedColor},
};

use crate::Emulator;

/// What a cell looks like, apart from its character.
#[derive(Clone, Copy, PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
}

const PEN_FLAGS: Flags = Flags::INVERSE
    .union(Flags::BOLD)
    .union(Flags::ITALIC)
    .union(Flags::DIM)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT)
    .union(Flags::ALL_UNDERLINES);

impl Pen {
    const DEFAULT: Self = Self {
        fg: Color::Named(NamedColor::Foreground),
        bg: Color::Named(NamedColor::Background),
        flags: Flags::empty(),
    };

    fn of(cell: &Cell) -> Self {
        Self { fg: cell.fg, bg: cell.bg, flags: cell.flags.intersection(PEN_FLAGS) }
    }

    fn write(self, out: &mut String) {
        out.push_str("\x1b[0");
        for (flag, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::UNDERLINE, "4"),
            (Flags::DOUBLE_UNDERLINE, "4:2"),
            (Flags::UNDERCURL, "4:3"),
            (Flags::DOTTED_UNDERLINE, "4:4"),
            (Flags::DASHED_UNDERLINE, "4:5"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if self.flags.contains(flag) {
                out.push(';');
                out.push_str(code);
            }
        }
        write_color(out, self.fg, 30);
        write_color(out, self.bg, 40);
        out.push('m');
    }
}

fn write_color(out: &mut String, color: Color, base: usize) {
    // Writing to a string can't fail.
    let _ = match color {
        Color::Named(name) if (name as usize) < 8 => write!(out, ";{}", base + name as usize),
        Color::Named(name) if (name as usize) < 16 => {
            write!(out, ";{}", base + 60 + name as usize - 8)
        }
        Color::Named(_) => Ok(()),
        Color::Indexed(index) => write!(out, ";{};5;{index}", base + 8),
        Color::Spec(rgb) => write!(out, ";{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b),
    };
}

impl Emulator {
    /// The bytes that bring a new terminal of the same size to this one's
    /// contents, colors, cursor and modes, scrollback included.
    pub fn snapshot(&self) -> Vec<u8> {
        let grid = self.term.grid();
        let mode = self.mode();
        let mut out = String::with_capacity(4096);

        // A full reset, so that it can also replace what a client shows.
        out.push_str("\x1bc\x1b[3J");
        if mode.contains(TermMode::ALT_SCREEN) {
            out.push_str("\x1b[?1049h");
        }

        let mut pen = Pen::DEFAULT;
        let (top, bottom) = (grid.topmost_line().0, grid.bottommost_line().0);
        for line in top..=bottom {
            let row = &grid[Line(line)];
            let wrapped = row[Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE);
            let len = if wrapped {
                grid.columns()
            } else {
                (0..grid.columns())
                    .rev()
                    .find(|&column| !is_blank(&row[Column(column)]))
                    .map_or(0, |column| column + 1)
            };

            for column in 0..len {
                let cell = &row[Column(column)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let next = Pen::of(cell);
                if next != pen {
                    next.write(&mut out);
                    pen = next;
                }
                // A tab's cell holds the tab itself; the grid has its blanks.
                out.push(if cell.c == '\t' { ' ' } else { cell.c });
                out.extend(cell.zerowidth().into_iter().flatten());
            }

            if line < bottom && !wrapped {
                // Scrolling fills the new line with the current background.
                if pen != Pen::DEFAULT {
                    Pen::DEFAULT.write(&mut out);
                    pen = Pen::DEFAULT;
                }
                out.push_str("\r\n");
            }
        }

        let cursor = &grid.cursor;
        let _ = write!(out, "\x1b[{};{}H", cursor.point.line.0 + 1, cursor.point.column.0 + 1);
        Pen::of(&cursor.template).write(&mut out);
        self.write_modes(&mut out, mode);
        out.into_bytes()
    }

    fn write_modes(&self, out: &mut String, mode: TermMode) {
        for (flag, on) in [
            (TermMode::APP_CURSOR, "\x1b[?1h"),
            (TermMode::APP_KEYPAD, "\x1b="),
            (TermMode::MOUSE_REPORT_CLICK, "\x1b[?1000h"),
            (TermMode::MOUSE_DRAG, "\x1b[?1002h"),
            (TermMode::MOUSE_MOTION, "\x1b[?1003h"),
            (TermMode::FOCUS_IN_OUT, "\x1b[?1004h"),
            (TermMode::UTF8_MOUSE, "\x1b[?1005h"),
            (TermMode::SGR_MOUSE, "\x1b[?1006h"),
            (TermMode::BRACKETED_PASTE, "\x1b[?2004h"),
            (TermMode::INSERT, "\x1b[4h"),
            (TermMode::LINE_FEED_NEW_LINE, "\x1b[20h"),
        ] {
            if mode.contains(flag) {
                out.push_str(on);
            }
        }
        for (flag, off) in [
            (TermMode::SHOW_CURSOR, "\x1b[?25l"),
            (TermMode::LINE_WRAP, "\x1b[?7l"),
            (TermMode::ALTERNATE_SCROLL, "\x1b[?1007l"),
        ] {
            if !mode.contains(flag) {
                out.push_str(off);
            }
        }

        let style = self.term.cursor_style();
        let shape = match style.shape {
            CursorShape::Underline => 4,
            CursorShape::Beam => 6,
            _ => 2,
        };
        let _ = write!(out, "\x1b[{} q", shape - u8::from(style.blinking));
    }
}

fn is_blank(cell: &Cell) -> bool {
    matches!(cell.c, ' ' | '\t')
        && Pen::of(cell) == Pen::DEFAULT
        && !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::WRAPLINE)
        && cell.zerowidth().is_none_or(|marks| marks.is_empty())
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::{grid::Dimensions, term::TermMode};

    use crate::Emulator;

    /// Feeds `input` to a terminal and checks that a copy made from its
    /// snapshot holds the same cells, cursor and modes.
    fn round_trip(input: &str) -> Emulator {
        let mut source = Emulator::new(12, 4, 100);
        source.feed(input.as_bytes());
        let mut copy = Emulator::new(12, 4, 100);
        copy.feed(b"left over from before\r\n\r\n\r\n\r\n");
        copy.feed(&source.snapshot());

        let (a, b) = (source.term.grid(), copy.term.grid());
        assert_eq!(a.history_size(), b.history_size(), "scrollback of {input:?}");
        for (left, right) in a.iter_from(first(&source)).zip(b.iter_from(first(&copy))) {
            assert_eq!(left.point, right.point);
            assert_eq!(left.c, right.c, "{:?} of {input:?}", left.point);
            assert_eq!((left.fg, left.bg), (right.fg, right.bg), "{:?} of {input:?}", left.point);
            assert_eq!(left.flags, right.flags, "{:?} of {input:?}", left.point);
        }
        assert_eq!(a.cursor.point, b.cursor.point, "cursor of {input:?}");
        assert_eq!(source.mode(), copy.mode(), "modes of {input:?}");
        copy
    }

    fn first(emulator: &Emulator) -> alacritty_terminal::index::Point {
        use alacritty_terminal::index::{Column, Point};
        Point::new(emulator.term.grid().topmost_line(), Column(0))
    }

    #[test]
    fn keeps_text_and_scrollback() {
        round_trip("");
        round_trip("one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix");
    }

    #[test]
    fn keeps_colors_and_styles() {
        round_trip("\x1b[1;31mred\x1b[0m \x1b[48;5;25mblue\x1b[0m\r\n\x1b[4:3;38;2;1;2;3mcurl");
        round_trip("\x1b[97;104mbright\x1b[K");
    }

    #[test]
    fn keeps_wrapped_and_wide_text() {
        round_trip("a line longer than the screen\r\nnext");
        round_trip("12345678901界界\r\nx");
    }

    #[test]
    fn keeps_modes_and_the_alternate_screen() {
        let copy = round_trip("\x1b[?1049h\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[?25l\x1b[2;3Hhi");
        assert!(copy.mode().contains(TermMode::ALT_SCREEN | TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn continues_in_the_same_style() {
        let mut source = Emulator::new(12, 4, 100);
        source.feed(b"\x1b[32mgreen");
        let mut copy = Emulator::new(12, 4, 100);
        copy.feed(&source.snapshot());
        for emulator in [&mut source, &mut copy] {
            emulator.feed(b"!");
        }
        assert_eq!(source.snapshot(), copy.snapshot());
    }
}
