//! The form that starts agents on a prompt.

use std::collections::BTreeMap;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState, Textarea, TextareaState},
        radio::RadioGroup,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_client::HostSpec;
use ruang_client::HostSpec;
use ruang_proto::{AgentInfo, PermissionMode, Request, Response, SessionInfo, StartAgents};

use crate::{
    hosts::{HostKey, Hosts},
    paths, status,
};

const MODES: [PermissionMode; 3] =
    [PermissionMode::Ask, PermissionMode::AcceptEdits, PermissionMode::Bypass];

pub enum NewAgentEvent {
    Started(Vec<SessionInfo>),
    Cancelled,
}

pub struct NewAgent {
    hosts: Entity<Hosts>,
    host: HostKey,
    project: String,
    /// How many of each agent to start.
    chosen: BTreeMap<String, usize>,
    prompt: Entity<TextareaState>,
    branch: Entity<InputState>,
    worktree: bool,
    permission: PermissionMode,
    max_local: usize,
    starting: bool,
    error: Option<SharedString>,
    _hosts: Subscription,
}

impl EventEmitter<NewAgentEvent> for NewAgent {}

impl Focusable for NewAgent {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.prompt.focus_handle(cx)
    }
}

/// A branch name that tells what the prompt was about.
fn branch_for(prompt: &str) -> String {
    let words: Vec<String> = prompt
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(5)
        .map(|word| word.to_lowercase())
        .collect();
    let name: String = words.join("-").chars().take(40).collect();
    let name = name.trim_matches('-');
    if name.is_empty() { "ruang/tugas".to_owned() } else { format!("ruang/{name}") }
}

/// A name no branch has yet.
fn unused(name: String, taken: &[String]) -> String {
    // Several agents get their own names after it, so those count too.
    let is_taken = |name: &str| {
        taken.iter().any(|branch| {
            branch == name || branch.strip_prefix(name).is_some_and(|rest| rest.starts_with('-'))
        })
    };
    if !is_taken(&name) {
        return name;
    }
    (2..).map(|n| format!("{name}-{n}")).find(|name| !is_taken(name)).unwrap_or(name)
}

impl NewAgent {
    pub fn new(
        hosts: Entity<Hosts>,
        host: HostKey,
        project: String,
        max_local: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let first = hosts
            .read(cx)
            .get(&host)
            .and_then(|host| host.agents.iter().find(|agent| agent.installed))
            .map(|agent| (agent.id.clone(), 1));
        let changes = cx.observe(&hosts, |_, _, cx| cx.notify());
        Self {
            hosts,
            host,
            project,
            chosen: first.into_iter().collect(),
            prompt: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(4, 12)
                    .placeholder("Apa yang harus dikerjakan? Boleh kosong.")
            }),
            branch: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Nama branch (kosong: dari isi tugas)")
            }),
            worktree: true,
            permission: PermissionMode::Ask,
            max_local,
            starting: false,
            error: None,
            _hosts: changes,
        }
    }

    fn agents<'a>(&self, cx: &'a App) -> &'a [AgentInfo] {
        self.hosts.read(cx).get(&self.host).map_or(&[], |host| &host.agents)
    }

    fn count(&self) -> usize {
        self.chosen.values().sum()
    }

    /// The modes that every chosen agent knows.
    fn modes(&self, cx: &App) -> Vec<PermissionMode> {
        let agents = self.agents(cx);
        MODES
            .into_iter()
            .filter(|mode| {
                *mode == PermissionMode::Ask
                    || self.chosen.keys().all(|id| {
                        agents
                            .iter()
                            .any(|agent| agent.id == *id && agent.permissions.contains(mode))
                    })
            })
            .collect()
    }

    /// Whether starting them would be too much for this laptop.
    fn too_many(&self, cx: &App) -> Option<String> {
        let hosts = self.hosts.read(cx);
        let host = hosts.get(&self.host)?;
        if matches!(host.spec, HostSpec::Ssh { .. }) {
            return None;
        }
        let running = hosts.local_agents();
        (running + self.count() > self.max_local).then(|| {
            format!(
                "Laptop ini dibatasi {} agen sekaligus, dan {running} sedang berjalan. \
                 Hentikan satu, pakai host SSH, atau ubah max_local_agents di config.json.",
                self.max_local
            )
        })
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.starting || self.count() == 0 {
            return;
        }
        if let Some(reason) = self.too_many(cx) {
            self.error = Some(reason.into());
            cx.notify();
            return;
        }
        let prompt = self.prompt.read(cx).value().trim().to_owned();
        let branch = self.branch.read(cx).value().trim().to_owned();
        let agents = self
            .chosen
            .iter()
            .flat_map(|(id, count)| std::iter::repeat_n(id.clone(), *count))
            .collect();
        let permission = if self.modes(cx).contains(&self.permission) {
            self.permission
        } else {
            PermissionMode::Ask
        };
        let mut start = StartAgents {
            agents,
            project: self.project.clone(),
            prompt,
            branch: None,
            permission,
            cols: 120,
            rows: 32,
        };
        let hosts = self.hosts.read(cx);
        let branches =
            hosts.request(&self.host, Request::GitBranches { path: self.project.clone() });
        let worktree = self.worktree;
        self.starting = true;
        self.error = None;
        cx.spawn(async move |this, cx| {
            if worktree {
                let taken = match branches.await {
                    Ok(Response::Branches(taken)) => taken,
                    _ => Vec::new(),
                };
                start.branch = Some(if branch.is_empty() {
                    unused(branch_for(&start.prompt), &taken)
                } else {
                    branch
                });
            }
            let Ok(answer) = this.update(cx, |this, cx| {
                this.hosts.read(cx).request(&this.host, Request::StartAgents(start))
            }) else {
                return;
            };
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.starting = false;
                match answer {
                    Ok(Response::Sessions(sessions)) => {
                        cx.emit(NewAgentEvent::Started(sessions));
                    }
                    Ok(_) => {}
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn change(&mut self, id: &str, by: isize, cx: &mut Context<Self>) {
        let count = self.chosen.get(id).copied().unwrap_or(0).saturating_add_signed(by).min(4);
        if count == 0 {
            self.chosen.remove(id);
        } else {
            self.chosen.insert(id.to_owned(), count);
        }
        self.error = None;
        cx.notify();
    }
}

impl Render for NewAgent {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agents = self.agents(cx).to_vec();
        let modes = self.modes(cx);
        let place = self.hosts.read(cx).get(&self.host).map(|host| host.spec.clone());
        let none = !agents.is_empty() && !agents.iter().any(|agent| agent.installed);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let label =
            |text: &'static str| div().text_sm().font_weight(FontWeight::MEDIUM).child(text);
        let rows = agents.iter().map(|agent| {
            let count = self.chosen.get(&agent.id).copied().unwrap_or(0);
            let id = agent.id.clone();
            let (less, more) = (id.clone(), id.clone());
            h_flex()
                .gap_2()
                .h(px(28.))
                .child(
                    Checkbox::new(SharedString::from(format!("agent-{id}")))
                        .label(agent.name.clone())
                        .checked(count > 0)
                        .disabled(!agent.installed)
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            let by = if *checked { 1 } else { -4 };
                            this.change(&id, by, cx);
                        })),
                )
                .child(div().flex_1())
                .when(!agent.installed, |this| {
                    this.child(
                        div().text_xs().text_color(muted).child("belum terpasang di host ini"),
                    )
                })
                .when(count > 0, |this| {
                    this.child(
                        Button::new(SharedString::from(format!("less-{less}")))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Minus)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.change(&less, -1, cx)),
                            ),
                    )
                    .child(div().text_sm().child(count.to_string()))
                    .child(
                        Button::new(SharedString::from(format!("more-{more}")))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(move |this, _, _, cx| this.change(&more, 1, cx))),
                    )
                })
        });
        let selected = modes.iter().position(|mode| *mode == self.permission).unwrap_or(0);
        let bypass = modes.get(selected) == Some(&PermissionMode::Bypass);
        let options = modes.clone();
        let count = self.count();
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("{} · {}", paths::name(&self.project), place.as_ref().map(HostSpec::label).unwrap_or_default())),
            )
            .child(Textarea::new(&self.prompt))
            .child(label("Agen"))
            .when(agents.is_empty(), |this| {
                this.child(div().text_sm().text_color(muted).child("Mencari agen di host ini…"))
            })
            .when(none, |this| {
                // The usual reason: they are in WSL, which sees the same drives.
                let hint = if place == Some(HostSpec::Local) {
                    "Belum ada agen di Windows. Kalau agennya ada di WSL, tambahkan WSL-nya \
                     lewat \"Tambah host\", lalu pilih proyek yang sama di sana."
                } else {
                    "Belum ada agen yang terpasang di host ini."
                };
                this.child(div().text_sm().text_color(theme.warning).child(hint))
            })
            .child(v_flex().children(rows))
            .child(
                Checkbox::new("worktree")
                    .label("Kerja di branch dan worktree sendiri")
                    .checked(self.worktree)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.worktree = *checked;
                        cx.notify();
                    })),
            )
            .when(self.worktree, |this| this.child(Input::new(&self.branch).small()))
            .when(!self.worktree && count > 1, |this| {
                this.child(div().text_sm().text_color(theme.warning).child(
                    "Beberapa agen di satu folder akan saling menimpa pekerjaan.",
                ))
            })
            .child(label("Izin"))
            .child(
                RadioGroup::vertical("permission")
                    .children(modes.iter().map(|mode| status::permission_text(*mode)))
                    .selected_index(Some(selected))
                    .on_click(cx.listener(move |this, index: &usize, _, cx| {
                        this.permission = options.get(*index).copied().unwrap_or_default();
                        cx.notify();
                    })),
            )
            .when(bypass, |this| {
                this.child(div().text_sm().text_color(theme.warning).child(
                    "Agen bisa menjalankan perintah apa pun tanpa bertanya, juga di luar worktree-nya.",
                ))
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(theme.danger).child(error))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Batal").on_click(
                        cx.listener(|_, _, _, cx| cx.emit(NewAgentEvent::Cancelled)),
                    ))
                    .child(
                        Button::new("start")
                            .primary()
                            .label(if count > 1 {
                                format!("Mulai {count} agen")
                            } else {
                                "Mulai".to_owned()
                            })
                            .loading(self.starting)
                            .disabled(count == 0 || self.starting)
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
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
    fn names_branches_after_the_prompt() {
        assert_eq!(
            branch_for("Perbaiki bug login, lalu tes!"),
            "ruang/perbaiki-bug-login-lalu-tes"
        );
        assert_eq!(branch_for("  "), "ruang/tugas");
        assert!(branch_for(&"a".repeat(100)).len() <= 46);
    }

    #[test]
    fn avoids_branches_that_exist() {
        let taken = ["ruang/a".to_owned(), "ruang/b-claude".to_owned()];
        assert_eq!(unused("ruang/a".into(), &taken), "ruang/a-2");
        assert_eq!(unused("ruang/b".into(), &taken), "ruang/b-2");
        assert_eq!(unused("ruang/c".into(), &taken), "ruang/c");
    }
}
