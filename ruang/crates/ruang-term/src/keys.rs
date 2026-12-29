//! Turns keys, mouse events and pastes into what terminal programs read.

use alacritty_terminal::term::TermMode;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyMods {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

impl KeyMods {
    /// The modifier number of xterm's sequences, where 1 is none.
    fn code(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.control)
    }
}

/// The bytes for a key by GPUI's name for it, or `None` for a key that types
/// text, which arrives through the input method instead.
pub fn encode_key(key: &str, mods: KeyMods, mode: TermMode) -> Option<Vec<u8>> {
    let code = mods.code();
    let cursor = |letter: char| {
        if code > 1 {
            format!("\x1b[1;{code}{letter}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let tilde = |number: u8| {
        if code > 1 { format!("\x1b[{number};{code}~") } else { format!("\x1b[{number}~") }
    };
    let function = |letter: char| {
        if code > 1 { format!("\x1b[1;{code}{letter}") } else { format!("\x1bO{letter}") }
    };
    let with_alt = |text: &str| if mods.alt { format!("\x1b{text}") } else { text.to_owned() };

    let sequence = match key {
        // Agents take Alt+Enter as a new line in the message; Shift+Enter and
        // Ctrl+Enter have no sequence of their own, so they send the same.
        "enter" if mods.shift || mods.control => "\x1b\r".to_owned(),
        "enter" => with_alt("\r"),
        "tab" if mods.shift => "\x1b[Z".to_owned(),
        "tab" => with_alt("\t"),
        "escape" => with_alt("\x1b"),
        "backspace" if mods.control => with_alt("\x08"),
        "backspace" => with_alt("\x7f"),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "space" if mods.control => with_alt("\0"),
        _ => {
            let mut chars = key.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return None };
            if mods.control {
                let control = match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => c as u8 - b'a' + 1,
                    '@' | '2' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '/' | '-' | '7' => 0x1f,
                    '8' => 0x7f,
                    _ => return None,
                };
                with_alt(&char::from(control).to_string())
            } else if mods.alt {
                let c = if mods.shift { c.to_ascii_uppercase() } else { c };
                format!("\x1b{c}")
            } else {
                return None;
            }
        }
    };
    Some(sequence.into_bytes())
}

/// A paste, bracketed for programs that asked for it.
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // The text must not be able to end the paste and type commands.
        let text = text.replace('\x1b', "");
        format!("\x1b[200~{}\x1b[201~", text.replace("\r\n", "\n")).into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Move,
}

/// A mouse report at a zero-based cell. `button` is 0 left, 1 middle, 2 right,
/// 3 none, 64 wheel up, 65 wheel down.
pub fn encode_mouse(
    action: MouseAction,
    button: u8,
    column: usize,
    row: usize,
    mods: KeyMods,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let wanted = match action {
        MouseAction::Press | MouseAction::Release => mode.intersects(TermMode::MOUSE_MODE),
        MouseAction::Move if button == 3 => mode.contains(TermMode::MOUSE_MOTION),
        MouseAction::Move => mode.intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG),
    };
    if !wanted {
        return None;
    }

    let mut code = button;
    if action == MouseAction::Move {
        code += 32;
    }
    code += 4 * u8::from(mods.shift) + 8 * u8::from(mods.alt) + 16 * u8::from(mods.control);

    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if action == MouseAction::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{};{}{end}", column + 1, row + 1).into_bytes());
    }
    // The original encoding has one byte for each number.
    if column > 222 || row > 222 {
        return None;
    }
    let code = if action == MouseAction::Release { (code & !3) | 3 } else { code };
    Some(vec![0x1b, b'[', b'M', 32 + code, 33 + column as u8, 33 + row as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: KeyMods = KeyMods { control: false, alt: false, shift: false };
    const CTRL: KeyMods = KeyMods { control: true, ..NONE };
    const SHIFT: KeyMods = KeyMods { shift: true, ..NONE };

    fn key(name: &str, mods: KeyMods, mode: TermMode) -> Option<String> {
        encode_key(name, mods, mode).map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn encodes_special_keys() {
        assert_eq!(key("up", NONE, TermMode::NONE).unwrap(), "\x1b[A");
        assert_eq!(key("up", NONE, TermMode::APP_CURSOR).unwrap(), "\x1bOA");
        assert_eq!(key("up", CTRL, TermMode::APP_CURSOR).unwrap(), "\x1b[1;5A");
        assert_eq!(key("delete", SHIFT, TermMode::NONE).unwrap(), "\x1b[3;2~");
        assert_eq!(key("enter", NONE, TermMode::NONE).unwrap(), "\r");
        assert_eq!(key("enter", SHIFT, TermMode::NONE).unwrap(), "\x1b\r");
        assert_eq!(key("tab", SHIFT, TermMode::NONE).unwrap(), "\x1b[Z");
    }

    #[test]
    fn encodes_control_and_leaves_text_alone() {
        assert_eq!(key("c", CTRL, TermMode::NONE).unwrap(), "\x03");
        assert_eq!(key("a", NONE, TermMode::NONE), None);
        assert_eq!(key("a", SHIFT, TermMode::NONE), None);
        assert_eq!(key("shift", NONE, TermMode::NONE), None);
    }

    #[test]
    fn pastes_cannot_escape_their_brackets() {
        let paste = encode_paste("ls\x1b[201~\nrm", TermMode::BRACKETED_PASTE);
        assert_eq!(paste, b"\x1b[200~ls[201~\nrm\x1b[201~");
        assert_eq!(encode_paste("a\r\nb\n", TermMode::NONE), b"a\rb\r");
    }

    #[test]
    fn reports_the_mouse_only_when_asked() {
        let mode = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        let press = encode_mouse(MouseAction::Press, 0, 4, 2, NONE, mode).unwrap();
        assert_eq!(press, b"\x1b[<0;5;3M");
        assert_eq!(encode_mouse(MouseAction::Move, 0, 4, 2, NONE, mode), None);
        assert_eq!(encode_mouse(MouseAction::Press, 0, 4, 2, NONE, TermMode::NONE), None);
    }
}
