//! The hosts in use, with what their daemons last said.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    process::{Child, Stdio},
    sync::{Arc, Mutex},
};

use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::*;
use ruang_client::{Forwards, Host, HostEvent, HostSpec, HostStatus, REMOTE_RUANGD, local_port};
use ruang_proto::{
    AgentInfo, Event, HostInfo, Request, Response, SessionId, SessionInfo, SessionStatus,
};

use crate::config::Tunnel;

/// Names a host in the app and in its settings, such as `wsl:Ubuntu`.
pub type HostKey = SharedString;

pub fn key(spec: &HostSpec) -> HostKey {
    match spec {
        HostSpec::Local => "local".into(),
        HostSpec::Wsl { distribution } => format!("wsl:{distribution}").into(),
        HostSpec::Ssh { target } => format!("ssh:{target}").into(),
    }
}

pub struct HostState {
    pub key: HostKey,
    pub spec: HostSpec,
    pub status: HostStatus,
    pub sessions: Vec<SessionInfo>,
    pub agents: Vec<AgentInfo>,
    host: Arc<Host>,
    /// The paths each view wants to hear about.
    watches: HashMap<EntityId, Vec<String>>,
    keepalive: Option<Child>,
}

impl HostState {
    pub fn info(&self) -> Option<&HostInfo> {
        match &self.status {
            HostStatus::Connected { info, .. } => Some(info),
            _ => None,
        }
    }

    pub fn home(&self) -> String {
        self.info().map(|info| info.home.clone()).unwrap_or_default()
    }

    /// WSL stops when no program started from Windows is left in it, so one
    /// stays there for as long as sessions run.
    fn keep_alive(&mut self) {
        let HostSpec::Wsl { .. } = self.spec else { return };
        let running = self.sessions.iter().any(|session| session.status.is_running());
        let kept = self
            .keepalive
            .as_mut()
            .is_some_and(|child| child.try_wait().is_ok_and(|ended| ended.is_none()));
        if !running || kept {
            return;
        }
        let Some(remote) = self.spec.remote() else { return };
        self.keepalive = remote
            .command(&format!("exec {REMOTE_RUANGD} keepalive"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
}

pub enum HostsEvent {
    /// A host connected, or connected again: views load what they show anew.
    Connected(HostKey),
    Disconnected(HostKey),
    /// A session is new or changed. `before` is what it was.
    Session {
        host: HostKey,
        before: Option<SessionStatus>,
        info: SessionInfo,
    },
    SessionRemoved {
        host: HostKey,
        session: SessionId,
    },
    Output {
        host: HostKey,
        session: SessionId,
        reset: bool,
        data: Vec<u8>,
    },
    Copy {
        text: String,
    },
    Files {
        host: HostKey,
        paths: Vec<String>,
    },
}

/// Keeps one entry for each port of a host.
fn remember(tunnels: &mut Vec<Tunnel>, tunnel: Tunnel) {
    tunnels.retain(|known| known.host != tunnel.host || known.port != tunnel.port);
    tunnels.push(tunnel);
}

pub struct Hosts {
    pub list: Vec<HostState>,
    assets: PathBuf,
    forwards: Arc<Mutex<Forwards>>,
    /// The ports opened, apart from `forwards` as that is held while one opens.
    tunnels: Arc<Mutex<Vec<Tunnel>>>,
}

impl EventEmitter<HostsEvent> for Hosts {}

impl Hosts {
    pub fn new(assets: PathBuf, tunnels: Vec<Tunnel>) -> Self {
        let tunnels = Arc::new(Mutex::new(tunnels));
        Self { list: Vec::new(), assets, forwards: Arc::default(), tunnels }
    }

    pub fn add(&mut self, spec: HostSpec, cx: &mut Context<Self>) -> HostKey {
        let key = key(&spec);
        if self.get(&key).is_some() {
            return key;
        }
        let (sender, mut events) = mpsc::unbounded();
        let host = Host::connect(spec.clone(), self.assets.clone(), move |event| {
            let _ = sender.unbounded_send(event);
        });
        self.list.push(HostState {
            key: key.clone(),
            spec,
            status: HostStatus::Connecting,
            sessions: Vec::new(),
            agents: Vec::new(),
            host,
            watches: HashMap::new(),
            keepalive: None,
        });
        cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                while let Some(event) = events.next().await {
                    if this.update(cx, |this, cx| this.handle(&key, event, cx)).is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
        cx.notify();
        key
    }

    pub fn remove(&mut self, key: &HostKey, cx: &mut Context<Self>) {
        self.list.retain(|host| host.key != *key);
        cx.notify();
    }

    pub fn get(&self, key: &str) -> Option<&HostState> {
        self.list.iter().find(|host| host.key.as_ref() == key)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut HostState> {
        self.list.iter_mut().find(|host| host.key.as_ref() == key)
    }

    pub fn session(&self, key: &str, session: SessionId) -> Option<&SessionInfo> {
        self.get(key)?.sessions.iter().find(|info| info.id == session)
    }

    pub fn is_connected(&self, key: &str) -> bool {
        self.get(key).is_some_and(|host| host.info().is_some())
    }

    /// Whether the host's daemon is the one that came with this app.
    pub fn is_current(&self, key: &str) -> bool {
        self.get(key).is_some_and(|host| {
            matches!(host.status, HostStatus::Connected { outdated: false, .. })
        })
    }

    pub fn reconnect(&self, key: &str) {
        if let Some(host) = self.get(key) {
            host.host.reconnect();
        }
    }

    pub fn restart_daemon(&self, key: &str) {
        if let Some(host) = self.get(key) {
            host.host.restart_daemon();
        }
    }

    pub fn request(
        &self,
        key: &str,
        request: Request,
    ) -> impl Future<Output = Result<Response, String>> + Send + use<> {
        let answer = self.get(key).map(|host| host.host.request(request));
        async move {
            match answer {
                Some(answer) => answer.await,
                None => Err("the host was removed".to_owned()),
            }
        }
    }

    /// For a request whose answer doesn't matter.
    pub fn send(&self, key: &str, request: Request) {
        drop(self.request(key, request));
    }

    /// Sets the paths `view` hears about, instead of those it had.
    pub fn watch(&mut self, key: &str, view: EntityId, paths: Vec<String>) {
        let Some(host) = self.get_mut(key) else { return };
        let before = if paths.is_empty() {
            host.watches.remove(&view)
        } else {
            host.watches.insert(view, paths.clone())
        };
        if before.unwrap_or_default() != paths {
            Self::send_watches(host);
        }
    }

    fn send_watches(host: &HostState) {
        let paths: BTreeSet<&String> = host.watches.values().flatten().collect();
        let paths = paths.into_iter().cloned().collect();
        drop(host.host.request(Request::Watch { paths }));
    }

    /// How many agents work on this laptop now.
    pub fn local_agents(&self) -> usize {
        self.list
            .iter()
            .filter(|host| !matches!(host.spec, HostSpec::Ssh { .. }))
            .flat_map(|host| &host.sessions)
            .filter(|session| session.agent.is_some() && session.status.is_running())
            .count()
    }

    /// The address at which this device reaches `url` of a host. For one by
    /// SSH, its port is opened here first.
    pub fn reachable(&self, key: &str, url: String, cx: &App) -> Task<anyhow::Result<String>> {
        let target = match self.get(key).map(|host| &host.spec) {
            Some(HostSpec::Ssh { target }) if local_port(&url).is_some() => target.clone(),
            _ => return Task::ready(Ok(url)),
        };
        let (forwards, tunnels) = (self.forwards.clone(), self.tunnels.clone());
        let host = key.to_owned();
        cx.background_spawn(async move {
            let Some((scheme, port, path)) = local_port(&url) else { return Ok(url) };
            let local = forwards.lock().unwrap().open(&target, port)?;
            remember(&mut tunnels.lock().unwrap(), Tunnel { host, port, local });
            Ok(format!("{scheme}://localhost:{local}{path}"))
        })
    }

    /// The ports opened that `used` says are still needed here.
    pub fn tunnels(&self, used: impl Fn(u16) -> bool) -> Vec<Tunnel> {
        self.tunnels.lock().unwrap().iter().filter(|tunnel| used(tunnel.local)).cloned().collect()
    }

    /// Opens ports of a host again, once it is back. Gives the ports they had
    /// here and the ones they have now.
    pub fn reopen(&self, key: &str, needed: Vec<Tunnel>, cx: &App) -> Task<Vec<(u16, u16)>> {
        let Some(HostSpec::Ssh { target }) = self.get(key).map(|host| host.spec.clone()) else {
            return Task::ready(Vec::new());
        };
        let (forwards, tunnels) = (self.forwards.clone(), self.tunnels.clone());
        let host = key.to_owned();
        cx.background_spawn(async move {
            let mut opened = Vec::new();
            for Tunnel { port, local: before, .. } in needed.into_iter().filter(|t| t.host == host)
            {
                let mut forwards = forwards.lock().unwrap();
                if let Ok(local) = forwards.reopen(&target, port, before) {
                    let tunnel = Tunnel { host: host.clone(), port, local };
                    remember(&mut tunnels.lock().unwrap(), tunnel);
                    opened.push((before, local));
                }
            }
            opened
        })
    }

    fn handle(&mut self, key: &HostKey, event: HostEvent, cx: &mut Context<Self>) {
        let Some(host) = self.get_mut(key) else { return };
        match event {
            HostEvent::Status(status) => {
                let was_connected = host.info().is_some();
                host.status = status;
                let connected = host.info().is_some();
                cx.notify();
                if connected {
                    Self::send_watches(host);
                    self.load(key, cx);
                } else if was_connected {
                    cx.emit(HostsEvent::Disconnected(key.clone()));
                }
            }
            HostEvent::Event(event) => self.handle_event(key, event, cx),
        }
    }

    fn load(&self, key: &HostKey, cx: &mut Context<Self>) {
        let sessions = self.request(key, Request::ListSessions);
        let agents = self.request(key, Request::ListAgents);
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(Response::Sessions(sessions)) = sessions.await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(host) = this.get_mut(&key) {
                        host.sessions = sessions;
                        host.keep_alive();
                    }
                    cx.emit(HostsEvent::Connected(key.clone()));
                    cx.notify();
                });
            }
            // Slower, as it looks for each agent's program.
            if let Ok(Response::Agents(agents)) = agents.await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(host) = this.get_mut(&key) {
                        host.agents = agents;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn handle_event(&mut self, key: &HostKey, event: Event, cx: &mut Context<Self>) {
        let Some(host) = self.get_mut(key) else { return };
        let key = key.clone();
        match event {
            Event::SessionChanged(info) => {
                let known = host.sessions.iter_mut().find(|session| session.id == info.id);
                let before = match known {
                    Some(known) => {
                        let before = known.status;
                        *known = info.clone();
                        Some(before)
                    }
                    None => {
                        host.sessions.push(info.clone());
                        None
                    }
                };
                host.keep_alive();
                cx.emit(HostsEvent::Session { host: key, before, info });
                cx.notify();
            }
            Event::SessionRemoved(session) => {
                host.sessions.retain(|info| info.id != session);
                cx.emit(HostsEvent::SessionRemoved { host: key, session });
                cx.notify();
            }
            Event::Output { session, reset, data } => {
                cx.emit(HostsEvent::Output { host: key, session, reset, data });
            }
            Event::Copy { text, .. } => cx.emit(HostsEvent::Copy { text }),
            Event::FilesChanged { paths } => cx.emit(HostsEvent::Files { host: key, paths }),
        }
    }
}

/// What child views ask of the workspace around them.
#[derive(Clone)]
pub enum Wish {
    /// An address as a host knows it.
    OpenUrl {
        host: HostKey,
        url: String,
    },
    OpenFile {
        host: HostKey,
        path: String,
        place: Option<crate::paths::Place>,
    },
    OpenTerminal {
        host: HostKey,
        folder: String,
    },
    OpenSession {
        host: HostKey,
        session: SessionId,
    },
    Compare {
        host: HostKey,
        group: u64,
    },
    /// Asks for a name, then does something with it.
    Prompt {
        title: String,
        value: String,
        done: PromptDone,
    },
    Confirm {
        title: String,
        text: String,
        button: String,
        done: ConfirmDone,
    },
    Error(String),
    Info(String),
    /// Serves the active project and shows it in the browser.
    LiveServer,
    /// Something the workspace shows of the view changed.
    Changed,
}

pub type PromptDone = std::rc::Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type ConfirmDone = std::rc::Rc<dyn Fn(&mut Window, &mut App)>;
