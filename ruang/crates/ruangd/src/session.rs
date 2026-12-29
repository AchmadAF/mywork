//! Sessions: programs on terminals that the daemon holds.

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ruang_proto::{
    AgentHook, AgentSession, Event, NewSession, PermissionMode, ServerMessage, SessionId,
    SessionInfo, SessionStatus, StartAgents, Transcript, Worktree,
};
use ruang_term::{Emulator, TermEvent, alacritty_terminal::term::TermMode, encode_paste};
use serde::{Deserialize, Serialize};

use crate::{
    agents::{self, Agent, Launch, Reports, Start},
    git,
    hook::SESSION_VARIABLE,
    transcript,
};

const SCROLLBACK: usize = 2000;
/// A client further behind than this gets the screen again instead of all the
/// output it missed.
const MAX_QUEUED: usize = 2 << 20;
/// How long an agent that shows no activity counts as working.
const QUIET: Duration = Duration::from_secs(12);
/// How long an agent's screen settles before a prompt is typed into it.
const SETTLE: Duration = Duration::from_millis(1500);

/// A connected app, and what waits to be sent to it.
#[derive(Clone)]
pub struct Client {
    pub id: u64,
    sender: mpsc::Sender<ServerMessage>,
    queued: Arc<AtomicUsize>,
}

impl Client {
    pub fn new(id: u64) -> (Self, ClientQueue) {
        let (sender, receiver) = mpsc::channel();
        let queued = Arc::new(AtomicUsize::new(0));
        (Self { id, sender, queued: queued.clone() }, ClientQueue { receiver, queued })
    }

    pub fn send(&self, message: ServerMessage) {
        self.queued.fetch_add(size(&message), Ordering::Relaxed);
        // A client that is gone is removed by its own thread.
        let _ = self.sender.send(message);
    }

    fn is_behind(&self) -> bool {
        self.queued.load(Ordering::Relaxed) > MAX_QUEUED
    }
}

pub struct ClientQueue {
    receiver: mpsc::Receiver<ServerMessage>,
    queued: Arc<AtomicUsize>,
}

impl ClientQueue {
    pub fn next(&self) -> Option<ServerMessage> {
        let message = self.receiver.recv().ok()?;
        self.queued.fetch_sub(size(&message), Ordering::Relaxed);
        Some(message)
    }
}

fn size(message: &ServerMessage) -> usize {
    match message {
        ServerMessage::Event(Event::Output { data, .. }) => data.len(),
        _ => 0,
    }
}

struct Viewer {
    client: Client,
    /// Missed output, so it needs the whole screen before anything else.
    behind: bool,
    /// Began while the alternate screen covered the primary one, whose
    /// contents it was never sent.
    lacks_primary: bool,
}

struct Program {
    master: Box<dyn MasterPty + Send>,
    input: mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pid: Option<u32>,
}

/// What of a session is kept on disk.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    info: SessionInfo,
    command: Vec<String>,
}

struct State {
    info: SessionInfo,
    command: Vec<String>,
    emulator: Emulator,
    cols: u16,
    rows: u16,
    program: Option<Program>,
    /// Counts the programs run, so that the threads of one that ended leave
    /// the next alone.
    generation: u64,
    viewers: Vec<Viewer>,
    last_output: Instant,
    /// Whether the agent ever reported its state itself.
    reported: bool,
    /// The first prompt, for an agent that has to have it typed in.
    typed: Option<String>,
    renamed: bool,
}

pub struct Session {
    pub id: SessionId,
    state: Mutex<State>,
    transcript: Mutex<transcript::Reader>,
    started: SystemTime,
}

pub struct Sessions {
    sessions: Mutex<BTreeMap<SessionId, Arc<Session>>>,
    clients: Mutex<Vec<Client>>,
    next: AtomicU64,
    dir: PathBuf,
    changed: AtomicBool,
    saving: Mutex<()>,
}

impl Sessions {
    /// Loads the sessions of an earlier daemon. Their programs ended with it.
    pub fn load(dir: PathBuf) -> Arc<Self> {
        let saved: Vec<Saved> = fs::read_to_string(dir.join("sessions.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let next = saved.iter().map(|saved| saved.info.id + 1).max().unwrap_or(1);
        let sessions = saved
            .into_iter()
            .map(|mut saved| {
                if saved.info.status.is_running() {
                    saved.info.status = SessionStatus::Exited(None);
                }
                (saved.info.id, Arc::new(Session::new(saved.info, saved.command, 80, 24)))
            })
            .collect();
        let sessions = Arc::new(Self {
            sessions: Mutex::new(sessions),
            clients: Mutex::default(),
            next: AtomicU64::new(next),
            dir,
            changed: AtomicBool::new(false),
            saving: Mutex::default(),
        });
        let weak = Arc::downgrade(&sessions);
        thread::spawn(move || {
            while let Some(sessions) = weak.upgrade() {
                sessions.tick();
                drop(sessions);
                thread::sleep(Duration::from_millis(250));
            }
        });
        sessions
    }

    pub fn add_client(&self, client: Client) {
        self.clients.lock().unwrap().push(client);
    }

    pub fn remove_client(&self, id: u64) {
        self.clients.lock().unwrap().retain(|client| client.id != id);
        for session in self.all() {
            session.lock().viewers.retain(|viewer| viewer.client.id != id);
        }
    }

    fn broadcast(&self, event: Event) {
        for client in self.clients.lock().unwrap().iter() {
            client.send(ServerMessage::Event(event.clone()));
        }
    }

    /// Tells everyone about a change. Called with the state locked, so that
    /// clients hear of changes in the order they happened.
    fn announce(&self, state: &State) {
        self.changed.store(true, Ordering::Relaxed);
        self.broadcast(Event::SessionChanged(state.info.clone()));
    }

    fn all(&self) -> Vec<Arc<Session>> {
        self.sessions.lock().unwrap().values().cloned().collect()
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        self.all().iter().map(|session| session.lock().info.clone()).collect()
    }

    pub fn get(&self, id: SessionId) -> Result<Arc<Session>> {
        self.sessions.lock().unwrap().get(&id).cloned().context("the session is gone")
    }

    pub fn save(&self) {
        let _saving = self.saving.lock().unwrap();
        self.changed.store(false, Ordering::Relaxed);
        let saved: Vec<Saved> = self
            .all()
            .iter()
            .map(|session| {
                let state = session.lock();
                Saved { info: state.info.clone(), command: state.command.clone() }
            })
            .collect();
        let write = || -> Result<()> {
            let temporary = self.dir.join("sessions.json.new");
            fs::write(&temporary, serde_json::to_vec_pretty(&saved)?)?;
            fs::rename(&temporary, self.dir.join("sessions.json"))?;
            Ok(())
        };
        if let Err(error) = write() {
            eprintln!("ruangd: could not save the sessions: {error:#}");
        }
    }

    // Terminals.

    pub fn create(self: &Arc<Self>, new: NewSession) -> Result<SessionInfo> {
        let command = if new.command.is_empty() { default_shell() } else { new.command };
        let title = if new.title.is_empty() { program_name(&command[0]) } else { new.title };
        let info = SessionInfo {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            title,
            cwd: new.cwd,
            status: SessionStatus::Idle,
            unseen: false,
            agent: None,
        };
        let launch = Launch { argv: command.clone(), ..Launch::default() };
        self.add(info, command, launch, new.cols, new.rows)
    }

    fn add(
        self: &Arc<Self>,
        info: SessionInfo,
        command: Vec<String>,
        launch: Launch,
        cols: u16,
        rows: u16,
    ) -> Result<SessionInfo> {
        let session = Arc::new(Session::new(info, command, cols, rows));
        let mut state = session.lock();
        self.run(&session, &mut state, launch)?;
        self.sessions.lock().unwrap().insert(session.id, session.clone());
        self.announce(&state);
        Ok(state.info.clone())
    }

    /// Starts a program on a new terminal of the session.
    fn run(
        self: &Arc<Self>,
        session: &Arc<Session>,
        state: &mut State,
        launch: Launch,
    ) -> Result<()> {
        if !std::path::Path::new(&state.info.cwd).is_dir() {
            bail!("the folder {} does not exist", state.info.cwd);
        }
        let size = PtySize {
            rows: state.rows.max(1),
            cols: state.cols.max(2),
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size)?;
        let mut command = CommandBuilder::from_argv(launch.argv.iter().map(Into::into).collect());
        command.cwd(&state.info.cwd);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "ruang");
        command.env(SESSION_VARIABLE, session.id.to_string());
        // Set when an agent started this daemon, and would make it think that
        // it runs inside itself.
        for variable in ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SESSION_ID"] {
            command.env_remove(variable);
        }
        for (key, value) in &launch.env {
            command.env(key, value);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("could not start {}", launch.argv[0]))?;
        // Held open here, the terminal would never report the program's end.
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;

        state.generation += 1;
        let generation = state.generation;
        let (input, inputs) = mpsc::channel::<Vec<u8>>();
        // Writing waits for the program to read, which must hold up nothing else.
        thread::spawn(move || {
            while let Ok(data) = inputs.recv() {
                if writer.write_all(&data).and_then(|()| writer.flush()).is_err() {
                    return;
                }
            }
        });
        state.program = Some(Program {
            master: pair.master,
            input,
            killer: child.clone_killer(),
            pid: child.process_id(),
        });
        state.last_output = Instant::now();
        state.typed = launch.typed;
        state.reported = false;

        let (drained, wait_drained) = mpsc::channel::<()>();
        let (sessions, output) = (self.clone(), session.clone());
        thread::spawn(move || {
            let mut buffer = vec![0; 32 * 1024];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 || !sessions.output(&output, generation, &buffer[..read]) {
                    break;
                }
            }
            drop(drained);
        });
        let (sessions, session) = (self.clone(), session.clone());
        thread::spawn(move || {
            let code = child.wait().ok().map(|status| status.exit_code());
            // Let its last words arrive. The terminal may stay open for a
            // program it left in the background, or on Windows until closed.
            let _ = wait_drained.recv_timeout(Duration::from_millis(300));
            let mut state = session.lock();
            if state.generation == generation {
                state.program = None;
                state.typed = None;
                state.info.status = SessionStatus::Exited(code);
                sessions.announce(&state);
            }
        });
        Ok(())
    }

    /// Takes in output, returning whether the program is still the session's.
    fn output(&self, session: &Session, generation: u64, data: &[u8]) -> bool {
        let mut state = session.lock();
        if state.generation != generation {
            return false;
        }
        state.last_output = Instant::now();
        let events = state.emulator.feed(data);
        state.forward(session.id, data);
        for event in events {
            match event {
                TermEvent::Reply(reply) => state.input(reply),
                TermEvent::Bell => {
                    // Agents that report nothing better ring it for attention.
                    if state.info.agent.is_some() && state.info.status == SessionStatus::Working {
                        self.set_status(&mut state, SessionStatus::NeedsYou);
                    }
                }
                TermEvent::Copy(text) => {
                    for viewer in &state.viewers {
                        let event = Event::Copy { session: session.id, text: text.clone() };
                        viewer.client.send(ServerMessage::Event(event));
                    }
                }
                TermEvent::Title(title) => {
                    // Agents animate their titles; a shell's says where it is.
                    let title = short_title(&title);
                    if state.info.agent.is_none()
                        && !state.renamed
                        && !title.is_empty()
                        && state.info.title != title
                    {
                        state.info.title = title;
                        self.announce(&state);
                    }
                }
                TermEvent::ResetTitle => {}
            }
        }
        true
    }

    fn set_status(&self, state: &mut State, status: SessionStatus) {
        if state.info.status == status || !state.info.status.is_running() {
            return;
        }
        state.info.status = status;
        state.info.unseen = matches!(status, SessionStatus::NeedsYou | SessionStatus::Done);
        self.announce(state);
    }

    pub fn attach(&self, id: SessionId, client: &Client, cols: u16, rows: u16) -> Result<()> {
        let session = self.get(id)?;
        let mut state = session.lock();
        state.resize(cols, rows);
        state.viewers.retain(|viewer| viewer.client.id != client.id);
        state.viewers.push(Viewer { client: client.clone(), behind: true, lacks_primary: false });
        state.catch_up(id);
        Ok(())
    }

    pub fn detach(&self, id: SessionId, client: &Client) -> Result<()> {
        self.get(id)?.lock().viewers.retain(|viewer| viewer.client.id != client.id);
        Ok(())
    }

    pub fn input(&self, id: SessionId, data: Vec<u8>) -> Result<()> {
        let session = self.get(id)?;
        let mut state = session.lock();
        let answered = data == b"\r"
            || (state.info.status == SessionStatus::NeedsYou && data.len() == 1 && data[0] > b' ');
        state.input(data);
        // Agents that report their state say so themselves soon after.
        if answered && state.info.agent.is_some() {
            state.last_output = Instant::now();
            self.set_status(&mut state, SessionStatus::Working);
        }
        Ok(())
    }

    pub fn resize(&self, id: SessionId, cols: u16, rows: u16) -> Result<()> {
        self.get(id)?.lock().resize(cols, rows);
        Ok(())
    }

    pub fn rename(&self, id: SessionId, title: String) -> Result<()> {
        let session = self.get(id)?;
        let mut state = session.lock();
        state.info.title = title;
        state.renamed = true;
        self.announce(&state);
        Ok(())
    }

    pub fn mark_seen(&self, id: SessionId) -> Result<()> {
        let session = self.get(id)?;
        let mut state = session.lock();
        if state.info.unseen {
            state.info.unseen = false;
            self.announce(&state);
        }
        Ok(())
    }

    pub fn restart(self: &Arc<Self>, id: SessionId) -> Result<()> {
        let session = self.get(id)?;
        let mut state = session.lock();
        if state.program.is_some() {
            bail!("the session is still running");
        }
        let launch = match state.info.agent.clone() {
            Some(info) => {
                let agent = self.agent(&info.agent)?;
                let start = Start::Resume { conversation: info.conversation.as_deref() };
                self.launch(&agent, info.permission, start)?
            }
            None => Launch { argv: state.command.clone(), ..Launch::default() },
        };
        state.emulator = Emulator::new(state.cols, state.rows, SCROLLBACK);
        self.run(&session, &mut state, launch)?;
        state.info.status = SessionStatus::Idle;
        state.viewers.iter_mut().for_each(|viewer| viewer.behind = true);
        state.catch_up(id);
        self.announce(&state);
        Ok(())
    }

    pub fn close(&self, id: SessionId) -> Result<()> {
        self.stop(&*self.get(id)?);
        self.sessions.lock().unwrap().remove(&id);
        self.changed.store(true, Ordering::Relaxed);
        self.broadcast(Event::SessionRemoved(id));
        Ok(())
    }

    /// Ends a session's program and waits for it to be gone.
    fn stop(&self, session: &Session) {
        let pid = {
            let mut state = session.lock();
            let Some(program) = &mut state.program else { return };
            let _ = program.killer.kill();
            program.pid
        };
        for attempt in 0..60 {
            thread::sleep(Duration::from_millis(50));
            if session.lock().program.is_none() {
                return;
            }
            #[cfg(unix)]
            if attempt == 40
                && let Some(pid) = pid
            {
                // SAFETY: only sends a signal. The program leads a process
                // group of its own, and has not been waited for yet.
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
            }
            #[cfg(not(unix))]
            let _ = (attempt, pid);
        }
    }

    pub fn stop_all(&self) {
        thread::scope(|scope| {
            for session in self.all() {
                scope.spawn(move || self.stop(&session));
            }
        });
        self.save();
    }

    fn tick(&self) {
        for session in self.all() {
            let mut state = session.lock();
            state.emulator.flush_expired_sync();
            state.catch_up(session.id);
            state.type_prompt();

            let quiet = state.last_output.elapsed();
            if quiet > QUIET && state.info.status == SessionStatus::Working {
                // One that reports its state but has not yet is held up by a
                // question before it begins, such as whether to trust a folder.
                let reports = state
                    .info
                    .agent
                    .as_ref()
                    .is_some_and(|agent| agent.agent == "claude" && !state.reported);
                let status = if reports { SessionStatus::NeedsYou } else { SessionStatus::Done };
                self.set_status(&mut state, status);
            }
        }
        if self.changed.load(Ordering::Relaxed) {
            self.save();
        }
    }

    // Agents.

    fn agent(&self, id: &str) -> Result<Agent> {
        agents::catalog(&self.dir)?
            .into_iter()
            .find(|agent| agent.id == id)
            .with_context(|| format!("there is no agent \"{id}\""))
    }

    fn launch(
        &self,
        agent: &Agent,
        permission: PermissionMode,
        start: Start<'_>,
    ) -> Result<Launch> {
        let ruangd = std::env::current_exe()?;
        let mut launch = agent.launch(permission, start, &self.dir, &ruangd.to_string_lossy())?;
        launch.argv = agents::through_shell(launch.argv);
        Ok(launch)
    }

    pub fn start_agents(self: &Arc<Self>, start: StartAgents) -> Result<Vec<SessionInfo>> {
        if start.agents.is_empty() {
            bail!("no agent was chosen");
        }
        if start.agents.len() > 1 && start.branch.is_none() {
            bail!("several agents need a branch each");
        }
        // Everything that can be refused is, before anything is made.
        let launches = start
            .agents
            .iter()
            .map(|id| {
                let agent = self.agent(id)?;
                let launch =
                    self.launch(&agent, start.permission, Start::New { prompt: &start.prompt })?;
                Ok((agent, launch))
            })
            .collect::<Result<Vec<_>>>()?;

        let mut trees: Vec<Option<Worktree>> = Vec::new();
        for (index, id) in start.agents.iter().enumerate() {
            let Some(branch) = &start.branch else {
                trees.push(None);
                continue;
            };
            let same = start.agents[..index].iter().filter(|other| *other == id).count();
            let branch = match (start.agents.len(), same) {
                (1, _) => branch.clone(),
                (_, 0) => format!("{branch}-{id}"),
                _ => format!("{branch}-{id}-{}", same + 1),
            };
            match git::add_worktree(&start.project, &self.dir.join("worktrees"), &branch) {
                Ok(tree) => trees.push(Some(tree)),
                Err(error) => {
                    for tree in trees.iter().flatten() {
                        let _ = git::remove_worktree(&start.project, tree);
                    }
                    return Err(error);
                }
            }
        }

        let group = (start.agents.len() > 1).then(|| self.next.fetch_add(1, Ordering::Relaxed));
        let prompt = start.prompt.trim();
        let mut sessions = Vec::new();
        for (index, ((agent, launch), tree)) in launches.into_iter().zip(trees).enumerate() {
            let first_line = prompt.lines().next().unwrap_or_default();
            let title: String = first_line.chars().take(60).collect();
            // Agents on one prompt are told apart by who they are.
            let who = match start.agents.iter().filter(|id| **id == agent.id).count() {
                1 => agent.name.clone(),
                _ => {
                    let before = start.agents[..index].iter().filter(|id| **id == agent.id);
                    format!("{} {}", agent.name, before.count() + 1)
                }
            };
            let title = match (title.is_empty(), group) {
                (true, _) => who,
                (false, None) => title,
                (false, Some(_)) => format!("{who} · {title}"),
            };
            let cwd = tree.as_ref().map_or(&start.project, |tree| &tree.path).clone();
            let info = SessionInfo {
                id: self.next.fetch_add(1, Ordering::Relaxed),
                title,
                cwd,
                status: if prompt.is_empty() {
                    SessionStatus::Idle
                } else {
                    SessionStatus::Working
                },
                unseen: false,
                agent: Some(AgentSession {
                    agent: agent.id.clone(),
                    project: start.project.clone(),
                    worktree: tree.clone(),
                    permission: start.permission,
                    group,
                    conversation: None,
                    chat: agent.reports != Reports::Nothing,
                }),
            };
            match self.add(info, agent.command, launch, start.cols, start.rows) {
                Ok(info) => sessions.push(info),
                Err(error) => {
                    if let Some(tree) = &tree {
                        let _ = git::remove_worktree(&start.project, tree);
                    }
                    return Err(error);
                }
            }
        }
        Ok(sessions)
    }

    pub fn agent_hook(&self, id: SessionId, event: AgentHook) -> Result<()> {
        let session = self.get(id)?;
        let mut state = session.lock();
        if state.info.agent.is_none() {
            return Ok(());
        }
        state.reported = true;
        match event {
            AgentHook::Started { conversation } => {
                if let Some(agent) = &mut state.info.agent
                    && agent.conversation.as_ref() != Some(&conversation)
                {
                    agent.conversation = Some(conversation);
                    self.announce(&state);
                }
            }
            AgentHook::Working => {
                state.last_output = Instant::now();
                self.set_status(&mut state, SessionStatus::Working);
            }
            AgentHook::NeedsYou => self.set_status(&mut state, SessionStatus::NeedsYou),
            AgentHook::Done => self.set_status(&mut state, SessionStatus::Done),
        }
        Ok(())
    }

    pub fn send_prompt(&self, id: SessionId, text: &str) -> Result<()> {
        let session = self.get(id)?;
        let state = session.lock();
        if state.program.is_none() {
            bail!("the session is not running");
        }
        let paste = encode_paste(text, state.emulator.mode());
        state.input(paste);
        drop(state);
        // Together with the text it would count as a new line in it.
        thread::sleep(Duration::from_millis(200));
        self.input(id, b"\r".to_vec())
    }

    pub fn transcript(&self, id: SessionId, after: usize) -> Result<Transcript> {
        let session = self.get(id)?;
        let info = session.lock().info.clone();
        let agent = info.agent.context("the session has no agent")?;
        let source = transcript::Source {
            reports: self.agent(&agent.agent)?.reports,
            conversation: agent.conversation.as_deref(),
            cwd: &info.cwd,
            started: session.started,
        };
        Ok(session.transcript.lock().unwrap().read(&source, after)?)
    }

    // Worktrees.

    fn worktree(&self, id: SessionId) -> Result<(String, Worktree)> {
        let info = self.get(id)?.lock().info.clone();
        let agent = info.agent.context("the session has no agent")?;
        let tree = agent.worktree.context("the session has no branch of its own")?;
        Ok((agent.project, tree))
    }

    pub fn merge(&self, id: SessionId) -> Result<String> {
        let (project, tree) = self.worktree(id)?;
        git::merge(&project, &tree)
    }

    pub fn discard(&self, id: SessionId, force: bool) -> Result<()> {
        let (project, tree) = self.worktree(id)?;
        let refuse_loss = || match git::unmerged_work(&project, &tree)? {
            Some(lost) if !force => Err(anyhow!("discarding this loses {lost}")),
            _ => Ok(()),
        };
        refuse_loss()?;
        self.stop(&*self.get(id)?);
        // The agent may have written something before it stopped.
        refuse_loss()?;
        git::remove_worktree(&project, &tree)?;
        self.close(id)
    }

    pub fn keep(&self, id: SessionId, force: bool) -> Result<()> {
        let group = |info: &SessionInfo| info.agent.as_ref().and_then(|agent| agent.group);
        let kept = self.get(id)?;
        let wanted = group(&kept.lock().info).context("the session was not started with others")?;
        let others: Vec<SessionInfo> = self
            .list()
            .into_iter()
            .filter(|info| info.id != id && group(info) == Some(wanted))
            .collect();
        if !force {
            for info in &others {
                let (project, tree) = self.worktree(info.id)?;
                if let Some(lost) = git::unmerged_work(&project, &tree)? {
                    bail!("discarding {} loses {lost}", tree.branch);
                }
            }
        }
        for info in &others {
            self.discard(info.id, force)?;
        }
        let mut state = kept.lock();
        if let Some(agent) = &mut state.info.agent {
            agent.group = None;
        }
        self.announce(&state);
        Ok(())
    }
}

impl Session {
    fn new(info: SessionInfo, command: Vec<String>, cols: u16, rows: u16) -> Self {
        Self {
            id: info.id,
            state: Mutex::new(State {
                info,
                command,
                emulator: Emulator::new(cols, rows, SCROLLBACK),
                cols,
                rows,
                program: None,
                generation: 0,
                viewers: Vec::new(),
                last_output: Instant::now(),
                reported: false,
                typed: None,
                renamed: false,
            }),
            transcript: Mutex::default(),
            started: SystemTime::now(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl State {
    fn input(&self, data: Vec<u8>) {
        if let Some(program) = &self.program {
            // Fails when the program just ended, which is reported on its own.
            let _ = program.input.send(data);
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        (self.cols, self.rows) = (cols, rows);
        self.emulator.resize(cols, rows);
        if let Some(program) = &self.program {
            let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
            let _ = program.master.resize(size);
        }
    }

    fn forward(&mut self, session: SessionId, data: &[u8]) {
        let on_primary = !self.emulator.mode().contains(TermMode::ALT_SCREEN);
        for viewer in &mut self.viewers {
            if viewer.client.is_behind() || (on_primary && viewer.lacks_primary) {
                viewer.behind = true;
            }
            if !viewer.behind {
                let event = Event::Output { session, reset: false, data: data.to_vec() };
                viewer.client.send(ServerMessage::Event(event));
            }
        }
        self.catch_up(session);
    }

    /// Sends the whole screen to viewers that missed something.
    fn catch_up(&mut self, session: SessionId) {
        let ready = |viewer: &Viewer| viewer.behind && !viewer.client.is_behind();
        if !self.viewers.iter().any(ready) {
            return;
        }
        let data = self.emulator.snapshot();
        let on_alternate = self.emulator.mode().contains(TermMode::ALT_SCREEN);
        for viewer in self.viewers.iter_mut().filter(|viewer| ready(viewer)) {
            viewer.behind = false;
            viewer.lacks_primary = on_alternate;
            let event = Event::Output { session, reset: true, data: data.clone() };
            viewer.client.send(ServerMessage::Event(event));
        }
    }

    /// Types a waiting first prompt once the agent shows its message box,
    /// which is when it asks for pastes to be marked.
    fn type_prompt(&mut self) {
        if self.typed.is_none()
            || self.last_output.elapsed() < SETTLE
            || !self.emulator.mode().contains(TermMode::BRACKETED_PASTE)
        {
            return;
        }
        if let Some(prompt) = self.typed.take() {
            self.input(encode_paste(&prompt, self.emulator.mode()));
            if let Some(program) = &self.program {
                let input = program.input.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(200));
                    let _ = input.send(b"\r".to_vec());
                });
            }
        }
    }
}

fn default_shell() -> Vec<String> {
    let shell = agents::shell();
    if cfg!(windows) { vec![shell, "-NoLogo".to_owned()] } else { vec![shell, "-l".to_owned()] }
}

/// Windows gives a program its whole path as title.
fn short_title(title: &str) -> String {
    let title = title.trim();
    let title = title.strip_prefix("Administrator: ").unwrap_or(title);
    let is_path = title.contains('\\') && title.to_ascii_lowercase().ends_with(".exe");
    if is_path { program_name(title) } else { title.to_owned() }
}

fn program_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".exe").unwrap_or(name).to_owned()
}
