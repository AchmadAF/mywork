use serde::{Deserialize, Serialize};

pub type SessionId = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    /// The daemon's version, which the app compares with its own.
    pub daemon: String,
    /// `linux` or `windows`.
    pub os: String,
    pub hostname: String,
    pub home: String,
}

/// Where a session runs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NewSession {
    pub title: String,
    pub cwd: String,
    /// The program and its arguments, or nothing for the user's shell.
    pub command: Vec<String>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub title: String,
    pub cwd: String,
    pub status: SessionStatus,
    /// Whether it finished or asked something since it was last looked at.
    pub unseen: bool,
    pub agent: Option<AgentSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    /// A terminal, or an agent that has not been given anything to do.
    Idle,
    Working,
    /// An agent waits for an answer or a permission.
    NeedsYou,
    /// An agent finished its turn.
    Done,
    /// The program ended. The code is `None` when the daemon stopped with it.
    Exited(Option<u32>),
}

impl SessionStatus {
    pub fn is_running(self) -> bool {
        !matches!(self, Self::Exited(_))
    }
}

/// What makes a session an agent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub agent: String,
    /// The folder the agent was started for.
    pub project: String,
    pub worktree: Option<Worktree>,
    pub permission: PermissionMode,
    /// Shared by the sessions started from one prompt.
    pub group: Option<u64>,
    /// The agent's own name for its conversation, once known.
    pub conversation: Option<String>,
    /// Whether the conversation can be shown as a chat.
    pub chat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub path: String,
    pub branch: String,
    /// The branch it started from, which it merges back into.
    pub base: String,
    /// The commit it started from, which it is compared with.
    pub base_commit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PermissionMode {
    /// The agent asks as it does by default.
    #[default]
    Ask,
    /// File edits are accepted; commands are still asked about.
    AcceptEdits,
    /// Nothing is asked.
    Bypass,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub chat: bool,
    /// The permission modes it can be started in.
    pub permissions: Vec<PermissionMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartAgents {
    /// One session for each, in one group when there are several. An agent may
    /// be named twice.
    pub agents: Vec<String>,
    pub project: String,
    pub prompt: String,
    /// The new branch, each agent's with its name after it when there are
    /// several, or `None` to work in the project's folder itself.
    pub branch: Option<String>,
    pub permission: PermissionMode,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentHook {
    /// A conversation began or was resumed under this id.
    Started {
        conversation: String,
    },
    Working,
    NeedsYou,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

/// A folder that is a repository or holds a project of some language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundProject {
    pub path: String,
    pub branch: Option<String>,
    /// When it was last worked on, in seconds since 1970.
    pub used: u64,
}

/// Tells whether a file changed since it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub len: u64,
    /// A hash of the contents, as editing twice can fit in one clock tick.
    pub hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitStatus {
    /// Whether the path is in a repository at all.
    pub repository: bool,
    pub root: String,
    pub branch: String,
    /// Files that differ from the last commit.
    pub files: Vec<GitFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitFile {
    /// From the repository's root.
    pub path: String,
    pub change: GitChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitChange {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Transcript {
    /// How many entries there are in all. An entry never changes once it is
    /// sent, except that a tool's result arrives as an entry of its own.
    pub total: usize,
    /// Set when the conversation is another than before, so that the entries
    /// replace what the client has.
    pub conversation: Option<String>,
    pub entries: Vec<TranscriptEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranscriptEntry {
    User(String),
    Assistant(String),
    Thinking(String),
    ToolCall { id: String, name: String, summary: String, detail: String },
    ToolResult { id: String, error: bool, output: String },
}
