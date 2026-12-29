//! Opens ports of an SSH host on this device, for its web servers.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::remote::{explain, no_window};

/// Splits an address on the host itself into its port and what follows, such
/// as `localhost:5173/app`. Addresses elsewhere give `None`.
pub fn local_port(url: &str) -> Option<(&str, u16, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (address, path) = rest.split_at(end);
    let (name, port) = match address.rsplit_once(':') {
        Some((name, port)) if !port.ends_with(']') => (name, port.parse().ok()?),
        _ => (address, if scheme == "https" { 443 } else { 80 }),
    };
    matches!(name, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]").then_some((scheme, port, path))
}

/// The ports opened so far. Dropping them closes them.
#[derive(Default)]
pub struct Forwards {
    open: HashMap<(String, u16), (u16, Child)>,
}

impl Forwards {
    /// Opens `port` of the host here, and returns the port it has here: the
    /// same one unless something else uses it.
    pub fn open(&mut self, target: &str, port: u16) -> Result<u16> {
        if let Some((local, child)) = self.open.get_mut(&(target.to_owned(), port))
            && child.try_wait().is_ok_and(|ended| ended.is_none())
        {
            return Ok(*local);
        }
        self.start(target, port, port)
    }

    /// Opens a port again after its connection was lost, as `local` here if
    /// that is still free.
    pub fn reopen(&mut self, target: &str, port: u16, local: u16) -> Result<u16> {
        self.close(target, port);
        self.start(target, port, local)
    }

    pub fn close(&mut self, target: &str, port: u16) {
        // What is left of a lost connection may take long to notice it.
        if let Some((_, mut child)) = self.open.remove(&(target.to_owned(), port)) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn start(&mut self, target: &str, port: u16, wanted: u16) -> Result<u16> {
        let local = free_port(wanted)?;
        let mut command = Command::new("ssh");
        command.args(["-T", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes"]);
        command.args(["-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-L"]);
        command.arg(format!("127.0.0.1:{local}:localhost:{port}")).args(["--", target]);
        // It reads until this process ends, however that happens, and takes
        // the connection with it.
        command.arg("cat");
        command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        no_window(&mut command);
        let mut child = command.spawn().context("could not start ssh")?;

        let deadline = Instant::now() + Duration::from_secs(15);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, local)).is_err() {
            if child.try_wait()?.is_some() || Instant::now() > deadline {
                let _ = child.kill();
                let output = child.wait_with_output()?;
                bail!("port {port} of {target}: {}", explain(&output.stderr, b""));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.open.insert((target.to_owned(), port), (local, child));
        Ok(local)
    }
}

impl Drop for Forwards {
    fn drop(&mut self) {
        for (_, child) in self.open.values_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn free_port(wanted: u16) -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, wanted))
        .or_else(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ports_of_the_host_itself() {
        assert_eq!(local_port("http://localhost:5173/a?b"), Some(("http", 5173, "/a?b")));
        assert_eq!(local_port("http://127.0.0.1"), Some(("http", 80, "")));
        assert_eq!(local_port("https://[::1]:8443"), Some(("https", 8443, "")));
        assert_eq!(local_port("https://[::1]"), Some(("https", 443, "")));
        assert_eq!(local_port("https://localhost.example.com/"), None);
        assert_eq!(local_port("https://example.com/http://localhost:1"), None);
        assert_eq!(local_port("about:blank"), None);
    }

    #[test]
    fn avoids_ports_in_use() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = taken.local_addr().unwrap().port();
        assert_ne!(free_port(port).unwrap(), port);
    }
}
