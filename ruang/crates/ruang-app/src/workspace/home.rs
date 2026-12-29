//! The start page: what to do next, what runs, and the projects last used.

use std::{
    collections::{HashMap, hash_map::Entry},
    time::SystemTime,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::ContextMenuExt as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_client::HostSpec;
use ruang_proto::SessionInfo;

use super::{Front, Slot, Workspace, side::Listed};
use crate::{
    hosts::{self, HostKey},
    paths,
    pill::{Act, act},
    status,
};

const CARDS: usize = 12;

impl Workspace {
    /// The projects of all hosts, the last used first.
    pub(super) fn all_projects(&self, cx: &App) -> Vec<Listed> {
        let hosts = self.hosts.read(cx);
        let mut all: Vec<Listed> =
            hosts.list.iter().flat_map(|host| self.projects_on(&host.key)).collect();
        all.sort_by_key(|listed| std::cmp::Reverse((listed.pinned, listed.used)));
        all
    }

    /// Those projects without the ones that are there twice, as Windows and WSL
    /// share the drives. Of two, the one where agents can work is kept.
    fn distinct_projects(&self, cx: &App) -> Vec<Listed> {
        let hosts = self.hosts.read(cx);
        let mut places: HashMap<String, usize> = HashMap::new();
        let mut distinct: Vec<Listed> = Vec::new();
        for listed in self.all_projects(cx) {
            let state = hosts.get(&listed.project.host);
            if state.is_none_or(|host| matches!(host.spec, HostSpec::Ssh { .. })) {
                distinct.push(listed);
                continue;
            }
            let has_agents = state.is_some_and(|host| host.agents.iter().any(|a| a.installed));
            let is_active = self.config.active_project.as_ref() == Some(&listed.project);
            match places.entry(paths::on_this_device(&listed.project.path)) {
                Entry::Vacant(place) => {
                    place.insert(distinct.len());
                    distinct.push(listed);
                }
                Entry::Occupied(place) => {
                    let known = &mut distinct[*place.get()];
                    let keeps =
                        known.pinned || self.config.active_project.as_ref() == Some(&known.project);
                    if is_active || (has_agents && !keeps) {
                        *known = listed;
                    }
                }
            }
        }
        distinct
    }

    pub(super) fn host_label(&self, host: &str, cx: &App) -> String {
        self.hosts.read(cx).get(host).map(|host| host.spec.label()).unwrap_or_default()
    }

    fn action_card(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        keys: &'static str,
        act: Act,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let hover = theme.list_hover;
        h_flex()
            .id(id)
            .flex_1()
            .min_w(px(170.))
            .h(px(56.))
            .px_3()
            .gap_3()
            .rounded(px(12.))
            .bg(theme.muted)
            .border_1()
            .border_color(theme.border)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(Icon::new(icon).text_color(theme.link))
            .child(
                v_flex()
                    .min_w_0()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(keys)),
            )
            .on_click(move |_, window, cx| act(window, cx))
    }

    fn session_card(
        &self,
        host: &HostKey,
        info: &SessionInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let hover = theme.list_hover;
        let project = info.agent.as_ref().map_or("", |agent| paths::name(&agent.project));
        let (host, session) = (host.clone(), info.id);
        h_flex()
            .id(SharedString::from(format!("running-{host}-{session}")))
            .h(px(36.))
            .px_3()
            .gap_3()
            .rounded(px(10.))
            .text_sm()
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(status::session_dot(info, cx))
            .child(div().flex_1().min_w_0().truncate().child(info.title.clone()))
            .child(div().text_color(theme.muted_foreground).child(project.to_owned()))
            .child(
                div()
                    .text_color(status::session_color(info.status, cx))
                    .child(status::session_text(info.status)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_session(host.clone(), session, window, cx);
            }))
    }

    fn project_card(
        &self,
        listed: &Listed,
        now: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let project = listed.project.clone();
        let active = self.config.active_project.as_ref() == Some(&project);
        let host = self.host_label(&project.host, cx);
        let this = cx.weak_entity();
        let (clicked, pinned) = (project.clone(), listed.pinned);
        let theme = cx.theme();
        let hover = theme.list_hover;
        let when = (listed.used > 0).then(|| status::ago(now.saturating_sub(listed.used)));
        let details = [listed.branch.clone(), when].into_iter().flatten().collect::<Vec<_>>();
        v_flex()
            .id(SharedString::from(format!("card-{}-{}", project.host, project.path)))
            .w(px(232.))
            .p_3()
            .gap_1()
            .rounded(px(12.))
            .bg(if active { theme.list_active } else { theme.muted })
            .border_1()
            .border_color(if active { theme.list_active_border } else { theme.border })
            .cursor_pointer()
            .when(!active, |this| this.hover(move |this| this.bg(hover)))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(if pinned { IconName::StarFill } else { IconName::Folder })
                            .small()
                            .text_color(theme.link),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(paths::name(&project.path).to_owned()),
                    ),
            )
            .child(
                v_flex()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(div().truncate().child(format!("{host} · {}", project.path)))
                    .child(div().truncate().child(details.join(" · "))),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_project(Some(clicked.clone()), cx);
                this.sync(window, cx);
            }))
            .context_menu(move |menu, _, _| Self::project_menu(&this, menu, &project, pinned))
    }

    /// What can be done in the project that is chosen.
    fn project_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, icon: IconName, label: &'static str, act: Act| {
            Button::new(id).small().icon(icon).label(label).on_click(move |_, window, cx| {
                act(window, cx);
            })
        };
        h_flex()
            .gap_2()
            .child(button(
                "home-files",
                IconName::FolderOpen,
                "File",
                act(cx, |this: &mut Self, window, cx| {
                    this.show_side(true);
                    this.toggled(window, cx);
                    cx.focus_view(&this.explorer.clone(), window);
                }),
            ))
            .child(button(
                "home-changes",
                IconName::Replace,
                "Perubahan",
                act(cx, |this: &mut Self, window, cx| {
                    if let Some(project) = this.config.active_project.clone() {
                        this.open_review(&project, window, cx);
                    }
                }),
            ))
    }

    pub(super) fn render_home(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hosts = self.hosts.read(cx);
        let agents: Vec<(HostKey, SessionInfo)> = hosts
            .list
            .iter()
            .flat_map(|host| host.sessions.iter().map(|info| (host.key.clone(), info.clone())))
            .filter(|(_, info)| info.agent.is_some() && info.status.is_running())
            .collect();
        // Those not in use yet, as each has projects and agents of its own.
        let wsl: Vec<HostSpec> = self
            .wsl
            .iter()
            .map(|distribution| HostSpec::Wsl { distribution: distribution.clone() })
            .filter(|spec| hosts.get(&hosts::key(spec)).is_none())
            .collect();
        let notes: Vec<String> = hosts
            .list
            .iter()
            .filter_map(|host| {
                let note = match host.info() {
                    Some(_) => self.project_note(&host.key, cx)?.to_owned(),
                    None => status::host_text(&host.status),
                };
                Some(format!("{}: {note}", host.spec.label()))
            })
            .collect();
        let projects = self.distinct_projects(cx);
        let more = projects.len().saturating_sub(CARDS);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let cards: Vec<AnyElement> = projects
            .iter()
            .take(CARDS)
            .map(|listed| self.project_card(listed, now, cx).into_any_element())
            .collect();
        let sessions: Vec<AnyElement> = agents
            .iter()
            .map(|(host, info)| self.session_card(host, info, cx).into_any_element())
            .collect();
        let actions = h_flex()
            .flex_wrap()
            .gap_2()
            .child(self.action_card(
                "home-agent",
                IconName::Bot,
                "Agen baru",
                "Ctrl+Shift+N",
                act(cx, Self::new_agent),
                cx,
            ))
            .child(self.action_card(
                "home-terminal",
                IconName::SquareTerminal,
                "Terminal baru",
                "Ctrl+Shift+T",
                act(cx, |this: &mut Self, window, cx| {
                    let (host, folder) = this.current_place(cx);
                    this.new_terminal(host, folder, window, cx);
                }),
                cx,
            ))
            .child(self.action_card(
                "home-browser",
                IconName::Globe,
                "Browser",
                "Ctrl+Shift+B",
                act(cx, |this: &mut Self, window, cx| {
                    this.reveal(Front::Browser);
                    this.go_to(Slot::Browser, window, cx);
                }),
                cx,
            ))
            .child(self.action_card(
                "home-search",
                IconName::Search,
                "Cari",
                "Ctrl+Shift+P",
                act(cx, Self::show_palette),
                cx,
            ));
        let chosen = self.config.active_project.clone();
        let project_actions = chosen.is_some().then(|| self.project_actions(cx).into_any_element());
        let theme = cx.theme();
        let heading = |text: String| {
            div().text_sm().text_color(theme.muted_foreground).child(text).into_any_element()
        };
        let title = match &chosen {
            Some(project) => paths::name(&project.path).to_owned(),
            None => "Pilih proyek".to_owned(),
        };
        let place = chosen
            .as_ref()
            .map(|project| format!("{} · {}", self.host_label(&project.host, cx), project.path));
        let empty = (cards.is_empty() && notes.is_empty()).then(|| {
            heading(
                "Belum ada proyek yang ditemukan. Tambah folder lewat tombol + di samping nama \
                 host."
                    .to_owned(),
            )
        });
        let notes: Vec<AnyElement> = notes.into_iter().map(heading).collect();
        div().id("home").size_full().overflow_y_scroll().child(
            v_flex()
                .w_full()
                .max_w(px(1020.))
                .mx_auto()
                .p_6()
                .gap_6()
                .child(
                    h_flex()
                        .gap_4()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_2xl()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(title),
                                )
                                .when_some(place, |this, place| {
                                    this.child(
                                        div()
                                            .text_sm()
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(place),
                                    )
                                }),
                        )
                        .children(project_actions),
                )
                .child(actions)
                .when(!sessions.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .gap_2()
                            .child(heading("Agen yang berjalan".to_owned()))
                            .children(sessions),
                    )
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(heading("Proyek terakhir dipakai".to_owned()))
                        .children(empty)
                        .children(notes)
                        .child(h_flex().flex_wrap().items_start().gap_2().children(cards))
                        .when(more > 0, |this| {
                            this.child(
                                h_flex().child(
                                    Button::new("home-more")
                                        .ghost()
                                        .small()
                                        .label(format!("Cari di {more} proyek lainnya"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.show_palette(window, cx);
                                        })),
                                ),
                            )
                        }),
                )
                .when(!wsl.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .gap_2()
                            .child(heading("WSL di laptop ini yang belum dipakai".to_owned()))
                            .child(h_flex().flex_wrap().gap_2().children(wsl.into_iter().map(
                                |spec| {
                                    Button::new(SharedString::from(format!("add-{}", spec.label())))
                                        .small()
                                        .icon(IconName::Plus)
                                        .label(spec.label())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.add_host(spec.clone(), cx);
                                        }))
                                },
                            ))),
                    )
                }),
        )
    }
}
