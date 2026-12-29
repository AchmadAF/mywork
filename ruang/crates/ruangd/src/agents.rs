//! The coding agents this host can run, and how each is started.

use std::{
    collections::HashSet,
    env, fs,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use ruang_proto::{AgentInfo, PermissionMode};
use serde::{Deserialize, Serialize};

/// The file in the state folder that adds agents or changes the built-in ones.
pub const CONFIG_FILE: &str = "agents.json";

/// An agent's command line. The same shape is read from [`CONFIG_FILE`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub prompt: PromptStyle,
    /// Extra arguments that make it ask before it acts.
    #[serde(default)]
    pub ask: Vec<String>,
    /// Extra arguments that let it edit files; without them it can't be
    /// started in that mode.
    #[serde(default)]
    pub accept_edits: Option<Vec<String>>,
    #[serde(default)]
    pub bypass: Option<Vec<String>>,
    /// Arguments that go on with the last conversation in the folder.
    #[serde(default)]
    pub resume: Vec<String>,
    /// Arguments that go on with a conversation by its id, put after them.
    #[serde(default)]
    pub resume_id: Vec<String>,
    /// Variables for each mode, as OpenCode takes its permissions there.
    #[serde(default)]
    pub ask_env: Vec<(String, String)>,
    #[serde(default)]
    pub accept_edits_env: Vec<(String, String)>,
    #[serde(skip)]
    pub reports: Reports,
}

/// How an agent takes its first prompt.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptStyle {
    /// As the last argument.
    #[default]
    Argument,
    /// After this option.
    Option(String),
    /// Typed in once it is ready.
    Typed,
}

/// What an agent tells about itself beyond what its terminal shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reports {
    #[default]
    Nothing,
    Claude,
    Codex,
}

/// What to run for a session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Launch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    /// A prompt to type in, for agents that take none as an argument.
    pub typed: Option<String>,
}

fn strings<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.map(str::to_owned).to_vec()
}

fn opencode_permissions(edit: &str) -> Vec<(String, String)> {
    let config = format!(r#"{{"permission":{{"edit":"{edit}","bash":"ask"}}}}"#);
    vec![("OPENCODE_CONFIG_CONTENT".to_owned(), config)]
}

fn built_in() -> Vec<Agent> {
    vec![
        Agent {
            id: "claude".into(),
            name: "Claude Code".into(),
            command: strings(["claude"]),
            ask: strings(["--permission-mode", "manual"]),
            accept_edits: Some(strings(["--permission-mode", "acceptEdits"])),
            bypass: Some(strings(["--permission-mode", "bypassPermissions"])),
            resume: strings(["--continue"]),
            resume_id: strings(["--resume"]),
            reports: Reports::Claude,
            ..Agent::default()
        },
        Agent {
            id: "codex".into(),
            name: "Codex".into(),
            command: strings(["codex"]),
            ask: strings(["--sandbox", "read-only", "--ask-for-approval", "on-request"]),
            accept_edits: Some(strings([
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "on-request",
            ])),
            bypass: Some(strings(["--dangerously-bypass-approvals-and-sandbox"])),
            resume: strings(["resume", "--last"]),
            resume_id: strings(["resume"]),
            reports: Reports::Codex,
            ..Agent::default()
        },
        Agent {
            id: "opencode".into(),
            name: "OpenCode".into(),
            command: strings(["opencode"]),
            prompt: PromptStyle::Option("--prompt".into()),
            ask_env: opencode_permissions("ask"),
            accept_edits: Some(vec![]),
            accept_edits_env: opencode_permissions("allow"),
            bypass: Some(strings(["--auto"])),
            resume: strings(["--continue"]),
            ..Agent::default()
        },
        Agent {
            id: "omp".into(),
            name: "OMP".into(),
            command: strings(["omp"]),
            bypass: Some(strings(["--auto-approve"])),
            resume: strings(["--continue"]),
            ..Agent::default()
        },
        Agent {
            id: "hermes".into(),
            name: "Hermes".into(),
            command: strings(["hermes", "--tui"]),
            prompt: PromptStyle::Option("--query".into()),
            bypass: Some(strings(["--yolo"])),
            ..Agent::default()
        },
        Agent {
            id: "gemini".into(),
            name: "Gemini CLI".into(),
            command: strings(["gemini"]),
            prompt: PromptStyle::Option("--prompt-interactive".into()),
            bypass: Some(strings(["--yolo"])),
            resume: strings(["--resume", "latest"]),
            ..Agent::default()
        },
    ]
}

/// The built-in agents with the user's own added or put in their place.
pub fn catalog(state_dir: &Path) -> Result<Vec<Agent>> {
    let mut agents = built_in();
    let path = state_dir.join(CONFIG_FILE);
    let Ok(text) = fs::read_to_string(&path) else { return Ok(agents) };
    let custom: Vec<Agent> =
        serde_json::from_str(&text).with_context(|| format!("in {}", path.display()))?;
    for mut agent in custom {
        if agent.id.is_empty() || agent.command.is_empty() {
            bail!("an agent in {} has no id or no command", path.display());
        }
        match agents.iter_mut().find(|known| known.id == agent.id) {
            Some(known) => {
                agent.reports = known.reports;
                *known = agent;
            }
            None => agents.push(agent),
        }
    }
    Ok(agents)
}

pub fn list(state_dir: &Path) -> Result<Vec<AgentInfo>> {
    let agents = catalog(state_dir)?;
    let installed = installed(&agents);
    Ok(agents
        .into_iter()
        .map(|agent| AgentInfo {
            installed: installed.contains(&agent.command[0]),
            chat: agent.reports != Reports::Nothing,
            permissions: agent.permissions(),
            id: agent.id,
            name: agent.name,
        })
        .collect())
}

/// Which programs a session would find. Asked of the login shell, as version
/// managers and `~/.local/bin` are often only on its path.
#[cfg(unix)]
fn installed(agents: &[Agent]) -> HashSet<String> {
    const MARK: &str = "ruang-has:";
    let script =
        format!(r#"for a in "$@"; do command -v -- "$a" >/dev/null && echo "{MARK}$a"; done"#);
    let mut command = if is_fish() {
        // Fish has its own syntax, but passes on the path it set up.
        let mut command = Command::new(shell());
        command.args(["-lc", "exec sh -c $argv", &script, "ruang"]);
        command
    } else {
        let mut command = Command::new(shell());
        command.args(["-lic", &script, "ruang"]);
        command
    };
    command.args(agents.iter().map(|agent| &agent.command[0]));
    command.stdin(Stdio::null()).stderr(Stdio::null());
    // An interactive shell takes over the terminal of whoever started it.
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
    let output = command.output().map(|output| output.stdout).unwrap_or_default();
    String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| line.split_once(MARK))
        .map(|(_, program)| program.trim().to_owned())
        .collect()
}

#[cfg(windows)]
fn installed(agents: &[Agent]) -> HashSet<String> {
    agents
        .iter()
        .map(|agent| agent.command[0].clone())
        .filter(|program| find_program(program).is_some())
        .collect()
}

#[cfg(windows)]
fn find_program(program: &str) -> Option<std::path::PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .flat_map(|dir| ["exe", "cmd", "bat"].map(|kind| dir.join(format!("{program}.{kind}"))))
        .find(|file| file.is_file())
}

pub fn shell() -> String {
    if cfg!(windows) {
        return "powershell.exe".to_owned();
    }
    env::var("SHELL").ok().filter(|shell| !shell.is_empty()).unwrap_or_else(|| {
        let bash = Path::new("/bin/bash").exists();
        if bash { "/bin/bash" } else { "/bin/sh" }.to_owned()
    })
}

fn is_fish() -> bool {
    shell().ends_with("/fish")
}

/// Runs a program as the user's shell would find it.
pub fn through_shell(argv: Vec<String>) -> Vec<String> {
    if cfg!(windows) {
        return argv;
    }
    let mut wrapped = if is_fish() {
        vec![shell(), "-lic".into(), "exec $argv".into()]
    } else {
        vec![shell(), "-lic".into(), r#"exec "$@""#.into(), "ruang".into()]
    };
    wrapped.extend(argv);
    wrapped
}

/// Whether a session starts anew or goes on.
#[derive(Debug, Clone, Copy)]
pub enum Start<'a> {
    New { prompt: &'a str },
    Resume { conversation: Option<&'a str> },
}

impl Agent {
    pub fn permissions(&self) -> Vec<PermissionMode> {
        let mut modes = vec![PermissionMode::Ask];
        modes.extend(self.accept_edits.is_some().then_some(PermissionMode::AcceptEdits));
        modes.extend(self.bypass.is_some().then_some(PermissionMode::Bypass));
        modes
    }

    /// The command for a session. `ruangd` is this program, which the agent
    /// runs to report what it is doing.
    pub fn launch(
        &self,
        permission: PermissionMode,
        start: Start<'_>,
        state_dir: &Path,
        ruangd: &str,
    ) -> Result<Launch> {
        let mut launch = Launch { argv: self.command.clone(), ..Launch::default() };

        // Codex's resume is a subcommand, so it comes before the options.
        if let Start::Resume { conversation } = start {
            match conversation {
                Some(id) if !self.resume_id.is_empty() => {
                    launch.argv.extend(self.resume_id.clone());
                    launch.argv.push(id.to_owned());
                }
                _ => launch.argv.extend(self.resume.clone()),
            }
        }

        let (arguments, variables) = match permission {
            PermissionMode::Ask => (Some(&self.ask), Some(&self.ask_env)),
            PermissionMode::AcceptEdits => {
                (self.accept_edits.as_ref(), Some(&self.accept_edits_env))
            }
            PermissionMode::Bypass => (self.bypass.as_ref(), None),
        };
        // Never start with fewer questions than were asked for, nor more.
        let Some(arguments) = arguments else {
            bail!("{} can't be started in this permission mode", self.name);
        };
        launch.argv.extend(arguments.clone());
        launch.env.extend(variables.into_iter().flatten().cloned());

        match self.reports {
            Reports::Claude => {
                let settings = state_dir.join("claude-hooks.json");
                fs::write(&settings, claude_settings(ruangd))?;
                launch.argv.extend(["--settings".into(), settings.display().to_string()]);
            }
            Reports::Codex => {
                let program = toml_string(ruangd);
                launch.argv.extend([
                    "-c".into(),
                    format!(r#"notify=[{program},"hook","codex"]"#),
                    "-c".into(),
                    r#"tui.notifications=["approval-requested"]"#.into(),
                    "-c".into(),
                    r#"tui.notification_method="bel""#.into(),
                ]);
            }
            Reports::Nothing => {}
        }

        if let Start::New { prompt } = start
            && !prompt.trim().is_empty()
        {
            // A prompt that begins like an option must not become one.
            let prompt =
                if prompt.starts_with('-') { format!(" {prompt}") } else { prompt.to_owned() };
            match &self.prompt {
                _ if needs_typing(&self.command[0]) => launch.typed = Some(prompt),
                PromptStyle::Typed => launch.typed = Some(prompt),
                PromptStyle::Argument => launch.argv.push(prompt),
                PromptStyle::Option(option) => launch.argv.extend([option.clone(), prompt]),
            }
        }
        Ok(launch)
    }
}

/// Windows runs scripts through `cmd.exe`, which would read parts of a prompt
/// as commands, so they are given none on their command line.
fn needs_typing(program: &str) -> bool {
    #[cfg(windows)]
    return find_program(program)
        .is_none_or(|path| path.extension().is_none_or(|kind| !kind.eq_ignore_ascii_case("exe")));
    #[cfg(not(windows))]
    {
        let _ = program;
        false
    }
}

fn toml_string(text: &str) -> String {
    // Paths have none of the control characters where the two would differ.
    serde_json::Value::from(text).to_string()
}

fn claude_settings(ruangd: &str) -> String {
    // Run by a POSIX shell, on Windows by Git Bash.
    let program = ruangd.replace('\\', "/").replace('\'', r"'\''");
    let hook = serde_json::json!([{
        "hooks": [{ "type": "command", "command": format!("'{program}' hook claude"), "timeout": 5 }]
    }]);
    let hooks: serde_json::Map<_, _> = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "Notification",
        "Stop",
    ]
    .into_iter()
    .map(|event| (event.to_owned(), hook.clone()))
    .collect();
    serde_json::json!({ "hooks": hooks }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str) -> Agent {
        built_in().into_iter().find(|agent| agent.id == id).unwrap()
    }

    fn launch(id: &str, permission: PermissionMode, start: Start<'_>) -> Launch {
        let dir = tempfile::tempdir().unwrap();
        agent(id).launch(permission, start, dir.path(), "/opt/ruangd").unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn asks_unless_told_otherwise() {
        let start = Start::New { prompt: "fix it" };
        let ask = launch("claude", PermissionMode::Ask, start).argv;
        assert_eq!(ask[..3], ["claude", "--permission-mode", "manual"]);
        assert_eq!(ask.last().unwrap(), "fix it");
        for id in ["claude", "codex", "opencode", "omp", "hermes", "gemini"] {
            for permission in [PermissionMode::Ask, PermissionMode::AcceptEdits] {
                if !agent(id).permissions().contains(&permission) {
                    continue;
                }
                let launch = launch(id, permission, start);
                for skipped in agent(id).bypass.unwrap() {
                    if skipped != "--permission-mode" {
                        assert!(!launch.argv.contains(&skipped), "{id} skips permissions");
                    }
                }
            }
        }
        let opencode = launch("opencode", PermissionMode::Ask, start);
        assert!(opencode.env[0].1.contains(r#""edit":"ask""#));
    }

    #[test]
    fn a_mode_an_agent_lacks_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let start = Start::New { prompt: "" };
        assert!(agent("omp").launch(PermissionMode::AcceptEdits, start, dir.path(), "x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_is_never_an_option() {
        let start = Start::New { prompt: "--dangerously-skip-permissions" };
        let argv = launch("claude", PermissionMode::Ask, start).argv;
        assert_eq!(argv.last().unwrap(), " --dangerously-skip-permissions");
    }

    #[test]
    fn resumes_by_id_when_known() {
        let start = Start::Resume { conversation: Some("abc") };
        assert_eq!(
            launch("codex", PermissionMode::Ask, start).argv[..3],
            ["codex", "resume", "abc"]
        );
        let start = Start::Resume { conversation: None };
        assert!(launch("claude", PermissionMode::Ask, start).argv.contains(&"--continue".into()));
    }

    #[test]
    fn users_add_their_own_agents() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(CONFIG_FILE),
            r#"[{"id": "mine", "name": "Mine", "command": ["mine"], "prompt": {"option": "-p"}},
                {"id": "omp", "name": "My OMP", "command": ["omp2"], "prompt": "typed"}]"#,
        )
        .unwrap();
        let agents = catalog(dir.path()).unwrap();
        assert_eq!(agents.len(), built_in().len() + 1);
        assert_eq!(agents.last().unwrap().prompt, PromptStyle::Option("-p".into()));
        assert_eq!(agents.iter().find(|agent| agent.id == "omp").unwrap().name, "My OMP");

        fs::write(dir.path().join(CONFIG_FILE), "[{").unwrap();
        assert!(catalog(dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn finds_programs_through_the_shell() {
        let program = |name: &str| Agent { command: strings([name]), ..Agent::default() };
        let found = installed(&[program("ls"), program("ruang-no-such-program")]);
        assert_eq!(found, HashSet::from(["ls".to_owned()]));
    }
}
