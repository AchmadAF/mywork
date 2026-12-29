//! Installs and uses the daemon as on another host, with `sh` in place of SSH.
#![cfg(target_os = "linux")]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::Duration,
};

use ruang_client::{Host, HostEvent, HostSpec, HostStatus, Remote};
use ruang_proto::{Request, Response};

/// The daemon built in this workspace.
fn ruangd() -> PathBuf {
    let status = Command::new(env!("CARGO"))
        .args(["build", "--package", "ruangd", "--locked"])
        .status()
        .unwrap();
    assert!(status.success());
    let test = std::env::current_exe().unwrap();
    test.ancestors().map(|folder| folder.join("ruangd")).find(|path| path.is_file()).unwrap()
}

/// What the package says of the daemon, taken from itself as in CI.
fn version(daemon: &Path) -> String {
    let output = Command::new(daemon).arg("--version").output().unwrap();
    let line = String::from_utf8(output.stdout).unwrap();
    line.split_whitespace().last().unwrap().to_owned()
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets");
        fs::create_dir(&assets).unwrap();
        fs::create_dir(dir.path().join("home")).unwrap();
        let daemon = ruangd();
        fs::copy(&daemon, assets.join("ruangd-linux-x86_64")).unwrap();
        fs::write(assets.join("version.txt"), version(&daemon)).unwrap();
        Self { dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn connect(&self) -> (Arc<Host>, mpsc::Receiver<HostEvent>) {
        let home = format!("HOME={}", self.home().display());
        let remote = Remote::new("env", ["-u", "RUANG_HOME", &home, "sh", "-c"]);
        let (sender, events) = mpsc::channel();
        let spec = HostSpec::ssh("test").unwrap();
        let assets = self.dir.path().join("assets");
        let host = Host::connect_through(spec, Some(remote), assets, move |event| {
            let _ = sender.send(event);
        });
        (host, events)
    }

    fn installed(&self) -> PathBuf {
        self.home().join(".local/share/ruang/bin/ruangd")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = Command::new(self.installed())
            .arg("stop")
            .env("HOME", self.home())
            .env_remove("RUANG_HOME")
            .output();
    }
}

fn wait_connected(events: &mpsc::Receiver<HostEvent>) -> Vec<HostStatus> {
    let mut seen = Vec::new();
    loop {
        if let HostEvent::Status(status) = events.recv_timeout(Duration::from_secs(60)).unwrap() {
            let done = matches!(status, HostStatus::Connected { .. });
            assert!(!matches!(status, HostStatus::Failed(_)), "{status:?}");
            seen.push(status);
            if done {
                return seen;
            }
        }
    }
}

fn answer(host: &Host, request: Request) -> Result<Response, String> {
    futures_channel_block_on(host.request(request))
}

/// Waits for a future without a runtime.
fn futures_channel_block_on<T>(future: impl Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return value;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn installs_the_daemon_once_and_reconnects() {
    let fixture = Fixture::new();
    let (host, events) = fixture.connect();
    let seen = wait_connected(&events);
    assert!(seen.contains(&HostStatus::Installing), "{seen:?}");
    assert!(matches!(seen.last(), Some(HostStatus::Connected { outdated: false, .. })));
    assert!(fixture.installed().exists());

    let home = fixture.home().to_str().unwrap().to_owned();
    assert!(matches!(answer(&host, Request::ListDir { path: home }), Ok(Response::Dir(_))));
    drop(host);

    let (host, events) = fixture.connect();
    assert!(!wait_connected(&events).contains(&HostStatus::Installing));

    // As when the host restarts.
    host.restart_daemon();
    loop {
        let event = events.recv_timeout(Duration::from_secs(60)).unwrap();
        if let HostEvent::Status(HostStatus::Failed(_)) = event {
            break;
        }
    }
    loop {
        let event = events.recv_timeout(Duration::from_secs(60)).unwrap();
        if let HostEvent::Status(HostStatus::Connected { .. }) = event {
            break;
        }
    }
    assert_eq!(answer(&host, Request::ListSessions), Ok(Response::Sessions(vec![])));
}

#[test]
fn says_why_a_host_can_not_be_reached() {
    let remote = Remote::new("sh", ["-c", "echo Permission denied >&2; exit 255"]);
    let (sender, events) = mpsc::channel();
    let spec = HostSpec::ssh("test").unwrap();
    let assets = Path::new("/nonexistent").to_owned();
    let host = Host::connect_through(spec, Some(remote), assets, move |event| {
        let _ = sender.send(event);
    });
    let failure = loop {
        let event = events.recv_timeout(Duration::from_secs(20)).unwrap();
        if let HostEvent::Status(HostStatus::Failed(error)) = event {
            break error;
        }
    };
    assert_eq!(failure, "Permission denied");
    assert_eq!(answer(&host, Request::ListSessions), Err("not connected".to_owned()));
}
