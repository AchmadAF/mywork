//! What several agents made of one prompt, side by side.

use std::{collections::BTreeMap, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    *,
};
use ruang_proto::{Request, SessionId, SessionInfo};

use crate::{
    hosts::{HostKey, Hosts, Wish},
    review::{ReviewView, Target},
    status,
};

pub struct CompareView {
    hosts: Entity<Hosts>,
    pub host: HostKey,
    pub group: u64,
    reviews: BTreeMap<SessionId, (Entity<ReviewView>, Subscription)>,
    /// The sessions shown, two at most, as more don't fit.
    shown: Vec<SessionId>,
    visible: bool,
    _hosts: Subscription,
}

impl EventEmitter<Wish> for CompareView {}

impl CompareView {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        group: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let changes = cx.observe_in(&hosts, window, |this, _, window, cx| {
            this.update_sessions(window, cx);
            cx.notify();
        });
        let mut this = Self {
            hosts,
            host,
            group,
            reviews: BTreeMap::new(),
            shown: Vec::new(),
            visible: false,
            _hosts: changes,
        };
        this.update_sessions(window, cx);
        this
    }

    fn sessions(&self, cx: &App) -> Vec<SessionInfo> {
        let Some(host) = self.hosts.read(cx).get(&self.host) else { return Vec::new() };
        host.sessions
            .iter()
            .filter(|info| info.agent.as_ref().is_some_and(|a| a.group == Some(self.group)))
            .cloned()
            .collect()
    }

    fn update_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sessions = self.sessions(cx);
        let exists = |id: &SessionId| sessions.iter().any(|info| info.id == *id);
        self.reviews.retain(|id, _| exists(id));
        self.shown.retain(exists);
        for info in &sessions {
            if self.reviews.contains_key(&info.id) {
                continue;
            }
            let (hosts, host) = (self.hosts.clone(), self.host.clone());
            let target = Target::Session(info.id);
            let review = cx.new(|cx| ReviewView::new(hosts, host, target, window, cx));
            let wishes = cx.subscribe(&review, |_, _, wish: &Wish, cx| cx.emit(wish.clone()));
            self.reviews.insert(info.id, (review, wishes));
            if self.shown.len() < 2 {
                self.shown.push(info.id);
            }
        }
        self.set_visible(self.visible, cx);
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.visible = visible;
        for (id, (review, _)) in &self.reviews {
            let visible = visible && self.shown.contains(id);
            review.update(cx, |review, cx| review.set_visible(visible, cx));
        }
    }

    fn toggle(&mut self, session: SessionId, cx: &mut Context<Self>) {
        if self.shown.contains(&session) {
            if self.shown.len() > 1 {
                self.shown.retain(|id| *id != session);
            }
        } else {
            if self.shown.len() >= 2 {
                self.shown.remove(0);
            }
            self.shown.push(session);
        }
        self.set_visible(self.visible, cx);
        cx.notify();
    }

    fn keep(&mut self, session: SessionId, title: &str, force: bool, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let name = title.to_owned();
        let (heading, text) = if force {
            (
                format!("Tetap pakai {title}?"),
                "Hasil agen lain belum di-commit atau digabung, dan akan hilang untuk selamanya.",
            )
        } else {
            (
                format!("Pakai hasil {title}?"),
                "Sesi lain di kelompok ini dibuang beserta worktree dan branch-nya.",
            )
        };
        cx.emit(Wish::Confirm {
            title: heading,
            text: text.to_owned(),
            button: if force { "Buang yang lain" } else { "Pakai ini" }.to_owned(),
            done: Rc::new(move |_, cx| {
                let name = name.clone();
                let _ = this.update(cx, |this, cx| {
                    let request = Request::KeepSession { session, force };
                    let answer = this.hosts.read(cx).request(&this.host, request);
                    cx.spawn(async move |this, cx| {
                        let answer = answer.await;
                        let _ = this.update(cx, |this, cx| match answer {
                            Ok(_) => {
                                cx.emit(Wish::Info(format!("{name} dipakai.")));
                                let host = this.host.clone();
                                cx.emit(Wish::OpenSession { host, session });
                            }
                            Err(_) if !force => this.keep(session, &name, true, cx),
                            Err(error) => cx.emit(Wish::Error(error)),
                        });
                    })
                    .detach();
                });
            }),
        });
    }
}

impl Render for CompareView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sessions = self.sessions(cx);
        let theme = cx.theme();
        let picker = h_flex()
            .px_3()
            .py_1()
            .gap_2()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .child("Tampilkan:")
            .children(sessions.iter().map(|info| {
                let id = info.id;
                Button::new(("pick", id))
                    .small()
                    .ghost()
                    .label(info.title.clone())
                    .selected(self.shown.contains(&id))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx)))
            }));
        let columns = self.shown.iter().filter_map(|id| {
            let info = sessions.iter().find(|info| info.id == *id)?;
            let (review, _) = self.reviews.get(id)?;
            let (id, title, host) = (info.id, info.title.clone(), self.host.clone());
            let agent = info.agent.as_ref().map(|agent| agent.agent.clone());
            let heading = h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .bg(theme.muted)
                .child(status::session_dot(info, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!("{title} · {}", agent.unwrap_or_default())),
                )
                .child(Button::new(("open", id)).small().ghost().label("Buka").on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.emit(Wish::OpenSession { host: host.clone(), session: id });
                    }),
                ))
                .child(
                    Button::new(("keep", id)).small().primary().label("Pakai ini").on_click(
                        cx.listener(move |this, _, _, cx| this.keep(id, &title, false, cx)),
                    ),
                );
            Some(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(heading)
                    .child(div().flex_1().min_h_0().child(review.clone())),
            )
        });
        v_flex()
            .size_full()
            .child(picker)
            .child(div().flex().flex_row().flex_1().min_h_0().children(columns))
    }
}
