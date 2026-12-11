//! GitHub Copilot CLI sessions. Copilot keeps each session in
//! `$COPILOT_HOME/session-state/<id>/` (default `~/.copilot`): an `events.jsonl` log of
//! typed events (`session.start`, `user.message`, `assistant.message`, ...), plus
//! `workspace.yaml`, checkpoints and other files. Older versions wrote a single
//! `session-state/<id>.jsonl`. A running session holds `inuse.<pid>.lock` in its folder.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use serde_json::Value;

use crate::session::{
    Message, Role, Session, Source, one_line, parse_ts, pid_alive, tool_input_summary, truncate,
};

/// Folder under the Copilot config dir that holds the sessions.
pub const STATE_DIR: &str = "session-state";
const EVENTS: &str = "events.jsonl";

/// The event log of every session in `state_dir`.
pub fn transcripts(state_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in fs::read_dir(state_dir)?.flatten() {
        let p = e.path();
        if p.is_dir() {
            let events = p.join(EVENTS);
            if events.is_file() {
                out.push(events);
            }
        } else if p.extension().is_some_and(|x| x == "jsonl") && p.is_file() {
            out.push(p);
        }
    }
    Ok(out)
}

/// Whether the session is a folder (current layout) rather than a single legacy file.
fn session_dir(path: &Path) -> Option<&Path> {
    if path.file_name()? == EVENTS {
        path.parent()
    } else {
        None
    }
}

fn session_id(path: &Path) -> String {
    session_dir(path)
        .unwrap_or(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A Copilot CLI process holds the session: its folder has an `inuse.<pid>.lock` of a
/// running process.
pub fn is_live(path: &Path) -> bool {
    let Some(dir) = session_dir(path) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .and_then(|n| n.strip_prefix("inuse.")?.strip_suffix(".lock"))
            .and_then(|pid| pid.parse().ok())
            .is_some_and(pid_alive)
    })
}

/// Event payload, for events of the main agent only (sub-agent events carry an `agentId`).
fn main_agent_data(v: &Value) -> Option<&Value> {
    if v.get("agentId").is_some() {
        return None;
    }
    v.get("data")
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// Text of a prompt the user typed (not one injected by a skill, another agent or autopilot).
fn user_prompt_text(data: &Value) -> Option<String> {
    if data.get("isAutopilotContinuation").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if let Some(src) = str_of(data, "source")
        && (src.starts_with("skill-") || src.starts_with("agent-"))
    {
        return None;
    }
    let t = str_of(data, "content")?.trim();
    (!t.is_empty()).then(|| t.to_string())
}

pub fn parse_summary(path: &Path) -> Result<Session> {
    let size = fs::metadata(path)?.len();
    let mut s = Session::new(Source::Copilot, session_id(path), path, size);
    // One model response can be split into several messages; count it once.
    let mut seen_calls = HashSet::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let Ok(line) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(ts) = parse_ts(&v) {
            s.start = Some(s.start.map_or(ts, |t| t.min(ts)));
            s.end = Some(s.end.map_or(ts, |t| t.max(ts)));
        }
        let ty = str_of(&v, "type").unwrap_or("");
        // Token usage counts for sub-agents too: they were spent on this session.
        if ty == "assistant.usage" {
            let g = |k: &str| v["data"].get(k).and_then(Value::as_u64).unwrap_or(0);
            s.input_tokens += g("inputTokens");
            s.output_tokens += g("outputTokens");
            continue;
        }
        let Some(data) = main_agent_data(&v) else {
            continue;
        };
        match ty {
            "session.start" | "session.resume" => {
                if let Some(ctx) = data.get("context") {
                    if s.cwd.is_none() {
                        s.cwd = str_of(ctx, "cwd").map(str::to_string);
                    }
                    if let Some(b) = str_of(ctx, "branch") {
                        s.branch = Some(b.to_string());
                    }
                }
                if let Some(m) = str_of(data, "selectedModel") {
                    s.model = Some(m.to_string());
                }
                if let Some(ver) = str_of(data, "copilotVersion") {
                    s.version = Some(ver.to_string());
                }
            }
            "session.model_change" => {
                if let Some(m) = str_of(data, "newModel") {
                    s.model = Some(m.to_string());
                }
            }
            "session.title_changed" => {
                if let Some(t) = str_of(data, "title") {
                    s.title = Some(t.to_string());
                }
            }
            "user.message" => {
                if let Some(text) = user_prompt_text(data) {
                    s.user_msgs += 1;
                    if s.first_prompt.is_none() {
                        s.first_prompt = Some(one_line(&text));
                    }
                }
            }
            "assistant.message" => {
                let call = str_of(data, "apiCallId")
                    .or_else(|| str_of(data, "messageId"))
                    .unwrap_or("");
                if call.is_empty() || seen_calls.insert(call.to_string()) {
                    s.assistant_msgs += 1;
                }
                if let Some(m) = str_of(data, "model") {
                    s.model = Some(m.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(s)
}

/// Loads the conversation of the main agent for display.
pub fn load_messages(path: &Path) -> Vec<Message> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(data) = main_agent_data(&v) else {
            continue;
        };
        let timestamp = parse_ts(&v);
        let mut push = |role, text| {
            out.push(Message {
                role,
                timestamp,
                text,
            })
        };
        match str_of(&v, "type") {
            Some("user.message") => {
                if let Some(text) = user_prompt_text(data) {
                    push(Role::User, text);
                }
            }
            Some("assistant.message") => {
                if let Some(t) = str_of(data, "content")
                    && !t.trim().is_empty()
                {
                    push(Role::Assistant, t.trim().to_string());
                }
                for req in data
                    .get("toolRequests")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = str_of(req, "name").unwrap_or("tool");
                    let input = str_of(req, "intentionSummary")
                        .map(one_line)
                        .or_else(|| req.get("arguments").map(tool_input_summary))
                        .unwrap_or_default();
                    push(Role::Tool, format!("⚙ {name}({})", truncate(&input, 160)));
                }
            }
            Some("tool.execution_complete") => {
                let body = data
                    .get("result")
                    .and_then(|r| str_of(r, "content"))
                    .or_else(|| data.get("error").and_then(|e| str_of(e, "message")))
                    .unwrap_or("");
                push(Role::Tool, format!("↳ {}", truncate(&one_line(body), 200)));
            }
            _ => {}
        }
    }
    out
}

/// Deletes the session folder (or legacy file), as Copilot CLI itself does. Returns 1.
pub fn delete_session(s: &Session) -> Result<usize> {
    match session_dir(&s.path) {
        Some(dir) => {
            // Guard against removing anything but the session's own folder.
            ensure!(
                dir.file_name().is_some_and(|n| *n == *s.id)
                    && dir.parent().and_then(Path::file_name) == Some(STATE_DIR.as_ref()),
                "unexpected session folder {}",
                dir.display()
            );
            fs::remove_dir_all(dir)?;
        }
        None => fs::remove_file(&s.path)?,
    }
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{DataDirs, delete_session as delete_any, load_all};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("cp-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("copilot").join(STATE_DIR)).unwrap();
            Fixture(root)
        }
        fn dirs(&self) -> DataDirs {
            // No Claude dir: Copilot sessions alone must load.
            DataDirs {
                claude: self.0.join("claude"),
                copilot: self.0.join("copilot"),
            }
        }
        fn state(&self) -> PathBuf {
            self.0.join("copilot").join(STATE_DIR)
        }
        fn load(&self) -> Vec<Session> {
            let mut all = load_all(&self.dirs(), &[]).unwrap();
            all.sort_by(|a, b| a.id.cmp(&b.id));
            all
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn events() -> String {
        [
            r#"{"type":"session.start","timestamp":"2026-01-01T10:00:00Z","data":{"sessionId":"s1","copilotVersion":"1.0.124","producer":"copilot-agent","selectedModel":"gpt-5","startTime":"2026-01-01T10:00:00Z","version":1,"context":{"cwd":"/work/app","branch":"main"}}}"#,
            r#"{"type":"user.message","timestamp":"2026-01-01T10:01:00Z","data":{"content":"  Fix the   login bug "}}"#,
            r#"{"type":"user.message","timestamp":"2026-01-01T10:01:01Z","data":{"content":"skill text","source":"skill-pdf"}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-01-01T10:02:00Z","data":{"messageId":"m1","apiCallId":"c1","content":"Looking.","model":"claude-sonnet-5-5","toolRequests":[{"toolCallId":"t1","name":"bash","arguments":{"command":"cargo test"}}]}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-01-01T10:02:01Z","data":{"messageId":"m2","apiCallId":"c1","content":""}}"#,
            r#"{"type":"tool.execution_complete","timestamp":"2026-01-01T10:02:30Z","data":{"toolCallId":"t1","success":true,"result":{"content":"ok"}}}"#,
            r#"{"type":"assistant.message","agentId":"sub","timestamp":"2026-01-01T10:03:00Z","data":{"messageId":"m3","content":"sub-agent"}}"#,
            r#"{"type":"assistant.usage","agentId":"sub","data":{"model":"x","inputTokens":100,"outputTokens":10}}"#,
            r#"{"type":"assistant.usage","data":{"model":"x","inputTokens":1000,"outputTokens":50}}"#,
            r#"{"type":"session.title_changed","timestamp":"2026-01-01T10:04:00Z","data":{"title":"Login fix"}}"#,
            "{broken",
        ]
        .join("\n")
    }

    #[test]
    fn reads_sessions() {
        let fx = Fixture::new("read");
        let dir = fx.state().join("s1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(EVENTS), events()).unwrap();
        fs::write(dir.join("workspace.yaml"), "id: s1\n").unwrap();
        // Legacy single-file layout.
        fs::write(fx.state().join("s2.jsonl"), events()).unwrap();

        let all = fx.load();
        assert_eq!(all.len(), 2);
        let s = &all[0];
        assert_eq!((s.source, s.id.as_str()), (Source::Copilot, "s1"));
        assert_eq!(s.cwd.as_deref(), Some("/work/app"));
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.version.as_deref(), Some("1.0.124"));
        assert_eq!(s.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(s.display_title(), "Login fix");
        assert_eq!(s.first_prompt.as_deref(), Some("Fix the login bug"));
        assert_eq!((s.user_msgs, s.assistant_msgs), (1, 1));
        assert_eq!((s.input_tokens, s.output_tokens), (1100, 60));
        assert_eq!(
            s.end.unwrap() - s.start.unwrap(),
            chrono::Duration::minutes(4)
        );
        assert!(!s.live);
        assert_eq!(all[1].id, "s2");

        let msgs: Vec<_> = load_messages(&s.path)
            .into_iter()
            .map(|m| (m.role, m.text))
            .collect();
        assert_eq!(
            msgs,
            [
                (Role::User, "Fix the   login bug".to_string()),
                (Role::Assistant, "Looking.".to_string()),
                (Role::Tool, "⚙ bash(cargo test)".to_string()),
                (Role::Tool, "↳ ok".to_string()),
            ]
        );
    }

    #[test]
    fn detects_live_and_deletes() {
        let fx = Fixture::new("live");
        let dir = fx.state().join("s1");
        fs::create_dir_all(dir.join("checkpoints")).unwrap();
        fs::write(dir.join(EVENTS), events()).unwrap();
        fs::write(fx.state().join("s2.jsonl"), events()).unwrap();
        let lock = dir.join(format!("inuse.{}.lock", std::process::id()));
        fs::write(&lock, "").unwrap();
        assert!(fx.load()[0].live);
        fs::remove_file(&lock).unwrap();
        // A lock left behind by a process that has exited.
        fs::write(dir.join(format!("inuse.{}.lock", u32::MAX)), "").unwrap();
        let all = fx.load();
        assert!(!all[0].live);

        for s in &all {
            assert_eq!(delete_any(&fx.dirs(), s).unwrap(), 1);
        }
        assert!(!dir.exists());
        assert_eq!(fs::read_dir(fx.state()).unwrap().count(), 0);
    }
}
