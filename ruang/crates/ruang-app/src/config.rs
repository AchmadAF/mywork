//! What the app remembers between runs, in one readable file.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ruang_client::HostSpec;
use ruang_proto::FoundProject;
use serde::{Deserialize, Serialize};

use crate::glass::Backdrop;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// The key of the host it is on.
    pub host: String,
    pub path: String,
}

/// A project that the daemon of a host found by itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub host: String,
    #[serde(flatten)]
    pub project: FoundProject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// Work, terminals and the browser beside each other.
    #[default]
    Split,
    /// Each of them a tab that fills the window.
    Tabs,
}

/// What is in front: of everything in tabs, and of the middle otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Front {
    Home,
    /// The files, agents and reviews that are open.
    #[default]
    Work,
    Terminal,
    Browser,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedTab {
    File { host: String, path: String },
    Agent { host: String, session: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

/// A port of an SSH host, and the one that stands for it here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tunnel {
    pub host: String,
    pub port: u16,
    pub local: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hosts: Vec<HostSpec>,
    /// The projects that were added or pinned, which come first.
    pub projects: Vec<Project>,
    /// The projects found, to have them at once next time.
    pub found: Vec<Found>,
    pub hidden: Vec<Project>,
    pub active_project: Option<Project>,
    pub tabs: Vec<SavedTab>,
    pub active_tab: usize,
    pub browser_tabs: Vec<String>,
    pub active_browser_tab: usize,
    /// The ports those tabs need open.
    pub tunnels: Vec<Tunnel>,

    pub window: Option<SavedWindow>,
    pub layout: Layout,
    pub front: Front,
    pub show_side: bool,
    /// The same while everything is a tab.
    pub show_side_in_tabs: bool,
    pub show_terminal: bool,
    pub show_browser: bool,
    pub side_width: f32,
    pub terminal_height: f32,
    pub browser_width: f32,
    pub explorer_height: f32,

    pub dark: bool,
    pub backdrop: Backdrop,
    pub font_size: f32,
    /// How many agents may work on this laptop, WSL included, at once.
    pub max_local_agents: usize,
    /// The address a search goes to, with the words after it.
    pub search: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hosts: vec![HostSpec::Local],
            projects: Vec::new(),
            found: Vec::new(),
            hidden: Vec::new(),
            active_project: None,
            tabs: Vec::new(),
            active_tab: 0,
            browser_tabs: Vec::new(),
            active_browser_tab: 0,
            tunnels: Vec::new(),
            window: None,
            layout: Layout::default(),
            front: Front::default(),
            show_side: true,
            show_side_in_tabs: false,
            show_terminal: true,
            show_browser: false,
            side_width: 260.,
            terminal_height: 260.,
            browser_width: 520.,
            explorer_height: 420.,
            dark: true,
            backdrop: Backdrop::default(),
            font_size: 13.,
            max_local_agents: 2,
            search: "https://www.google.com/search?q=".to_owned(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        ruang_ipc::state_dir().unwrap_or_else(|_| PathBuf::from(".")).join("config.json")
    }

    /// Loads the file. One that can't be read is kept aside, not overwritten.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else { return Self::default() };
        serde_json::from_str(&text).unwrap_or_else(|_| {
            let _ = fs::rename(path, path.with_extension("broken.json"));
            Self::default()
        })
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let temporary = path.with_extension("new");
        fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&temporary, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_everything_and_fills_in_what_is_missing() {
        let config = Config {
            hosts: vec![HostSpec::Local, HostSpec::Wsl { distribution: "ubuntu".into() }],
            found: vec![Found {
                host: "local".into(),
                project: FoundProject { path: "D:\\app".into(), branch: None, used: 7 },
            }],
            layout: Layout::Tabs,
            tabs: vec![SavedTab::Agent { host: "local".into(), session: 3 }],
            ..Config::default()
        };
        let text = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&text).unwrap(), config);
        assert_eq!(serde_json::from_str::<Config>("{}").unwrap(), Config::default());
    }
}
