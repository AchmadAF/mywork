//! What changed in a session's worktree or a project, with comments for the
//! agent, commits, and merging back.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::{
            Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffLineRange, DiffMode,
            DiffParseOptions, DiffSide, DiffState,
        },
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_proto::{Request, Response, SessionId, SessionInfo, SessionStatus};

use crate::hosts::{HostKey, Hosts, HostsEvent, Wish};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// What a session did since it began.
    Session(SessionId),
    /// What a project's folder has uncommitted.
    Folder(String),
}

#[derive(Clone)]
struct Comment {
    id: usize,
    range: DiffLineRange,
    /// The line commented on, as the agent may have moved it since.
    code: String,
    text: SharedString,
}

/// The message in which an agent gets its comments.
fn message(comments: &[Comment]) -> String {
    let mut text = String::from("Tolong tangani komentar review ini:\n");
    for comment in comments {
        let range = &comment.range;
        let (first, last) = (range.start().min(range.end()), range.start().max(range.end()));
        let lines = if first == last { first.to_string() } else { format!("{first}-{last}") };
        let removed = if range.side() == DiffSide::Original { " (baris lama)" } else { "" };
        text.push_str(&format!("\n- {}:{lines}{removed}", range.path()));
        if !comment.code.trim().is_empty() {
            text.push_str(&format!(" `{}`", comment.code.trim()));
        }
        text.push_str(&format!("\n  {}\n", comment.text.replace('\n', "\n  ")));
    }
    text
}

struct Draft {
    range: DiffLineRange,
    input: Entity<InputState>,
    _submit: Subscription,
}

pub struct ReviewView {
    hosts: Entity<Hosts>,
    pub host: HostKey,
    pub target: Target,
    diff: Entity<DiffState>,
    patch: String,
    loaded: bool,
    loading: bool,
    error: Option<SharedString>,
    uncommitted: usize,
    comments: Vec<Comment>,
    next_comment: usize,
    draft: Option<Draft>,
    commit: Entity<InputState>,
    busy: bool,
    visible: bool,
    _hosts: Subscription,
}

impl EventEmitter<Wish> for ReviewView {}

impl ReviewView {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let events = cx.subscribe(&hosts, |this, _, event, cx| match event {
            // An agent that finished a turn has probably changed something.
            HostsEvent::Session { host, info, before }
                if *host == this.host
                    && this.target == Target::Session(info.id)
                    && *before != Some(info.status) =>
            {
                let stopped = !matches!(info.status, SessionStatus::Working);
                if this.visible && stopped {
                    this.refresh(cx);
                } else if stopped {
                    this.loaded = false;
                }
                cx.notify();
            }
            _ => {}
        });
        Self {
            hosts,
            host,
            target,
            diff: cx.new(|cx| DiffState::new(Vec::new(), cx)),
            patch: String::new(),
            loaded: false,
            loading: false,
            error: None,
            uncommitted: 0,
            comments: Vec::new(),
            next_comment: 0,
            draft: None,
            commit: cx.new(|cx| InputState::new(window, cx).placeholder("Pesan commit")),
            busy: false,
            visible: false,
            _hosts: events,
        }
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            if visible && !self.loaded {
                self.refresh(cx);
            }
        }
    }

    fn session<'a>(&self, cx: &'a App) -> Option<&'a SessionInfo> {
        match &self.target {
            Target::Session(session) => self.hosts.read(cx).session(&self.host, *session),
            Target::Folder(_) => None,
        }
    }

    /// The folder with the changes, and the commit they are compared with.
    fn place(&self, cx: &App) -> Option<(String, Option<String>)> {
        if let Target::Folder(path) = &self.target {
            return Some((path.clone(), None));
        }
        let info = self.session(cx)?;
        let tree = info.agent.as_ref().and_then(|agent| agent.worktree.as_ref());
        Some(match tree {
            Some(tree) => (tree.path.clone(), Some(tree.base_commit.clone())),
            None => (info.cwd.clone(), None),
        })
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some((path, base)) = self.place(cx) else { return };
        if std::mem::replace(&mut self.loading, true) {
            return;
        }
        let hosts = self.hosts.read(cx);
        let status = hosts.request(&self.host, Request::GitStatus { path: path.clone() });
        let diff = hosts.request(&self.host, Request::GitDiff { path, base, file: None });
        cx.spawn(async move |this, cx| {
            let (status, diff) = (status.await, diff.await);
            // Reading a large diff takes a while, so not on the main thread.
            let parsed = match diff {
                Ok(Response::Diff(patch)) => {
                    cx.background_executor()
                        .spawn(async move {
                            let options = DiffParseOptions::new().truncated_hunks(true);
                            let files = DiffFile::parse_with(&patch, options)
                                .map_err(|error| error.to_string());
                            files.map(|files| (patch, files))
                        })
                        .await
                }
                Ok(_) => Err("unexpected answer".to_owned()),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.loaded = true;
                if let Ok(Response::GitStatus(status)) = status {
                    this.uncommitted = status.files.len();
                }
                match parsed {
                    Ok((patch, files)) => {
                        this.error = None;
                        if patch != this.patch {
                            this.patch = patch;
                            this.diff.update(cx, |diff, cx| diff.set_files(files, cx));
                        }
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_comment(
        &mut self,
        range: &DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Komentar untuk agen, lalu Enter"));
        let submit = cx.subscribe_in(&input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add_comment(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.draft = Some(Draft { range: range.clone(), input, _submit: submit });
        cx.notify();
    }

    fn add_comment(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.take() else { return };
        let text = draft.input.read(cx).value();
        if !text.trim().is_empty() {
            let position = end_of(&draft.range);
            let code = self
                .diff
                .read(cx)
                .files()
                .iter()
                .filter(|file| file.path() == draft.range.path())
                .flat_map(DiffFile::source_lines)
                .find(|(line, _)| *line == position)
                .map(|(_, text)| text.to_string())
                .unwrap_or_default();
            let id = self.next_comment;
            self.next_comment += 1;
            self.comments.push(Comment { id, range: draft.range, code, text });
        }
        cx.notify();
    }

    fn send_comments(&mut self, cx: &mut Context<Self>) {
        let Target::Session(session) = self.target else { return };
        let request = Request::SendPrompt { session, text: message(&self.comments) };
        self.run(request, cx, |this, _, cx| {
            this.comments.clear();
            cx.emit(Wish::Info("Komentar dikirim ke agen.".to_owned()));
        });
    }

    fn run(
        &mut self,
        request: Request,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Response, &mut Context<Self>) + 'static,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        let answer = self.hosts.read(cx).request(&self.host, request);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match answer {
                    Ok(response) => done(this, response, cx),
                    Err(error) => cx.emit(Wish::Error(error)),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn make_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, _)) = self.place(cx) else { return };
        let message = self.commit.read(cx).value().trim().to_owned();
        if message.is_empty() {
            self.commit.update(cx, |input, cx| input.focus(window, cx));
            cx.emit(Wish::Info("Tulis pesan commit dulu.".to_owned()));
            return;
        }
        let input = self.commit.clone();
        let handle = window.window_handle();
        self.run(Request::GitCommit { path, message }, cx, move |_, _, cx| {
            cx.emit(Wish::Info("Perubahan di-commit.".to_owned()));
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                });
            });
        });
    }

    fn merge(&mut self, cx: &mut Context<Self>) {
        let Target::Session(session) = self.target else { return };
        let Some(tree) = self
            .session(cx)
            .and_then(|info| info.agent.as_ref())
            .and_then(|agent| agent.worktree.clone())
        else {
            return;
        };
        let this = cx.weak_entity();
        cx.emit(Wish::Confirm {
            title: format!("Gabungkan {}?", tree.branch),
            text: format!("Branch ini digabung ke {}. Sesi dan worktree-nya tetap ada.", tree.base),
            button: "Gabungkan".to_owned(),
            done: Rc::new(move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.run(Request::MergeSession { session }, cx, |_, _, cx| {
                        cx.emit(Wish::Info("Branch digabung.".to_owned()));
                    });
                });
            }),
        });
    }
}

/// The line under which a comment on `range` stands.
fn end_of(range: &DiffLineRange) -> DiffLinePosition {
    let line =
        if range.side() == range.end_side() { range.start().max(range.end()) } else { range.end() };
    DiffLinePosition::new(range.path().clone(), range.end_side(), line)
}

/// Takes what a function asks of the workspace.
pub type WishDone = Rc<dyn Fn(Wish, &mut App)>;

/// Asks before a session is thrown away, and again when work would be lost.
pub fn discard(
    hosts: &Entity<Hosts>,
    host: HostKey,
    session: SessionId,
    title: &str,
    wish: WishDone,
    cx: &mut App,
) {
    let hosts = hosts.clone();
    let name = title.to_owned();
    let wished = wish.clone();
    let ask = Wish::Confirm {
        title: format!("Buang sesi {title}?"),
        text: "Agennya dihentikan, lalu worktree dan branch-nya dihapus.".to_owned(),
        button: "Buang".to_owned(),
        done: Rc::new(move |_, cx| {
            let request = Request::DiscardSession { session, force: false };
            let answer = hosts.read(cx).request(&host, request);
            let (hosts, host, wish) = (hosts.clone(), host.clone(), wish.clone());
            let name = name.clone();
            cx.spawn(async move |cx| {
                let Err(error) = answer.await else { return };
                cx.update(|cx| {
                    let report = wish.clone();
                    let force = Wish::Confirm {
                        title: format!("Tetap buang {name}?"),
                        text: format!("Ada pekerjaan yang akan hilang untuk selamanya: {error}"),
                        button: "Buang untuk selamanya".to_owned(),
                        done: Rc::new(move |_, cx| {
                            let request = Request::DiscardSession { session, force: true };
                            let answer = hosts.read(cx).request(&host, request);
                            let report = report.clone();
                            cx.spawn(async move |cx| {
                                if let Err(error) = answer.await {
                                    cx.update(|cx| report(Wish::Error(error), cx));
                                }
                            })
                            .detach();
                        }),
                    };
                    wish(force, cx);
                });
            })
            .detach();
        }),
    };
    wished(ask, cx);
}

impl Render for ReviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let worktree = self
            .session(cx)
            .and_then(|info| info.agent.as_ref())
            .and_then(|agent| agent.worktree.clone());
        let is_session = matches!(self.target, Target::Session(_));
        let theme = cx.theme();
        let state = self.diff.read(cx);
        let mode = state.mode();
        let files = state.files();
        let (added, removed) =
            files.iter().fold((0, 0), |(a, r), file| (a + file.additions(), r + file.deletions()));
        let count = files.len();

        let split = mode == DiffMode::Split;
        let header = h_flex()
            .px_3()
            .py_1()
            .gap_3()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .child(format!("{count} file"))
            .child(div().text_color(theme.green).child(format!("+{added}")))
            .child(div().text_color(theme.red).child(format!("−{removed}")))
            .when_some(worktree.as_ref(), |this, tree| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(format!("{} → {}", tree.branch, tree.base)),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("split")
                    .ghost()
                    .small()
                    .label("Berdampingan")
                    .selected(split)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mode = if split { DiffMode::Unified } else { DiffMode::Split };
                        this.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
                        cx.notify();
                    })),
            )
            .child(
                Button::new("refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .tooltip("Muat ulang")
                    .loading(self.loading)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );

        let content = if let Some(error) = &self.error {
            div().p_4().text_sm().text_color(theme.danger).child(error.clone()).into_any_element()
        } else if count == 0 {
            let text = if self.loaded { "Belum ada perubahan." } else { "Memuat…" };
            div().p_4().text_sm().text_color(theme.muted_foreground).child(text).into_any_element()
        } else {
            let mut annotations: Vec<DiffAnnotation> = self
                .comments
                .iter()
                .map(|comment| {
                    DiffAnnotation::line(("comment", comment.id), end_of(&comment.range))
                })
                .collect();
            if let Some(draft) = &self.draft {
                annotations.push(DiffAnnotation::line("draft", end_of(&draft.range)));
            }
            let comments = self.comments.clone();
            let draft = self.draft.as_ref().map(|draft| draft.input.clone());
            let this = cx.weak_entity();
            let diff = Diff::new(&self.diff).annotations(annotations).render_annotation(
                move |annotation, _, cx| {
                    let theme = cx.theme();
                    let card = h_flex()
                        .m_2()
                        .p_2()
                        .gap_2()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .text_sm();
                    let comment = comments.iter().find(|comment| {
                        *annotation.id() == ElementId::from(("comment", comment.id))
                    });
                    if let Some(comment) = comment {
                        let (this, id) = (this.clone(), comment.id);
                        return card
                            .child(div().flex_1().min_w_0().child(comment.text.clone()))
                            .child(
                                Button::new(("remove", id))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.comments.retain(|comment| comment.id != id);
                                            cx.notify();
                                        });
                                    }),
                            );
                    }
                    let Some(input) = &draft else { return card };
                    let (add, cancel) = (this.clone(), this.clone());
                    card.child(div().flex_1().min_w_0().child(Input::new(input).small()))
                        .child(Button::new("add").small().primary().label("Tambah").on_click(
                            move |_, _, cx| {
                                let _ = add.update(cx, |this, cx| this.add_comment(cx));
                            },
                        ))
                        .child(Button::new("cancel").small().ghost().label("Batal").on_click(
                            move |_, _, cx| {
                                let _ = cancel.update(cx, |this, cx| {
                                    this.draft = None;
                                    cx.notify();
                                });
                            },
                        ))
                },
            );
            let diff = if is_session {
                let this = cx.weak_entity();
                diff.on_add_annotation(move |range, window, cx| {
                    let _ = this.update(cx, |this, cx| this.start_comment(range, window, cx));
                })
            } else {
                diff
            };
            diff.into_any_element()
        };

        let commits = self.uncommitted > 0;
        let footer = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(theme.border)
            .child(div().flex_1().min_w_0().child(Input::new(&self.commit).small()))
            .child(
                Button::new("commit")
                    .small()
                    .label(format!("Commit {} file", self.uncommitted))
                    .disabled(!commits || self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.make_commit(window, cx))),
            )
            .when(!self.comments.is_empty(), |this| {
                this.child(
                    Button::new("comments")
                        .small()
                        .primary()
                        .label(format!("Kirim {} komentar ke agen", self.comments.len()))
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.send_comments(cx))),
                )
            })
            .when_some(worktree, |this, tree| {
                this.child(
                    Button::new("merge")
                        .small()
                        .label(format!("Gabung ke {}", tree.base))
                        .disabled(commits || self.busy || count == 0)
                        .tooltip(if commits {
                            "Commit dulu perubahannya"
                        } else {
                            "Gabungkan branch sesi ini"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.merge(cx))),
                )
            });

        v_flex()
            .size_full()
            .bg(theme.background)
            .child(header)
            .child(div().flex_1().min_h_0().child(content))
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn tells_the_agent_where_each_comment_is() {
        let comment = |range, code: &str, text: &str| Comment {
            id: 0,
            range,
            code: code.into(),
            text: text.to_owned().into(),
        };
        let text = message(&[
            comment(
                DiffLineRange::new("src/a.rs", DiffSide::Modified, 7, 5),
                "  let a = 1;",
                "Kenapa?",
            ),
            comment(DiffLineRange::new("b.rs", DiffSide::Original, 3, 3), "", "Kembalikan"),
        ]);
        assert!(text.contains("- src/a.rs:5-7 `let a = 1;`\n  Kenapa?\n"), "{text}");
        assert!(text.contains("- b.rs:3 (baris lama)\n  Kembalikan\n"), "{text}");
    }
}
