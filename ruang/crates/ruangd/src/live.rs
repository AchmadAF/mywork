//! Serves a folder over HTTP, reloading its pages as files change.

use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead as _, BufReader, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use notify::{Config, PollWatcher, RecursiveMode, Watcher};

use crate::watch::on_windows_drive;

/// Where a served page keeps its reload connection open.
const LIVE: &str = "/__ruang_live";
/// The script added to every page served.
const SCRIPT: &str =
    "<script>new EventSource('/__ruang_live').onmessage = () => location.reload();</script>";
/// How long changes are gathered before a page is told to reload.
const GATHER: Duration = Duration::from_millis(120);
const KEEPALIVE: Duration = Duration::from_secs(15);
const MAX_HEAD: usize = 16 << 10;
const POLL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct LiveServers {
    servers: Mutex<HashMap<String, Live>>,
}

impl LiveServers {
    /// Serves the folder at `path` and answers with its port. A folder that is
    /// already served keeps its port.
    pub fn start(&self, path: &str) -> Result<u16> {
        let root = Path::new(path);
        if !root.is_dir() {
            bail!("{path} is not a folder");
        }
        let root = root.canonicalize().with_context(|| path.to_owned())?;
        let key = root.to_string_lossy().into_owned();
        let mut servers = self.servers.lock().unwrap();
        if let Some(live) = servers.get(&key) {
            return Ok(live.port);
        }
        let live = Live::start(root)?;
        let port = live.port;
        servers.insert(key, live);
        Ok(port)
    }
}

struct Live {
    port: u16,
    address: SocketAddr,
    shared: Arc<Shared>,
    _watcher: Box<dyn Watcher + Send>,
}

impl Live {
    fn start(root: PathBuf) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared::default());
        let (sender, changes) = mpsc::channel();
        let watching = shared.clone();
        thread::spawn(move || {
            while changes.recv().is_ok() {
                thread::sleep(GATHER);
                while changes.try_recv().is_ok() {}
                if watching.stop.load(Ordering::Relaxed) {
                    return;
                }
                watching.bump();
            }
        });
        let handler = move |event: notify::Result<notify::Event>| {
            if let Ok(event) = event
                && !event.kind.is_access()
                && !event.paths.iter().any(|path| ignored(path))
            {
                let _ = sender.send(());
            }
        };
        let mut watcher: Box<dyn Watcher + Send> = if on_windows_drive(&root) {
            let config = Config::default().with_poll_interval(POLL);
            Box::new(PollWatcher::new(handler, config)?)
        } else {
            Box::new(notify::recommended_watcher(handler)?)
        };
        watcher.watch(&root, RecursiveMode::Recursive)?;

        let accepting = shared.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                if accepting.stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(stream) = stream {
                    let (root, shared) = (root.clone(), accepting.clone());
                    thread::spawn(move || {
                        let _ = serve(stream, &root, &shared);
                    });
                }
            }
        });
        Ok(Self { port: address.port(), address, shared, _watcher: watcher })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake();
        // Wakes the accept loop, which then sees the flag.
        let _ = TcpStream::connect(self.address);
    }
}

#[derive(Default)]
struct Shared {
    version: Mutex<u64>,
    changed: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn bump(&self) {
        *self.version.lock().unwrap() += 1;
        self.changed.notify_all();
    }

    fn wake(&self) {
        self.changed.notify_all();
    }

    fn version(&self) -> u64 {
        *self.version.lock().unwrap()
    }

    /// Waits until the version moves past `seen`, the stop flag is set, or the
    /// timeout passes.
    fn wait(&self, seen: u64, timeout: Duration) -> u64 {
        let version = self.version.lock().unwrap();
        let (version, _) = self
            .changed
            .wait_timeout_while(version, timeout, |version| {
                *version == seen && !self.stop.load(Ordering::Relaxed)
            })
            .unwrap();
        *version
    }
}

/// Changes here are noise, and come often while packages install or Git runs.
fn ignored(path: &Path) -> bool {
    path.components().any(|part| matches!(part.as_os_str().to_str(), Some(".git" | "node_modules")))
}

fn serve(stream: TcpStream, root: &Path, shared: &Arc<Shared>) -> io::Result<()> {
    let Some(head) = read_head(&stream)? else { return Ok(()) };
    let mut lines = head.lines();
    let mut request = lines.next().unwrap_or_default().split_whitespace();
    let (method, target) = (request.next().unwrap_or_default(), request.next().unwrap_or("/"));
    let host = lines.take_while(|line| !line.is_empty()).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("host").then(|| value.trim())
    });
    if !host.is_some_and(local_host) {
        return reply(
            &stream,
            false,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"local addresses only",
        );
    }
    let url = target.split(['?', '#']).next().unwrap_or("/");
    if url == LIVE {
        return if method == "GET" {
            stream_live(stream, shared)
        } else {
            reply(
                &stream,
                false,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                b"GET only",
            )
        };
    }
    if method != "GET" && method != "HEAD" {
        return reply(
            &stream,
            false,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"GET only",
        );
    }
    let head_only = method == "HEAD";
    let Some(parts) = path_parts(url) else {
        return reply(
            &stream,
            head_only,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            b"bad path",
        );
    };
    let mut path = root.to_path_buf();
    for part in parts {
        path.push(part);
    }
    if path.is_dir() {
        let index = ["index.html", "index.htm"]
            .into_iter()
            .map(|name| path.join(name))
            .find(|index| index.is_file());
        if let Some(index) = index {
            path = index;
        } else {
            let body = listing(&path, url.trim_end_matches('/'));
            return reply(&stream, head_only, "200 OK", "text/html; charset=utf-8", &body);
        }
    }
    let Ok(data) = fs::read(&path) else {
        return reply(
            &stream,
            head_only,
            "404 Not Found",
            "text/plain; charset=utf-8",
            b"not found",
        );
    };
    let kind = mime(&path);
    let data = if kind.starts_with("text/html") { with_live(data) } else { data };
    reply(&stream, head_only, "200 OK", kind, &data)
}

fn read_head(stream: &TcpStream) -> io::Result<Option<String>> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        head.push_str(&line);
        if line == "\r\n" || line == "\n" {
            return Ok(Some(head));
        }
        if head.len() > MAX_HEAD {
            return Ok(None);
        }
    }
}

fn local_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

fn path_parts(url: &str) -> Option<Vec<String>> {
    let mut bytes = Vec::with_capacity(url.len());
    let mut rest = url.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(first);
            rest = tail;
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    let mut parts = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part if part.bytes().any(|byte| matches!(byte, b'\\' | b':' | b'\0')) => return None,
            part => parts.push(part.to_owned()),
        }
    }
    Some(parts)
}

fn reply(
    mut stream: &TcpStream,
    head_only: bool,
    status: &str,
    kind: &str,
    body: &[u8],
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if !head_only {
        stream.write_all(body)?;
    }
    stream.flush()
}

/// Keeps the page's event stream open and tells it to reload after a change.
fn stream_live(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: keep-alive\r\n\r\n",
    )?;
    stream.flush()?;
    let mut seen = shared.version();
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let now = shared.wait(seen, KEEPALIVE);
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if now != seen {
            seen = now;
            stream.write_all(b"data: reload\n\n")?;
        } else {
            stream.write_all(b": keepalive\n\n")?;
        }
        stream.flush()?;
    }
}

fn mime(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

fn with_live(data: Vec<u8>) -> Vec<u8> {
    let html = match String::from_utf8(data) {
        Ok(html) => html,
        Err(error) => return error.into_bytes(),
    };
    let at = html.to_ascii_lowercase().rfind("</body>").unwrap_or(html.len());
    format!("{}{SCRIPT}{}", &html[..at], &html[at..]).into_bytes()
}

fn listing(dir: &Path, base: &str) -> Vec<u8> {
    let mut entries: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    entries.sort_by_cached_key(|entry| {
        let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        (!folder, entry.file_name().to_string_lossy().to_lowercase())
    });
    let mut html = String::from("<!doctype html><meta charset=\"utf-8\"><title>Folder</title><ul>");
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let slash = if folder { "/" } else { "" };
        html.push_str(&format!(
            "<li><a href=\"{base}/{}{slash}\">{}</a></li>",
            encode(&name),
            escape(&name)
        ));
    }
    html.push_str("</ul>");
    with_live(html.into_bytes())
}

fn encode(name: &str) -> String {
    let mut text = String::new();
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                text.push(char::from(byte));
            }
            byte => text.push_str(&format!("%{byte:02X}")),
        }
    }
    text
}

fn escape(name: &str) -> String {
    let mut text = String::new();
    for ch in name.chars() {
        match ch {
            '&' => text.push_str("&amp;"),
            '<' => text.push_str("&lt;"),
            '>' => text.push_str("&gt;"),
            '"' => text.push_str("&quot;"),
            ch => text.push(ch),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn request(port: u16, text: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::io::Write::write_all(&mut stream, text.as_bytes()).unwrap();
        let mut answer = String::new();
        std::io::Read::read_to_string(&mut stream, &mut answer).unwrap();
        answer
    }

    fn get(port: u16, path: &str) -> String {
        request(port, &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"))
    }

    #[test]
    fn serves_files_and_marks_pages_for_reload() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index.html"), "<body>hi</body>").unwrap();
        fs::write(dir.path().join("site.css"), "body{}").unwrap();
        let servers = LiveServers::default();
        let path = dir.path().to_str().unwrap();
        let port = servers.start(path).unwrap();
        assert_eq!(port, servers.start(path).unwrap());

        let page = get(port, "/");
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        assert!(page.contains("<body>hi<script>new EventSource('/__ruang_live')"));
        let css = get(port, "/site.css");
        assert!(css.contains("Content-Type: text/css"), "{css}");
        assert!(css.ends_with("body{}"), "{css}");
    }

    #[test]
    fn only_serves_inside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret.txt"), "no").unwrap();
        let servers = LiveServers::default();
        let port = servers.start(dir.path().to_str().unwrap()).unwrap();

        assert!(get(port, "/missing.html").starts_with("HTTP/1.1 404"));
        assert!(get(port, "/../secret.txt").starts_with("HTTP/1.1 400"));
        assert!(get(port, "/%2e%2e/secret.txt").starts_with("HTTP/1.1 400"));
        assert!(get(port, "/..%5csecret.txt").starts_with("HTTP/1.1 400"));
        let foreign = request(port, "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n");
        assert!(foreign.starts_with("HTTP/1.1 403"), "{foreign}");
        let listing = get(port, "/");
        assert!(listing.contains("secret.txt"), "{listing}");
        let not_a_folder = dir.path().join("secret.txt");
        assert!(servers.start(not_a_folder.to_str().unwrap()).is_err());
    }

    #[test]
    fn tells_open_pages_when_a_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index.html"), "one").unwrap();
        let servers = LiveServers::default();
        let port = servers.start(dir.path().to_str().unwrap()).unwrap();

        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::io::Write::write_all(
            &mut stream,
            b"GET /__ruang_live HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        fs::write(dir.path().join("index.html"), "two").unwrap();
        let mut seen = String::new();
        while !seen.contains("data: reload") {
            let mut buffer = [0; 64];
            let read = reader.read(&mut buffer).unwrap();
            assert!(read > 0, "the stream closed before a reload came");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
    }
}
