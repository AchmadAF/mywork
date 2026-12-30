//! The protocol between the app and the daemon on each host.
//!
//! Messages are postcard, each after its length, over any byte stream: a named
//! pipe, a Unix socket, or the standard streams of `ruangd bridge` started
//! through `wsl.exe` or `ssh`.

mod types;
mod wire;

use serde::{Deserialize, Serialize};

pub use types::*;
pub use wire::{MAX_MESSAGE, read_message, write_message};

/// Raised with any change to the messages there are. New ones go last instead,
/// and are not sent to an older daemon: the app installs its own on each host,
/// so the two only differ while an update waits for old sessions.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Always first.
    Hello {
        version: u32,
    },
    Request {
        id: u64,
        request: Request,
    },
    /// Ends the daemon and all it runs, or with `if_idle` only when nothing
    /// runs. Answered as request 0. Like the messages above it keeps its
    /// place, so that any version can stop any other.
    Stop {
        if_idle: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMessage {
    Hello { version: u32, host: HostInfo },
    Response { id: u64, result: Result<Response, String> },
    Event(Event),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Request {
    // Sessions.
    ListSessions,
    CreateSession(NewSession),
    /// Starts sending the session's output, beginning with its whole screen.
    Attach {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
    Detach {
        session: SessionId,
    },
    Input {
        session: SessionId,
        data: Vec<u8>,
    },
    Resize {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
    Rename {
        session: SessionId,
        title: String,
    },
    /// Runs a session's program again, an agent on its last conversation.
    Restart {
        session: SessionId,
    },
    /// Marks a finished turn as seen.
    MarkSeen {
        session: SessionId,
    },
    /// Ends the program and forgets the session. Its worktree stays.
    Close {
        session: SessionId,
    },

    // Files. Paths are absolute, in the host's own form.
    ListDir {
        path: String,
    },
    ReadFile {
        path: String,
    },
    /// Writes a file, refusing when it no longer matches `expected`.
    WriteFile {
        path: String,
        data: Vec<u8>,
        expected: Option<FileStamp>,
    },
    CreateFile {
        path: String,
    },
    CreateDir {
        path: String,
    },
    RenamePath {
        from: String,
        to: String,
    },
    /// Moves to the system's trash.
    TrashPath {
        path: String,
    },
    /// Replaces the set of paths whose changes this client hears about.
    Watch {
        paths: Vec<String>,
    },

    // Agents.
    ListAgents,
    StartAgents(StartAgents),
    /// The conversation of an agent's session, from entry `after` on.
    Transcript {
        session: SessionId,
        after: usize,
    },
    /// Types a prompt into an agent and submits it.
    SendPrompt {
        session: SessionId,
        text: String,
    },
    /// Reported by an agent's hook, through `ruangd hook`.
    AgentHook {
        session: SessionId,
        event: AgentHook,
    },

    // Git, in any folder of a working tree.
    GitStatus {
        path: String,
    },
    /// What the working tree holds beyond `base`, or beyond the last commit.
    GitDiff {
        path: String,
        base: Option<String>,
        file: Option<String>,
    },
    GitCommit {
        path: String,
        message: String,
    },
    GitBranches {
        path: String,
    },
    GitInit {
        path: String,
    },
    /// Merges a session's branch into the branch it started from.
    MergeSession {
        session: SessionId,
    },
    /// Deletes a session with its worktree and branch. Without `force` it
    /// refuses when that would lose work.
    DiscardSession {
        session: SessionId,
        force: bool,
    },
    /// Keeps one session of a fan-out and discards the rest.
    KeepSession {
        session: SessionId,
        force: bool,
    },

    /// Looks for the projects on the host.
    FindProjects,

    /// Serves a folder over HTTP, reloading pages as its files change.
    LiveServer {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Done,
    Sessions(Vec<SessionInfo>),
    Dir(Vec<DirEntry>),
    File {
        data: Vec<u8>,
        stamp: FileStamp,
    },
    Written(FileStamp),
    Agents(Vec<AgentInfo>),
    Transcript(Transcript),
    GitStatus(GitStatus),
    Diff(String),
    Branches(Vec<String>),
    /// The commit made or merged.
    Commit(String),
    /// The last used first.
    Projects(Vec<FoundProject>),
    /// The port the folder is served on, at `127.0.0.1`.
    LiveServer {
        port: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    SessionChanged(SessionInfo),
    SessionRemoved(SessionId),
    /// Output of an attached session. With `reset` it is the whole screen,
    /// replacing what the client has.
    Output {
        session: SessionId,
        reset: bool,
        data: Vec<u8>,
    },
    /// Text a program put on the clipboard.
    Copy {
        session: SessionId,
        text: String,
    },
    /// Something changed at or directly under these watched paths.
    FilesChanged {
        paths: Vec<String>,
    },
}
