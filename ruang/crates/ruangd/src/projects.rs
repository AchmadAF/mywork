//! Finds the projects on a host, so that nobody has to add them by hand.

use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;
use ruang_proto::FoundProject;

/// Looking ends here, with what was found so far.
const LONGEST: Duration = Duration::from_secs(10);
const MOST: usize = 300;
/// How many folders below a starting point a project may be.
const DEPTH: usize = 4;

/// Files that make a folder a project when it is no repository.
const MARKERS: [&str; 14] = [
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "go.mod",
    "composer.json",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "pubspec.yaml",
    "deno.json",
    "mix.exs",
    "Gemfile",
];

/// Folders that hold other people's code, or none.
const SKIPPED: [&str; 18] = [
    "node_modules",
    "target",
    "vendor",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "snap",
    "Library",
    "AppData",
    "Application Data",
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "System Volume Information",
    "Recovery",
    "PerfLogs",
];

/// The projects on this host, the last used first.
pub fn find() -> Result<Vec<FoundProject>> {
    Ok(search(roots(), Instant::now() + LONGEST))
}

fn is_skipped(name: &str) -> bool {
    name.starts_with(['.', '$']) || SKIPPED.iter().any(|skipped| skipped.eq_ignore_ascii_case(name))
}

/// Looks level by level, so that when time runs out the near ones are known.
fn search(roots: Vec<(PathBuf, usize)>, end: Instant) -> Vec<FoundProject> {
    let starts: HashSet<PathBuf> = roots.iter().map(|(path, _)| path.clone()).collect();
    let mut queue: VecDeque<(PathBuf, usize)> = roots.into();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    while let Some((folder, depth)) = queue.pop_front() {
        if Instant::now() > end {
            break;
        }
        if !seen.insert(folder.clone()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else { continue };
        let mut folders = Vec::new();
        let mut is_project = false;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            is_project |= name == ".git" || MARKERS.contains(&name.as_str());
            // Not through links, which may lead back up.
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && !is_skipped(&name) {
                folders.push(entry.path());
            }
        }
        // A home folder kept in Git is still where the projects are.
        if is_project && !starts.contains(&folder) {
            found.push(describe(&folder));
        } else if depth > 0 {
            // One that is a starting point itself keeps its own depth.
            let below = folders.into_iter().filter(|folder| !starts.contains(folder));
            queue.extend(below.map(|folder| (folder, depth - 1)));
        }
    }
    found.sort_by_key(|project| std::cmp::Reverse(project.used));
    found.truncate(MOST);
    found
}

fn describe(folder: &Path) -> FoundProject {
    let git = folder.join(".git");
    let head = fs::read_to_string(git.join("HEAD")).unwrap_or_default();
    let branch = head.trim().strip_prefix("ref: refs/heads/").map(str::to_owned);
    // Git touches these with each commit, checkout and add.
    let used = [git.join("index"), git.join("HEAD"), folder.to_owned()]
        .iter()
        .filter_map(|path| fs::metadata(path).ok()?.modified().ok())
        .filter_map(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|time| time.as_secs())
        .max()
        .unwrap_or_default();
    FoundProject { path: folder.to_string_lossy().into_owned(), branch, used }
}

#[cfg(windows)]
fn roots() -> Vec<(PathBuf, usize)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const FIXED: u32 = 3;
    let mut roots: Vec<_> = ruang_ipc::home_dir().into_iter().map(|home| (home, DEPTH)).collect();
    for letter in 'A'..='Z' {
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
        // Neither a network drive nor a disc, which may take long to answer.
        // SAFETY: the text ends with a zero.
        if unsafe { GetDriveTypeW(wide.as_ptr()) } == FIXED {
            roots.push((PathBuf::from(root), DEPTH - 1));
        }
    }
    roots
}

#[cfg(unix)]
fn roots() -> Vec<(PathBuf, usize)> {
    let mut roots: Vec<_> = ruang_ipc::home_dir().into_iter().map(|home| (home, DEPTH)).collect();
    roots.extend(["/srv", "/var/www"].map(|path| (PathBuf::from(path), DEPTH - 1)));
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    if kernel.to_lowercase().contains("microsoft") {
        roots.extend(windows_drives());
    }
    roots
}

/// The drives of Windows as WSL sees them. Its system drive is left to the
/// folders of its users, as looking there is slow from here.
#[cfg(unix)]
fn windows_drives() -> Vec<(PathBuf, usize)> {
    let folders = |path: &str| {
        let entries = fs::read_dir(path).into_iter().flatten().flatten();
        entries.map(|entry| (entry.path(), entry.file_name().to_string_lossy().into_owned()))
    };
    let drives = folders("/mnt")
        .filter(|(_, name)| name.len() == 1 && name != "c")
        .map(|(path, _)| (path, DEPTH - 1));
    let users = folders("/mnt/c/Users")
        .filter(|(_, name)| {
            !["All Users", "Default", "Default User", "Public"].contains(&name.as_str())
        })
        .filter(|(path, _)| path.is_dir())
        .map(|(path, _)| (path, DEPTH - 2));
    drives.chain(users).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_projects_and_not_what_is_inside_them() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let make = |path: &str, text: &str| {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        make(".git/HEAD", "ref: refs/heads/dotfiles\n");
        make("work/app/.git/HEAD", "ref: refs/heads/feat/a\n");
        make("work/app/tool/package.json", "{}");
        make("site/package.json", "{}");
        make("site/node_modules/lib/package.json", "{}");
        make(".cache/thing/Cargo.toml", "");
        make("notes/todo.txt", "");
        make("a/b/c/d/e/Cargo.toml", "");

        let end = Instant::now() + Duration::from_secs(60);
        let mut found: Vec<_> = search(vec![(home.to_owned(), DEPTH)], end)
            .into_iter()
            .map(|project| {
                assert!(project.used > 0);
                let path = Path::new(&project.path).strip_prefix(home).unwrap().to_owned();
                (path, project.branch)
            })
            .collect();
        found.sort();
        let app = Path::new("work").join("app");
        assert_eq!(found, [("site".into(), None), (app, Some("feat/a".to_owned()))]);
    }

    #[test]
    fn stops_when_time_runs_out() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("app")).unwrap();
        fs::write(dir.path().join("app").join("go.mod"), "").unwrap();
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert!(search(vec![(dir.path().to_owned(), DEPTH)], past).is_empty());
    }
}
