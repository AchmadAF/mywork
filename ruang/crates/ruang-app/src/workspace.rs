//! The window: projects and files on the left, work in the middle with the
//! terminals below it, and the browser on the right. Or each of these but the
//! first as a tab that fills the window.

mod home;
mod palette;
mod side;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, Theme, TitleBar,
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
        status_bar::StatusBar,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use ruang_client::{HostSpec, HostStatus, wsl_distributions};
use ruang_proto::{NewSession, Request, Response, SessionId, SessionInfo, SessionStatus};

use crate::{
    browser::Browser,
    compare::CompareView,
    config::{Config, Front, Layout, Project, SavedTab, SavedWindow},
    dialogs,
    explorer::Explorer,
    file_tab::FileTab,
    glass::{self, GAP},
    hosts::{HostKey, Hosts, HostsEvent, Wish},
    new_agent::{NewAgent, NewAgentEvent},
    paths::{self, Place},
    pill::{Act, Pill, act, strip},
    review::{ReviewView, Target},
    session_tab::{Mode, SessionTab},
    status,
    terminal::TerminalView,
};

actions!(
    ruang,
    [
        ToggleSide,
        ToggleTerminal,
        ToggleBrowser,
        NewTerminal,
        StartAgent,
        CloseTab,
        NextTab,
        PreviousTab,
        FocusAddress,
        FocusExplorer,
        LargerText,
        SmallerText,
        ToggleTabs,
        ToggleFullscreen,
        ShowPalette,
        GoHome,
    ]
);

pub fn init(cx: &mut App) {
    // Shift goes with Ctrl where a terminal program may want Ctrl alone.
    cx.bind_keys([
        KeyBinding::new("ctrl-shift-b", ToggleBrowser, None),
        KeyBinding::new("ctrl-shift-s", ToggleSide, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("ctrl-shift-t", NewTerminal, None),
        KeyBinding::new("ctrl-shift-n", StartAgent, None),
        KeyBinding::new("ctrl-shift-w", CloseTab, None),
        KeyBinding::new("ctrl-w", CloseTab, Some("FileTab")),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-shift-l", FocusAddress, None),
        KeyBinding::new("ctrl-shift-e", FocusExplorer, None),
        KeyBinding::new("ctrl-=", LargerText, None),
        KeyBinding::new("ctrl--", SmallerText, None),
        KeyBinding::new("ctrl-shift-m", ToggleTabs, None),
        KeyBinding::new("f11", ToggleFullscreen, None),
        KeyBinding::new("ctrl-shift-p", ShowPalette, None),
        KeyBinding::new("ctrl-shift-h", GoHome, None),
    ]);
}

#[derive(Clone)]
enum Item {
    File(Entity<FileTab>),
    Session(Entity<SessionTab>),
    Compare(Entity<CompareView>),
    Review(Entity<ReviewView>),
}

struct OpenTab {
    item: Item,
    _wishes: Subscription,
}

type SessionKey = (HostKey, SessionId);

/// One of the tabs that fill the window.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Work(usize),
    Terminal(SessionId),
    Browser,
}

pub struct Workspace {
    config: Config,
    config_path: PathBuf,
    saving: Option<Task<()>>,
    hosts: Entity<Hosts>,
    explorer: Entity<Explorer>,
    browser: Entity<Browser>,
    /// The host whose terminals show while no project is chosen.
    host: Option<HostKey>,
    tabs: Vec<OpenTab>,
    active: usize,
    tab_scroll: ScrollHandle,
    terminal_scroll: ScrollHandle,
    /// The plain terminals that were looked at.
    terminals: HashMap<SessionKey, (Entity<TerminalView>, Subscription)>,
    active_terminal: HashMap<HostKey, SessionId>,
    columns: Entity<ResizableState>,
    rows: Entity<ResizableState>,
    side_rows: Entity<ResizableState>,
    /// The columns while everything is a tab, which are fewer.
    tab_columns: Entity<ResizableState>,
    /// What shows through the glass, once it is made.
    picture: Option<Arc<RenderImage>>,
    painting: Option<Task<()>>,
    /// The hosts where projects are still being looked for.
    scanning: HashSet<HostKey>,
    /// The hosts all of whose projects are listed.
    unfolded: HashSet<HostKey>,
    /// The WSL distributions on this laptop, once known.
    wsl: Vec<String>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        assets: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hosts = cx.new(|_| Hosts::new(assets, config.tunnels.clone()));
        let explorer = cx.new(|cx| Explorer::new(hosts.clone(), cx));
        let data = config_path.with_file_name("webview");
        let browser = cx.new(|cx| {
            let urls = config.browser_tabs.clone();
            let active = config.active_browser_tab;
            Browser::new(data, config.search.clone(), urls, active, window, cx)
        });
        let subscriptions = vec![
            cx.subscribe_in(&hosts, window, Self::on_hosts_event),
            cx.observe(&hosts, |_, _, cx| cx.notify()),
            cx.subscribe_in(&explorer, window, Self::on_wish),
            cx.subscribe_in(&browser, window, Self::on_wish),
            cx.observe_window_activation(window, |this, window, cx| this.mark_seen(window, cx)),
            cx.observe_window_bounds(window, |this, _, cx| this.save_soon(cx)),
        ];
        let mut this = Self {
            config,
            config_path,
            saving: None,
            hosts,
            explorer,
            browser,
            host: None,
            tabs: Vec::new(),
            active: 0,
            tab_scroll: ScrollHandle::new(),
            terminal_scroll: ScrollHandle::new(),
            terminals: HashMap::new(),
            active_terminal: HashMap::new(),
            columns: cx.new(|_| ResizableState::default()),
            rows: cx.new(|_| ResizableState::default()),
            side_rows: cx.new(|_| ResizableState::default()),
            tab_columns: cx.new(|_| ResizableState::default()),
            picture: None,
            painting: None,
            scanning: HashSet::new(),
            unfolded: HashSet::new(),
            wsl: Vec::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        for spec in this.config.hosts.clone() {
            this.hosts.update(cx, |hosts, cx| hosts.add(spec, cx));
        }
        // Opening the tabs brings them to the front.
        let front = this.config.front;
        for tab in this.config.tabs.clone() {
            match tab {
                SavedTab::File { host, path } => {
                    this.open_file(host.into(), path, None, window, cx);
                }
                SavedTab::Agent { host, session } => {
                    this.open_session(host.into(), session, window, cx);
                }
            }
        }
        this.active = this.config.active_tab.min(this.tabs.len().saturating_sub(1));
        this.config.front = front;
        this.paint_picture(cx);
        this.show_project(this.config.active_project.clone(), cx);
        this.sync(window, cx);

        let wsl = cx.background_spawn(async { wsl_distributions() });
        cx.spawn(async move |this, cx| {
            let wsl = wsl.await;
            let _ = this.update(cx, |this, cx| {
                this.wsl = wsl;
                cx.notify();
            });
        })
        .detach();

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        window.focus(&this.focus, cx);
        this
    }

    /// Makes the picture behind the glass, aside as it takes a moment.
    fn paint_picture(&mut self, cx: &mut Context<Self>) {
        let (backdrop, dark) = (self.config.backdrop, self.config.dark);
        let picture = cx.background_spawn(async move { glass::picture(backdrop, dark) });
        // Instead of one that is still being made, which nobody wants any more.
        self.painting = Some(cx.spawn(async move |this, cx| {
            let picture = picture.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(old) = this.picture.replace(Arc::new(picture)) {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        }));
    }

    // What is in front.

    fn in_tabs(&self) -> bool {
        self.config.layout == Layout::Tabs
    }

    fn front(&self) -> Front {
        match self.config.front {
            Front::Terminal | Front::Browser if !self.in_tabs() => self.work_or_home(),
            Front::Work => self.work_or_home(),
            front => front,
        }
    }

    fn work_or_home(&self) -> Front {
        if self.tabs.is_empty() { Front::Home } else { Front::Work }
    }

    fn shows_terminals(&self) -> bool {
        if self.in_tabs() { self.front() == Front::Terminal } else { self.config.show_terminal }
    }

    fn shows_browser(&self) -> bool {
        if self.in_tabs() { self.front() == Front::Browser } else { self.config.show_browser }
    }

    fn shows_side(&self) -> bool {
        if self.in_tabs() { self.config.show_side_in_tabs } else { self.config.show_side }
    }

    /// Brings something into view, whichever way the window is laid out.
    fn reveal(&mut self, what: Front) {
        match what {
            Front::Terminal if !self.in_tabs() => self.config.show_terminal = true,
            Front::Browser if !self.in_tabs() => self.config.show_browser = true,
            front => self.config.front = front,
        }
    }

    /// Shows the terminals or the browser, or puts them away again.
    fn toggle(&mut self, what: Front, window: &mut Window, cx: &mut Context<Self>) {
        match what {
            Front::Terminal if !self.in_tabs() => {
                self.config.show_terminal = !self.config.show_terminal;
            }
            Front::Browser if !self.in_tabs() => {
                self.config.show_browser = !self.config.show_browser;
            }
            front if self.front() == front => self.config.front = Front::Work,
            front => self.config.front = front,
        }
        self.toggled(window, cx);
        self.focus_active(window, cx);
    }

    fn toggle_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = !self.shows_side();
        self.show_side(shown);
        self.toggled(window, cx);
        if !shown {
            self.focus_active(window, cx);
        }
    }

    fn show_side(&mut self, shown: bool) {
        if self.in_tabs() {
            self.config.show_side_in_tabs = shown;
        } else {
            self.config.show_side = shown;
        }
    }

    fn toggle_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let front = self.front();
        self.config.layout = if self.in_tabs() { Layout::Split } else { Layout::Tabs };
        // What filled the window stays in view beside the rest.
        self.reveal(front);
        if !self.in_tabs() && front != Front::Home {
            self.config.front = Front::Work;
        }
        self.toggled(window, cx);
        self.focus_active(window, cx);
    }

    fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.front = Front::Home;
        self.toggled(window, cx);
        window.focus(&self.focus, cx);
    }

    fn slots(&self, cx: &App) -> Vec<Slot> {
        let mut slots: Vec<Slot> = (0..self.tabs.len()).map(Slot::Work).collect();
        if self.in_tabs() {
            let (_, terminals) = self.terminal_list(cx);
            slots.extend(terminals.iter().map(|info| Slot::Terminal(info.id)));
            slots.push(Slot::Browser);
        }
        slots
    }

    fn slot(&self, cx: &App) -> Option<Slot> {
        match self.front() {
            Front::Home => None,
            Front::Work => Some(Slot::Work(self.active)),
            Front::Terminal => self.active_terminal(cx).map(|(_, id)| Slot::Terminal(id)),
            Front::Browser => Some(Slot::Browser),
        }
    }

    fn go_to(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        match slot {
            Slot::Work(index) => self.select(index, window, cx),
            Slot::Terminal(session) => {
                let (host, _) = self.current_place(cx);
                self.show_terminal(host, session, window, cx);
            }
            Slot::Browser => {
                self.reveal(Front::Browser);
                self.toggled(window, cx);
                self.focus_active(window, cx);
            }
        }
        if let Some(place) = self.slots(cx).iter().position(|other| *other == slot) {
            self.tab_scroll.scroll_to_item(place);
        }
    }

    /// Goes to the tab before or after this one, and around at the ends.
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let slots = self.slots(cx);
        if slots.is_empty() {
            return;
        }
        let current = self.slot(cx).and_then(|slot| slots.iter().position(|s| *s == slot));
        let next = match current {
            Some(at) if forward => (at + 1) % slots.len(),
            Some(at) => (at + slots.len() - 1) % slots.len(),
            None => 0,
        };
        self.go_to(slots[next], window, cx);
    }

    /// The open file, agent or review that is in view.
    fn work_in_view(&self) -> Option<&Item> {
        let tab = self.tabs.get(self.active).filter(|_| self.front() == Front::Work);
        tab.map(|tab| &tab.item)
    }

    // What is remembered.

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(800)).await;
            let _ = this.update(cx, |this, cx| this.save(cx));
        }));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.saving = None;
        self.config.hosts = self.hosts.read(cx).list.iter().map(|host| host.spec.clone()).collect();
        self.config.tabs = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.item {
                Item::File(file) => {
                    let file = file.read(cx);
                    Some(SavedTab::File { host: file.host.to_string(), path: file.path.clone() })
                }
                Item::Session(session) => {
                    let session = session.read(cx);
                    let host = session.host.to_string();
                    Some(SavedTab::Agent { host, session: session.session })
                }
                Item::Compare(_) | Item::Review(_) => None,
            })
            .collect();
        self.config.active_tab = self.active;
        let (urls, active) = self.browser.read(cx).saved();
        self.config.browser_tabs = urls;
        self.config.active_browser_tab = active;
        let browser = self.browser.read(cx);
        self.config.tunnels = self.hosts.read(cx).tunnels(|port| browser.uses_port(port));
        if let Err(error) = self.config.save(&self.config_path) {
            eprintln!("ruang: could not save the settings: {error}");
        }
    }

    fn remember_window(&mut self, window: &Window) {
        let (bounds, maximized) = match window.window_bounds() {
            WindowBounds::Windowed(bounds) => (bounds, false),
            WindowBounds::Maximized(bounds) | WindowBounds::Fullscreen(bounds) => (bounds, true),
        };
        self.config.window = Some(SavedWindow {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
            maximized,
        });
    }

    /// Whether the window may close: not while there is unsaved text.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.remember_window(window);
        self.save(cx);
        let unsaved: Vec<String> = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.item {
                Item::File(file) if file.read(cx).dirty => Some(file.read(cx).title().to_string()),
                _ => None,
            })
            .collect();
        if unsaved.is_empty() {
            return true;
        }
        // Terminals and agents go on in the daemon; only this would be lost.
        let done = Rc::new(|window: &mut Window, _: &mut App| window.remove_window());
        dialogs::confirm(
            "Tutup tanpa menyimpan?".to_owned(),
            format!("Perubahan di {} akan hilang.", unsaved.join(", ")),
            "Tutup tanpa menyimpan".to_owned(),
            done,
            window,
            cx,
        );
        false
    }

    // Projects.

    fn show_project(&mut self, project: Option<Project>, cx: &mut Context<Self>) {
        let root = project
            .as_ref()
            .map(|project| (HostKey::from(project.host.clone()), project.path.clone()));
        self.config.active_project = project;
        self.explorer.update(cx, |explorer, cx| explorer.set_root(root, cx));
        self.save_soon(cx);
        cx.notify();
    }

    fn add_project(&mut self, project: Project, cx: &mut Context<Self>) {
        self.config.hidden.retain(|hidden| {
            hidden.host != project.host || !paths::same(&hidden.path, &project.path)
        });
        let known =
            self.config.projects.iter().find(|known| {
                known.host == project.host && paths::same(&known.path, &project.path)
            });
        let project = match known {
            Some(known) => known.clone(),
            None => {
                self.config.projects.push(project.clone());
                project
            }
        };
        self.show_project(Some(project), cx);
    }

    /// The host new terminals go to, and the folder they start in.
    fn current_place(&self, cx: &App) -> (HostKey, String) {
        match &self.config.active_project {
            Some(project) => (project.host.clone().into(), project.path.clone()),
            None => {
                let hosts = self.hosts.read(cx);
                let chosen = self.host.as_ref().and_then(|key| hosts.get(key));
                chosen
                    .or_else(|| hosts.list.iter().find(|host| host.info().is_some()))
                    .or(hosts.list.first())
                    .map(|host| (host.key.clone(), host.home()))
                    .unwrap_or_default()
            }
        }
    }

    // Tabs.

    fn add_tab(&mut self, item: Item, wishes: Subscription) {
        self.tabs.push(OpenTab { item, _wishes: wishes });
        self.active = self.tabs.len() - 1;
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
        self.config.front = Front::Work;
        self.tab_scroll.scroll_to_item(self.active);
        self.sync(window, cx);
        self.focus_active(window, cx);
        self.save_soon(cx);
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.front() == Front::Terminal
            && let Some(key) = self.active_terminal(cx)
            && let Some((view, _)) = self.terminals.get(&key)
        {
            cx.focus_view(&view.clone(), window);
            return;
        }
        match self.work_in_view() {
            Some(Item::File(file)) => cx.focus_view(file, window),
            Some(Item::Session(session)) => {
                session.update(cx, |session, cx| session.focus(window, cx));
            }
            _ => window.focus(&self.focus, cx),
        }
    }

    fn open_file(
        &mut self,
        host: HostKey,
        path: String,
        place: Option<Place>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.tabs.iter().position(|tab| match &tab.item {
            Item::File(file) => {
                let file = file.read(cx);
                file.host == host && paths::same(&file.path, &path)
            }
            _ => false,
        });
        if let Some(index) = open {
            if let (Item::File(file), Some(place)) = (self.tabs[index].item.clone(), place) {
                file.update(cx, |file, cx| file.go_to(place, window, cx));
            }
            self.select(index, window, cx);
            return;
        }
        let hosts = self.hosts.clone();
        let file = cx.new(|cx| FileTab::new(hosts, host, path, place, window, cx));
        let wishes = cx.subscribe_in(&file, window, Self::on_wish);
        self.add_tab(Item::File(file), wishes);
        self.select(self.active, window, cx);
    }

    fn open_session(
        &mut self,
        host: HostKey,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_terminal =
            self.hosts.read(cx).session(&host, session).is_some_and(|info| info.agent.is_none());
        if is_terminal {
            self.show_terminal(host, session, window, cx);
            return;
        }
        let open = self.tabs.iter().position(|tab| match &tab.item {
            Item::Session(tab) => {
                let tab = tab.read(cx);
                tab.host == host && tab.session == session
            }
            _ => false,
        });
        if let Some(index) = open {
            if let Item::Session(tab) = self.tabs[index].item.clone() {
                // From the chat, this asks for the terminal.
                if self.active == index && self.front() == Front::Work {
                    tab.update(cx, |tab, cx| tab.set_mode(Mode::Terminal, window, cx));
                }
            }
            self.select(index, window, cx);
            return;
        }
        let (hosts, size) = (self.hosts.clone(), self.config.font_size);
        let tab = cx.new(|cx| SessionTab::new(hosts, host, session, size, cx));
        let wishes = cx.subscribe_in(&tab, window, Self::on_wish);
        self.add_tab(Item::Session(tab), wishes);
        self.select(self.active, window, cx);
    }

    fn open_compare(
        &mut self,
        host: HostKey,
        group: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.tabs.iter().position(|tab| match &tab.item {
            Item::Compare(view) => view.read(cx).group == group && view.read(cx).host == host,
            _ => false,
        });
        if let Some(index) = open {
            self.select(index, window, cx);
            return;
        }
        let hosts = self.hosts.clone();
        let view = cx.new(|cx| CompareView::new(hosts, host, group, window, cx));
        let wishes = cx.subscribe_in(&view, window, Self::on_wish);
        self.add_tab(Item::Compare(view), wishes);
        self.select(self.active, window, cx);
    }

    fn open_review(&mut self, project: &Project, window: &mut Window, cx: &mut Context<Self>) {
        let host = HostKey::from(project.host.clone());
        let target = Target::Folder(project.path.clone());
        let open = self.tabs.iter().position(|tab| match &tab.item {
            Item::Review(view) => view.read(cx).target == target && view.read(cx).host == host,
            _ => false,
        });
        if let Some(index) = open {
            if let Item::Review(view) = &self.tabs[index].item {
                view.update(cx, |view, cx| view.refresh(cx));
            }
            self.select(index, window, cx);
            return;
        }
        let hosts = self.hosts.clone();
        let view = cx.new(|cx| ReviewView::new(hosts, host, target, window, cx));
        let wishes = cx.subscribe_in(&view, window, Self::on_wish);
        self.add_tab(Item::Review(view), wishes);
        self.select(self.active, window, cx);
    }

    /// Closes a tab, asking first when that would lose text.
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else { return };
        if let Item::File(file) = &tab.item
            && file.read(cx).dirty
        {
            let (this, id) = (cx.weak_entity(), file.entity_id());
            let done = Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    let index = this.tabs.iter().position(
                        |tab| matches!(&tab.item, Item::File(file) if file.entity_id() == id),
                    );
                    if let Some(index) = index {
                        this.drop_tab(index, window, cx);
                    }
                });
            });
            let title = format!("Tutup {} tanpa menyimpan?", file.read(cx).title());
            let button = "Tutup tanpa menyimpan".to_owned();
            let text = "Perubahan terakhir akan hilang.".to_owned();
            dialogs::confirm(title, text, button, done, window, cx);
            return;
        }
        self.drop_tab(index, window, cx);
    }

    fn drop_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.remove(index);
        match &tab.item {
            Item::File(file) => file.update(cx, |file, cx| file.close(cx)),
            Item::Session(session) => session.update(cx, |tab, cx| tab.set_visible(false, cx)),
            _ => {}
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.config.front == Front::Work {
            self.select(self.active, window, cx);
        } else {
            self.toggled(window, cx);
        }
    }

    // Terminals.

    /// The plain terminals of the current host.
    fn terminal_list(&self, cx: &App) -> (HostKey, Vec<SessionInfo>) {
        let (host, _) = self.current_place(cx);
        let hosts = self.hosts.read(cx);
        let sessions = hosts.get(&host).map_or(&[][..], |host| &host.sessions);
        let list = sessions.iter().filter(|info| info.agent.is_none()).cloned().collect();
        (host, list)
    }

    fn active_terminal(&self, cx: &App) -> Option<SessionKey> {
        let (host, sessions) = self.terminal_list(cx);
        let wanted = self.active_terminal.get(&host);
        let info = sessions
            .iter()
            .find(|info| Some(&info.id) == wanted)
            .or_else(|| sessions.iter().find(|info| info.status.is_running()))
            .or(sessions.first())?;
        Some((host, info.id))
    }

    fn new_terminal(
        &mut self,
        host: HostKey,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new = NewSession {
            title: paths::name(&folder).to_owned(),
            cwd: folder,
            command: Vec::new(),
            cols: 100,
            rows: 24,
        };
        let answer = self.hosts.read(cx).request(&host, Request::CreateSession(new));
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(Response::Sessions(sessions)) => {
                    if let Some(info) = sessions.first() {
                        this.show_terminal(host, info.id, window, cx);
                    }
                }
                Err(error) => this.report(Notification::error(error), window, cx),
                Ok(_) => {}
            });
        })
        .detach();
    }

    fn show_terminal(
        &mut self,
        host: HostKey,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.current_place(cx).0 != host {
            // The panel shows the terminals of the current project's host.
            let project =
                self.config.projects.iter().find(|project| project.host == host.as_ref()).cloned();
            self.show_project(project, cx);
            self.host = Some(host.clone());
        }
        self.reveal(Front::Terminal);
        self.active_terminal.insert(host.clone(), session);
        self.sync(window, cx);
        if let Some((view, _)) = self.terminals.get(&(host, session)) {
            cx.focus_view(&view.clone(), window);
        }
        self.save_soon(cx);
    }

    /// Makes only what is on screen take output, and creates the view of a
    /// terminal when it is first shown.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (index, tab) in self.tabs.iter().enumerate() {
            let visible = index == self.active && self.front() == Front::Work;
            match &tab.item {
                Item::Session(tab) => tab.update(cx, |tab, cx| tab.set_visible(visible, cx)),
                Item::Compare(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
                Item::Review(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
                Item::File(_) => {}
            }
        }
        let shown = self.active_terminal(cx).filter(|_| self.shows_terminals());
        for (key, (view, _)) in &self.terminals {
            if Some(key) != shown.as_ref() {
                view.update(cx, |view, cx| view.hide(cx));
            }
        }
        if let Some(key) = shown
            && !self.terminals.contains_key(&key)
        {
            let (hosts, size) = (self.hosts.clone(), self.config.font_size);
            let (host, session) = key.clone();
            let view = cx.new(|cx| TerminalView::new(hosts, host, session, size, cx));
            let wishes = cx.subscribe_in(&view, window, Self::on_wish);
            self.terminals.insert(key, (view, wishes));
        }
        let shown = self.shows_browser();
        self.browser.update(cx, |browser, cx| browser.set_shown(shown, window, cx));
        self.mark_seen(window, cx);
        cx.notify();
    }

    /// Tells the daemon that a finished turn was looked at.
    fn mark_seen(&self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        if let Some(Item::Session(tab)) = self.work_in_view() {
            let tab = tab.read(cx);
            if tab.info(cx).is_some_and(|info| info.unseen) {
                let request = Request::MarkSeen { session: tab.session };
                self.hosts.read(cx).send(&tab.host, request);
            }
        }
    }

    // What happens on the hosts.

    fn on_hosts_event(
        &mut self,
        _: &Entity<Hosts>,
        event: &HostsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            HostsEvent::Connected(host) => {
                self.forget_gone(host, window, cx);
                self.sync(window, cx);
                self.reopen_ports(host, cx);
            }
            HostsEvent::Disconnected(_) => cx.notify(),
            HostsEvent::Session { host, before, info } => {
                if before.is_none() {
                    self.sync(window, cx);
                }
                self.mark_seen(window, cx);
                let news = matches!(info.status, SessionStatus::NeedsYou | SessionStatus::Done);
                if info.agent.is_some() && news && *before != Some(info.status) {
                    self.announce(host.clone(), info, window, cx);
                }
            }
            HostsEvent::SessionRemoved { host, session } => {
                self.terminals.remove(&(host.clone(), *session));
                self.forget_gone(host, window, cx);
                if self.config.front == Front::Terminal && self.terminal_list(cx).1.is_empty() {
                    self.config.front = Front::Work;
                }
                self.sync(window, cx);
            }
            HostsEvent::Copy { text } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }
            HostsEvent::Output { .. } | HostsEvent::Files { .. } => {}
        }
    }

    /// Brings back the pages of a host that was away.
    fn reopen_ports(&self, host: &HostKey, cx: &mut Context<Self>) {
        let browser = self.browser.read(cx);
        let needed = self.hosts.read(cx).tunnels(|port| browser.uses_port(port));
        let opened = self.hosts.read(cx).reopen(host, needed, cx);
        cx.spawn(async move |this, cx| {
            let opened = opened.await;
            let _ = this.update(cx, |this, cx| {
                if !opened.is_empty() {
                    this.browser.update(cx, |browser, cx| browser.ports_opened(&opened, cx));
                    this.save_soon(cx);
                }
            });
        })
        .detach();
    }

    /// Closes the tabs of sessions a host no longer has.
    fn forget_gone(&mut self, host: &HostKey, window: &mut Window, cx: &mut Context<Self>) {
        let hosts = self.hosts.read(cx);
        let gone: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| match &tab.item {
                Item::Session(tab) => {
                    let tab = tab.read(cx);
                    tab.host == *host && hosts.session(host, tab.session).is_none()
                }
                Item::Compare(view) => {
                    let view = view.read(cx);
                    view.host == *host
                        && !hosts.get(host).is_some_and(|host| {
                            host.sessions.iter().any(|info| {
                                info.agent.as_ref().is_some_and(|a| a.group == Some(view.group))
                            })
                        })
                }
                _ => false,
            })
            .map(|(index, _)| index)
            .collect();
        for index in gone.into_iter().rev() {
            self.drop_tab(index, window, cx);
        }
    }

    /// Tells about an agent that finished or waits, unless it is in view.
    fn announce(
        &self,
        host: HostKey,
        info: &SessionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = window.is_window_active();
        let in_view = match self.work_in_view() {
            Some(Item::Session(tab)) => {
                tab.read(cx).session == info.id && tab.read(cx).host == host
            }
            _ => false,
        };
        if active && in_view {
            return;
        }
        let text = match info.status {
            SessionStatus::NeedsYou => "Butuh jawaban atau izin Anda.",
            _ => "Selesai mengerjakan tugasnya.",
        };
        struct AgentNews;
        let (this, session) = (cx.weak_entity(), info.id);
        let note = Notification::new()
            .id1::<AgentNews>(SharedString::from(format!("{host}/{session}")))
            .title(info.title.clone())
            .message(text)
            .on_click(move |_, window, cx| {
                let host = host.clone();
                let _ = this.update(cx, |this, cx| this.open_session(host, session, window, cx));
            });
        window.push_notification(if active { note } else { note.system() }, cx);
    }

    fn report(&self, note: Notification, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(note, cx);
    }

    fn on_wish<T>(
        &mut self,
        _: &Entity<T>,
        wish: &Wish,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match wish.clone() {
            Wish::OpenUrl { host, url } => self.open_url(&host, url, window, cx),
            Wish::OpenFile { host, path, place } => {
                self.explorer.update(cx, |explorer, cx| explorer.reveal(&host, &path, cx));
                self.open_file(host, path, place, window, cx);
            }
            Wish::OpenTerminal { host, folder } => self.new_terminal(host, folder, window, cx),
            Wish::OpenSession { host, session } => self.open_session(host, session, window, cx),
            Wish::Compare { host, group } => self.open_compare(host, group, window, cx),
            Wish::LiveServer => self.live_server(window, cx),
            // Later, as dialogs are drawn by the window around this view.
            Wish::Prompt { title, value, done } => window.defer(cx, move |window, cx| {
                dialogs::prompt(title, None, value, done, window, cx);
            }),
            Wish::Confirm { title, text, button, done } => window.defer(cx, move |window, cx| {
                dialogs::confirm(title, text, button, done, window, cx);
            }),
            Wish::Error(error) => self.report(Notification::error(error), window, cx),
            Wish::Info(text) => self.report(Notification::success(text), window, cx),
            Wish::Changed => {
                self.save_soon(cx);
                cx.notify();
            }
        }
    }

    fn open_url(&mut self, host: &str, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal(Front::Browser);
        self.sync(window, cx);
        let url = self.hosts.read(cx).reachable(host, url, cx);
        cx.spawn_in(window, async move |this, cx| {
            let url = url.await;
            let _ = this.update_in(cx, |this, window, cx| match url {
                Ok(url) => this.browser.update(cx, |browser, cx| browser.open(url, window, cx)),
                Err(error) => {
                    let text = format!("Port belum bisa diteruskan: {error:#}");
                    this.report(Notification::error(text), window, cx);
                }
            });
        })
        .detach();
    }

    /// Serves the active project on a port of its host and opens it as a page
    /// that reloads as its files change.
    fn live_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.config.active_project.clone() else {
            let note = Notification::info("Pilih proyek dulu, lalu buka live server-nya.");
            self.report(note, window, cx);
            return;
        };
        let host = HostKey::from(project.host);
        let answer = self.hosts.read(cx).request(&host, Request::LiveServer { path: project.path });
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(Response::LiveServer { port }) => {
                    this.open_url(&host, format!("http://localhost:{port}/"), window, cx);
                }
                Ok(_) => {}
                Err(error) => {
                    let text = format!("Live server gagal dimulai: {error}");
                    this.report(Notification::error(text), window, cx);
                }
            });
        })
        .detach();
    }

    // Agents.

    fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.config.active_project.clone() else {
            let note = Notification::info("Pilih proyek dulu, lalu mulai agen di sana.");
            self.report(note, window, cx);
            return;
        };
        let host = HostKey::from(project.host);
        if !self.hosts.read(cx).is_connected(&host) {
            self.report(Notification::info("Host proyek ini belum terhubung."), window, cx);
            return;
        }
        let (hosts, max) = (self.hosts.clone(), self.config.max_local_agents);
        let opened = host.clone();
        let form = cx.new(|cx| NewAgent::new(hosts, host, project.path, max, window, cx));
        let events = cx.subscribe_in(&form, window, move |this, _, event, window, cx| {
            window.close_dialog(cx);
            if let NewAgentEvent::Started(sessions) = event {
                for info in sessions {
                    this.open_session(opened.clone(), info.id, window, cx);
                }
            }
        });
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            let _alive = &events;
            if first.replace(false) {
                form.focus_handle(cx).focus(window, cx);
            }
            dialog.title("Agen baru").w(px(520.)).child(form.clone())
        });
    }

    fn change_text_size(&mut self, by: f32, cx: &mut Context<Self>) {
        let size = (self.config.font_size + by).clamp(8., 28.);
        self.config.font_size = size;
        Theme::global_mut(cx).mono_font_size = px(size);
        for (view, _) in self.terminals.values() {
            view.update(cx, |view, cx| view.set_font_size(size, cx));
        }
        for tab in &self.tabs {
            if let Item::Session(tab) = &tab.item {
                let terminal = tab.read(cx).terminal.clone();
                terminal.update(cx, |view, cx| view.set_font_size(size, cx));
            }
        }
        cx.refresh_windows();
        self.save_soon(cx);
    }

    // Drawing.

    fn change_theme(&mut self, cx: &mut Context<Self>) {
        self.config.dark = !self.config.dark;
        glass::apply(self.config.dark, cx);
        self.paint_picture(cx);
        self.save_soon(cx);
        cx.notify();
    }

    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let config = &self.config;
        let in_tabs = self.in_tabs();
        let theme = cx.theme();
        let tool = |id: &'static str, icon: IconName, tip: &'static str, on: bool, act: Act| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(tip)
                .selected(on)
                // The title bar drags the window; a press on a control is its own.
                .occlude()
                .on_click(move |_, window, cx| act(window, cx))
        };
        let project = config.active_project.as_ref().map_or("Ruang".to_owned(), |project| {
            let host = self.hosts.read(cx).get(&project.host).map(|host| host.spec.label());
            format!("{} — {}", paths::name(&project.path), host.unwrap_or_default())
        });
        let home = tool(
            "home",
            IconName::LayoutDashboard,
            "Beranda (Ctrl+Shift+H)",
            self.front() == Front::Home,
            act(cx, Self::go_home),
        );
        let side = tool(
            "side",
            IconName::PanelLeft,
            "Proyek dan file (Ctrl+Shift+S)",
            self.shows_side(),
            act(cx, Self::toggle_side),
        );
        let middle = if in_tabs {
            let pills = self.render_pills(true, cx);
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(strip("all-tabs", &self.tab_scroll, pills))
                .child(self.add_terminal(cx))
        } else {
            let open = act(cx, Self::show_palette);
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_3()
                .child(div().flex_1().min_w_0().truncate().text_sm().child(project))
                .child(
                    glass::raised(h_flex(), cx)
                        .id("search")
                        .occlude()
                        .flex_none()
                        .w(px(320.))
                        .h(px(28.))
                        .px_3()
                        .gap_2()
                        .rounded(px(14.))
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .cursor_pointer()
                        .child(Icon::new(IconName::Search).small())
                        .child(
                            div().flex_1().min_w_0().truncate().child("Cari proyek atau perintah"),
                        )
                        .child(div().text_xs().child("Ctrl+Shift+P"))
                        .on_click(move |_, window, cx| open(window, cx)),
                )
                .child(div().flex_1())
        };
        TitleBar::new().h(px(44.)).child(
            h_flex()
                .size_full()
                .pr_2()
                .gap_1()
                .child(side)
                .child(home)
                .child(middle)
                .when(in_tabs, |this| {
                    this.child(tool(
                        "palette",
                        IconName::Search,
                        "Cari proyek atau perintah (Ctrl+Shift+P)",
                        false,
                        act(cx, Self::show_palette),
                    ))
                })
                .child(
                    Button::new("new-agent")
                        .small()
                        .primary()
                        .rounded(px(14.))
                        .icon(IconName::Bot)
                        .label("Agen baru")
                        .occlude()
                        .on_click(cx.listener(|this, _, window, cx| this.new_agent(window, cx))),
                )
                .when(!in_tabs, |this| {
                    this.child(tool(
                        "terminals",
                        IconName::PanelBottom,
                        "Terminal (Ctrl+`)",
                        config.show_terminal,
                        act(cx, |this, window, cx| this.toggle(Front::Terminal, window, cx)),
                    ))
                    .child(tool(
                        "browser",
                        IconName::PanelRight,
                        "Browser (Ctrl+Shift+B)",
                        config.show_browser,
                        act(cx, |this, window, cx| this.toggle(Front::Browser, window, cx)),
                    ))
                })
                .child(tool(
                    "layout",
                    IconName::GalleryVerticalEnd,
                    if in_tabs {
                        "Kembali ke panel berdampingan (Ctrl+Shift+M)"
                    } else {
                        "Mode tab: semua sepenuh jendela (Ctrl+Shift+M)"
                    },
                    in_tabs,
                    act(cx, Self::toggle_tabs),
                ))
                .child(tool(
                    "theme",
                    if config.dark { IconName::Sun } else { IconName::Moon },
                    if config.dark { "Tema terang" } else { "Tema gelap" },
                    false,
                    act(cx, |this, _, cx| this.change_theme(cx)),
                )),
        )
    }

    fn toggled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        self.save_soon(cx);
    }

    fn work_pill(&self, index: usize, tab: &OpenTab, cx: &mut Context<Self>) -> Pill {
        let icon = |icon: IconName| Some(Icon::new(icon).small().into_any_element());
        let (id, title, lead): (_, SharedString, _) = match &tab.item {
            Item::File(view) => {
                let file = view.read(cx);
                let lead = if file.dirty {
                    Some(status::dot(cx.theme().warning).into_any_element())
                } else {
                    icon(IconName::FileText)
                };
                (view.entity_id(), file.title(), lead)
            }
            Item::Session(view) => match view.read(cx).info(cx) {
                Some(info) => {
                    let lead = Some(status::session_dot(info, cx).into_any_element());
                    (view.entity_id(), info.title.clone().into(), lead)
                }
                None => (view.entity_id(), "Agen".into(), icon(IconName::Bot)),
            },
            Item::Compare(view) => (view.entity_id(), "Bandingkan".into(), icon(IconName::Frame)),
            Item::Review(view) => {
                let title = match &view.read(cx).target {
                    Target::Folder(path) => format!("Perubahan {}", paths::name(path)),
                    Target::Session(_) => "Perubahan".to_owned(),
                };
                (view.entity_id(), title.into(), icon(IconName::Replace))
            }
        };
        let click = act(cx, move |this, window, cx| {
            this.go_to(Slot::Work(index), window, cx);
        });
        let close = act(cx, move |this, window, cx| this.close_tab(index, window, cx));
        Pill::new(format!("tab-{id}"), title, click)
            .lead(lead)
            .active(index == self.active && self.front() == Front::Work)
            .on_close("Tutup", close)
    }

    fn terminal_pills(&self, cx: &mut Context<Self>) -> Vec<Pill> {
        let (host, sessions) = self.terminal_list(cx);
        let active = self.active_terminal(cx).filter(|_| self.shows_terminals());
        sessions
            .iter()
            .map(|info| {
                let (host, session) = (host.clone(), info.id);
                let click = act(cx, move |this, window, cx| {
                    this.go_to(Slot::Terminal(session), window, cx);
                });
                let close = act(cx, move |this, _, cx| {
                    this.hosts.read(cx).send(&host, Request::Close { session });
                });
                Pill::new(format!("terminal-{session}"), status::terminal_title(&info.title), click)
                    .lead(Some(Icon::new(IconName::SquareTerminal).small().into_any_element()))
                    .active(active.as_ref().is_some_and(|(_, id)| *id == session))
                    .dim(!info.status.is_running())
                    .on_close("Hentikan dan tutup", close)
            })
            .collect()
    }

    /// The tabs of the middle, or with `all` of everything, in the order of
    /// [`Self::slots`].
    fn render_pills(&self, all: bool, cx: &mut Context<Self>) -> Vec<Pill> {
        let mut pills: Vec<Pill> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| self.work_pill(index, tab, cx))
            .collect();
        if all {
            pills.extend(self.terminal_pills(cx));
            let click = act(cx, |this, window, cx| this.go_to(Slot::Browser, window, cx));
            pills.push(
                Pill::new("browser-tab", "Browser", click)
                    .lead(Some(Icon::new(IconName::Globe).small().into_any_element()))
                    .active(self.front() == Front::Browser),
            );
        }
        pills
    }

    fn add_terminal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("add-terminal")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip("Terminal baru (Ctrl+Shift+T)")
            .occlude()
            .on_click(cx.listener(|this, _, window, cx| {
                let (host, folder) = this.current_place(cx);
                this.new_terminal(host, folder, window, cx);
            }))
    }

    /// The open file, agent or review, or the start page.
    fn render_work(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.work_in_view() {
            Some(Item::File(view)) => view.clone().into_any_element(),
            Some(Item::Session(view)) => view.clone().into_any_element(),
            Some(Item::Compare(view)) => view.clone().into_any_element(),
            Some(Item::Review(view)) => view.clone().into_any_element(),
            None => self.render_home(cx).into_any_element(),
        }
    }

    fn render_center(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pills = self.render_pills(false, cx);
        glass::panel(true, cx)
            .flex()
            .flex_col()
            .when(!pills.is_empty(), |this| {
                this.child(div().flex_none().p(px(5.)).child(strip(
                    "tabs",
                    &self.tab_scroll,
                    pills,
                )))
            })
            .child(div().flex_1().min_h_0().child(self.render_work(cx)))
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = self.active_terminal(cx).and_then(|key| self.terminals.get(&key));
        match view {
            Some((view, _)) => div().size_full().p_2().child(view.clone()).into_any_element(),
            None => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Belum ada terminal di host ini.")
                .child(Button::new("first-terminal").small().label("Buka terminal").on_click(
                    cx.listener(|this, _, window, cx| {
                        let (host, folder) = this.current_place(cx);
                        this.new_terminal(host, folder, window, cx);
                    }),
                ))
                .into_any_element(),
        }
    }

    fn render_terminals(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pills = self.terminal_pills(cx);
        glass::panel(true, cx)
            .flex()
            .flex_col()
            .child(
                h_flex()
                    .flex_none()
                    .p(px(5.))
                    .gap_1()
                    .child(strip("terminals", &self.terminal_scroll, pills))
                    .child(self.add_terminal(cx)),
            )
            .child(div().flex_1().min_h_0().child(self.render_terminal(cx)))
    }

    fn render_browser(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Pages have square corners, which stay inside the round ones.
        glass::panel(true, cx).p(px(4.)).child(self.browser.clone())
    }

    /// What fills the window while everything is a tab.
    fn render_front(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.front() {
            Front::Browser => self.render_browser(cx).into_any_element(),
            Front::Terminal => {
                glass::panel(true, cx).child(self.render_terminal(cx)).into_any_element()
            }
            Front::Work | Front::Home => {
                glass::panel(true, cx).child(self.render_work(cx)).into_any_element()
            }
        }
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hosts = self.hosts.read(cx);
        let agents: Vec<&SessionInfo> = hosts
            .list
            .iter()
            .flat_map(|host| &host.sessions)
            .filter(|info| info.agent.is_some())
            .collect();
        let count = |status: SessionStatus| agents.iter().filter(|a| a.status == status).count();
        let (working, waiting) = (count(SessionStatus::Working), count(SessionStatus::NeedsYou));
        let branch = self.explorer.read(cx).branch();
        let position = match self.work_in_view() {
            Some(Item::File(file)) => file.read(cx).cursor(cx),
            _ => None,
        };
        let failed = hosts.list.iter().find_map(|host| match &host.status {
            HostStatus::Failed(error) => {
                Some(format!("{}: {}", host.key, error.lines().next().unwrap_or_default()))
            }
            _ => None,
        });
        StatusBar::new()
            .min_h(px(28.))
            .when(!branch.is_empty(), |bar| bar.left(format!("Branch {branch}")))
            .when_some(failed, |bar, failed| {
                bar.left(div().max_w(px(560.)).truncate().child(failed))
            })
            .when_some(position, |bar, place| {
                bar.right(format!("Baris {}, kolom {}", place.line + 1, place.column + 1))
            })
            .when(waiting > 0, |bar| bar.right(format!("{waiting} agen butuh Anda")))
            .when(working > 0, |bar| bar.right(format!("{working} agen bekerja")))
    }

    /// Keeps the sizes the panels were dragged to.
    fn keep_sizes(&mut self, cx: &mut Context<Self>) {
        let split = !self.in_tabs();
        let all = split && self.config.show_side && self.config.show_browser;
        // While a panel is hidden the others fill its place, which is not a
        // size anyone chose.
        let columns = self.columns.read(cx).sizes().clone();
        if let [side, _, browser] = columns[..] {
            if split && self.config.show_side {
                self.config.side_width = side.into();
            }
            if all {
                self.config.browser_width = browser.into();
            }
        }
        if let [side, _] = self.tab_columns.read(cx).sizes()[..]
            && self.in_tabs()
            && self.shows_side()
        {
            self.config.side_width = side.into();
        }
        if let [_, terminal] = self.rows.read(cx).sizes()[..]
            && split
            && self.config.show_terminal
        {
            self.config.terminal_height = terminal.into();
        }
        if let [_, explorer] = self.side_rows.read(cx).sizes()[..]
            && self.config.active_project.is_some()
        {
            self.config.explorer_height = explorer.into();
        }
        self.save_soon(cx);
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Pages lie over everything the app draws, so they make way.
        let covered = window.has_active_dialog(cx);
        let browser = self.browser.clone();
        window.defer(cx, move |window, cx| {
            browser.update(cx, |browser, cx| browser.set_covered(covered, window, cx));
        });

        let config = &self.config;
        let (show_side, in_tabs) = (self.shows_side(), self.in_tabs());
        let resized = |cx: &mut Context<Self>| {
            let this = cx.weak_entity();
            move |_: &Entity<ResizableState>, _: &mut Window, cx: &mut App| {
                let this = this.clone();
                cx.defer(move |cx| drop(this.update(cx, |this, cx| this.keep_sizes(cx))));
            }
        };
        let framed = |panel: AnyElement| div().size_full().p(GAP).child(panel);
        let projects = glass::panel(false, cx).child(self.render_projects(cx)).into_any_element();
        let files = glass::panel(false, cx).py_1().child(self.explorer.clone()).into_any_element();
        let side = v_resizable("side")
            .with_handle_appearance(glass::grip())
            .with_state(&self.side_rows)
            .child(resizable_panel().size_range(px(80.)..Pixels::MAX).child(framed(projects)))
            .child(
                resizable_panel()
                    .size(px(config.explorer_height))
                    .size_range(px(100.)..Pixels::MAX)
                    .visible(config.active_project.is_some())
                    .child(framed(files)),
            )
            .on_resize(resized(cx));
        let side = resizable_panel()
            .size(px(config.side_width))
            .size_range(px(180.)..px(600.))
            .fixed()
            .visible(show_side)
            .child(side);
        let columns = if in_tabs {
            let front = self.render_front(cx);
            h_resizable("tab-columns")
                .with_handle_appearance(glass::grip())
                .with_state(&self.tab_columns)
                .child(side)
                .child(resizable_panel().size_range(px(300.)..Pixels::MAX).child(framed(front)))
                .on_resize(resized(cx))
        } else {
            let work = self.render_center(cx).into_any_element();
            let terminals = self.render_terminals(cx).into_any_element();
            let center = v_resizable("center")
                .with_handle_appearance(glass::grip())
                .with_state(&self.rows)
                .child(resizable_panel().size_range(px(120.)..Pixels::MAX).child(framed(work)))
                .child(
                    resizable_panel()
                        .size(px(config.terminal_height))
                        .size_range(px(80.)..Pixels::MAX)
                        .fixed()
                        .visible(config.show_terminal)
                        .child(framed(terminals)),
                )
                .on_resize(resized(cx));
            let pages = self.render_browser(cx).into_any_element();
            h_resizable("columns")
                .with_handle_appearance(glass::grip())
                .with_state(&self.columns)
                .child(side)
                .child(resizable_panel().size_range(px(300.)..Pixels::MAX).child(center))
                .child(
                    resizable_panel()
                        .size(px(config.browser_width))
                        .size_range(px(280.)..Pixels::MAX)
                        .fixed()
                        .visible(config.show_browser)
                        .child(framed(pages)),
                )
                .on_resize(resized(cx))
        };
        // The picture is made even by the theme's own colour, so that text on
        // the glass reads the same over any wallpaper.
        let theme = cx.theme();
        let veil = theme.background.opacity(if theme.is_dark() { 0.22 } else { 0.10 });
        let backdrop = self.picture.clone().map(|picture| {
            div()
                .absolute()
                .inset_0()
                .child(img(picture).size_full().object_fit(ObjectFit::Cover))
                .child(div().absolute().inset_0().bg(veil))
        });

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &ToggleSide, window, cx| this.toggle_side(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleTabs, window, cx| this.toggle_tabs(window, cx)))
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &GoHome, window, cx| this.go_home(window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowPalette, window, cx| this.show_palette(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleBrowser, window, cx| {
                this.toggle(Front::Browser, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.toggle(Front::Terminal, window, cx);
                // Beside other work too, as it was asked for.
                let shown = this.active_terminal(cx).filter(|_| this.shows_terminals());
                if let Some((view, _)) = shown.and_then(|key| this.terminals.get(&key)) {
                    cx.focus_view(&view.clone(), window);
                }
            }))
            .on_action(cx.listener(|this, _: &NewTerminal, window, cx| {
                let (host, folder) = this.current_place(cx);
                this.new_terminal(host, folder, window, cx);
            }))
            .on_action(cx.listener(|this, _: &StartAgent, window, cx| this.new_agent(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                // Terminals only close by their button, as that ends them.
                if this.front() == Front::Work {
                    this.close_tab(this.active, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.step(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| {
                this.reveal(Front::Browser);
                this.toggled(window, cx);
                this.browser.update(cx, |browser, cx| browser.focus_address(window, cx));
            }))
            .on_action(cx.listener(|this, _: &FocusExplorer, window, cx| {
                this.show_side(true);
                this.toggled(window, cx);
                cx.focus_view(&this.explorer.clone(), window);
            }))
            .on_action(cx.listener(|this, _: &LargerText, _, cx| this.change_text_size(1., cx)))
            .on_action(cx.listener(|this, _: &SmallerText, _, cx| this.change_text_size(-1., cx)))
            .children(backdrop)
            .child(self.render_title(cx))
            .child(
                div().flex_1().min_h_0().px(GAP).when(in_tabs, |this| this.pb(GAP)).child(columns),
            )
            .when(!in_tabs, |this| this.child(self.render_status(cx)))
    }
}

/// A host from what someone typed, or why it isn't one.
fn ssh_host(text: &str) -> Result<HostSpec, String> {
    HostSpec::ssh(text).map_err(|_| "Tulis alamat SSH seperti nama@alamat.".to_owned())
}
