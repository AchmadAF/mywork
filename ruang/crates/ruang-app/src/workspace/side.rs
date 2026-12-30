//! The list of hosts, projects, and what runs in them.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_client::{HostSpec, REMOTE_RUANGD};
use ruang_proto::{Request, Response, SessionId, SessionInfo};

use super::{Workspace, ssh_host};
use crate::{
    config::{Found, Project},
    dialogs,
    hosts::{HostKey, Wish},
    paths, review, status,
};

/// How many of the projects found are listed at first, and how many when
/// other hosts need room below.
const SHORT: usize = 8;
const SHORTER: usize = 4;

type MenuAct = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// A menu item that does something to the workspace.
fn item(
    this: &WeakEntity<Workspace>,
    label: impl Into<SharedString>,
    act: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> PopupMenuItem {
    let (this, act): (_, MenuAct) = (this.clone(), Rc::new(act));
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let (this, act) = (this.clone(), act.clone());
        // After the menu is closed, so that a dialog keeps the focus.
        window.defer(cx, move |window, cx| {
            let _ = this.update(cx, |this, cx| act(this, window, cx));
        });
    })
}

/// A project in the list, with the branch it was last seen on.
pub(super) struct Listed {
    pub project: Project,
    pub branch: Option<String>,
    /// When it was last worked on, or 0 when only the user knows of it.
    pub used: u64,
    pub pinned: bool,
}

impl Workspace {
    /// Has a host look for its projects.
    pub(super) fn find_projects(&mut self, host: &HostKey, cx: &mut Context<Self>) {
        // An older daemon doesn't know how.
        if !self.hosts.read(cx).is_current(host) || !self.scanning.insert(host.clone()) {
            return;
        }
        let answer = self.hosts.read(cx).request(host, Request::FindProjects);
        let host = host.clone();
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.scanning.remove(&host);
                if let Ok(Response::Projects(found)) = answer {
                    this.config.found.retain(|found| found.host != host.as_ref());
                    let found =
                        found.into_iter().map(|project| Found { host: host.to_string(), project });
                    this.config.found.extend(found);
                    this.save_soon(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Why the projects of a host are not all there yet, if they aren't.
    pub(super) fn project_note(&self, host: &HostKey, cx: &App) -> Option<&'static str> {
        if self.scanning.contains(host) {
            return Some("Mencari proyek…");
        }
        let hosts = self.hosts.read(cx);
        let known = self.config.found.iter().any(|found| found.host == host.as_ref());
        // An older daemon goes on until what it runs has ended.
        (hosts.is_connected(host) && !hosts.is_current(host) && !known).then_some(
            "ruangd lama masih memegang terminal di sini. Tutup terminalnya, lalu pilih \
             \"Sambung ulang\" di menu host supaya proyeknya dicari.",
        )
    }

    /// The projects of a host: those pinned first, then those found.
    pub(super) fn projects_on(&self, host: &str) -> Vec<Listed> {
        let config = &self.config;
        let is = |project: &Project, path: &str| {
            project.host == host && paths::same(&project.path, path)
        };
        let found = || config.found.iter().filter(|found| found.host == host);
        let pinned = config.projects.iter().filter(|project| project.host == host).map(|project| {
            let known = found().find(|found| paths::same(&found.project.path, &project.path));
            Listed {
                project: project.clone(),
                branch: known.and_then(|found| found.project.branch.clone()),
                used: known.map_or(0, |found| found.project.used),
                pinned: true,
            }
        });
        let others = found()
            .map(|found| &found.project)
            .filter(|found| !config.projects.iter().any(|project| is(project, &found.path)))
            .filter(|found| !config.hidden.iter().any(|project| is(project, &found.path)))
            .map(|found| Listed {
                project: Project { host: host.to_owned(), path: found.path.clone() },
                branch: found.branch.clone(),
                used: found.used,
                pinned: false,
            });
        pinned.chain(others).collect()
    }

    pub(super) fn add_host(&mut self, spec: HostSpec, cx: &mut Context<Self>) {
        self.hosts.update(cx, |hosts, cx| hosts.add(spec, cx));
        self.save_soon(cx);
        cx.notify();
    }

    fn ask_ssh_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        dialogs::prompt(
            "Host SSH".to_owned(),
            Some(
                "Contoh: saya@192.168.1.10. Login harus memakai kunci, dan host harus sudah \
                 pernah dihubungi sekali dengan ssh dari terminal."
                    .to_owned(),
            ),
            String::new(),
            Rc::new(move |text, window, cx| match ssh_host(&text) {
                Ok(spec) => drop(this.update(cx, |this, cx| this.add_host(spec, cx))),
                Err(error) => window.push_notification(Notification::error(error), cx),
            }),
            window,
            cx,
        );
    }

    /// Asks for a folder: with the system's own dialog for this device, and
    /// as text for others.
    fn ask_project(&mut self, host: HostKey, window: &mut Window, cx: &mut Context<Self>) {
        let hosts = self.hosts.read(cx);
        let Some(state) = hosts.get(&host) else { return };
        if state.spec == HostSpec::Local {
            let folders = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: None,
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(folders))) = folders.await else { return };
                let Some(folder) = folders.first() else { return };
                let project =
                    Project { host: host.to_string(), path: folder.to_string_lossy().into_owned() };
                let _ = this.update(cx, |this, cx| this.add_project(project, cx));
            })
            .detach();
            return;
        }
        let home = state.home();
        let this = cx.weak_entity();
        dialogs::prompt(
            "Folder proyek".to_owned(),
            Some(format!("Di {host}, misalnya ~/proyek")),
            format!("{home}/"),
            Rc::new(move |text, window, cx| {
                let path = paths::resolve(&home, &home, text.trim());
                let path =
                    if path.len() > 1 { path.trim_end_matches('/').to_owned() } else { path };
                let host = host.clone();
                let _ = this.update(cx, |this, cx| {
                    let request = Request::ListDir { path: path.clone() };
                    let answer = this.hosts.read(cx).request(&host, request);
                    cx.spawn_in(window, async move |this, cx| {
                        let answer = answer.await;
                        let _ = this.update_in(cx, |this, window, cx| match answer {
                            Ok(_) => {
                                let project = Project { host: host.to_string(), path };
                                this.add_project(project, cx);
                            }
                            Err(error) => {
                                this.report(Notification::error(error), window, cx);
                            }
                        });
                    })
                    .detach();
                });
            }),
            window,
            cx,
        );
    }

    fn remove_host(&mut self, host: &HostKey, window: &mut Window, cx: &mut Context<Self>) {
        self.config.projects.retain(|project| project.host != host.as_ref());
        self.config.found.retain(|found| found.host != host.as_ref());
        if self.config.active_project.as_ref().is_some_and(|at| at.host == host.as_ref()) {
            self.show_project(None, cx);
        }
        self.hosts.update(cx, |hosts, cx| hosts.remove(host, cx));
        self.terminals.retain(|(at, _), _| at != host);
        self.sync(window, cx);
        self.save_soon(cx);
    }

    /// Makes the daemon start with the host, so that agents outlive a restart
    /// of the connection and of the machine.
    fn install_service(&mut self, host: &HostKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = self.hosts.read(cx).get(host).and_then(|host| host.spec.remote()) else {
            return;
        };
        let output = cx.background_spawn(async move {
            remote.command(&format!("{REMOTE_RUANGD} install-service")).output()
        });
        cx.spawn_in(window, async move |this, cx| {
            let output = output.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let note = match output {
                    Ok(output) if output.status.success() => {
                        Notification::success("ruangd dipasang sebagai layanan systemd.")
                    }
                    Ok(output) => {
                        let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                        Notification::error(format!("Belum terpasang: {error}"))
                    }
                    Err(error) => Notification::error(format!("Belum terpasang: {error}")),
                };
                this.report(note, window, cx);
            });
        })
        .detach();
    }

    fn request_and_report(
        &mut self,
        host: &HostKey,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = self.hosts.read(cx).request(host, request);
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = answer.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.report(Notification::error(error), window, cx);
                });
            }
        })
        .detach();
    }

    fn rename_session(
        &mut self,
        host: HostKey,
        info: &SessionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (hosts, session) = (self.hosts.clone(), info.id);
        dialogs::prompt(
            "Nama sesi".to_owned(),
            None,
            info.title.clone(),
            Rc::new(move |title, _, cx| {
                let title = title.trim().to_owned();
                if !title.is_empty() {
                    hosts.read(cx).send(&host, Request::Rename { session, title });
                }
            }),
            window,
            cx,
        );
    }

    fn close_session(
        &mut self,
        host: HostKey,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hosts = self.hosts.clone();
        dialogs::confirm(
            "Hentikan sesi ini?".to_owned(),
            "Agennya dihentikan dan sesinya hilang dari daftar. Worktree dan branch-nya tetap ada."
                .to_owned(),
            "Hentikan".to_owned(),
            Rc::new(move |_, cx| hosts.read(cx).send(&host, Request::Close { session })),
            window,
            cx,
        );
    }

    fn add_menu(this: &WeakEntity<Self>, menu: PopupMenu, wsl: &[String]) -> PopupMenu {
        let mut menu = menu.item(item(this, "Windows (laptop ini)", |this, _, cx| {
            this.add_host(HostSpec::Local, cx);
        }));
        for distribution in wsl {
            let spec = HostSpec::Wsl { distribution: distribution.clone() };
            menu = menu.item(item(this, spec.label(), move |this, _, cx| {
                this.add_host(spec.clone(), cx);
            }));
        }
        menu.separator()
            .item(item(this, "Lewat SSH…", |this, window, cx| this.ask_ssh_host(window, cx)))
    }

    fn host_menu(this: &WeakEntity<Self>, menu: PopupMenu, host: &HostKey, ssh: bool) -> PopupMenu {
        let act = |label: &'static str,
                   act: fn(&mut Self, HostKey, &mut Window, &mut Context<Self>)| {
            let host = host.clone();
            item(this, label, move |this, window, cx| act(this, host.clone(), window, cx))
        };
        let menu = menu
            .item(act("Tambah proyek…", |this, host, window, cx| {
                this.ask_project(host, window, cx);
            }))
            .item(act("Cari proyek lagi", |this, host, _, cx| this.find_projects(&host, cx)))
            .item(act("Terminal baru", |this, host, window, cx| {
                let folder = this.hosts.read(cx).get(&host).map(|host| host.home());
                this.new_terminal(host, folder.unwrap_or_default(), window, cx);
            }))
            .separator()
            .item(act("Sambung ulang", |this, host, _, cx| {
                this.hosts.read(cx).reconnect(&host);
            }));
        let menu = if ssh {
            menu.item(act("Pasang sebagai layanan", |this, host, window, cx| {
                this.install_service(&host, window, cx);
            }))
        } else {
            menu
        };
        menu.item(act("Mulai ulang ruangd…", |this, host, window, cx| {
            let hosts = this.hosts.clone();
            dialogs::confirm(
                "Mulai ulang ruangd?".to_owned(),
                "Semua terminal dan agen di host ini dihentikan.".to_owned(),
                "Mulai ulang".to_owned(),
                Rc::new(move |_, cx| hosts.read(cx).restart_daemon(&host)),
                window,
                cx,
            );
        }))
        .separator()
        .item(act("Hapus dari daftar", |this, host, window, cx| {
            this.remove_host(&host, window, cx);
        }))
    }

    pub(super) fn project_menu(
        this: &WeakEntity<Self>,
        menu: PopupMenu,
        project: &Project,
        pinned: bool,
    ) -> PopupMenu {
        let act = |label: &'static str,
                   act: fn(&mut Self, Project, &mut Window, &mut Context<Self>)| {
            let project = project.clone();
            item(this, label, move |this, window, cx| act(this, project.clone(), window, cx))
        };
        let pin = if pinned {
            act("Lepas sematan", |this, project, _, cx| {
                this.config.projects.retain(|known| *known != project);
                this.save_soon(cx);
                cx.notify();
            })
        } else {
            act("Sematkan di atas", |this, project, _, cx| {
                this.config.projects.push(project);
                this.save_soon(cx);
                cx.notify();
            })
        };
        menu.item(act("Agen baru…", |this, project, window, cx| {
            this.show_project(Some(project), cx);
            this.new_agent(window, cx);
        }))
        .item(act("Terminal baru", |this, project, window, cx| {
            this.show_project(Some(project.clone()), cx);
            this.new_terminal(project.host.into(), project.path, window, cx);
        }))
        .item(act("Live server", |this, project, window, cx| {
            this.show_project(Some(project), cx);
            this.live_server(window, cx);
        }))
        .item(act("Lihat perubahan", |this, project, window, cx| {
            this.open_review(&project, window, cx);
        }))
        .item(act("Jadikan repository Git", |this, project, window, cx| {
            let request = Request::GitInit { path: project.path };
            this.request_and_report(&project.host.into(), request, window, cx);
        }))
        .separator()
        .item(pin)
        .item(act("Sembunyikan", |this, project, _, cx| {
            this.config.projects.retain(|known| *known != project);
            this.config.hidden.push(project.clone());
            if this.config.active_project.as_ref() == Some(&project) {
                this.show_project(None, cx);
            }
            this.save_soon(cx);
            cx.notify();
        }))
    }

    fn session_menu(
        this: &WeakEntity<Self>,
        menu: PopupMenu,
        host: &HostKey,
        info: &SessionInfo,
    ) -> PopupMenu {
        let act = |label: &'static str,
                   act: fn(
            &mut Self,
            HostKey,
            &SessionInfo,
            &mut Window,
            &mut Context<Self>,
        )| {
            let (host, info) = (host.clone(), info.clone());
            item(this, label, move |this, window, cx| act(this, host.clone(), &info, window, cx))
        };
        let grouped = info.agent.as_ref().is_some_and(|agent| agent.group.is_some());
        let menu = menu.item(act("Ganti nama…", |this, host, info, window, cx| {
            this.rename_session(host, info, window, cx);
        }));
        let menu = if info.status.is_running() {
            menu
        } else {
            menu.item(act("Lanjutkan", |this, host, info, window, cx| {
                let request = Request::Restart { session: info.id };
                this.request_and_report(&host, request, window, cx);
            }))
        };
        let menu = if grouped {
            menu.item(act("Bandingkan", |this, host, info, window, cx| {
                if let Some(group) = info.agent.as_ref().and_then(|agent| agent.group) {
                    this.open_compare(host, group, window, cx);
                }
            }))
        } else {
            menu
        };
        menu.separator()
            .item(act("Hentikan dan tutup…", |this, host, info, window, cx| {
                this.close_session(host, info.id, window, cx);
            }))
            .item(
                act("Buang beserta branch-nya…", |this, host, info, window, cx| {
                    let me = cx.entity();
                    let handle = window.window_handle();
                    let wish = Rc::new(move |wish: Wish, cx: &mut App| {
                        let me = me.clone();
                        cx.defer(move |cx| {
                            let _ = handle.update(cx, |_, window, cx| {
                                me.update(cx, |this, cx| this.on_wish(&me, &wish, window, cx));
                            });
                        });
                    });
                    review::discard(&this.hosts, host, info.id, &info.title, wish, cx);
                })
                .danger(),
            )
    }

    fn render_session(
        &self,
        host: &HostKey,
        info: &SessionInfo,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        let (menu_host, menu_info) = (host.clone(), info.clone());
        let (host, session) = (host.clone(), info.id);
        h_flex()
            .id(SharedString::from(format!("session-{host}-{session}")))
            .flex_none()
            .h(px(28.))
            .mx_1p5()
            .pl(px(28.))
            .pr_2()
            .gap_2()
            .rounded(px(8.))
            .text_sm()
            .cursor_pointer()
            .hover(|this| this.bg(cx.theme().list_hover))
            .child(status::session_dot(info, cx))
            .child(div().flex_1().min_w_0().truncate().child(info.title.clone()))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(status::session_text(info.status)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_session(host.clone(), session, window, cx);
            }))
            .context_menu(move |menu, _, _| Self::session_menu(&this, menu, &menu_host, &menu_info))
            .into_any_element()
    }

    fn render_project(&self, listed: &Listed, cx: &mut Context<Self>) -> AnyElement {
        let project = &listed.project;
        let active = self.config.active_project.as_ref() == Some(project);
        let this = cx.weak_entity();
        let (clicked, menu_project, pinned) = (project.clone(), project.clone(), listed.pinned);
        let theme = cx.theme();
        let path = SharedString::from(project.path.clone());
        h_flex()
            .id(SharedString::from(format!("project-{}-{}", project.host, project.path)))
            .flex_none()
            .h(px(30.))
            .mx_1p5()
            .px_2()
            .gap_2()
            .rounded(px(8.))
            .text_sm()
            .cursor_pointer()
            .when(active, |this| this.bg(theme.list_active))
            .when(!active, |this| this.hover(|this| this.bg(theme.list_hover)))
            .child(
                Icon::new(if active { IconName::FolderOpen } else { IconName::Folder })
                    .small()
                    .text_color(if active { theme.link } else { theme.muted_foreground }),
            )
            .child(div().flex_1().min_w_0().truncate().child(paths::name(&project.path).to_owned()))
            .when_some(listed.branch.clone(), |this, branch| {
                this.child(
                    div()
                        .flex_none()
                        .max_w(px(96.))
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(branch),
                )
            })
            .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_project(Some(clicked.clone()), cx);
                this.sync(window, cx);
            }))
            .context_menu(move |menu, _, _| Self::project_menu(&this, menu, &menu_project, pinned))
            .into_any_element()
    }

    /// The projects of a host with the agents in each. Of those found only the
    /// last used are listed, unless there is a reason to show another.
    fn render_projects_on(
        &self,
        host: &HostKey,
        mut agents: Vec<SessionInfo>,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let unfolded = self.unfolded.contains(host);
        let alone = self.hosts.read(cx).list.len() == 1;
        let (mut short, mut left_out) = (if alone { SHORT } else { SHORTER }, 0);
        for listed in self.projects_on(host) {
            let path = &listed.project.path;
            let inside: Vec<SessionInfo> = agents
                .extract_if(.., |info| {
                    info.agent.as_ref().is_some_and(|a| paths::same(&a.project, path))
                })
                .collect();
            let active = self.config.active_project.as_ref() == Some(&listed.project);
            if !listed.pinned {
                let fits = short > 0;
                short = short.saturating_sub(1);
                if !(fits || unfolded || active || !inside.is_empty()) {
                    left_out += 1;
                    continue;
                }
            }
            rows.push(self.render_project(&listed, cx));
            for info in &inside {
                rows.push(self.render_session(host, info, cx));
            }
        }
        // Agents of folders that are not in the list.
        for info in &agents {
            rows.push(self.render_session(host, info, cx));
        }
        let muted = cx.theme().muted_foreground;
        if left_out > 0 || unfolded {
            let key = host.clone();
            let text = if unfolded {
                "Ringkas daftar".to_owned()
            } else {
                format!("{left_out} proyek lainnya")
            };
            rows.push(
                h_flex()
                    .id(SharedString::from(format!("more-{host}")))
                    .flex_none()
                    .h(px(28.))
                    .mx_1p5()
                    .px_2()
                    .gap_2()
                    .rounded(px(8.))
                    .text_sm()
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(|this| this.bg(cx.theme().list_hover))
                    .child(
                        Icon::new(if unfolded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .small(),
                    )
                    .child(text)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.unfolded.remove(&key) {
                            this.unfolded.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if let Some(note) = self.project_note(host, cx) {
            rows.push(
                div()
                    .flex_none()
                    .px(px(14.))
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child(note)
                    .into_any_element(),
            );
        }
    }

    pub(super) fn render_projects(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hosts = self.hosts.read(cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        // Copied out, as drawing a row needs the context the list is read by.
        let list: Vec<_> = hosts
            .list
            .iter()
            .map(|host| {
                let agents: Vec<SessionInfo> =
                    host.sessions.iter().filter(|info| info.agent.is_some()).cloned().collect();
                (host.key.clone(), host.spec.clone(), host.status.clone(), agents)
            })
            .collect();
        for (key, spec, state, agents) in list {
            let this = cx.weak_entity();
            let ssh = matches!(spec, HostSpec::Ssh { .. });
            let menu_key = key.clone();
            let add_key = key.clone();
            rows.push(
                h_flex()
                    .id(SharedString::from(format!("host-{key}")))
                    .flex_none()
                    .h(px(32.))
                    .px(px(14.))
                    .gap_2()
                    .text_sm()
                    .child(status::dot(status::host_color(&state, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            // Not on the row, as its menu would take it over.
                            .font_weight(FontWeight::MEDIUM)
                            .child(spec.label()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("add-project-{key}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip("Tambah proyek")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_project(add_key.clone(), window, cx);
                            })),
                    )
                    .tooltip({
                        let text = SharedString::from(status::host_text(&state));
                        move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                    })
                    .context_menu(move |menu, _, _| Self::host_menu(&this, menu, &menu_key, ssh))
                    .into_any_element(),
            );
            self.render_projects_on(&key, agents, &mut rows, cx);
        }
        let (this, wsl) = (cx.weak_entity(), self.wsl.clone());
        let theme = cx.theme();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h(px(36.))
                    .pl(px(14.))
                    .pr_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(div().flex_1().child("Proyek"))
                    .child(
                        Button::new("add-host")
                            .ghost()
                            .xsmall()
                            .label("Tambah host")
                            .dropdown_menu(move |menu, _, _| Self::add_menu(&this, menu, &wsl)),
                    ),
            )
            .child(
                v_flex()
                    .id("projects")
                    .flex_1()
                    .min_h_0()
                    .pb_2()
                    .overflow_y_scroll()
                    .children(rows),
            )
    }
}
