//! Runs the real daemon and talks to it as the app does.

use std::{
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use ruang_proto::*;
use ruang_term::Emulator;

struct Daemon {
    home: tempfile::TempDir,
}

impl Daemon {
    fn new() -> Self {
        Self { home: tempfile::tempdir().unwrap() }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ruangd"));
        command.args(args).env("RUANG_HOME", self.home.path().join("state"));
        command
    }

    fn work(&self) -> String {
        let work = self.home.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        work.to_str().unwrap().to_owned()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.command(&["stop"]).stderr(Stdio::null()).status();
    }
}

struct App {
    bridge: Child,
    input: ChildStdin,
    messages: std::sync::mpsc::Receiver<ServerMessage>,
    events: Vec<Event>,
    next: u64,
}

impl App {
    fn connect(daemon: &Daemon) -> Self {
        // A daemon started through a bridge on Windows holds its pipes open,
        // so the app starts it there itself, and so does this.
        let mut bridge = daemon
            .command(&["bridge"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = bridge.stdin.take().unwrap();
        let mut output: ChildStdout = bridge.stdout.take().unwrap();
        let (sender, messages) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(message)) = read_message(&mut output) {
                if sender.send(message).is_err() {
                    return;
                }
            }
        });
        write_message(&mut input, &ClientMessage::Hello { version: PROTOCOL_VERSION }).unwrap();
        let mut app = Self { bridge, input, messages, events: vec![], next: 1 };
        assert!(matches!(app.message(), ServerMessage::Hello { version: PROTOCOL_VERSION, .. }));
        app
    }

    fn message(&mut self) -> ServerMessage {
        self.messages.recv_timeout(Duration::from_secs(30)).expect("the daemon went silent")
    }

    fn try_request(&mut self, request: Request) -> Result<Response, String> {
        let id = self.next;
        self.next += 1;
        write_message(&mut self.input, &ClientMessage::Request { id, request }).unwrap();
        loop {
            match self.message() {
                ServerMessage::Response { id: answered, result } if answered == id => {
                    return result;
                }
                ServerMessage::Event(event) => self.events.push(event),
                _ => {}
            }
        }
    }

    fn request(&mut self, request: Request) -> Response {
        self.try_request(request).unwrap()
    }

    fn event(&mut self) -> Event {
        if !self.events.is_empty() {
            return self.events.remove(0);
        }
        loop {
            if let ServerMessage::Event(event) = self.message() {
                return event;
            }
        }
    }

    fn session(&mut self, request: Request) -> SessionInfo {
        match self.request(request) {
            Response::Sessions(mut sessions) => sessions.remove(0),
            other => panic!("{other:?}"),
        }
    }

    /// Follows a session until its screen shows `text`.
    fn wait_for(&mut self, id: SessionId, screen: &mut Emulator, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !screen.screen_text().iter().any(|line| line.contains(text)) {
            assert!(Instant::now() < deadline, "no {text:?} in {:#?}", screen.screen_text());
            if let Event::Output { session, data, .. } = self.event()
                && session == id
            {
                screen.feed(&data);
            }
        }
    }

    fn wait_for_status(&mut self, id: SessionId, wanted: impl Fn(SessionStatus) -> bool) {
        loop {
            if let Event::SessionChanged(info) = self.event()
                && info.id == id
                && wanted(info.status)
            {
                return;
            }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.bridge.kill();
        let _ = self.bridge.wait();
    }
}

fn terminal(daemon: &Daemon) -> Request {
    Request::CreateSession(NewSession {
        cwd: daemon.work(),
        cols: 80,
        rows: 24,
        ..Default::default()
    })
}

fn type_line(app: &mut App, session: SessionId, line: &str) {
    app.request(Request::Input { session, data: format!("{line}\r").into_bytes() });
}

#[test]
fn a_session_outlives_the_app() {
    let daemon = Daemon::new();
    let mut app = App::connect(&daemon);
    let id = app.session(terminal(&daemon)).id;
    app.request(Request::Attach { session: id, cols: 80, rows: 24 });
    let mut screen = Emulator::new(80, 24, 100);
    // Joined by the shell, so that the typed line doesn't already match.
    type_line(&mut app, id, "echo first'-'word");
    app.wait_for(id, &mut screen, "first-word");
    drop(app);

    let mut app = App::connect(&daemon);
    assert_eq!(app.session(Request::ListSessions).id, id);
    app.request(Request::Attach { session: id, cols: 80, rows: 24 });
    let mut screen = Emulator::new(80, 24, 100);
    app.wait_for(id, &mut screen, "first-word");
    type_line(&mut app, id, "echo second'-'word");
    app.wait_for(id, &mut screen, "second-word");

    type_line(&mut app, id, "exit");
    app.wait_for_status(id, |status| matches!(status, SessionStatus::Exited(_)));
    app.request(Request::Restart { session: id });
    app.wait_for_status(id, |status| status == SessionStatus::Idle);
    app.request(Request::Close { session: id });
    assert_eq!(app.request(Request::ListSessions), Response::Sessions(vec![]));
}

#[test]
fn requests_that_fail_say_why() {
    let daemon = Daemon::new();
    let mut app = App::connect(&daemon);
    let missing = daemon.home.path().join("missing").to_str().unwrap().to_owned();
    let error = app.try_request(Request::ListDir { path: missing }).unwrap_err();
    assert!(error.contains("missing"), "{error}");
    let input = Request::Input { session: 99, data: vec![] };
    assert!(app.try_request(input).unwrap_err().contains("gone"));
}

#[test]
fn serves_a_folder_for_live_reload() {
    let daemon = Daemon::new();
    let folder = daemon.work();
    std::fs::write(std::path::Path::new(&folder).join("index.html"), "<h1>hi</h1>").unwrap();
    let mut app = App::connect(&daemon);
    let Response::LiveServer { port } = app.request(Request::LiveServer { path: folder }) else {
        panic!("no live server");
    };
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    std::io::Write::write_all(&mut stream, b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut page = String::new();
    std::io::Read::read_to_string(&mut stream, &mut page).unwrap();
    assert!(page.contains("<h1>hi</h1>"), "{page}");
    assert!(page.contains("/__ruang_live"), "{page}");
}

#[cfg(unix)]
mod with_agents {
    use super::*;

    fn git(dir: &str, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repository(daemon: &Daemon) -> String {
        let work = daemon.work();
        git(&work, &["init", "--quiet", "-b", "main"]);
        git(&work, &["config", "user.name", "Test"]);
        git(&work, &["config", "user.email", "test@example.com"]);
        std::fs::write(std::path::Path::new(&work).join("a.txt"), "one\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "--quiet", "-m", "first"]);
        work
    }

    /// An agent that writes its prompt to a file, asks, and reads the answer.
    fn add_agent(daemon: &Daemon) {
        let state = daemon.home.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let script = r#"echo "$1" > made.txt; echo ready; printf "\a"; read answer; echo "got $answer"; sleep 60"#;
        let agents = serde_json::json!([{
            "id": "fake", "name": "Fake", "command": ["sh", "-c", script, "fake"], "bypass": [],
        }]);
        std::fs::write(state.join("agents.json"), agents.to_string()).unwrap();
    }

    fn start(project: &str, agents: usize) -> Request {
        Request::StartAgents(StartAgents {
            agents: vec!["fake".into(); agents],
            project: project.into(),
            prompt: "do the thing".into(),
            branch: Some("try".into()),
            permission: PermissionMode::Ask,
            cols: 80,
            rows: 24,
        })
    }

    #[test]
    fn an_agent_works_on_a_branch_of_its_own() {
        let daemon = Daemon::new();
        let project = repository(&daemon);
        add_agent(&daemon);
        let mut app = App::connect(&daemon);
        let info = app.session(start(&project, 1));
        let tree = info.agent.unwrap().worktree.unwrap();
        assert_eq!((tree.branch.as_str(), tree.base.as_str()), ("try", "main"));

        app.wait_for_status(info.id, |status| status == SessionStatus::NeedsYou);
        assert!(!std::path::Path::new(&project).join("made.txt").exists());
        type_line(&mut app, info.id, "");
        app.wait_for_status(info.id, |status| status == SessionStatus::Working);

        let diff =
            Request::GitDiff { path: tree.path.clone(), base: Some(tree.base_commit), file: None };
        match app.request(diff) {
            Response::Diff(diff) => assert!(diff.contains("+do the thing"), "{diff}"),
            other => panic!("{other:?}"),
        }

        // Losing work takes a clear yes.
        let discard = |force| Request::DiscardSession { session: info.id, force };
        let error = app.try_request(discard(false)).unwrap_err();
        assert!(error.contains("1 uncommitted files"), "{error}");
        assert!(std::path::Path::new(&tree.path).join("made.txt").exists());

        app.request(Request::GitCommit { path: tree.path.clone(), message: "made".into() });
        app.request(Request::MergeSession { session: info.id });
        assert!(std::path::Path::new(&project).join("made.txt").exists());
        app.request(discard(false));
        assert!(!std::path::Path::new(&tree.path).exists());
        assert_eq!(app.request(Request::ListSessions), Response::Sessions(vec![]));
    }

    #[test]
    fn one_of_several_is_kept() {
        let daemon = Daemon::new();
        let project = repository(&daemon);
        add_agent(&daemon);
        let mut app = App::connect(&daemon);
        let Response::Sessions(sessions) = app.request(start(&project, 3)) else { panic!() };
        let branch = |info: &SessionInfo| {
            info.agent.as_ref().unwrap().worktree.as_ref().unwrap().branch.clone()
        };
        let branches: Vec<_> = sessions.iter().map(branch).collect();
        assert_eq!(branches, ["try-fake", "try-fake-2", "try-fake-3"]);
        for info in &sessions {
            while !std::path::Path::new(&info.cwd).join("made.txt").exists() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        let keep = |force| Request::KeepSession { session: sessions[1].id, force };
        assert!(app.try_request(keep(false)).is_err());
        app.request(keep(true));
        let left = app.session(Request::ListSessions);
        assert_eq!((left.id, left.agent.unwrap().group), (sessions[1].id, None));
        assert!(!std::path::Path::new(&sessions[0].cwd).exists());
        assert!(std::path::Path::new(&sessions[1].cwd).join("made.txt").exists());
    }

    #[test]
    fn hooks_reach_the_session() {
        let daemon = Daemon::new();
        let project = repository(&daemon);
        add_agent(&daemon);
        let mut app = App::connect(&daemon);
        let id = app.session(start(&project, 1)).id;
        app.wait_for_status(id, |status| status == SessionStatus::NeedsYou);

        let mut hook = daemon
            .command(&["hook", "claude"])
            .env("RUANG_SESSION", id.to_string())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let input = br#"{"hook_event_name": "Stop"}"#;
        std::io::Write::write_all(&mut hook.stdin.take().unwrap(), input).unwrap();
        assert!(hook.wait().unwrap().success());
        app.wait_for_status(id, |status| status == SessionStatus::Done);
    }
}
