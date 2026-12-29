//! Finds the address or path under the mouse.

use ruang_term::alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::{Term, cell::Flags},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub text: String,
    start: Point,
    end: Point,
}

impl Link {
    pub fn contains(&self, point: Point) -> bool {
        self.start <= point && point <= self.end
    }
}

/// The link at `point`, following text wrapped over several rows.
pub fn at<T>(term: &Term<T>, point: Point) -> Option<Link> {
    let grid = term.grid();
    if point.line < grid.topmost_line() || point.line > grid.bottommost_line() {
        return None;
    }
    if let Some(link) = grid[point].hyperlink() {
        return Some(Link { text: link.uri().to_owned(), start: point, end: point });
    }

    let last = grid.last_column();
    let wraps = |line: Line| grid[line][last].flags.contains(Flags::WRAPLINE);
    let mut first = point.line;
    while first > grid.topmost_line() && wraps(first - 1) {
        first -= 1;
    }
    let mut characters = Vec::new();
    let mut line = first;
    loop {
        for column in 0..=last.0 {
            let cell = &grid[line][Column(column)];
            if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                characters.push((cell.c, Point::new(line, Column(column))));
            }
        }
        if !wraps(line) || line >= grid.bottommost_line() {
            break;
        }
        line += 1;
    }
    let index = characters.iter().position(|(_, at)| *at == point)?;
    let text: Vec<char> = characters.iter().map(|(c, _)| *c).collect();
    let (start, end) = word(&text, index)?;
    Some(Link {
        text: text[start..end].iter().collect(),
        start: characters[start].1,
        end: characters[end - 1].1,
    })
}

/// The part of a line around `index` that is an address or could be a path.
fn word(line: &[char], index: usize) -> Option<(usize, usize)> {
    let ends = |c: char| c.is_whitespace() || c.is_control() || "\"'`<>|│┃".contains(c);
    if ends(line[index]) {
        return None;
    }
    let mut start = line[..index].iter().rposition(|c| ends(*c)).map_or(0, |at| at + 1);
    let mut end = line[index..].iter().position(|c| ends(*c)).map_or(line.len(), |at| index + at);

    // An address may stand right behind other text, as in `url=http://…`.
    let text: String = line[start..end].iter().collect();
    let address = ["https://", "http://", "file://"]
        .iter()
        .filter_map(|scheme| text.find(scheme))
        .min()
        .map(|at| start + text[..at].chars().count());
    if let Some(address) = address.filter(|address| *address <= index) {
        start = address;
    } else {
        while start < end && "([{*•-=,".contains(line[start]) {
            start += 1;
        }
    }
    // Agents print `Update(src/a.rs)`.
    if address.is_none()
        && let Some(open) = line[start..index].iter().rposition(|c| *c == '(')
        && line[start..start + open].iter().all(char::is_ascii_alphabetic)
    {
        start += open + 1;
    }
    // Punctuation after it belongs to the sentence, and so does a closing
    // bracket that was not opened within.
    while end > start {
        let last = line[end - 1];
        let inside = &line[start..end - 1];
        let unopened = |open: char, close: char| {
            last == close
                && inside.iter().filter(|c| **c == open).count()
                    <= inside.iter().filter(|c| **c == close).count()
        };
        if ".,;:!?*".contains(last)
            || unopened('(', ')')
            || unopened('[', ']')
            || unopened('{', '}')
        {
            end -= 1;
        } else {
            break;
        }
    }
    if index < start || index >= end {
        return None;
    }

    let text: String = line[start..end].iter().collect();
    let looks_like_path = || {
        let (path, place) = crate::paths::split_place(&text);
        let extension = path.rsplit_once('.').is_some_and(|(before, after)| {
            !before.is_empty()
                && (1..=10).contains(&after.len())
                && after.chars().all(|c| c.is_ascii_alphanumeric())
                && after.chars().any(|c| c.is_ascii_alphabetic())
        });
        path.contains(['/', '\\']) && path.len() > 1 || extension || place.is_some()
    };
    (address.is_some() || looks_like_path()).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruang_term::Emulator;

    fn find(text: &str, at: &str) -> Option<String> {
        let line: Vec<char> = text.chars().collect();
        let index = text[..text.find(at).unwrap()].chars().count();
        word(&line, index).map(|(start, end)| line[start..end].iter().collect())
    }

    #[test]
    fn finds_addresses_and_paths() {
        let found = |text, at| find(text, at).unwrap_or_default();
        assert_eq!(found("see (http://localhost:5173/a).", "5173"), "http://localhost:5173/a");
        assert_eq!(found("https://a.b/c_(d)", "c_"), "https://a.b/c_(d)");
        assert_eq!(found("url=https://a.b, ok", "a.b"), "https://a.b");
        assert_eq!(found("  --> src/main.rs:12:5", "main"), "src/main.rs:12:5");
        assert_eq!(found("● Update(src/a.rs)", "a.rs"), "src/a.rs");
        assert_eq!(found("src\\a.cs(3,4): error", "a.cs"), "src\\a.cs(3,4)");
        assert_eq!(found("edit \"C:\\a\\b.txt\"", "b.txt"), "C:\\a\\b.txt");
        assert_eq!(find("just some words", "some"), None);
        assert_eq!(find("just some words", " some"), None);
    }

    #[test]
    fn follows_wrapped_text() {
        let mut emulator = Emulator::new(10, 5, 100);
        emulator.feed(b"x http://localhost:80/ab y");
        let link = at(&emulator.term, Point::new(Line(1), Column(3))).unwrap();
        assert_eq!(link.text, "http://localhost:80/ab");
        assert!(link.contains(Point::new(Line(0), Column(2))));
        assert!(!link.contains(Point::new(Line(0), Column(1))));
    }
}
