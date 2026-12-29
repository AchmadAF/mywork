//! Finds, starts and connects to the daemon on this device.

use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use interprocess::local_socket::{ListenerOptions, Name, prelude::*};
use ruang_proto::{
    ClientMessage, PROTOCOL_VERSION, Request, Response, ServerMessage, read_message, write_message,
};

pub use interprocess::local_socket::{Listener, Stream, traits::ListenerExt};

/// Overrides the state folder, which also gives a daemon of its own.
pub const HOME_VARIABLE: &str = "RUANG_HOME";

/// Where the daemon keeps its state on this device.
pub fn state_dir() -> io::Result<PathBuf> {
    if let Some(dir) = env::var_os(HOME_VARIABLE) {
        return Ok(dir.into());
    }
    let missing = || io::Error::other("the home folder is unknown");
    if cfg!(windows) {
        let base = env::var_os("LOCALAPPDATA").ok_or_else(missing)?;
        Ok(PathBuf::from(base).join("ruang"))
    } else {
        Ok(home_dir().ok_or_else(missing)?.join(".local/state/ruang"))
    }
}

pub fn home_dir() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Creates the state folder, closed to other users as sockets are in it.
pub fn create_state_dir() -> io::Result<PathBuf> {
    let dir = state_dir()?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

fn socket_name(dir: &Path) -> io::Result<Name<'static>> {
    if cfg!(windows) {
        use interprocess::local_socket::GenericNamespaced;
        let mut hasher = DefaultHasher::new();
        dir.hash(&mut hasher);
        format!("ruang-{:016x}", hasher.finish()).to_ns_name::<GenericNamespaced>()
    } else {
        use interprocess::local_socket::GenericFilePath;
        dir.join("daemon.sock").to_fs_name::<GenericFilePath>()
    }
}

pub fn connect() -> io::Result<Stream> {
    Stream::connect(socket_name(&state_dir()?)?)
}

/// Starts listening, or fails with `AddrInUse` when a daemon already does.
pub fn listen() -> io::Result<Listener> {
    let dir = create_state_dir()?;
    if connect().is_ok() {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    // A daemon that was killed leaves its socket file behind.
    #[cfg(unix)]
    match fs::remove_file(dir.join("daemon.sock")) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    ListenerOptions::new().name(socket_name(&dir)?).create_sync()
}

/// Connects to the daemon, starting `ruangd` when none runs.
pub fn connect_or_start(ruangd: &Path) -> io::Result<Stream> {
    if let Ok(stream) = connect() {
        return Ok(stream);
    }
    if !start_service() {
        start_detached(ruangd, &["serve"])?;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match connect() {
            Ok(stream) => return Ok(stream),
            Err(error) if Instant::now() >= deadline => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("the daemon did not start: {error}"),
                ));
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// The path of the user's systemd unit, when this device has one for us.
pub fn service_file() -> Option<PathBuf> {
    // A daemon with a state folder of its own is not the service's.
    if !cfg!(target_os = "linux") || env::var_os(HOME_VARIABLE).is_some() {
        return None;
    }
    Some(home_dir()?.join(".config/systemd/user/ruangd.service"))
}

/// A command to the user's own systemd.
pub fn systemctl(args: &[&str]) -> Command {
    let mut command = Command::new("systemctl");
    command.arg("--user").args(args);
    // Not every SSH server sets what `systemctl` finds systemd by.
    #[cfg(target_os = "linux")]
    if env::var_os("XDG_RUNTIME_DIR").is_none()
        && let Ok(process) = fs::metadata("/proc/self")
    {
        use std::os::unix::fs::MetadataExt as _;
        let dir = PathBuf::from(format!("/run/user/{}", process.uid()));
        if dir.exists() {
            command.env("XDG_RUNTIME_DIR", dir);
        }
    }
    command
}

fn start_service() -> bool {
    service_file().is_some_and(|unit| unit.exists())
        && systemctl(&["start", "ruangd.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

/// Starts a program that outlives this one and has no window.
pub fn start_detached(program: &Path, args: &[&str]) -> io::Result<()> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no memory of ours.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = command.spawn()?;
    // Collected when it ends, so that it never lingers as a zombie.
    thread::spawn(move || child.wait());
    Ok(())
}

/// Sends the daemon on this device one request.
pub fn request(request: Request) -> io::Result<Response> {
    exchange(&ClientMessage::Request { id: 0, request })
}

/// Stops the daemon on this device, whichever version it is.
pub fn stop(if_idle: bool) -> io::Result<()> {
    exchange(&ClientMessage::Stop { if_idle }).map(|_| ())
}

fn exchange(message: &ClientMessage) -> io::Result<Response> {
    let mut stream = connect()?;
    write_message(&mut stream, &ClientMessage::Hello { version: PROTOCOL_VERSION })?;
    write_message(&mut stream, message)?;
    loop {
        match read_message(&mut stream)? {
            Some(ServerMessage::Response { id: 0, result }) => {
                return result.map_err(io::Error::other);
            }
            Some(_) => {}
            None => return Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}
