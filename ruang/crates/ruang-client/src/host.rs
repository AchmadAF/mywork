use std::{
    collections::HashMap,
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_channel::oneshot;
use ruang_proto::{
    ClientMessage, Event, HostInfo, PROTOCOL_VERSION, Request, Response, ServerMessage,
    read_message, write_message,
};

use crate::remote::{self, HostSpec, REMOTE_RUANGD, Remote};

const LONGEST_WAIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq)]
pub enum HostStatus {
    Connecting,
    /// Putting the daemon on the host.
    Installing,
    Connected {
        info: HostInfo,
        /// The daemon is of another build, and stays until its sessions end.
        outdated: bool,
    },
    /// Tried again after a while, or at once with [`Host::reconnect`].
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Status(HostStatus),
    Event(Event),
}

type Answer = oneshot::Sender<Result<Response, String>>;

#[derive(Default)]
struct Link {
    /// Present while connected.
    sender: Option<mpsc::Sender<ClientMessage>>,
    pending: HashMap<u64, Answer>,
    /// The program the connection runs through, which ends with the host.
    child: Option<Child>,
}

/// A host the app uses. Dropping it ends the connection, not the sessions.
pub struct Host {
    pub spec: HostSpec,
    link: Mutex<Link>,
    next: AtomicU64,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl Host {
    /// Connects in the background and stays connected. `assets` holds the
    /// daemons that came with the app.
    pub fn connect(
        spec: HostSpec,
        assets: PathBuf,
        report: impl Fn(HostEvent) + Send + 'static,
    ) -> Arc<Self> {
        let remote = spec.remote();
        Self::connect_through(spec, remote, assets, report)
    }

    /// Like [`Self::connect`], through a program of the caller's choice.
    pub fn connect_through(
        spec: HostSpec,
        remote: Option<Remote>,
        assets: PathBuf,
        report: impl Fn(HostEvent) + Send + 'static,
    ) -> Arc<Self> {
        let host = Arc::new(Self {
            spec,
            link: Mutex::default(),
            next: AtomicU64::new(1),
            wake: Arc::default(),
        });
        let (weak, wake) = (Arc::downgrade(&host), host.wake.clone());
        thread::spawn(move || supervise(&weak, &wake, remote.as_ref(), &assets, &report));
        host
    }

    /// Asks the daemon for something. The answer comes as a future; the
    /// request is on its way whether that is awaited or not.
    pub fn request(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<Response, String>> + Send + use<> {
        let (answer, response) = oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut link = self.link.lock().unwrap();
            if let Some(sender) = &link.sender
                && sender.send(ClientMessage::Request { id, request }).is_ok()
            {
                link.pending.insert(id, answer);
            }
        }
        async move {
            // Dropped unanswered when there is no connection or it is lost.
            response.await.unwrap_or_else(|_| Err("not connected".to_owned()))
        }
    }

    pub fn is_connected(&self) -> bool {
        self.link.lock().unwrap().sender.is_some()
    }

    /// Tries again now instead of after the wait.
    pub fn reconnect(&self) {
        let (now, condition) = &*self.wake;
        *now.lock().unwrap() = true;
        condition.notify_all();
    }

    /// Stops the daemon with all its sessions, after which it is started anew.
    pub fn restart_daemon(&self) {
        if let Some(sender) = &self.link.lock().unwrap().sender {
            let _ = sender.send(ClientMessage::Stop { if_idle: false });
        }
        self.reconnect();
    }

    fn close(&self) {
        let mut link = self.link.lock().unwrap();
        link.sender = None;
        link.pending.clear();
        if let Some(mut child) = link.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.close();
        self.reconnect();
    }
}

fn supervise(
    host: &Weak<Host>,
    wake: &(Mutex<bool>, Condvar),
    remote: Option<&Remote>,
    assets: &Path,
    report: &dyn Fn(HostEvent),
) {
    let mut wait = Duration::from_secs(1);
    let mut installed = false;
    while host.strong_count() > 0 {
        report(HostEvent::Status(HostStatus::Connecting));
        let mut connected = false;
        let result = run(host, remote, assets, &mut installed, &mut connected, report);
        let Some(strong) = host.upgrade() else { return };
        strong.close();
        drop(strong);
        let error = match result {
            Ok(()) => "the connection was lost".to_owned(),
            Err(error) => format!("{error:#}"),
        };
        report(HostEvent::Status(HostStatus::Failed(error)));
        wait = if connected { Duration::from_secs(1) } else { (wait * 2).min(LONGEST_WAIT) };

        let (now, condition) = wake;
        let guard = now.lock().unwrap();
        let (mut guard, _) = condition.wait_timeout_while(guard, wait, |now| !*now).unwrap();
        *guard = false;
    }
}

struct Connection {
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    child: Option<Child>,
    /// Collects what the program says about a failure.
    errors: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Connection {
    fn open(remote: Option<&Remote>, assets: &Path) -> Result<Self> {
        let Some(remote) = remote else {
            let ruangd = remote::install_local(assets)?;
            let stream = Arc::new(ruang_ipc::connect_or_start(&ruangd)?);
            return Ok(Self {
                reader: Box::new(Shared(stream.clone())),
                writer: Box::new(Shared(stream)),
                child: None,
                errors: None,
            });
        };
        let mut child = remote
            .command(&format!("exec {REMOTE_RUANGD} bridge"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not start the connection")?;
        let mut stderr = child.stderr.take().context("no stderr")?;
        let errors = thread::spawn(move || {
            let mut kept = Vec::new();
            let mut buffer = [0; 1024];
            while let Ok(read @ 1..) = stderr.read(&mut buffer) {
                if kept.len() < 4096 {
                    kept.extend_from_slice(&buffer[..read]);
                }
            }
            kept
        });
        Ok(Self {
            reader: Box::new(child.stdout.take().context("no stdout")?),
            writer: Box::new(child.stdin.take().context("no stdin")?),
            child: Some(child),
            errors: Some(errors),
        })
    }

    fn greet(&mut self) -> Result<(u32, HostInfo)> {
        // A program that ended already is explained by what it said instead.
        let _ =
            write_message(&mut self.writer, &ClientMessage::Hello { version: PROTOCOL_VERSION });
        match read_message(&mut self.reader) {
            Ok(Some(ServerMessage::Hello { version, host })) => Ok((version, host)),
            Ok(Some(_)) => bail!("the daemon did not introduce itself"),
            Ok(None) | Err(_) => bail!("{}", self.failure()),
        }
    }

    /// Ends the program and returns what it said.
    fn failure(&mut self) -> String {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let said = self.errors.take().and_then(|errors| errors.join().ok()).unwrap_or_default();
        remote::explain(&said, b"")
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A stream used from two threads.
struct Shared(Arc<ruang_ipc::Stream>);

impl Read for Shared {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buffer)
    }
}

impl Write for Shared {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// Connects once and passes messages on until the connection ends.
fn run(
    host: &Weak<Host>,
    remote: Option<&Remote>,
    assets: &Path,
    installed: &mut bool,
    connected: &mut bool,
    report: &dyn Fn(HostEvent),
) -> Result<()> {
    let ours = env_version(assets);
    let mut connection = Connection::open(remote, assets)?;
    let mut greeting = connection.greet();
    let same = |greeting: &Result<(u32, HostInfo)>| {
        greeting.as_ref().is_ok_and(|(version, info)| {
            *version == PROTOCOL_VERSION && ours.as_ref().is_none_or(|ours| *ours == info.daemon)
        })
    };
    // Installed at most once, so that a host where it doesn't help is left
    // alone after that.
    if !same(&greeting) && !*installed {
        *installed = true;
        if let Some(remote) = remote {
            report(HostEvent::Status(HostStatus::Installing));
            // When the host can't be reached, both fail for the same reason.
            remote.install(assets)?;
        }
        if greeting.is_ok() {
            // Makes way for the new one unless something runs in it.
            write_message(&mut connection.writer, &ClientMessage::Stop { if_idle: true })?;
            while let Ok(Some(message)) = read_message(&mut connection.reader) {
                if matches!(message, ServerMessage::Response { id: 0, .. }) {
                    break;
                }
            }
        }
        drop(connection);
        connection = Connection::open(remote, assets)?;
        greeting = connection.greet();
    }
    let outdated = !same(&greeting);
    let (version, info) = greeting?;
    if version != PROTOCOL_VERSION {
        bail!("an older daemon still runs sessions there; end it with: ruangd stop");
    }

    let (sender, outgoing) = mpsc::channel::<ClientMessage>();
    let mut writer = std::mem::replace(&mut connection.writer, Box::new(std::io::sink()));
    // Ends when the host is closed, which drops the sender.
    thread::spawn(move || {
        while let Ok(message) = outgoing.recv() {
            if write_message(&mut writer, &message).is_err() {
                return;
            }
        }
    });
    {
        let Some(host) = host.upgrade() else { return Ok(()) };
        let mut link = host.link.lock().unwrap();
        link.sender = Some(sender);
        link.child = connection.child.take();
    }
    *connected = true;
    report(HostEvent::Status(HostStatus::Connected { info, outdated }));

    let mut reader = BufReader::with_capacity(
        64 * 1024,
        std::mem::replace(&mut connection.reader, Box::new(std::io::empty())),
    );
    while let Some(message) = read_message(&mut reader)? {
        match message {
            ServerMessage::Response { id, result } => {
                let Some(host) = host.upgrade() else { return Ok(()) };
                let answer = host.link.lock().unwrap().pending.remove(&id);
                if let Some(answer) = answer {
                    let _ = answer.send(result);
                }
            }
            ServerMessage::Event(event) => report(HostEvent::Event(event)),
            ServerMessage::Hello { .. } => {}
        }
    }
    Ok(())
}

/// The version of the daemons in `assets`, which the build writes beside them.
fn env_version(assets: &Path) -> Option<String> {
    let text = std::fs::read_to_string(assets.join("version.txt")).ok()?;
    Some(text.trim().to_owned())
}
