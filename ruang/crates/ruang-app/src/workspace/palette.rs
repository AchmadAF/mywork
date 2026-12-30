//! One place to find anything: sessions, projects and commands.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
        command::{Command, CommandGroup, CommandItem, CommandState},
        h_flex,
    },
    *,
};

use super::{Front, Item, Workspace};
use crate::{
    glass::Backdrop,
    paths,
    pill::{Act, act},
    status,
};

/// A command with its icon, name and what else tells it apart.
struct Entry {
    icon: IconName,
    label: SharedString,
    detail: SharedString,
    act: Act,
}

impl Entry {
    fn item(&self) -> CommandItem {
        let (icon, label, detail) = (self.icon.clone(), self.label.clone(), self.detail.clone());
        CommandItem::new().label(label.clone()).keywords([detail.clone()]).child(move |_, cx| {
            let muted = cx.theme().muted_foreground;
            h_flex()
                .w_full()
                .gap_3()
                .child(Icon::new(icon.clone()).small().text_color(muted))
                .child(div().flex_none().max_w(px(280.)).truncate().child(label.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_right()
                        .text_xs()
                        .text_color(muted)
                        .child(detail.clone()),
                )
        })
    }
}

impl Workspace {
    fn file_entries(&self, cx: &Context<Self>) -> Vec<Entry> {
        let files = self.tabs.iter().enumerate().filter_map(|(index, tab)| match &tab.item {
            Item::File(file) => Some((index, file.read(cx))),
            _ => None,
        });
        files
            .map(|(index, file)| Entry {
                icon: IconName::FileText,
                label: file.title(),
                detail: format!("{} · {}", self.host_label(&file.host, cx), file.path).into(),
                act: act(cx, move |this: &mut Self, window, cx| this.select(index, window, cx)),
            })
            .collect()
    }

    fn session_entries(&self, cx: &Context<Self>) -> Vec<Entry> {
        let hosts = self.hosts.read(cx);
        let sessions = hosts.list.iter().flat_map(|host| {
            host.sessions.iter().map(move |info| (host.key.clone(), host.spec.label(), info))
        });
        sessions
            .map(|(host, place, info)| {
                let (session, is_agent) = (info.id, info.agent.is_some());
                let state = is_agent.then(|| status::session_text(info.status));
                let details: Vec<&str> =
                    [Some(place.as_str()), state].into_iter().flatten().collect();
                Entry {
                    icon: if is_agent { IconName::Bot } else { IconName::SquareTerminal },
                    label: status::terminal_title(&info.title),
                    detail: details.join(" · ").into(),
                    act: act(cx, move |this: &mut Self, window, cx| {
                        this.open_session(host.clone(), session, window, cx);
                    }),
                }
            })
            .collect()
    }

    fn project_entries(&self, cx: &Context<Self>) -> Vec<Entry> {
        self.all_projects(cx)
            .into_iter()
            .map(|listed| {
                let project = listed.project;
                Entry {
                    icon: IconName::Folder,
                    label: paths::name(&project.path).to_owned().into(),
                    detail: format!("{} · {}", self.host_label(&project.host, cx), project.path)
                        .into(),
                    act: act(cx, move |this: &mut Self, window, cx| {
                        this.show_project(Some(project.clone()), cx);
                        this.go_home(window, cx);
                    }),
                }
            })
            .collect()
    }

    fn command_entries(&self, cx: &Context<Self>) -> Vec<Entry> {
        let entry = |icon: IconName, label: &str, keys: &str, act: Act| Entry {
            icon,
            label: label.to_owned().into(),
            detail: keys.to_owned().into(),
            act,
        };
        let (layout, theme) = (self.in_tabs(), self.config.dark);
        let backdrop = match self.config.backdrop {
            Backdrop::Wallpaper => ("Latar: aurora", Backdrop::Aurora),
            Backdrop::Aurora => ("Latar: wallpaper desktop", Backdrop::Wallpaper),
        };
        vec![
            entry(IconName::Bot, "Agen baru", "Ctrl+Shift+N", act(cx, Self::new_agent)),
            entry(
                IconName::SquareTerminal,
                "Terminal baru",
                "Ctrl+Shift+T",
                act(cx, |this: &mut Self, window, cx| {
                    let (host, folder) = this.current_place(cx);
                    this.new_terminal(host, folder, window, cx);
                }),
            ),
            entry(IconName::Play, "Live server", "", act(cx, Self::live_server)),
            entry(
                IconName::Globe,
                "Buka browser",
                "Ctrl+Shift+L",
                act(cx, |this: &mut Self, window, cx| {
                    this.reveal(Front::Browser);
                    this.toggled(window, cx);
                    this.browser.update(cx, |browser, cx| browser.focus_address(window, cx));
                }),
            ),
            entry(
                IconName::Replace,
                "Lihat perubahan proyek",
                "",
                act(cx, |this: &mut Self, window, cx| {
                    if let Some(project) = this.config.active_project.clone() {
                        this.open_review(&project, window, cx);
                    }
                }),
            ),
            entry(IconName::LayoutDashboard, "Beranda", "Ctrl+Shift+H", act(cx, Self::go_home)),
            entry(
                IconName::PanelLeft,
                "Tampilkan atau sembunyikan proyek dan file",
                "Ctrl+Shift+S",
                act(cx, Self::toggle_side),
            ),
            entry(
                IconName::GalleryVerticalEnd,
                if layout { "Panel berdampingan" } else { "Mode tab" },
                "Ctrl+Shift+M",
                act(cx, Self::toggle_tabs),
            ),
            entry(
                IconName::Maximize,
                "Layar penuh",
                "F11",
                act(cx, |_: &mut Self, window, _| window.toggle_fullscreen()),
            ),
            entry(
                if theme { IconName::Sun } else { IconName::Moon },
                if theme { "Tema terang" } else { "Tema gelap" },
                "",
                act(cx, |this: &mut Self, _, cx| this.change_theme(cx)),
            ),
            entry(
                IconName::Palette,
                backdrop.0,
                "",
                act(cx, move |this: &mut Self, _, cx| {
                    this.config.backdrop = backdrop.1;
                    this.paint_picture(cx);
                    this.save_soon(cx);
                }),
            ),
            entry(
                IconName::RefreshCw,
                "Cari proyek lagi di semua host",
                "",
                act(cx, |this: &mut Self, _, cx| {
                    let hosts = this.hosts.read(cx).list.iter().map(|host| host.key.clone());
                    for host in hosts.collect::<Vec<_>>() {
                        this.find_projects(&host, cx);
                    }
                }),
            ),
        ]
    }

    pub(super) fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups: Vec<(&str, Vec<Entry>)> = [
            ("File yang terbuka", self.file_entries(cx)),
            ("Sesi", self.session_entries(cx)),
            ("Proyek", self.project_entries(cx)),
            ("Perintah", self.command_entries(cx)),
        ]
        .into_iter()
        .filter(|(_, entries)| !entries.is_empty())
        .collect();
        let groups = Rc::new(groups);
        let state = cx.new(|cx| CommandState::new(window, cx));
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                // Its field is there only once it was drawn.
                let state = state.clone();
                window.defer(cx, move |window, cx| {
                    state.update(cx, |state, cx| state.focus(window, cx));
                });
            }
            let chosen = groups.clone();
            let mut command = Command::new(&state)
                .bordered(false)
                .placeholder("Cari file terbuka, sesi, proyek, atau perintah")
                .max_h(px(420.))
                .empty(|_, _, _| div().p_4().text_sm().child("Tidak ada yang cocok."))
                .on_confirm(move |index, window, cx| {
                    let entry = chosen.get(index.section).and_then(|(_, list)| list.get(index.row));
                    let Some(act) = entry.map(|entry| entry.act.clone()) else { return };
                    window.close_dialog(cx);
                    // After the dialog gave the focus back.
                    window.defer(cx, move |window, cx| act(window, cx));
                });
            for (label, entries) in groups.iter() {
                let items = entries.iter().map(Entry::item);
                command = command.group(CommandGroup::new().label(*label).items(items));
            }
            let surface = cx.theme().popover;
            dialog.close_button(false).w(px(620.)).p(px(5.)).bg(surface).child(command)
        });
    }
}
