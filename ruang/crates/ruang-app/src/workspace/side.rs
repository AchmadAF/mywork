//! The list of hosts, projects, and what runs in them.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_client::{HostSpec, REMOTE_RUANGD};
use ruang_proto::{Request, SessionId, SessionInfo};

use super::{Workspace, ssh_host};
use crate::{
    config::Project,
    dialogs,
    hosts::{HostKey, Wish},
    paths, review, status,
};

type Act = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// A menu item that does something to the workspace.
fn item(
    this: &WeakEntity<Workspace>,
    label: impl Into<SharedString>,
    act: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> PopupMenuItem {
    let (this, act): (_, Act) = (this.clone(), Rc::new(act));
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let (this, act) = (this.clone(), act.clone());
        // After the menu is closed, so that a dialog keeps the focus.
        window.defer(cx, move |window, cx| {
            let _ = this.update(cx, |this, cx| act(this, window, cx));
        });
    })
}

impl Workspace {
    fn add_host(&mut self, spec: HostSpec, cx: &mut Context<Self>) {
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

    fn project_menu(this: &WeakEntity<Self>, menu: PopupMenu, project: &Project) -> PopupMenu {
        let act = |label: &'static str,
                   act: fn(&mut Self, Project, &mut Window, &mut Context<Self>)| {
            let project = project.clone();
            item(this, label, move |this, window, cx| act(this, project.clone(), window, cx))
        };
        menu.item(act("Agen baru…", |this, project, window, cx| {
            this.show_project(Some(project), cx);
            this.new_agent(window, cx);
        }))
        .item(act("Terminal baru", |this, project, window, cx| {
            this.show_project(Some(project.clone()), cx);
            this.new_terminal(project.host.into(), project.path, window, cx);
        }))
        .item(act("Lihat perubahan", |this, project, window, cx| {
            this.open_review(&project, window, cx);
        }))
        .item(act("Jadikan repository Git", |this, project, window, cx| {
            let request = Request::GitInit { path: project.path };
            this.request_and_report(&project.host.into(), request, window, cx);
        }))
        .separator()
        .item(act("Hapus dari daftar", |this, project, _, cx| {
            this.config.projects.retain(|known| *known != project);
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
            .h(px(24.))
            .pl(px(32.))
            .pr_2()
            .gap_2()
            .text_sm()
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

    fn render_project(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let active = self.config.active_project.as_ref() == Some(project);
        let this = cx.weak_entity();
        let (clicked, menu_project) = (project.clone(), project.clone());
        h_flex()
            .id(SharedString::from(format!("project-{}-{}", project.host, project.path)))
            .flex_none()
            .h(px(26.))
            .pl(px(16.))
            .pr_2()
            .gap_2()
            .text_sm()
            .when(active, |this| this.bg(cx.theme().list_active))
            .hover(|this| this.bg(cx.theme().list_hover))
            .child(
                Icon::new(if active { IconName::FolderOpen } else { IconName::Folder })
                    .small()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(paths::name(&project.path).to_owned()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_project(Some(clicked.clone()), cx);
                this.sync(window, cx);
            }))
            .context_menu(move |menu, _, _| Self::project_menu(&this, menu, &menu_project))
            .into_any_element()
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
        for (key, spec, state, mut agents) in list {
            let this = cx.weak_entity();
            let ssh = matches!(spec, HostSpec::Ssh { .. });
            let menu_key = key.clone();
            let add_key = key.clone();
            rows.push(
                h_flex()
                    .id(SharedString::from(format!("host-{key}")))
                    .flex_none()
                    .h(px(28.))
                    .px_2()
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
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(text.clone())
                                .build(window, cx)
                        }
                    })
                    .context_menu(move |menu, _, _| Self::host_menu(&this, menu, &menu_key, ssh))
                    .into_any_element(),
            );
            let projects: Vec<Project> = self
                .config
                .projects
                .iter()
                .filter(|project| project.host == key.as_ref())
                .cloned()
                .collect();
            for project in projects {
                rows.push(self.render_project(&project, cx));
                let belongs = |info: &SessionInfo| {
                    info.agent.as_ref().is_some_and(|a| paths::same(&a.project, &project.path))
                };
                for info in agents.iter().filter(|info| belongs(info)) {
                    rows.push(self.render_session(&key, info, cx));
                }
                agents.retain(|info| !belongs(info));
            }
            // Agents of projects that are no longer in the list.
            for info in &agents {
                rows.push(self.render_session(&key, info, cx));
            }
        }
        let (this, wsl) = (cx.weak_entity(), self.wsl.clone());
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .h(px(32.))
                    .px_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(div().flex_1().child("PROYEK"))
                    .child(
                        Button::new("add-host")
                            .ghost()
                            .xsmall()
                            .label("Tambah host")
                            .dropdown_menu(move |menu, _, _| Self::add_menu(&this, menu, &wsl)),
                    ),
            )
            .child(v_flex().id("projects").flex_1().min_h_0().overflow_y_scroll().children(rows))
    }
}
