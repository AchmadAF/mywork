//! Tells a client when folders it shows change.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use notify::{Config, PollWatcher, RecursiveMode, Watcher};

/// How long changes are gathered before they are reported together.
const GATHER: Duration = Duration::from_millis(200);
const POLL: Duration = Duration::from_secs(3);

pub struct Watch {
    native: Option<Box<dyn Watcher + Send>>,
    /// For the Windows drives in WSL, which report no changes.
    poll: Option<Box<dyn Watcher + Send>>,
    sender: mpsc::Sender<PathBuf>,
    /// The watched paths, each as the client wrote it.
    paths: Arc<Mutex<BTreeMap<PathBuf, String>>>,
}

impl Watch {
    pub fn new(report: impl Fn(Vec<String>) + Send + 'static) -> Self {
        let (sender, changes) = mpsc::channel::<PathBuf>();
        let paths = Arc::new(Mutex::new(BTreeMap::<PathBuf, String>::new()));
        let watched = paths.clone();
        // Ends when the watchers are dropped, and the sender with them.
        thread::spawn(move || {
            while let Ok(first) = changes.recv() {
                thread::sleep(GATHER);
                let changed: Vec<PathBuf> =
                    std::iter::once(first).chain(changes.try_iter()).collect();
                let watched = watched.lock().unwrap();
                let found: BTreeSet<&String> = changed
                    .iter()
                    .flat_map(|path| [Some(path.as_path()), path.parent()])
                    .flatten()
                    .filter_map(|path| watched.get(path))
                    .collect();
                let found: Vec<String> = found.into_iter().cloned().collect();
                drop(watched);
                if !found.is_empty() {
                    report(found);
                }
            }
        });
        Self { native: None, poll: None, sender, paths }
    }

    /// Watches exactly these paths from now on. A path that can't be watched
    /// is left out: the client still sees its changes when it looks again.
    pub fn set(&mut self, wanted: Vec<String>) {
        let wanted: BTreeMap<PathBuf, String> =
            wanted.into_iter().map(|path| (PathBuf::from(&path), path)).collect();
        let current = std::mem::take(&mut *self.paths.lock().unwrap());
        for path in current.keys().filter(|path| !wanted.contains_key(*path)) {
            if let Some(watcher) = self.watcher(path) {
                let _ = watcher.unwatch(path);
            }
        }
        for path in wanted.keys().filter(|path| !current.contains_key(*path)) {
            if let Some(watcher) = self.watcher(path) {
                let _ = watcher.watch(path, RecursiveMode::NonRecursive);
            }
        }
        *self.paths.lock().unwrap() = wanted;
    }

    fn watcher(&mut self, path: &Path) -> Option<&mut Box<dyn Watcher + Send>> {
        let sender = self.sender.clone();
        let handler = move |event: notify::Result<notify::Event>| {
            if let Ok(event) = event
                && !event.kind.is_access()
            {
                for path in event.paths {
                    let _ = sender.send(path);
                }
            }
        };
        if on_windows_drive(path) {
            if self.poll.is_none() {
                let config = Config::default().with_poll_interval(POLL);
                self.poll = Some(Box::new(PollWatcher::new(handler, config).ok()?));
            }
            self.poll.as_mut()
        } else {
            if self.native.is_none() {
                self.native = Some(Box::new(notify::recommended_watcher(handler).ok()?));
            }
            self.native.as_mut()
        }
    }
}

pub(crate) fn on_windows_drive(path: &Path) -> bool {
    cfg!(target_os = "linux")
        && path.to_str().and_then(|path| path.strip_prefix("/mnt/")).is_some_and(|rest| {
            let mut chars = rest.chars();
            chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && matches!(chars.next(), None | Some('/'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_folder_a_file_changed_in() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let path = root.to_str().unwrap().to_owned();
        let (sender, reports) = mpsc::channel();
        let mut watch = Watch::new(move |paths| sender.send(paths).unwrap());
        watch.set(vec![path.clone()]);
        std::fs::write(root.join("new.txt"), "x").unwrap();
        assert_eq!(reports.recv_timeout(Duration::from_secs(10)).unwrap(), [path]);

        watch.set(vec![]);
        thread::sleep(GATHER * 3);
        while reports.try_recv().is_ok() {}
        std::fs::write(root.join("more.txt"), "x").unwrap();
        assert!(reports.recv_timeout(GATHER * 4).is_err());
    }

    #[test]
    fn knows_windows_drives() {
        let expected = cfg!(target_os = "linux");
        assert_eq!(on_windows_drive(Path::new("/mnt/d/work")), expected);
        assert!(!on_windows_drive(Path::new("/mnt/data")));
        assert!(!on_windows_drive(Path::new("/home/me")));
    }
}
