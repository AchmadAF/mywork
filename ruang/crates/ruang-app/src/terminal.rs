//! A view of one session's terminal.
//!
//! It takes the session's output only while it is shown. When it is shown
//! again the daemon sends the whole screen, so nothing is lost.

mod colors;
mod link;

use std::ops::Range;

use gpui_kit::{component::ActiveTheme as _, prelude::FluentBuilder as _, *};
use ruang_proto::{Request, SessionId, SessionStatus};
use ruang_term::{
    Emulator, KeyMods, MouseAction, TermEvent,
    alacritty_terminal::{
        grid::Dimensions as _,
        index::{Column, Line, Point as CellPoint, Side},
        selection::{Selection, SelectionType},
        term::{TermMode, cell::Flags},
        vte::ansi::CursorShape,
    },
    encode_key, encode_mouse, encode_paste,
};

use crate::{
    hosts::{HostKey, Hosts, HostsEvent, Wish},
    paths,
};
use colors::Palette;
use link::Link;

actions!(terminal, [SendTab, SendBackTab, CopyText, PasteText]);

const SCROLLBACK: usize = 5000;
const PADDING: Pixels = px(6.);
const CONTEXT: &str = "Terminal";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        // Otherwise these move the focus between controls.
        KeyBinding::new("tab", SendTab, Some(CONTEXT)),
        KeyBinding::new("shift-tab", SendBackTab, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-c", CopyText, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-v", PasteText, Some(CONTEXT)),
        KeyBinding::new("shift-insert", PasteText, Some(CONTEXT)),
    ]);
}

pub struct TerminalView {
    hosts: Entity<Hosts>,
    pub host: HostKey,
    pub session: SessionId,
    emulator: Emulator,
    focus: FocusHandle,
    font_size: Pixels,
    cell: Size<Pixels>,
    bounds: Bounds<Pixels>,
    /// Whether the daemon sends this session's output.
    attached: bool,
    /// Whether the screen arrived since.
    ready: bool,
    /// Text the input method is still composing.
    composing: String,
    /// What is left of scrolling after whole lines.
    scrolled: f32,
    selecting: bool,
    /// The button a program is told about until it is released.
    reported_button: Option<u8>,
    last_cell: Option<(usize, usize)>,
    hovered: Option<Link>,
    _hosts: Subscription,
}

impl EventEmitter<Wish> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        session: SessionId,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&hosts, Self::on_hosts_event);
        Self {
            hosts,
            host,
            session,
            emulator: Emulator::new(80, 24, SCROLLBACK),
            focus: cx.focus_handle(),
            font_size: px(font_size),
            cell: size(px(8.), px(17.)),
            bounds: Bounds::default(),
            attached: false,
            ready: false,
            composing: String::new(),
            scrolled: 0.,
            selecting: false,
            reported_button: None,
            last_cell: None,
            hovered: None,
            _hosts: subscription,
        }
    }

    pub fn set_font_size(&mut self, font_size: f32, cx: &mut Context<Self>) {
        self.font_size = px(font_size);
        cx.notify();
    }

    /// Stops the output while nobody sees it. Painting starts it again.
    pub fn hide(&mut self, cx: &App) {
        if std::mem::take(&mut self.attached) {
            self.ready = false;
            self.send(Request::Detach { session: self.session }, cx);
        }
    }

    fn send(&self, request: Request, cx: &App) {
        self.hosts.read(cx).send(&self.host, request);
    }

    fn on_hosts_event(&mut self, _: Entity<Hosts>, event: &HostsEvent, cx: &mut Context<Self>) {
        match event {
            HostsEvent::Output { host, session, reset, data }
                if *session == self.session && *host == self.host && self.attached =>
            {
                if *reset {
                    let (cols, rows) = (self.emulator.cols() as u16, self.emulator.rows() as u16);
                    self.emulator = Emulator::new(cols, rows, SCROLLBACK);
                    self.ready = true;
                }
                self.feed(data, cx);
                cx.notify();
            }
            HostsEvent::Connected(host) | HostsEvent::Disconnected(host) if *host == self.host => {
                self.attached = false;
                cx.notify();
            }
            HostsEvent::Session { host, info, .. }
                if info.id == self.session && *host == self.host =>
            {
                cx.notify();
            }
            _ => {}
        }
    }

    fn feed(&mut self, data: &[u8], cx: &mut Context<Self>) {
        // What was under the mouse may be gone.
        self.hovered = None;
        // Its replies are dropped, as the daemon has answered already.
        for event in self.emulator.feed(data) {
            if let TermEvent::Copy(text) = event {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        if let Some(deadline) = self.emulator.sync_deadline() {
            let wait = deadline.saturating_duration_since(std::time::Instant::now());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    if this.emulator.flush_expired_sync() {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn input(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        self.emulator.term.selection = None;
        self.emulator.scroll_to_bottom();
        self.send(Request::Input { session: self.session, data }, cx);
        cx.notify();
    }

    pub fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        self.input(encode_paste(text, self.emulator.mode()), cx);
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste(&text, cx);
        }
    }

    /// Copies what is selected, if anything is.
    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.emulator.term.selection_to_string().filter(|text| !text.is_empty())
        else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.emulator.term.selection = None;
        cx.notify();
        true
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // AltGr arrives as Ctrl+Alt but types a character.
        if event.prefer_character_input || !self.composing.is_empty() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if modifiers.platform {
            return;
        }
        if modifiers.shift && !modifiers.control && !modifiers.alt {
            let page = self.emulator.rows() as i32 - 1;
            let lines = match event.keystroke.key.as_str() {
                "pageup" => page,
                "pagedown" => -page,
                _ => 0,
            };
            if lines != 0 && !self.emulator.mode().contains(TermMode::ALT_SCREEN) {
                self.emulator.scroll(lines);
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if let Some(data) = encode_key(&event.keystroke.key, mods(modifiers), self.emulator.mode())
        {
            cx.stop_propagation();
            self.input(data, cx);
        }
    }

    /// The cell at a position of the window, on the visible screen, and the
    /// half of it.
    fn cell_at(&self, position: Point<Pixels>) -> (usize, usize, Side) {
        let x = ((position.x - self.bounds.origin.x) / self.cell.width).max(0.);
        let y = ((position.y - self.bounds.origin.y) / self.cell.height).max(0.);
        let column = (x as usize).min(self.emulator.cols() - 1);
        let row = (y as usize).min(self.emulator.rows() - 1);
        let side = if x - column as f32 > 0.5 { Side::Right } else { Side::Left };
        (column, row, side)
    }

    fn grid_point(&self, column: usize, row: usize) -> CellPoint {
        let offset = self.emulator.term.grid().display_offset() as i32;
        CellPoint::new(Line(row as i32 - offset), Column(column))
    }

    /// Tells the program about the mouse, if it asked. Shift keeps the mouse
    /// for selecting text.
    fn report(
        &mut self,
        action: MouseAction,
        button: u8,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        if modifiers.shift {
            return false;
        }
        let (column, row, _) = self.cell_at(position);
        let mode = self.emulator.mode();
        let Some(data) = encode_mouse(action, button, column, row, mods(modifiers), mode) else {
            return false;
        };
        if action != MouseAction::Move || self.last_cell != Some((column, row)) {
            self.last_cell = Some((column, row));
            self.send(Request::Input { session: self.session, data }, cx);
        }
        true
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let (column, row, side) = self.cell_at(event.position);
        let point = self.grid_point(column, row);
        if event.button == MouseButton::Left
            && event.modifiers.control
            && let Some(link) = link::at(&self.emulator.term, point)
        {
            self.open(&link.text, cx);
            return;
        }
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => return,
        };
        if self.report(MouseAction::Press, button, event.position, event.modifiers, cx) {
            self.reported_button = Some(button);
            return;
        }
        match event.button {
            MouseButton::Left => {
                if event.modifiers.shift && self.emulator.term.selection.is_some() {
                    if let Some(selection) = &mut self.emulator.term.selection {
                        selection.update(point, side);
                    }
                } else {
                    let kind = match event.click_count {
                        1 if event.modifiers.alt => SelectionType::Block,
                        1 => SelectionType::Simple,
                        2 => SelectionType::Semantic,
                        _ => SelectionType::Lines,
                    };
                    self.emulator.term.selection = Some(Selection::new(kind, point, side));
                }
                self.selecting = true;
                cx.notify();
            }
            // As in the other terminals of Windows.
            MouseButton::Right => {
                if !self.copy(cx) {
                    self.paste_clipboard(cx);
                }
            }
            _ => {}
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (column, row, side) = self.cell_at(event.position);
        let point = self.grid_point(column, row);
        if self.selecting {
            if event.pressed_button != Some(MouseButton::Left) {
                self.selecting = false;
                return;
            }
            if event.position.y < self.bounds.top() {
                self.emulator.scroll(1);
            } else if event.position.y > self.bounds.bottom() {
                self.emulator.scroll(-1);
            }
            if let Some(selection) = &mut self.emulator.term.selection {
                selection.update(point, side);
            }
            cx.notify();
            return;
        }
        let hovered =
            if event.modifiers.control { link::at(&self.emulator.term, point) } else { None };
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.notify();
        }
        let button = self.reported_button.unwrap_or(3);
        self.report(MouseAction::Move, button, event.position, event.modifiers, cx);
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reported_button.take() {
            self.report(MouseAction::Release, button, event.position, event.modifiers, cx);
        }
        if std::mem::take(&mut self.selecting)
            && self.emulator.term.selection.as_ref().is_some_and(Selection::is_empty)
        {
            self.emulator.term.selection = None;
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.scrolled += event.delta.pixel_delta(self.cell.height).y / self.cell.height;
        let lines = self.scrolled.trunc();
        self.scrolled -= lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }
        cx.stop_propagation();
        let mode = self.emulator.mode();
        if mode.intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift {
            let button = if lines > 0 { 64 } else { 65 };
            for _ in 0..lines.unsigned_abs() {
                self.report(MouseAction::Press, button, event.position, event.modifiers, cx);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let key = if lines > 0 { "up" } else { "down" };
            let data = encode_key(key, KeyMods::default(), mode).unwrap_or_default();
            let data = data.repeat(lines.unsigned_abs() as usize);
            self.send(Request::Input { session: self.session, data }, cx);
        } else {
            self.emulator.scroll(lines);
            cx.notify();
        }
    }

    /// Opens an address in the browser, or a file in the editor.
    fn open(&self, text: &str, cx: &mut Context<Self>) {
        let host = self.host.clone();
        if text.starts_with("http://") || text.starts_with("https://") {
            cx.emit(Wish::OpenUrl { host, url: text.to_owned() });
            return;
        }
        let text = text.strip_prefix("file://").unwrap_or(text);
        let (path, place) = paths::split_place(text);
        let hosts = self.hosts.read(cx);
        let folder = hosts.session(&host, self.session).map_or("", |info| info.cwd.as_str());
        let home = hosts.get(&host).map(|host| host.home()).unwrap_or_default();
        let path = paths::resolve(folder, &home, path);
        cx.emit(Wish::OpenFile { host, path, place });
    }

    /// Fits the terminal to its place and gathers what to paint.
    fn layout(&mut self, area: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> Frame {
        let font = font(cx.theme().mono_font_family.clone());
        let text_system = window.text_system().clone();
        let font_id = text_system.resolve_font(&font);
        let width = text_system.ch_advance(font_id, self.font_size).unwrap_or(px(8.));
        self.cell = size(width, window.pixel_snap(self.font_size * 1.35));
        self.bounds = Bounds::new(
            area.origin + point(PADDING, PADDING),
            size(area.size.width - PADDING * 2., area.size.height - PADDING * 2.),
        );
        let cols = (self.bounds.size.width / self.cell.width).floor().clamp(2., 1000.) as u16;
        let rows = (self.bounds.size.height / self.cell.height).floor().clamp(1., 500.) as u16;
        let resized =
            (usize::from(cols), usize::from(rows)) != (self.emulator.cols(), self.emulator.rows());
        if resized {
            self.emulator.resize(cols, rows);
        }
        if !self.attached {
            if self.hosts.read(cx).is_connected(&self.host) {
                self.attached = true;
                self.send(Request::Attach { session: self.session, cols, rows }, cx);
            }
        } else if resized {
            self.send(Request::Resize { session: self.session, cols, rows }, cx);
        }
        self.frame(&font, window, cx)
    }

    fn frame(&self, base_font: &Font, window: &mut Window, cx: &App) -> Frame {
        let theme = cx.theme();
        let palette = Palette::new(theme.background, theme.foreground, theme.is_dark());
        let focused = self.focus.is_focused(window);
        let content = self.emulator.term.renderable_content();
        let offset = content.display_offset as i32;
        let cursor = content.cursor;
        let origin = self.bounds.origin;
        let position = |row: i32, column: usize| {
            origin + point(self.cell.width * column as f32, self.cell.height * row as f32)
        };

        let mut frame = Frame { cell: self.cell, ..Frame::default() };
        let mut background: Option<(i32, Range<usize>, Hsla)> = None;
        let mut batch: Option<Batch> = None;
        let mut batches = Vec::new();
        let flush = |background: &mut Option<(i32, Range<usize>, Hsla)>, frame: &mut Frame| {
            if let Some((row, columns, color)) = background.take() {
                let width = self.cell.width * columns.len() as f32;
                let area = Bounds::new(position(row, columns.start), size(width, self.cell.height));
                frame.backgrounds.push(fill(area, color));
            }
        };

        for cell in content.display_iter {
            let (row, column) = (cell.point.line.0 + offset, cell.point.column.0);
            let flags = cell.flags;
            let mut fg = palette.color(cell.fg, content.colors, flags.contains(Flags::BOLD));
            let mut bg = palette.color(cell.bg, content.colors, false);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::DIM) {
                fg = fg.opacity(0.65);
            }
            if content.selection.is_some_and(|selection| selection.contains(cell.point)) {
                bg = theme.selection;
            }
            let is_cursor = focused && cursor.point == cell.point;
            if is_cursor && cursor.shape == CursorShape::Block {
                bg = theme.caret;
                fg = theme.background;
            }

            // Colours, joined along the row.
            match &mut background {
                Some((last, columns, color))
                    if *last == row && columns.end == column && *color == bg =>
                {
                    columns.end += 1;
                }
                _ => {
                    flush(&mut background, &mut frame);
                    if bg != palette.background {
                        background = Some((row, column..column + 1, bg));
                    }
                }
            }

            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                || flags.contains(Flags::HIDDEN)
            {
                continue;
            }
            let linked = self.hovered.as_ref().is_some_and(|link| link.contains(cell.point));
            let style = Style {
                color: fg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: linked || flags.intersects(Flags::ALL_UNDERLINES),
                wavy: flags.contains(Flags::UNDERCURL),
                strikeout: flags.contains(Flags::STRIKEOUT),
            };
            let blank = cell.c == ' ' && !style.underline && !style.strikeout;
            let combining = cell.zerowidth();
            // Characters whose glyphs may be of another width than one cell
            // are placed on their own.
            let alone = flags.contains(Flags::WIDE_CHAR) || combining.is_some();
            let joins = batch.as_ref().is_some_and(|batch| {
                batch.row == row && batch.end == column && batch.style == style && !batch.alone
            }) && !alone;
            if !joins {
                batches.extend(batch.take());
                if blank {
                    continue;
                }
                let end = column;
                batch = Some(Batch { row, start: column, end, text: String::new(), style, alone });
            }
            if let Some(batch) = &mut batch {
                batch.text.push(cell.c);
                batch.text.extend(combining.into_iter().flatten());
                batch.end += 1;
            }
        }
        flush(&mut background, &mut frame);
        batches.extend(batch);

        for batch in batches {
            let text = if batch.style.underline || batch.style.strikeout {
                batch.text
            } else {
                batch.text.trim_end().to_owned()
            };
            if text.is_empty() {
                continue;
            }
            let run = batch.style.run(text.len(), base_font);
            let line = window.text_system().shape_line(
                text.into(),
                self.font_size,
                &[run],
                (!batch.alone).then_some(self.cell.width),
            );
            frame.lines.push((position(batch.row, batch.start), line));
        }

        // The cursor, unless it is a block painted with its cell above.
        let cursor_row = cursor.point.line.0 + offset;
        let at = position(cursor_row, cursor.point.column.0);
        frame.cursor = Bounds::new(at, self.cell);
        let visible = cursor.shape != CursorShape::Hidden
            && cursor_row < self.emulator.term.screen_lines() as i32
            && self.ready;
        if visible {
            frame.marks = match cursor.shape {
                _ if !focused => vec![outline(frame.cursor, theme.caret, BorderStyle::Solid)],
                CursorShape::Beam => {
                    vec![fill(Bounds::new(at, size(px(2.), self.cell.height)), theme.caret)]
                }
                CursorShape::Underline => {
                    let at = at + point(px(0.), self.cell.height - px(2.));
                    vec![fill(Bounds::new(at, size(self.cell.width, px(2.))), theme.caret)]
                }
                _ => Vec::new(),
            };
        }
        if !self.composing.is_empty() {
            let style = Style {
                color: theme.foreground,
                underline: true,
                ..Style::plain(theme.foreground)
            };
            let line = window.text_system().shape_line(
                self.composing.clone().into(),
                self.font_size,
                &[style.run(self.composing.len(), base_font)],
                None,
            );
            let width = line.width.max(self.cell.width);
            frame
                .marks
                .push(fill(Bounds::new(at, size(width, self.cell.height)), theme.background));
            frame.composing = Some((at, line));
        }
        frame
    }
}

/// What one painting needs, gathered before it.
#[derive(Default)]
struct Frame {
    cell: Size<Pixels>,
    cursor: Bounds<Pixels>,
    backgrounds: Vec<PaintQuad>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    marks: Vec<PaintQuad>,
    composing: Option<(Point<Pixels>, ShapedLine)>,
}

impl Frame {
    fn paint(self, area: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
            for quad in self.backgrounds {
                window.paint_quad(quad);
            }
            let height = self.cell.height;
            for (origin, line) in self.lines {
                let _ = line.paint(origin, height, TextAlign::Left, None, window, cx);
            }
            for quad in self.marks {
                window.paint_quad(quad);
            }
            if let Some((origin, line)) = self.composing {
                let _ = line.paint(origin, height, TextAlign::Left, None, window, cx);
            }
        });
    }
}

struct Batch {
    row: i32,
    start: usize,
    end: usize,
    text: String,
    style: Style,
    alone: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    color: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
    wavy: bool,
    strikeout: bool,
}

impl Style {
    fn plain(color: Hsla) -> Self {
        Self { color, bold: false, italic: false, underline: false, wavy: false, strikeout: false }
    }

    fn run(self, len: usize, font: &Font) -> TextRun {
        TextRun {
            len,
            font: Font {
                weight: if self.bold { FontWeight::BOLD } else { FontWeight::NORMAL },
                style: if self.italic { FontStyle::Italic } else { FontStyle::Normal },
                ..font.clone()
            },
            color: self.color,
            background_color: None,
            underline: self.underline.then_some(UnderlineStyle {
                thickness: px(1.),
                color: Some(self.color),
                wavy: self.wavy,
            }),
            strikethrough: self
                .strikeout
                .then_some(StrikethroughStyle { thickness: px(1.), color: Some(self.color) }),
        }
    }
}

fn mods(modifiers: Modifiers) -> KeyMods {
    KeyMods { control: modifiers.control, alt: modifiers.alt, shift: modifiers.shift }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.composing.is_empty()).then(|| 0..self.composing.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing.clear();
        if !text.is_empty() {
            self.input(text.as_bytes().to_vec(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        text.clone_into(&mut self.composing);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The canvas passes the cursor, where the input method shows itself.
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hosts = self.hosts.read(cx);
        let connected = hosts.is_connected(&self.host);
        let ended = match hosts.session(&self.host, self.session).map(|info| info.status) {
            Some(SessionStatus::Exited(code)) => Some(match code {
                Some(code) => format!("Program selesai (kode {code})"),
                None => "Program berhenti bersama daemon-nya".to_owned(),
            }),
            _ => None,
        };
        let notice = if connected { ended } else { Some("Host tidak terhubung".to_owned()) };
        let theme = cx.theme();
        let (background, muted) = (theme.background, theme.muted);
        let (muted_foreground, border) = (theme.muted_foreground, theme.border);
        let view = cx.entity();
        let input = view.clone();
        let focus = self.focus.clone();

        div()
            .id("terminal")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(background)
            .cursor(if self.hovered.is_some() {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            })
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|this, _: &SendTab, _, cx| this.input(b"\t".to_vec(), cx)))
            .on_action(
                cx.listener(|this, _: &SendBackTab, _, cx| this.input(b"\x1b[Z".to_vec(), cx)),
            )
            .on_action(cx.listener(|this, _: &CopyText, _, cx| {
                this.copy(cx);
            }))
            .on_action(cx.listener(|this, _: &PasteText, _, cx| this.paste_clipboard(cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let paths: Vec<String> =
                    paths.paths().iter().map(|path| format!("\"{}\"", path.display())).collect();
                this.paste(&paths.join(" "), cx);
            }))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        view.update(cx, |view, cx| view.layout(bounds, window, cx))
                    },
                    move |bounds, frame, window, cx| {
                        let handler = ElementInputHandler::new(frame.cursor, input);
                        window.handle_input(&focus, handler, cx);
                        frame.paint(bounds, window, cx);
                    },
                )
                .size_full(),
            )
            .when_some(notice, |this, notice| {
                this.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .right_2()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(border)
                        .bg(muted)
                        .text_xs()
                        .text_color(muted_foreground)
                        .child(notice),
                )
            })
    }
}
