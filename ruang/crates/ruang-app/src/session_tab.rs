//! An agent's session: its terminal, its conversation, and its changes.

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_proto::{Request, SessionId, SessionInfo, SessionStatus};

use crate::{
    chat::ChatView,
    hosts::{HostKey, Hosts, Wish},
    review::{self, ReviewView, Target},
    status,
    terminal::TerminalView,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Terminal,
    Chat,
    Review,
}

pub struct SessionTab {
    hosts: Entity<Hosts>,
    pub host: HostKey,
    pub session: SessionId,
    pub mode: Mode,
    pub terminal: Entity<TerminalView>,
    chat: Option<Entity<ChatView>>,
    review: Option<Entity<ReviewView>>,
    visible: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Wish> for SessionTab {}

/// Passes a child's wishes on to the workspace.
fn forward<T, C>(child: &Entity<C>, cx: &mut Context<T>) -> Subscription
where
    T: EventEmitter<Wish>,
    C: EventEmitter<Wish> + 'static,
{
    cx.subscribe(child, |_, _, wish: &Wish, cx| cx.emit(wish.clone()))
}

impl SessionTab {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        session: SessionId,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        let terminal =
            cx.new(|cx| TerminalView::new(hosts.clone(), host.clone(), session, font_size, cx));
        let subscriptions =
            vec![forward(&terminal, cx), cx.observe(&hosts, |_, _, cx| cx.notify())];
        Self {
            hosts,
            host,
            session,
            mode: Mode::Terminal,
            terminal,
            chat: None,
            review: None,
            visible: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn info<'a>(&self, cx: &'a App) -> Option<&'a SessionInfo> {
        self.hosts.read(cx).session(&self.host, self.session)
    }

    /// Only what is on screen takes output or asks for news.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.visible = visible;
        if !visible || self.mode != Mode::Terminal {
            self.terminal.update(cx, |terminal, cx| terminal.hide(cx));
        }
        if let Some(chat) = &self.chat {
            let visible = visible && self.mode == Mode::Chat;
            chat.update(cx, |chat, cx| chat.set_visible(visible, cx));
        }
        if let Some(review) = &self.review {
            let visible = visible && self.mode == Mode::Review;
            review.update(cx, |review, cx| review.set_visible(visible, cx));
        }
    }

    pub fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        let (hosts, host, session) = (self.hosts.clone(), self.host.clone(), self.session);
        match mode {
            Mode::Chat if self.chat.is_none() => {
                let chat = cx.new(|cx| ChatView::new(hosts, host, session, window, cx));
                self._subscriptions.push(forward(&chat, cx));
                self.chat = Some(chat);
            }
            Mode::Review if self.review.is_none() => {
                let target = Target::Session(session);
                let review = cx.new(|cx| ReviewView::new(hosts, host, target, window, cx));
                self._subscriptions.push(forward(&review, cx));
                self.review = Some(review);
            }
            _ => {}
        }
        self.set_visible(self.visible, cx);
        self.focus(window, cx);
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Terminal => cx.focus_view(&self.terminal, window),
            Mode::Chat => {
                if let Some(chat) = &self.chat {
                    cx.focus_view(chat, window);
                }
            }
            Mode::Review => {}
        }
    }
}

impl Render for SessionTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(info) = self.info(cx).cloned() else {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Menunggu host terhubung…")
                .into_any_element();
        };
        let agent = info.agent.clone();
        let mode = self.mode;
        let button = |id: &'static str, label: &'static str, to: Mode| {
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .selected(mode == to)
                .on_click(cx.listener(move |this, _, window, cx| this.set_mode(to, window, cx)))
        };
        let ended = matches!(info.status, SessionStatus::Exited(_));
        let (hosts, host, session) = (self.hosts.clone(), self.host.clone(), self.session);
        let theme = cx.theme();
        let details = agent.as_ref().map(|agent| {
            let place = match &agent.worktree {
                Some(tree) => tree.branch.clone(),
                None => "di folder proyek".to_owned(),
            };
            format!("{} · {place} · {}", agent.agent, status::permission_text(agent.permission))
        });
        let group = agent.as_ref().and_then(|agent| agent.group);
        let header = h_flex()
            .px_3()
            .py_1()
            .gap_2()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .child(status::session_dot(&info, cx))
            .child(div().flex_none().child(status::session_text(info.status)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(details.unwrap_or_default()),
            )
            .child(button("terminal-mode", "Terminal", Mode::Terminal))
            .when(agent.as_ref().is_some_and(|agent| agent.chat), |this| {
                this.child(button("chat-mode", "Chat", Mode::Chat))
            })
            .child(button("review-mode", "Perubahan", Mode::Review))
            .when_some(group, |this, group| {
                let host = self.host.clone();
                this.child(Button::new("compare").small().ghost().label("Bandingkan").on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.emit(Wish::Compare { host: host.clone(), group });
                    }),
                ))
            })
            .when(ended, |this| {
                let (hosts, host) = (hosts.clone(), host.clone());
                this.child(Button::new("restart").small().primary().label("Lanjutkan").on_click(
                    move |_, _, cx| {
                        hosts.read(cx).send(&host, Request::Restart { session });
                    },
                ))
            })
            .child(
                Button::new("discard")
                    .small()
                    .ghost()
                    .label("Buang")
                    .tooltip("Buang sesi ini beserta branch-nya")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let title = this.info(cx).map(|info| info.title.clone());
                        let me = cx.weak_entity();
                        let wish = std::rc::Rc::new(move |wish: Wish, cx: &mut App| {
                            let _ = me.update(cx, |_, cx| cx.emit(wish));
                        });
                        let title = title.unwrap_or_default();
                        // After this, as it reads this view again.
                        let (hosts, host) = (hosts.clone(), host.clone());
                        cx.defer(move |cx| {
                            review::discard(&hosts, host, session, &title, wish, cx);
                        });
                    })),
            );
        let content = match (self.mode, &self.chat, &self.review) {
            (Mode::Chat, Some(chat), _) => chat.clone().into_any_element(),
            (Mode::Review, _, Some(review)) => review.clone().into_any_element(),
            _ => self.terminal.clone().into_any_element(),
        };
        v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }
}
