//! Reads the conversations agents record, to show them as a chat.

use std::{
    env, fs,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

use ruang_proto::{Transcript, TranscriptEntry};
use serde_json::Value;

use crate::agents::Reports;

/// How much of a tool's input or output is kept.
const MAX_TEXT: usize = 12_000;

/// Follows one session's conversation as the agent adds to it.
#[derive(Default)]
pub struct Reader {
    file: Option<PathBuf>,
    conversation: Option<String>,
    offset: u64,
    entries: Vec<TranscriptEntry>,
    /// Codex records its conversation twice, for people and for its model.
    codex_items: bool,
}

/// What tells a session's conversation from others.
pub struct Source<'a> {
    pub reports: Reports,
    pub conversation: Option<&'a str>,
    pub cwd: &'a str,
    pub started: SystemTime,
}

impl Reader {
    pub fn read(&mut self, source: &Source<'_>, after: usize) -> std::io::Result<Transcript> {
        if self.file.is_none() || self.conversation.as_deref() != source.conversation {
            let file = match source.reports {
                Reports::Claude => source.conversation.and_then(find_claude),
                Reports::Codex => find_codex(source),
                Reports::Nothing => None,
            };
            if file != self.file {
                *self = Self { file, ..Self::default() };
            }
            self.conversation = source.conversation.map(str::to_owned);
        }
        if let Some(file) = self.file.clone() {
            self.follow(&file, source.reports)?;
        }
        Ok(Transcript {
            total: self.entries.len(),
            conversation: self.file.as_ref().map(|file| file.display().to_string()),
            entries: self.entries.get(after..).unwrap_or_default().to_vec(),
        })
    }

    fn follow(&mut self, path: &Path, reports: Reports) -> std::io::Result<()> {
        let mut file = BufReader::new(fs::File::open(path)?);
        file.seek(SeekFrom::Start(self.offset))?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = file.read_until(b'\n', &mut line)?;
            // The last line may still be being written.
            if line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += read as u64;
            if let Ok(record) = serde_json::from_slice::<Value>(&line) {
                match reports {
                    Reports::Claude => claude_record(&record, &mut self.entries),
                    Reports::Codex => self.codex_record(&record),
                    Reports::Nothing => {}
                }
            }
        }
    }

    fn codex_record(&mut self, record: &Value) {
        let payload = &record["payload"];
        let kind = payload["type"].as_str().unwrap_or_default();
        match record["type"].as_str() {
            Some("event_msg") if kind == "item_completed" => {
                // From here on the items tell everything, and the model's own
                // records would only repeat it.
                self.codex_items = true;
                codex_item(&payload["item"], &mut self.entries);
            }
            Some("event_msg") if kind == "user_message" && !self.codex_items => {
                push_text(&mut self.entries, TranscriptEntry::User, payload["message"].as_str());
            }
            Some("response_item") if !self.codex_items => {
                codex_response(payload, &mut self.entries);
            }
            _ => {}
        }
    }
}

fn agent_home(variable: &str, folder: &str) -> Option<PathBuf> {
    env::var_os(variable).map(PathBuf::from).or_else(|| Some(ruang_ipc::home_dir()?.join(folder)))
}

/// Claude Code keeps a folder for each working directory, and a file for each
/// conversation in it.
fn find_claude(conversation: &str) -> Option<PathBuf> {
    // The id becomes part of a path.
    if !conversation.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let projects = agent_home("CLAUDE_CONFIG_DIR", ".claude")?.join("projects");
    fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|folder| folder.path().join(format!("{conversation}.jsonl")))
        .find(|file| file.is_file())
}

/// Codex keeps a file for each conversation in folders by day. Its id is only
/// known after the first turn; until then the working directory tells.
fn find_codex(source: &Source<'_>) -> Option<PathBuf> {
    let root = agent_home("CODEX_HOME", ".codex")?.join("sessions");
    let mut files = Vec::new();
    collect_files(&root, 4, &mut files);
    files.sort();
    if let Some(id) = source.conversation {
        let end = format!("-{id}.jsonl");
        return files.into_iter().rev().find(|file| file.to_string_lossy().ends_with(&end));
    }
    files.into_iter().rev().take(50).find(|file| {
        let recent = fs::metadata(file)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified >= source.started);
        recent && first_record(file).is_some_and(|meta| meta["payload"]["cwd"] == source.cwd)
    })
}

fn first_record(file: &Path) -> Option<Value> {
    let mut line = String::new();
    BufReader::new(fs::File::open(file).ok()?).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

fn collect_files(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                collect_files(&path, depth - 1, files);
            }
        } else if path.extension().is_some_and(|kind| kind == "jsonl") {
            files.push(path);
        }
    }
}

fn shorten(text: &str) -> String {
    if text.len() <= MAX_TEXT {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(MAX_TEXT);
    format!("{}\n... {} more bytes", &text[..end], text.len() - end)
}

fn push_text(
    entries: &mut Vec<TranscriptEntry>,
    entry: fn(String) -> TranscriptEntry,
    text: Option<&str>,
) {
    if let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) {
        entries.push(entry(text.to_owned()));
    }
}

/// The text of a content field: a string, or blocks that have text.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let texts: Vec<&str> =
                blocks.iter().filter_map(|block| block["text"].as_str()).collect();
            texts.join("\n")
        }
        _ => String::new(),
    }
}

fn claude_record(record: &Value, entries: &mut Vec<TranscriptEntry>) {
    // Notes to the model, and the conversations of subagents.
    if record["isMeta"] == true || record["isSidechain"] == true {
        return;
    }
    let content = &record["message"]["content"];
    match record["type"].as_str() {
        Some("user") => {
            for block in content.as_array().into_iter().flatten() {
                if block["type"] == "tool_result" {
                    entries.push(TranscriptEntry::ToolResult {
                        id: block["tool_use_id"].as_str().unwrap_or_default().to_owned(),
                        error: block["is_error"] == true,
                        output: shorten(&content_text(&block["content"])),
                    });
                }
            }
            let said = match content {
                Value::Array(blocks) => content_text(&Value::Array(
                    blocks.iter().filter(|block| block["type"] == "text").cloned().collect(),
                )),
                _ => content_text(content),
            };
            push_text(entries, TranscriptEntry::User, claude_prompt(&said).as_deref());
        }
        Some("assistant") => {
            for block in content.as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => {
                        push_text(entries, TranscriptEntry::Assistant, block["text"].as_str());
                    }
                    Some("thinking") => {
                        push_text(entries, TranscriptEntry::Thinking, block["thinking"].as_str());
                    }
                    Some("tool_use") => entries.push(tool_call(
                        block["id"].as_str().unwrap_or_default(),
                        block["name"].as_str().unwrap_or_default(),
                        &block["input"],
                    )),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// What the user typed, without what Claude Code puts around or beside it.
fn claude_prompt(text: &str) -> Option<String> {
    if let Some((_, rest)) = text.split_once("<command-name>") {
        let name = rest.split("</command-name>").next()?;
        let args = text
            .split_once("<command-args>")
            .and_then(|(_, rest)| rest.split("</command-args>").next())
            .unwrap_or_default();
        return Some(format!("{name} {args}").trim().to_owned());
    }
    if text.starts_with("<local-command") || text.starts_with("<task-notification>") {
        return None;
    }
    let mut kept = String::new();
    let mut rest = text;
    while let Some((before, inside)) = rest.split_once("<system-reminder>") {
        kept.push_str(before);
        rest = inside.split_once("</system-reminder>").map_or("", |(_, after)| after);
    }
    kept.push_str(rest);
    Some(kept)
}

fn tool_call(id: &str, name: &str, input: &Value) -> TranscriptEntry {
    let summary =
        ["command", "file_path", "path", "pattern", "query", "url", "description", "prompt"]
            .iter()
            .find_map(|key| input[key].as_str())
            .unwrap_or_default();
    let detail = match (input["old_string"].as_str(), input["new_string"].as_str()) {
        (Some(old), Some(new)) => edit_lines(old, new),
        _ => match (input["content"].as_str(), input["command"].as_str()) {
            (Some(content), _) => edit_lines("", content),
            (_, Some(command)) => command.to_owned(),
            _ => serde_json::to_string_pretty(input).unwrap_or_default(),
        },
    };
    TranscriptEntry::ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        summary: summary.lines().next().unwrap_or_default().to_owned(),
        detail: shorten(&detail),
    }
}

fn edit_lines(old: &str, new: &str) -> String {
    let old = old.lines().map(|line| format!("-{line}"));
    let new = new.lines().map(|line| format!("+{line}"));
    old.chain(new).collect::<Vec<_>>().join("\n")
}

/// The model's own records, which older versions of Codex only have.
fn codex_response(payload: &Value, entries: &mut Vec<TranscriptEntry>) {
    let id = payload["call_id"].as_str().unwrap_or_default();
    match payload["type"].as_str() {
        // What the user said is taken from `user_message`, as these also hold
        // the instructions Codex adds.
        Some("message") if payload["role"] == "assistant" => {
            let text = content_text(&payload["content"]);
            push_text(entries, TranscriptEntry::Assistant, Some(&text));
        }
        Some("reasoning") => {
            let text = content_text(&payload["summary"]);
            push_text(entries, TranscriptEntry::Thinking, Some(&text));
        }
        Some("function_call") => {
            let input = payload["arguments"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default();
            entries.push(tool_call(id, payload["name"].as_str().unwrap_or_default(), &input));
        }
        Some("custom_tool_call") => entries.push(TranscriptEntry::ToolCall {
            id: id.to_owned(),
            name: payload["name"].as_str().unwrap_or_default().to_owned(),
            summary: String::new(),
            detail: shorten(payload["input"].as_str().unwrap_or_default()),
        }),
        Some("function_call_output" | "custom_tool_call_output") => {
            let output = &payload["output"];
            let text = match output["content"].as_str() {
                Some(text) => text.to_owned(),
                None => content_text(output),
            };
            entries.push(TranscriptEntry::ToolResult {
                id: id.to_owned(),
                error: false,
                output: shorten(&text),
            });
        }
        _ => {}
    }
}

/// The conversation as newer versions of Codex show it.
fn codex_item(item: &Value, entries: &mut Vec<TranscriptEntry>) {
    let text = || {
        let text = item["text"].as_str().or_else(|| item["message"].as_str());
        text.map_or_else(|| content_text(&item["content"]), str::to_owned)
    };
    let id = item["id"].as_str().unwrap_or_default();
    let mut tool = |name: &str, summary: &str, detail: &str, output: Option<(bool, &str)>| {
        entries.push(TranscriptEntry::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            summary: summary.lines().next().unwrap_or_default().to_owned(),
            detail: shorten(detail),
        });
        if let Some((error, output)) = output {
            entries.push(TranscriptEntry::ToolResult {
                id: id.to_owned(),
                error,
                output: shorten(output),
            });
        }
    };
    // Written both as `AgentMessage` and as `agent_message`.
    let kind = item["type"].as_str().unwrap_or_default().replace('_', "").to_lowercase();
    match kind.as_str() {
        "usermessage" => push_text(entries, TranscriptEntry::User, Some(&text())),
        "agentmessage" | "plan" => push_text(entries, TranscriptEntry::Assistant, Some(&text())),
        "reasoning" => {
            let mut said = text();
            if said.is_empty() {
                said = content_text(&item["summary"]);
            }
            push_text(entries, TranscriptEntry::Thinking, Some(&said));
        }
        "commandexecution" => {
            let command = match &item["command"] {
                Value::Array(parts) => {
                    parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")
                }
                command => command.as_str().unwrap_or_default().to_owned(),
            };
            let output = item["aggregated_output"].as_str().or_else(|| item["output"].as_str());
            let failed = item["exit_code"].as_i64().is_some_and(|code| code != 0);
            tool("Command", &command, &command, Some((failed, output.unwrap_or_default())));
        }
        "filechange" => {
            let mut paths = Vec::new();
            let mut diff = String::new();
            let mut add = |path: Option<&str>, change: &Value| {
                paths.extend(path.map(str::to_owned));
                let text = change["unified_diff"].as_str().or_else(|| change["diff"].as_str());
                diff.push_str(text.unwrap_or_default());
            };
            match &item["changes"] {
                Value::Array(changes) => {
                    changes.iter().for_each(|change| add(change["path"].as_str(), change));
                }
                Value::Object(changes) => {
                    changes.iter().for_each(|(path, change)| add(Some(path), change));
                }
                _ => {}
            }
            tool("Edit", &paths.join(", "), &diff, None);
        }
        "mcptoolcall" | "websearch" => {
            let name = item["tool"].as_str().unwrap_or("Web search");
            let detail = serde_json::to_string_pretty(&item["arguments"]).unwrap_or_default();
            tool(name, item["query"].as_str().unwrap_or_default(), &detail, None);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    fn read_all(reports: Reports, records: &[Value]) -> Vec<TranscriptEntry> {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
        let mut reader = Reader::default();
        reader.follow(file.path(), reports).unwrap();
        reader.entries
    }

    #[test]
    fn reads_claude_code() {
        let entries = read_all(
            Reports::Claude,
            &[
                json!({ "type": "mode", "mode": "x" }),
                json!({ "type": "user", "message": { "content":
                    "<system-reminder>\nnote\n</system-reminder>\nfix the bug" } }),
                json!({ "type": "user", "isMeta": true, "message": { "content": "hidden" } }),
                json!({ "type": "assistant", "message": { "content": [
                    { "type": "thinking", "thinking": "hmm" },
                    { "type": "text", "text": "On it." },
                    { "type": "tool_use", "id": "t1", "name": "Edit", "input": {
                        "file_path": "a.rs", "old_string": "one", "new_string": "two" } },
                ] } }),
                json!({ "type": "user", "message": { "content": [
                    { "type": "tool_result", "tool_use_id": "t1", "is_error": true,
                      "content": [{ "type": "text", "text": "no such file" }] },
                ] } }),
            ],
        );
        assert_eq!(
            entries,
            [
                TranscriptEntry::User("fix the bug".into()),
                TranscriptEntry::Thinking("hmm".into()),
                TranscriptEntry::Assistant("On it.".into()),
                TranscriptEntry::ToolCall {
                    id: "t1".into(),
                    name: "Edit".into(),
                    summary: "a.rs".into(),
                    detail: "-one\n+two".into(),
                },
                TranscriptEntry::ToolResult {
                    id: "t1".into(),
                    error: true,
                    output: "no such file".into(),
                },
            ]
        );
    }

    #[test]
    fn reads_both_kinds_of_codex_records() {
        let old = read_all(
            Reports::Codex,
            &[
                json!({ "type": "session_meta", "payload": { "cwd": "/a" } }),
                json!({ "type": "event_msg", "payload": { "type": "user_message", "message": "hi" } }),
                json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant",
                    "content": [{ "type": "output_text", "text": "hello" }] } }),
                json!({ "type": "response_item", "payload": { "type": "function_call", "name": "shell",
                    "call_id": "c", "arguments": "{\"command\":\"ls\"}" } }),
            ],
        );
        assert_eq!(old.len(), 3, "{old:?}");
        let new = read_all(
            Reports::Codex,
            &[
                json!({ "type": "event_msg", "payload": { "type": "item_completed",
                    "item": { "type": "UserMessage", "content": [{ "text": "hi" }] } } }),
                json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant",
                    "content": [{ "text": "a copy" }] } }),
                json!({ "type": "event_msg", "payload": { "type": "item_completed",
                    "item": { "type": "AgentMessage", "text": "hello" } } }),
            ],
        );
        assert_eq!(
            new,
            [TranscriptEntry::User("hi".into()), TranscriptEntry::Assistant("hello".into())]
        );
    }

    #[test]
    fn waits_for_a_line_to_be_finished() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let record = json!({ "type": "user", "message": { "content": "hello" } }).to_string();
        let (start, end) = record.split_at(20);
        let mut reader = Reader::default();
        write!(file, "{start}").unwrap();
        reader.follow(file.path(), Reports::Claude).unwrap();
        assert!(reader.entries.is_empty());
        writeln!(file, "{end}").unwrap();
        reader.follow(file.path(), Reports::Claude).unwrap();
        assert_eq!(reader.entries, [TranscriptEntry::User("hello".into())]);
    }

    #[test]
    fn a_conversation_id_is_not_a_path() {
        assert_eq!(find_claude("../../secrets"), None);
    }

    #[test]
    fn shows_commands_as_typed() {
        let text = "<command-name>/review</command-name>\n<command-args>12</command-args>";
        assert_eq!(claude_prompt(text).as_deref(), Some("/review 12"));
    }
}
