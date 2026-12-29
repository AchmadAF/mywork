//! The files of the active project.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_proto::{DirEntry, GitChange, Request, Response};

use crate::{
    hosts::{HostKey, Hosts, HostsEvent, Wish},
    paths,
};

actions!(explorer, [SelectNext, SelectPrevious, Expand, Collapse, OpenEntry, RenameEntry, Trash]);

const CONTEXT: &str = "Explorer";
const ROW: Pixels = px(24.);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(CONTEXT)),
        KeyBinding::new("right", Expand, Some(CONTEXT)),
        KeyBinding::new("left", Collapse, Some(CONTEXT)),
        KeyBinding::new("enter", OpenEntry, Some(CONTEXT)),
        KeyBinding::new("f2", RenameEntry, Some(CONTEXT)),
        KeyBinding::new("delete", Trash, Some(CONTEXT)),
    ]);
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: String,
    name: SharedString,
    is_dir: bool,
    depth: usize,
}

pub struct Explorer {
    hosts: Entity<Hosts>,
    root: Option<(HostKey, String)>,
    folders: HashMap<String, Vec<DirEntry>>,
    expanded: BTreeSet<String>,
    rows: Vec<Row>,
    selected: Option<String>,
    changes: HashMap<String, GitChange>,
    branch: SharedString,
    error: Option<SharedString>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    git_refresh: Option<Task<()>>,
    _hosts: Subscription,
}

impl EventEmitter<Wish> for Explorer {}

impl Focusable for Explorer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Explorer {
    pub fn new(hosts: Entity<Hosts>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&hosts, |this, _, event, cx| match event {
            HostsEvent::Connected(host) if this.is_at(host) => this.reload(cx),
            HostsEvent::Files { host, paths } if this.is_at(host) => {
                for path in paths {
                    if this.folders.contains_key(path) {
                        this.load(path.clone(), cx);
                    }
                }
                this.refresh_git(cx);
            }
            _ => {}
        });
        Self {
            hosts,
            root: None,
            folders: HashMap::new(),
            expanded: BTreeSet::new(),
            rows: Vec::new(),
            selected: None,
            changes: HashMap::new(),
            branch: SharedString::default(),
            error: None,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            git_refresh: None,
            _hosts: subscription,
        }
    }

    fn is_at(&self, host: &HostKey) -> bool {
        self.root.as_ref().is_some_and(|(at, _)| at == host)
    }

    pub fn branch(&self) -> SharedString {
        self.branch.clone()
    }

    pub fn set_root(&mut self, root: Option<(HostKey, String)>, cx: &mut Context<Self>) {
        if self.root == root {
            return;
        }
        if let Some((host, _)) = self.root.take() {
            let id = cx.entity_id();
            self.hosts.update(cx, |hosts, _| hosts.watch(&host, id, Vec::new()));
        }
        self.root = root;
        self.folders.clear();
        self.expanded.clear();
        self.rows.clear();
        self.changes.clear();
        self.selected = None;
        self.error = None;
        self.branch = SharedString::default();
        self.reload(cx);
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some((_, root)) = &self.root else {
            cx.notify();
            return;
        };
        let folders: Vec<String> = std::iter::once(root).chain(&self.expanded).cloned().collect();
        for folder in folders {
            self.load(folder, cx);
        }
        self.watch(cx);
        self.refresh_git(cx);
    }

    fn watch(&self, cx: &mut Context<Self>) {
        let Some((host, root)) = &self.root else { return };
        let paths = std::iter::once(root).chain(&self.expanded).cloned().collect();
        let (host, id) = (host.clone(), cx.entity_id());
        self.hosts.update(cx, |hosts, _| hosts.watch(&host, id, paths));
    }

    fn load(&mut self, folder: String, cx: &mut Context<Self>) {
        let Some((host, root)) = self.root.clone() else { return };
        let answer = self.hosts.read(cx).request(&host, Request::ListDir { path: folder.clone() });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.root.as_ref() != Some(&(host, root.clone())) {
                    return;
                }
                match answer {
                    Ok(Response::Dir(entries)) => {
                        this.folders.insert(folder, entries);
                        this.error = None;
                    }
                    Err(error) if folder == root => {
                        if this.folders.is_empty() {
                            this.error = Some(error.into());
                        }
                    }
                    // The folder is gone, which its parent's listing shows.
                    _ => {
                        this.folders.remove(&folder);
                        this.expanded.remove(&folder);
                    }
                }
                this.rebuild(cx);
            });
        })
        .detach();
    }

    /// Looks at Git soon, once for all changes that come together.
    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.git_refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let Ok(Some((root, answer))) = this.update(cx, |this, cx| {
                let (host, root) = this.root.clone()?;
                let request = Request::GitStatus { path: root.clone() };
                Some(((host.clone(), root), this.hosts.read(cx).request(&host, request)))
            }) else {
                return;
            };
            let Ok(Response::GitStatus(status)) = answer.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.root.as_ref() != Some(&root) {
                    return;
                }
                this.changes.clear();
                for file in status.files {
                    let path = paths::resolve(&status.root, "", &file.path);
                    // Git writes Windows paths with slashes, and its root may
                    // differ in case, so the project's own form is used.
                    let path = this.own_form(&status.root, &path);
                    let mut folder = paths::parent(&path);
                    while let Some(parent) = folder {
                        if this.changes.contains_key(parent) || parent.len() < root.1.len() {
                            break;
                        }
                        this.changes.insert(parent.to_owned(), GitChange::Modified);
                        folder = paths::parent(parent);
                    }
                    this.changes.insert(path, file.change);
                }
                this.branch = status.branch.into();
                cx.emit(Wish::Changed);
                cx.notify();
            });
        }));
    }

    fn own_form(&self, git_root: &str, path: &str) -> String {
        let Some((_, root)) = &self.root else { return path.to_owned() };
        if paths::same(git_root, root)
            && let Some(rest) = path.get(git_root.trim_end_matches('/').len() + 1..)
        {
            return paths::resolve(root, "", rest);
        }
        if root.contains('\\') { path.replace('/', "\\") } else { path.to_owned() }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        if let Some((_, root)) = &self.root {
            self.add_rows(root, 0, &mut rows);
        }
        self.rows = rows;
        cx.notify();
    }

    fn add_rows(&self, folder: &str, depth: usize, rows: &mut Vec<Row>) {
        let Some(entries) = self.folders.get(folder) else { return };
        for entry in entries {
            let path = paths::join(folder, &entry.name);
            let open = entry.is_dir && self.expanded.contains(&path);
            rows.push(Row {
                path: path.clone(),
                name: entry.name.clone().into(),
                is_dir: entry.is_dir,
                depth,
            });
            if open {
                self.add_rows(&path, depth + 1, rows);
            }
        }
    }

    fn toggle(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.expanded.remove(path) {
            self.watch(cx);
            self.rebuild(cx);
        } else {
            self.expanded.insert(path.to_owned());
            self.watch(cx);
            self.load(path.to_owned(), cx);
        }
    }

    fn activate(&mut self, path: String, cx: &mut Context<Self>) {
        let Some((host, _)) = self.root.clone() else { return };
        let Some(row) = self.rows.iter().find(|row| row.path == path) else { return };
        let is_dir = row.is_dir;
        self.selected = Some(path.clone());
        if is_dir {
            self.toggle(&path, cx);
        } else {
            cx.emit(Wish::OpenFile { host, path, place: None });
        }
        cx.notify();
    }

    /// Unfolds the tree down to a file and selects it.
    pub fn reveal(&mut self, host: &HostKey, path: &str, cx: &mut Context<Self>) {
        let Some((at, root)) = self.root.clone() else { return };
        if at != *host || paths::relative(&root, path).is_none() {
            return;
        }
        let mut folder = paths::parent(path);
        while let Some(parent) = folder {
            if parent.len() <= root.len() {
                break;
            }
            if self.expanded.insert(parent.to_owned()) {
                self.load(parent.to_owned(), cx);
            }
            folder = paths::parent(parent);
        }
        self.watch(cx);
        self.selected = Some(path.to_owned());
        self.rebuild(cx);
        if let Some(index) = self.rows.iter().position(|row| row.path == path) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let at = self.selected_index();
        let next = match at {
            Some(at) => at.saturating_add_signed(by).min(self.rows.len() - 1),
            None => 0,
        };
        self.selected = Some(self.rows[next].path.clone());
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().position(|row| row.path == *selected)
    }

    fn selected_row(&self) -> Option<Row> {
        self.selected_index().map(|index| self.rows[index].clone())
    }

    /// Opens or closes the selected folder, or moves to the one around it.
    fn unfold(&mut self, open: bool, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row() else { return };
        if row.is_dir && self.expanded.contains(&row.path) != open {
            self.toggle(&row.path, cx);
        } else if !open {
            let parent = paths::parent(&row.path).unwrap_or_default();
            if self.rows.iter().any(|row| row.path == parent) {
                self.selected = Some(parent.to_owned());
                cx.notify();
            }
        }
    }

    fn act(&self, request: Request, cx: &mut Context<Self>) {
        let Some((host, _)) = &self.root else { return };
        let answer = self.hosts.read(cx).request(host, request);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = answer {
                    cx.emit(Wish::Error(error));
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Asks for a name and creates a file or folder in `folder`.
    pub fn create(&mut self, folder: Option<String>, is_dir: bool, cx: &mut Context<Self>) {
        let Some((host, root)) = self.root.clone() else { return };
        let folder = folder.unwrap_or(root);
        let this = cx.weak_entity();
        cx.emit(Wish::Prompt {
            title: if is_dir { "Nama folder baru" } else { "Nama file baru" }.to_owned(),
            value: String::new(),
            done: Rc::new(move |name, _, cx| {
                let name = name.trim().to_owned();
                if name.is_empty() {
                    return;
                }
                let path = paths::resolve(&folder, "", &name);
                let _ = this.update(cx, |this, cx| {
                    if folder != this.root.as_ref().map_or("", |(_, root)| root) {
                        this.expanded.insert(folder.clone());
                    }
                    if is_dir {
                        this.act(Request::CreateDir { path }, cx);
                        return;
                    }
                    let request = Request::CreateFile { path: path.clone() };
                    let answer = this.hosts.read(cx).request(&host, request);
                    let host = host.clone();
                    cx.spawn(async move |this, cx| {
                        let answer = answer.await;
                        let _ = this.update(cx, |this, cx| {
                            match answer {
                                Ok(_) => cx.emit(Wish::OpenFile { host, path, place: None }),
                                Err(error) => cx.emit(Wish::Error(error)),
                            }
                            this.reload(cx);
                        });
                    })
                    .detach();
                });
            }),
        });
    }

    fn rename(&mut self, path: String, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.emit(Wish::Prompt {
            title: "Nama baru".to_owned(),
            value: paths::name(&path).to_owned(),
            done: Rc::new(move |name, _, cx| {
                let name = name.trim();
                let Some(folder) = paths::parent(&path) else { return };
                if name.is_empty() || name == paths::name(&path) {
                    return;
                }
                let to = paths::resolve(folder, "", name);
                let from = path.clone();
                let _ = this.update(cx, |this, cx| {
                    this.act(Request::RenamePath { from, to }, cx);
                });
            }),
        });
    }

    fn trash(&mut self, path: String, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.emit(Wish::Confirm {
            title: format!("Hapus {}?", paths::name(&path)),
            text: "Dipindahkan ke tempat sampah.".to_owned(),
            button: "Hapus".to_owned(),
            done: Rc::new(move |_, cx| {
                let path = path.clone();
                let _ = this.update(cx, |this, cx| this.act(Request::TrashPath { path }, cx));
            }),
        });
    }

    fn menu(
        menu: PopupMenu,
        this: &WeakEntity<Self>,
        host: &HostKey,
        path: &str,
        is_dir: bool,
        is_root: bool,
    ) -> PopupMenu {
        let folder = if is_dir { path } else { paths::parent(path).unwrap_or(path) }.to_owned();
        let item = |label: &str, act: fn(&mut Self, String, &mut Context<Self>), path: String| {
            let this = this.clone();
            PopupMenuItem::new(label.to_owned()).on_click(move |_, _, cx| {
                let path = path.clone();
                let _ = this.update(cx, |this, cx| act(this, path, cx));
            })
        };
        let new_file = |this: &mut Self, folder, cx: &mut Context<Self>| {
            this.create(Some(folder), false, cx);
        };
        let new_folder = |this: &mut Self, folder, cx: &mut Context<Self>| {
            this.create(Some(folder), true, cx);
        };
        let terminal = {
            let (this, host, folder) = (this.clone(), host.clone(), folder.clone());
            PopupMenuItem::new("Buka terminal di sini").on_click(move |_, _, cx| {
                let wish = Wish::OpenTerminal { host: host.clone(), folder: folder.clone() };
                let _ = this.update(cx, |_, cx| cx.emit(wish));
            })
        };
        let copy = {
            let path = path.to_owned();
            PopupMenuItem::new("Salin path").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
            })
        };
        let menu = menu
            .item(item("File baru…", new_file, folder.clone()))
            .item(item("Folder baru…", new_folder, folder))
            .item(terminal)
            .separator()
            .item(copy);
        if is_root {
            return menu;
        }
        menu.separator()
            .item(item("Ganti nama…", Self::rename, path.to_owned()))
            .item(item("Hapus…", Self::trash, path.to_owned()).danger())
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[index];
        let theme = cx.theme();
        let change = self.changes.get(&row.path).copied();
        let color = match change {
            Some(GitChange::Added | GitChange::Untracked) => theme.green,
            Some(GitChange::Modified | GitChange::Renamed) => theme.yellow,
            Some(GitChange::Deleted | GitChange::Conflicted) => theme.red,
            None => theme.foreground,
        };
        let open = self.expanded.contains(&row.path);
        let icon = match (row.is_dir, open) {
            (true, true) => IconName::FolderOpen,
            (true, false) => IconName::Folder,
            _ => IconName::File,
        };
        let selected = self.selected.as_ref() == Some(&row.path);
        let path = row.path.clone();
        let this = cx.weak_entity();
        let (menu_path, is_dir) = (row.path.clone(), row.is_dir);
        let host = self.root.as_ref().map(|(host, _)| host.clone()).unwrap_or_default();
        h_flex()
            .id(("file", index))
            .h(ROW)
            .w_full()
            .gap_1()
            .rounded(px(6.))
            .pl(px(8. + 14. * row.depth as f32))
            .pr_2()
            .text_sm()
            .text_color(color)
            .when(selected, |this| this.bg(theme.list_active))
            .hover(|this| this.bg(theme.list_hover))
            .child(Icon::new(icon).small().text_color(theme.muted_foreground))
            .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
            .on_click(cx.listener(move |this, _, _, cx| this.activate(path.clone(), cx)))
            .context_menu(move |menu, _, _| {
                Self::menu(menu, &this, &host, &menu_path, is_dir, false)
            })
            .into_any_element()
    }
}

impl Render for Explorer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some((host, root)) = self.root.clone() else {
            return v_flex()
                .size_full()
                .p_3()
                .text_sm()
                .text_color(muted)
                .child("Pilih atau tambah proyek untuk melihat file-nya.")
                .into_any_element();
        };
        let this = cx.weak_entity();
        let list = uniform_list(
            "files",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range.map(|index| this.row(index, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        v_flex()
            .id("explorer")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &Expand, _, cx| this.unfold(true, cx)))
            .on_action(cx.listener(|this, _: &Collapse, _, cx| this.unfold(false, cx)))
            .on_action(cx.listener(|this, _: &OpenEntry, _, cx| {
                if let Some(path) = this.selected.clone() {
                    this.activate(path, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RenameEntry, _, cx| {
                if let Some(row) = this.selected_row() {
                    this.rename(row.path, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Trash, _, cx| {
                if let Some(row) = this.selected_row() {
                    this.trash(row.path, cx);
                }
            }))
            .when_some(self.error.clone(), |this, error| {
                this.child(div().p_3().text_sm().text_color(cx.theme().danger).child(error))
            })
            .child(
                div().id("files-area").px_1p5().flex_1().min_h_0().child(list).context_menu(
                    move |menu, _, _| Self::menu(menu, &this, &host, &root, true, true),
                ),
            )
            .into_any_element()
    }
}
