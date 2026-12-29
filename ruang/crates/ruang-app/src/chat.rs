//! An agent's conversation, read from the record the agent keeps itself.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{InputEvent, Textarea, TextareaState},
        text::TextView,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_proto::{Request, Response, SessionId, SessionStatus, TranscriptEntry};

use crate::hosts::{HostKey, Hosts, HostsEvent, Wish};

/// Longer output of a tool is cut in the chat; the terminal has all of it.
const MAX_OUTPUT: usize = 6000;

#[derive(Debug, Clone, PartialEq)]
enum Item {
    User(SharedString),
    Assistant(SharedString),
    Thinking(SharedString),
    Tool {
        name: SharedString,
        summary: SharedString,
        detail: SharedString,
        result: Option<(bool, SharedString)>,
    },
}

/// The conversation as it is shown, with each result inside its tool call.
#[derive(Default)]
struct Items {
    list: Vec<Item>,
    calls: HashMap<String, usize>,
    received: usize,
}

impl Items {
    /// Adds what came after, and returns which earlier items changed.
    fn extend(&mut self, entries: Vec<TranscriptEntry>) -> Vec<usize> {
        let mut changed = Vec::new();
        self.received += entries.len();
        for entry in entries {
            self.list.push(match entry {
                TranscriptEntry::User(text) => Item::User(text.into()),
                TranscriptEntry::Assistant(text) => Item::Assistant(text.into()),
                TranscriptEntry::Thinking(text) => Item::Thinking(text.into()),
                TranscriptEntry::ToolCall { id, name, summary, detail } => {
                    self.calls.insert(id, self.list.len());
                    Item::Tool {
                        name: name.into(),
                        summary: summary.into(),
                        detail: detail.into(),
                        result: None,
                    }
                }
                TranscriptEntry::ToolResult { id, error, output } => {
                    if let Some(index) = self.calls.get(&id)
                        && let Item::Tool { result, .. } = &mut self.list[*index]
                    {
                        *result = Some((error, shorten(output).into()));
                        changed.push(*index);
                    }
                    continue;
                }
            });
        }
        changed
    }
}

fn shorten(mut text: String) -> String {
    if text.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n… (dipotong; lengkapnya di terminal)");
    }
    text
}

pub struct ChatView {
    hosts: Entity<Hosts>,
    host: HostKey,
    session: SessionId,
    items: Items,
    list: ListState,
    opened: HashSet<usize>,
    draft: Entity<TextareaState>,
    error: Option<SharedString>,
    asking: bool,
    poll: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<Wish> for ChatView {}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.draft.focus_handle(cx)
    }
}

impl ChatView {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder("Tulis ke agen. Enter mengirim, Shift+Enter baris baru.")
        });
        let submit = cx.subscribe_in(&draft, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.submit(window, cx);
            }
        });
        let events = cx.subscribe(&hosts, |this, _, event, cx| match event {
            HostsEvent::Session { host, info, .. }
                if info.id == this.session && *host == this.host && this.poll.is_some() =>
            {
                this.fetch(cx);
                cx.notify();
            }
            _ => {}
        });
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            hosts,
            host,
            session,
            items: Items::default(),
            list,
            opened: HashSet::new(),
            draft,
            error: None,
            asking: false,
            poll: None,
            _subscriptions: [submit, events],
        }
    }

    fn status(&self, cx: &App) -> Option<SessionStatus> {
        self.hosts.read(cx).session(&self.host, self.session).map(|info| info.status)
    }

    /// Follows the conversation only while it is on screen.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible == self.poll.is_some() {
            return;
        }
        self.poll = visible.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    let Ok(status) = this.update(cx, |this, cx| {
                        this.fetch(cx);
                        this.status(cx)
                    }) else {
                        return;
                    };
                    let wait = match status {
                        Some(SessionStatus::Working) => 1,
                        Some(SessionStatus::Exited(_)) | None => 30,
                        _ => 3,
                    };
                    cx.background_executor().timer(Duration::from_secs(wait)).await;
                }
            })
        });
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.asking, true) {
            return;
        }
        let request = Request::Transcript { session: self.session, after: self.items.received };
        let answer = self.hosts.read(cx).request(&self.host, request);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = false;
                match answer {
                    Ok(Response::Transcript(transcript)) => {
                        let had_error = this.error.take().is_some();
                        if transcript.conversation.is_some() {
                            this.items = Items::default();
                            this.opened.clear();
                            this.list.reset(0);
                        }
                        if transcript.entries.is_empty() && !had_error {
                            return;
                        }
                        let before = this.items.list.len();
                        for index in this.items.extend(transcript.entries) {
                            if index < before {
                                this.list.remeasure_items(index..index + 1);
                            }
                        }
                        let added = this.items.list.len() - before;
                        this.list.splice(before..before, added);
                        cx.notify();
                    }
                    Err(error) => {
                        this.error = Some(error.into());
                        cx.notify();
                    }
                    Ok(_) => {}
                }
            });
        })
        .detach();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.draft.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let request = Request::SendPrompt { session: self.session, text: text.clone() };
        let answer = self.hosts.read(cx).request(&self.host, request);
        self.draft.update(cx, |draft, cx| draft.set_value("", window, cx));
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(error) = answer {
                    // Nothing typed is lost.
                    this.draft.update(cx, |draft, cx| draft.set_value(text, window, cx));
                    cx.emit(Wish::Error(format!("Belum terkirim: {error}")));
                }
            });
        })
        .detach();
    }

    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.opened.remove(&index) {
            self.opened.insert(index);
        }
        self.list.remeasure_items(index..index + 1);
        cx.notify();
    }

    fn item(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(item) = self.items.list.get(index) else { return Empty.into_any_element() };
        let open = self.opened.contains(&index);
        let mono = theme.mono_font_family.clone();
        let host = self.host.clone();
        let this = cx.weak_entity();
        let markdown = move |id: &'static str, text: &SharedString| {
            TextView::markdown((id, index), text.clone()).selectable(true).on_link_click(
                move |url, _, _, cx| {
                    let wish = Wish::OpenUrl { host: host.clone(), url: url.to_string() };
                    let _ = this.update(cx, |_, cx| cx.emit(wish));
                },
            )
        };
        let fold = |icon: IconName, title: SharedString, note: SharedString, color: Hsla| {
            h_flex()
                .id(("fold", index))
                .gap_2()
                .cursor_pointer()
                .text_sm()
                .child(Icon::new(icon).small().text_color(color))
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(title))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(note),
                )
                .child(
                    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                        .small()
                        .text_color(theme.muted_foreground),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
        };
        let block = |text: SharedString| {
            div()
                .mt_1()
                .p_2()
                .rounded(px(4.))
                .bg(theme.muted)
                .font_family(mono.clone())
                .text_xs()
                .child(text)
        };
        let content = match item {
            Item::User(text) => div()
                .p_3()
                .rounded(px(6.))
                .bg(theme.secondary)
                .child(markdown("user", text))
                .into_any_element(),
            Item::Assistant(text) => markdown("assistant", text).into_any_element(),
            Item::Thinking(text) => v_flex()
                .child(fold(
                    IconName::Asterisk,
                    "Berpikir".into(),
                    text.lines().next().unwrap_or_default().to_owned().into(),
                    theme.muted_foreground,
                ))
                .when(open, |this| {
                    this.child(
                        div()
                            .mt_1()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(markdown("thinking", text)),
                    )
                })
                .into_any_element(),
            Item::Tool { name, summary, detail, result } => {
                let (icon, color) = match result {
                    None => (IconName::LoaderCircle, theme.blue),
                    Some((false, _)) => (IconName::Check, theme.green),
                    Some((true, _)) => (IconName::CircleX, theme.red),
                };
                v_flex()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .child(fold(icon, name.clone(), summary.clone(), color))
                    .when(open && !detail.is_empty(), |this| this.child(block(detail.clone())))
                    .when_some(result.as_ref().filter(|_| open), |this, (_, output)| {
                        this.when(!output.is_empty(), |this| this.child(block(output.clone())))
                    })
                    .into_any_element()
            }
        };
        div().w_full().px_4().py_2().child(content).into_any_element()
    }
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status(cx);
        let theme = cx.theme();
        let (host, session) = (self.host.clone(), self.session);
        let empty = self.items.list.is_empty();
        let notice = match (&self.error, status) {
            (Some(error), _) => Some(error.clone()),
            (None, Some(SessionStatus::Working)) => Some("Agen sedang bekerja…".into()),
            _ if empty => Some("Belum ada percakapan.".into()),
            _ => None,
        };
        let asks = status == Some(SessionStatus::NeedsYou);
        v_flex()
            .size_full()
            .bg(theme.background)
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, index: usize, _, cx| this.item(index, cx)),
                )
                .flex_1()
                .min_h_0(),
            )
            .when_some(notice, |this, notice| {
                this.child(
                    div().px_4().py_1().text_sm().text_color(theme.muted_foreground).child(notice),
                )
            })
            .when(asks, |this| {
                this.child(
                    h_flex()
                        .mx_4()
                        .my_2()
                        .p_2()
                        .gap_2()
                        .rounded(px(6.))
                        .bg(theme.warning.opacity(0.15))
                        .text_sm()
                        .child(div().flex_1().min_w_0().child(
                            "Agen menunggu jawaban atau izin Anda. Pilihannya ada di terminal.",
                        ))
                        .child(
                            Button::new("to-terminal")
                                .small()
                                .primary()
                                .label("Buka terminal")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(Wish::OpenSession { host: host.clone(), session });
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .items_end()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(div().flex_1().min_w_0().child(Textarea::new(&self.draft)))
                    .child(
                        Button::new("send")
                            .primary()
                            .icon(IconName::ArrowUp)
                            .tooltip("Kirim")
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn puts_results_into_their_calls() {
        let mut items = Items::default();
        let call = |id: &str| TranscriptEntry::ToolCall {
            id: id.into(),
            name: "Bash".into(),
            summary: "ls".into(),
            detail: String::new(),
        };
        let result = |id: &str| TranscriptEntry::ToolResult {
            id: id.into(),
            error: false,
            output: "a.rs".into(),
        };
        assert!(items.extend(vec![TranscriptEntry::User("hi".into()), call("1")]).is_empty());
        assert_eq!(items.extend(vec![result("1"), result("gone"), call("2")]), [1]);
        assert_eq!(items.received, 5);
        assert_eq!(items.list.len(), 3);
        let done = |item: &Item| matches!(item, Item::Tool { result: Some((false, _)), .. });
        assert!(done(&items.list[1]) && !done(&items.list[2]));
    }

    #[test]
    fn cuts_long_output_between_characters() {
        let text = shorten("界".repeat(MAX_OUTPUT));
        assert!(text.len() < MAX_OUTPUT + 60 && text.contains("dipotong"));
        assert_eq!(shorten("a".into()), "a");
    }
}
