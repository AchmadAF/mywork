//! The window: projects and files on the left, work in the middle with the
//! terminals below it, and the browser on the right.

mod side;

use std::{collections::HashMap, path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, IconName, Selectable as _, Sizable as _, Theme, ThemeMode, TitleBar,
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
        status_bar::StatusBar,
        tab::{Tab, TabBar},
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
    config::{Config, Project, SavedTab, SavedWindow},
    dialogs,
    explorer::Explorer,
    file_tab::FileTab,
    hosts::{HostKey, Hosts, HostsEvent, Wish},
    new_agent::{NewAgent, NewAgentEvent},
    paths::{self, Place},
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
    /// The plain terminals that were looked at.
    terminals: HashMap<SessionKey, (Entity<TerminalView>, Subscription)>,
    active_terminal: HashMap<HostKey, SessionId>,
    columns: Entity<ResizableState>,
    rows: Entity<ResizableState>,
    side_rows: Entity<ResizableState>,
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
            terminals: HashMap::new(),
            active_terminal: HashMap::new(),
            columns: cx.new(|_| ResizableState::default()),
            rows: cx.new(|_| ResizableState::default()),
            side_rows: cx.new(|_| ResizableState::default()),
            wsl: Vec::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        for spec in this.config.hosts.clone() {
            this.hosts.update(cx, |hosts, cx| hosts.add(spec, cx));
        }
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
        this.show_project(this.config.active_project.clone(), cx);
        this.sync(window, cx);

        let wsl = cx.background_spawn(async { wsl_distributions() });
        cx.spawn(async move |this, cx| {
            let wsl = wsl.await;
            let _ = this.update(cx, |this, _| this.wsl = wsl);
        })
        .detach();

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        window.focus(&this.focus, cx);
        this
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
        self.tab_scroll.scroll_to_item(self.active);
        self.sync(window, cx);
        self.focus_active(window, cx);
        self.save_soon(cx);
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active).map(|tab| &tab.item) {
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
                if self.active == index {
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
        self.select(self.active, window, cx);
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
        self.config.show_terminal = true;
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
            let visible = index == self.active;
            match &tab.item {
                Item::Session(tab) => tab.update(cx, |tab, cx| tab.set_visible(visible, cx)),
                Item::Compare(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
                Item::Review(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
                Item::File(_) => {}
            }
        }
        let shown = self.active_terminal(cx).filter(|_| self.config.show_terminal);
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
        let shown = self.config.show_browser;
        self.browser.update(cx, |browser, cx| browser.set_shown(shown, window, cx));
        self.mark_seen(window, cx);
        cx.notify();
    }

    /// Tells the daemon that a finished turn was looked at.
    fn mark_seen(&self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        if let Some(Item::Session(tab)) = self.tabs.get(self.active).map(|tab| &tab.item) {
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
        let in_view = match self.tabs.get(self.active).map(|tab| &tab.item) {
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
        self.config.show_browser = true;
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

    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let config = &self.config;
        let toggle = |id: &'static str, icon: IconName, tip: &'static str, on: bool| {
            Button::new(id).ghost().small().icon(icon).tooltip(tip).selected(on)
        };
        let dark = config.dark;
        let project = config.active_project.as_ref().map_or("Ruang".to_owned(), |project| {
            let host = self.hosts.read(cx).get(&project.host).map(|host| host.spec.label());
            format!("{} — {}", paths::name(&project.path), host.unwrap_or_default())
        });
        TitleBar::new().child(
            h_flex()
                .w_full()
                .pr_2()
                .gap_1()
                .child(div().text_sm().child(project))
                .child(div().flex_1())
                .child(
                    Button::new("new-agent")
                        .small()
                        .primary()
                        .icon(IconName::Bot)
                        .label("Agen baru")
                        .on_click(cx.listener(|this, _, window, cx| this.new_agent(window, cx))),
                )
                .child(
                    toggle("side", IconName::PanelLeft, "Proyek (Ctrl+Shift+S)", config.show_side)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.config.show_side = !this.config.show_side;
                            this.toggled(window, cx);
                        })),
                )
                .child(
                    toggle(
                        "terminals",
                        IconName::PanelBottom,
                        "Terminal (Ctrl+`)",
                        config.show_terminal,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.config.show_terminal = !this.config.show_terminal;
                        this.toggled(window, cx);
                    })),
                )
                .child(
                    toggle(
                        "browser",
                        IconName::PanelRight,
                        "Browser (Ctrl+Shift+B)",
                        config.show_browser,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.config.show_browser = !this.config.show_browser;
                        this.toggled(window, cx);
                    })),
                )
                .child(
                    Button::new("theme")
                        .ghost()
                        .small()
                        .icon(if dark { IconName::Sun } else { IconName::Moon })
                        .tooltip(if dark { "Tema terang" } else { "Tema gelap" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.config.dark = !dark;
                            let mode = if dark { ThemeMode::Light } else { ThemeMode::Dark };
                            Theme::change(mode, Some(window), cx);
                            this.save_soon(cx);
                        })),
                ),
        )
    }

    fn toggled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        self.save_soon(cx);
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("tabs")
            .selected_index(self.active)
            .menu(true)
            .max_width(px(220.))
            .track_scroll(&self.tab_scroll)
            .on_click(cx.listener(|this, index: &usize, window, cx| {
                this.select(*index, window, cx);
            }))
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let (title, mark): (SharedString, Option<AnyElement>) = match &tab.item {
                    Item::File(file) => {
                        let file = file.read(cx);
                        let mark = file
                            .dirty
                            .then(|| status::dot(cx.theme().foreground).into_any_element());
                        (file.title(), mark)
                    }
                    Item::Session(tab) => match tab.read(cx).info(cx) {
                        Some(info) => (
                            info.title.clone().into(),
                            Some(status::session_dot(info, cx).into_any_element()),
                        ),
                        None => ("Agen".into(), None),
                    },
                    Item::Compare(_) => ("Bandingkan".into(), None),
                    Item::Review(view) => match &view.read(cx).target {
                        Target::Folder(path) => {
                            (format!("Perubahan {}", paths::name(path)).into(), None)
                        }
                        Target::Session(_) => ("Perubahan".into(), None),
                    },
                };
                Tab::new()
                    .label(title)
                    .when_some(mark, |tab, mark| tab.prefix(div().pl_2().child(mark)))
                    .suffix(
                        Button::new(("close-tab", index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, window, cx);
                            })),
                    )
            }))
    }

    fn render_center(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let content = match self.tabs.get(self.active).map(|tab| &tab.item) {
            Some(Item::File(view)) => view.clone().into_any_element(),
            Some(Item::Session(view)) => view.clone().into_any_element(),
            Some(Item::Compare(view)) => view.clone().into_any_element(),
            Some(Item::Review(view)) => view.clone().into_any_element(),
            None => {
                let line = |keys: &'static str, text: &'static str| {
                    h_flex().gap_3().child(div().w(px(120.)).text_right().child(keys)).child(text)
                };
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(line("Ctrl+Shift+N", "Agen baru"))
                    .child(line("Ctrl+Shift+T", "Terminal baru"))
                    .child(line("Ctrl+Shift+E", "Pindah ke file"))
                    .child(line("Ctrl+Shift+B", "Buka atau tutup browser"))
                    .child(line("Ctrl+`", "Buka atau tutup terminal"))
                    .into_any_element()
            }
        };
        v_flex()
            .size_full()
            .bg(theme.background)
            .when(!self.tabs.is_empty(), |this| this.child(self.render_tabs(cx)))
            .child(div().flex_1().min_h_0().child(content))
    }

    fn render_terminals(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (host, sessions) = self.terminal_list(cx);
        let active = self.active_terminal(cx);
        let selected = sessions
            .iter()
            .position(|info| active.as_ref().is_some_and(|(_, id)| *id == info.id))
            .unwrap_or(0);
        let ids: Vec<SessionId> = sessions.iter().map(|info| info.id).collect();
        let view = active.and_then(|key| self.terminals.get(&key)).map(|(view, _)| view.clone());
        let theme = cx.theme();
        let clicked = host.clone();
        let tabs = TabBar::new("terminals")
            .min_h(px(32.))
            .max_width(px(200.))
            .selected_index(selected)
            .on_click(cx.listener(move |this, index: &usize, window, cx| {
                if let Some(session) = ids.get(*index) {
                    this.show_terminal(clicked.clone(), *session, window, cx);
                }
            }))
            .children(sessions.iter().map(|info| {
                let (host, session) = (host.clone(), info.id);
                let ended = !info.status.is_running();
                Tab::new()
                    .label(status::terminal_title(&info.title))
                    .when(ended, |tab| tab.opacity(0.6))
                    .suffix(
                        Button::new(("close-terminal", session))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Hentikan dan tutup")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.hosts.read(cx).send(&host, Request::Close { session });
                            })),
                    )
            }))
            .suffix(
                Button::new("add-terminal")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip("Terminal baru (Ctrl+Shift+T)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let (host, folder) = this.current_place(cx);
                        this.new_terminal(host, folder, window, cx);
                    })),
            );
        v_flex()
            .size_full()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(tabs)
            .child(
                div().flex_1().min_h_0().child(match view {
                    Some(view) => view.into_any_element(),
                    None => div()
                        .p_4()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Belum ada terminal di host ini.")
                        .into_any_element(),
                }),
            )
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
        let position = match self.tabs.get(self.active).map(|tab| &tab.item) {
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
        let all = self.config.show_side && self.config.show_browser;
        // While a panel is hidden the others fill its place, which is not a
        // size anyone chose.
        let columns = self.columns.read(cx).sizes().clone();
        if let [side, _, browser] = columns[..] {
            if self.config.show_side {
                self.config.side_width = side.into();
            }
            if all {
                self.config.browser_width = browser.into();
            }
        }
        if let [_, terminal] = self.rows.read(cx).sizes()[..]
            && self.config.show_terminal
        {
            self.config.terminal_height = terminal.into();
        }
        if let [_, explorer] = self.side_rows.read(cx).sizes()[..] {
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
        let (show_side, show_terminal) = (config.show_side, config.show_terminal);
        let show_browser = config.show_browser;
        let resized = |cx: &mut Context<Self>| {
            let this = cx.weak_entity();
            move |_: &Entity<ResizableState>, _: &mut Window, cx: &mut App| {
                let this = this.clone();
                cx.defer(move |cx| drop(this.update(cx, |this, cx| this.keep_sizes(cx))));
            }
        };
        let side = v_resizable("side")
            .with_state(&self.side_rows)
            .child(
                resizable_panel().size_range(px(80.)..Pixels::MAX).child(self.render_projects(cx)),
            )
            .child(
                resizable_panel()
                    .size(px(config.explorer_height))
                    .size_range(px(100.)..Pixels::MAX)
                    .child(self.explorer.clone()),
            )
            .on_resize(resized(cx));
        let center = v_resizable("center")
            .with_state(&self.rows)
            .child(
                resizable_panel().size_range(px(120.)..Pixels::MAX).child(self.render_center(cx)),
            )
            .child(
                resizable_panel()
                    .size(px(config.terminal_height))
                    .size_range(px(80.)..Pixels::MAX)
                    .fixed()
                    .visible(show_terminal)
                    .child(self.render_terminals(cx)),
            )
            .on_resize(resized(cx));
        let columns = h_resizable("columns")
            .with_state(&self.columns)
            .child(
                resizable_panel()
                    .size(px(config.side_width))
                    .size_range(px(180.)..px(600.))
                    .fixed()
                    .visible(show_side)
                    .child(side),
            )
            .child(resizable_panel().size_range(px(300.)..Pixels::MAX).child(center))
            .child(
                resizable_panel()
                    .size(px(config.browser_width))
                    .size_range(px(280.)..Pixels::MAX)
                    .fixed()
                    .visible(show_browser)
                    .child(self.browser.clone()),
            )
            .on_resize(resized(cx));

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &ToggleSide, window, cx| {
                this.config.show_side = !this.config.show_side;
                this.toggled(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBrowser, window, cx| {
                this.config.show_browser = !this.config.show_browser;
                this.toggled(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.config.show_terminal = !this.config.show_terminal;
                this.toggled(window, cx);
                let shown = this.active_terminal(cx).filter(|_| this.config.show_terminal);
                match shown.and_then(|key| this.terminals.get(&key)) {
                    Some((view, _)) => cx.focus_view(&view.clone(), window),
                    None => this.focus_active(window, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &NewTerminal, window, cx| {
                let (host, folder) = this.current_place(cx);
                this.new_terminal(host, folder, window, cx);
            }))
            .on_action(cx.listener(|this, _: &StartAgent, window, cx| this.new_agent(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_tab(this.active, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                if !this.tabs.is_empty() {
                    this.select((this.active + 1) % this.tabs.len(), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                if !this.tabs.is_empty() {
                    let count = this.tabs.len();
                    this.select((this.active + count - 1) % count, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| {
                this.config.show_browser = true;
                this.toggled(window, cx);
                this.browser.update(cx, |browser, cx| browser.focus_address(window, cx));
            }))
            .on_action(cx.listener(|this, _: &FocusExplorer, window, cx| {
                this.config.show_side = true;
                this.toggled(window, cx);
                cx.focus_view(&this.explorer.clone(), window);
            }))
            .on_action(cx.listener(|this, _: &LargerText, _, cx| this.change_text_size(1., cx)))
            .on_action(cx.listener(|this, _: &SmallerText, _, cx| this.change_text_size(-1., cx)))
            .child(self.render_title(cx))
            .child(div().flex_1().min_h_0().child(columns))
            .child(self.render_status(cx))
    }
}

/// A host from what someone typed, or why it isn't one.
fn ssh_host(text: &str) -> Result<HostSpec, String> {
    HostSpec::ssh(text).map_err(|_| "Tulis alamat SSH seperti nama@alamat.".to_owned())
}
