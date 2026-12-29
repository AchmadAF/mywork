//! One open file in the editor.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, InputEvent, Position, TabSize},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_proto::{FileStamp, Request, Response};

use crate::{
    hosts::{HostKey, Hosts, HostsEvent, Wish},
    paths::{self, Place},
};

actions!(file, [Save]);

const CONTEXT: &str = "FileTab";
/// How the daemon begins its refusal to write over a changed file.
const CHANGED: &str = "the file changed on disk";
/// Colouring a longer file makes typing slow on a small laptop.
const MAX_HIGHLIGHTED: usize = 2 << 20;

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-s", Save, Some(CONTEXT))]);
}

/// How a file is written, which its text in the editor doesn't tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Format {
    mark: bool,
    crlf: bool,
}

const MARK: &[u8] = b"\xef\xbb\xbf";

/// The text of a file, or `None` when it isn't text.
fn decode(data: &[u8]) -> Option<(String, Format)> {
    let mark = data.starts_with(MARK);
    let text = std::str::from_utf8(if mark { &data[MARK.len()..] } else { data }).ok()?;
    if text.contains('\0') {
        return None;
    }
    // A file with both kinds of line ends is left exactly as it is.
    let lines = text.matches('\n').count();
    let crlf = lines > 0 && text.matches("\r\n").count() == lines;
    let text = if crlf { text.replace("\r\n", "\n") } else { text.to_owned() };
    Some((text, Format { mark, crlf }))
}

fn encode(text: &str, format: Format) -> Vec<u8> {
    let mut data = if format.mark { MARK.to_vec() } else { Vec::new() };
    if format.crlf {
        data.extend(text.replace('\n', "\r\n").into_bytes());
    } else {
        data.extend(text.as_bytes());
    }
    data
}

enum State {
    Loading,
    Ready,
    /// Why it can't be shown.
    Failed(SharedString),
}

pub struct FileTab {
    hosts: Entity<Hosts>,
    pub host: HostKey,
    pub path: String,
    editor: Entity<EditorState>,
    state: State,
    format: Format,
    stamp: Option<FileStamp>,
    pub dirty: bool,
    saving: bool,
    /// The file is no longer what was opened, while there are changes here.
    conflict: bool,
    place: Option<Place>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<Wish> for FileTab {}

impl Focusable for FileTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl FileTab {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        path: String,
        place: Option<Place>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(paths::language(&path))
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize { tab_size: 4, hard_tabs: false })
        });
        let changes = cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && matches!(this.state, State::Ready) {
                if !this.dirty {
                    this.dirty = true;
                    cx.emit(Wish::Changed);
                }
                cx.notify();
            }
        });
        let events = cx.subscribe_in(&hosts, window, |this, _, event, window, cx| match event {
            HostsEvent::Connected(host) if *host == this.host => {
                this.watch(cx);
                this.load(false, window, cx);
            }
            HostsEvent::Files { host, paths }
                if *host == this.host && paths.contains(&this.path) =>
            {
                this.load(false, window, cx);
            }
            _ => {}
        });
        let mut this = Self {
            hosts,
            host,
            path,
            editor,
            state: State::Loading,
            format: Format::default(),
            stamp: None,
            dirty: false,
            saving: false,
            conflict: false,
            place,
            _subscriptions: [changes, events],
        };
        this.watch(cx);
        this.load(false, window, cx);
        this
    }

    pub fn title(&self) -> SharedString {
        paths::name(&self.path).to_owned().into()
    }

    fn watch(&self, cx: &mut Context<Self>) {
        let (host, path, id) = (self.host.clone(), self.path.clone(), cx.entity_id());
        self.hosts.update(cx, |hosts, _| hosts.watch(&host, id, vec![path]));
    }

    /// Stops hearing about the file, before the tab goes.
    pub fn close(&self, cx: &mut Context<Self>) {
        let (host, id) = (self.host.clone(), cx.entity_id());
        self.hosts.update(cx, |hosts, _| hosts.watch(&host, id, Vec::new()));
    }

    pub fn go_to(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Ready) {
            self.editor.update(cx, |editor, cx| {
                editor.set_cursor_position(Position::new(place.line, place.column), window, cx);
            });
        } else {
            self.place = Some(place);
        }
    }

    pub fn cursor(&self, cx: &App) -> Option<Place> {
        let position = self.editor.read(cx).cursor_position();
        matches!(self.state, State::Ready)
            .then_some(Place { line: position.line, column: position.character })
    }

    /// Reads the file. Changes made here are only lost with `discard`.
    fn load(&mut self, discard: bool, window: &mut Window, cx: &mut Context<Self>) {
        let request = Request::ReadFile { path: self.path.clone() };
        let answer = self.hosts.read(cx).request(&self.host, request);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loaded(answer, discard, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn loaded(
        &mut self,
        answer: Result<Response, String>,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ready = matches!(self.state, State::Ready);
        let (data, stamp) = match answer {
            Ok(Response::File { data, stamp }) => (data, stamp),
            // What is open stays open when the file or its host is gone.
            Err(_) if ready => return,
            // It is read once the host is back.
            Err(_) if !self.hosts.read(cx).is_connected(&self.host) => return,
            Err(error) => {
                self.state = State::Failed(error.into());
                return;
            }
            Ok(_) => return,
        };
        if ready && !discard {
            if self.saving || self.stamp == Some(stamp) {
                return;
            }
            if self.dirty {
                self.conflict = true;
                return;
            }
        }
        let Some((text, format)) = decode(&data) else {
            self.state = State::Failed("Bukan file teks UTF-8, jadi tidak dibuka di sini.".into());
            return;
        };
        let highlighted = text.len() <= MAX_HIGHLIGHTED;
        self.editor.update(cx, |editor, cx| {
            let position = editor.cursor_position();
            if !highlighted {
                editor.set_highlighter("text", cx);
            }
            editor.set_value(text, window, cx);
            if ready {
                editor.set_cursor_position(position, window, cx);
            }
        });
        self.format = format;
        self.stamp = Some(stamp);
        self.conflict = false;
        self.state = State::Ready;
        if std::mem::take(&mut self.dirty) {
            cx.emit(Wish::Changed);
        }
        if let Some(place) = self.place.take() {
            self.go_to(place, window, cx);
        }
    }

    pub fn save(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Ready) || self.saving {
            return;
        }
        let text = self.editor.read(cx).value();
        let request = Request::WriteFile {
            path: self.path.clone(),
            data: encode(&text, self.format),
            expected: self.stamp.filter(|_| !overwrite),
        };
        let answer = self.hosts.read(cx).request(&self.host, request);
        self.saving = true;
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match answer {
                    Ok(Response::Written(stamp)) => {
                        this.stamp = Some(stamp);
                        this.conflict = false;
                        // Unless typing went on in the meantime.
                        this.dirty = this.editor.read(cx).value() != text;
                    }
                    Err(error) if error.starts_with(CHANGED) => this.conflict = true,
                    Err(error) => cx.emit(Wish::Error(format!("Belum tersimpan: {error}"))),
                    Ok(_) => {}
                }
                cx.emit(Wish::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for FileTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let content = match &self.state {
            State::Ready => Editor::new(&self.editor)
                .bordered(false)
                .h(relative(1.))
                .font_family(theme.mono_font_family.clone())
                .text_size(theme.mono_font_size)
                .into_any_element(),
            State::Loading => div()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Membuka…")
                .into_any_element(),
            State::Failed(error) => div()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(error.clone())
                .into_any_element(),
        };
        let conflict = self.conflict.then(|| {
            h_flex()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .bg(theme.warning.opacity(0.15))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child("File ini berubah di disk sejak dibuka, dan ada perubahan Anda yang belum disimpan."),
                )
                .child(
                    Button::new("reload")
                        .small()
                        .label("Muat dari disk")
                        .on_click(cx.listener(|this, _, window, cx| this.load(true, window, cx))),
                )
                .child(
                    Button::new("overwrite")
                        .small()
                        .danger()
                        .label("Timpa dengan milik saya")
                        .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                )
        });
        v_flex()
            .key_context(CONTEXT)
            .size_full()
            .on_action(cx.listener(|this, _: &Save, _, cx| this.save(false, cx)))
            .when_some(conflict, |this, conflict| this.child(conflict))
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn writes_a_file_back_as_it_was() {
        for data in [
            &b"one\ntwo\n"[..],
            b"one\r\ntwo\r\n",
            b"one\r\ntwo\nthree",
            b"\xef\xbb\xbfone\r\n",
            b"",
            "héllo 界".as_bytes(),
        ] {
            let (text, format) = decode(data).unwrap();
            assert_eq!(encode(&text, format), data);
        }
        assert_eq!(decode(b"one\r\n").unwrap().0, "one\n");
    }

    #[test]
    fn leaves_binaries_alone() {
        assert_eq!(decode(b"\xff\xfe"), None);
        assert_eq!(decode(b"PK\0\x01"), None);
    }
}
