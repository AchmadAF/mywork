//! `ruangd hook`, which agents run to report what they are doing.

use std::{env, io::Read};

use anyhow::{Context, Result};
use ruang_proto::{AgentHook, Request, SessionId};
use serde_json::Value;

/// Names the session to a program running in it.
pub const SESSION_VARIABLE: &str = "RUANG_SESSION";

pub fn run(args: &[String]) -> Result<()> {
    let session: SessionId = env::var(SESSION_VARIABLE)?.parse()?;
    let events = match args.first().map(String::as_str) {
        Some("claude") => {
            let mut text = String::new();
            std::io::stdin().take(16 << 20).read_to_string(&mut text)?;
            claude(&serde_json::from_str(&text)?)
        }
        // Codex puts its notification on the command line.
        Some("codex") => codex(&serde_json::from_str(args.get(1).context("no notification")?)?),
        _ => return Ok(()),
    };
    for event in events {
        ruang_ipc::request(Request::AgentHook { session, event })?;
    }
    Ok(())
}

fn started(value: &Value, key: &str) -> Option<AgentHook> {
    Some(AgentHook::Started { conversation: value[key].as_str()?.to_owned() })
}

fn claude(input: &Value) -> Vec<AgentHook> {
    match input["hook_event_name"].as_str().unwrap_or_default() {
        "SessionStart" => started(input, "session_id").into_iter().collect(),
        "UserPromptSubmit" | "PostToolUse" => vec![AgentHook::Working],
        // These tools are questions to the user.
        "PreToolUse" => match input["tool_name"].as_str() {
            Some("AskUserQuestion" | "ExitPlanMode") => vec![AgentHook::NeedsYou],
            _ => vec![AgentHook::Working],
        },
        "PermissionRequest" => vec![AgentHook::NeedsYou],
        "Notification" => match input["notification_type"].as_str() {
            Some("permission_prompt" | "elicitation_dialog") => vec![AgentHook::NeedsYou],
            _ => vec![],
        },
        "Stop" => vec![AgentHook::Done],
        _ => vec![],
    }
}

fn codex(input: &Value) -> Vec<AgentHook> {
    if input["type"] != "agent-turn-complete" {
        return vec![];
    }
    started(input, "thread-id").into_iter().chain([AgentHook::Done]).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_claude_code_events() {
        let event = |name: &str| claude(&json!({ "hook_event_name": name, "session_id": "s1" }));
        assert_eq!(event("SessionStart"), [AgentHook::Started { conversation: "s1".into() }]);
        assert_eq!(event("UserPromptSubmit"), [AgentHook::Working]);
        assert_eq!(event("PermissionRequest"), [AgentHook::NeedsYou]);
        assert_eq!(event("Stop"), [AgentHook::Done]);
        assert_eq!(event("SomethingNew"), []);
        let question = json!({ "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion" });
        assert_eq!(claude(&question), [AgentHook::NeedsYou]);
        // Sent a minute after a turn ends, which "done" already says.
        let idle = json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt" });
        assert_eq!(claude(&idle), []);
    }

    #[test]
    fn reads_codex_notifications() {
        let events = codex(&json!({ "type": "agent-turn-complete", "thread-id": "t1" }));
        assert_eq!(events, [AgentHook::Started { conversation: "t1".into() }, AgentHook::Done]);
        assert_eq!(codex(&json!({ "type": "other" })), []);
    }
}
