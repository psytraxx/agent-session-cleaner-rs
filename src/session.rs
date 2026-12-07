use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::Result;
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use serde_json::Value;

/// Summary of one Claude Code session transcript (`projects/<dir>/<id>.jsonl`).
#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub path: PathBuf,
    pub project_dir: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub user_msgs: usize,
    pub assistant_msgs: usize,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    /// A Claude Code process is currently running this session.
    pub live: bool,
    pub model: Option<String>,
    pub branch: Option<String>,
    pub version: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Session {
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .or(self.first_prompt.as_deref())
            .unwrap_or("(no prompt)")
    }

    /// Human-friendly project path: the session's cwd with `$HOME` shortened to `~`,
    /// falling back to the encoded directory name.
    pub fn project(&self) -> String {
        match &self.cwd {
            Some(cwd) => shorten_home(cwd),
            None => self.project_dir.clone(),
        }
    }

    pub fn last_active(&self) -> Option<DateTime<Utc>> {
        self.end.or(self.start)
    }
}

pub fn shorten_home(p: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home = home.to_string_lossy();
        if let Some(rest) = p.strip_prefix(home.as_ref()) {
            return format!("~{rest}");
        }
    }
    p.to_string()
}

/// One rendered message of a transcript, for the preview / conversation view.
#[derive(Debug, Clone)]
pub struct Message {
    pub role: Role,
    pub timestamp: Option<DateTime<Utc>>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

pub fn claude_dir() -> PathBuf {
    if let Some(arg) = std::env::args().nth(1) {
        return PathBuf::from(arg);
    }
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::home_dir().unwrap_or_default().join(".claude")
}

/// Loads every session. Sessions in `prev` whose file is unchanged (same size and mtime)
/// are reused instead of re-parsed, so frequent reloads stay cheap.
pub fn load_all(claude_dir: &Path, prev: &[Session]) -> Result<Vec<Session>> {
    let prev: HashMap<&Path, &Session> = prev.iter().map(|s| (s.path.as_path(), s)).collect();
    let live = live_session_ids(claude_dir);
    let projects = claude_dir.join("projects");
    let mut files = Vec::new();
    for entry in fs::read_dir(&projects)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        for f in fs::read_dir(entry.path())?.flatten() {
            let p = f.path();
            if p.extension().is_some_and(|e| e == "jsonl") && p.is_file() {
                files.push((dir_name.clone(), p));
            }
        }
    }
    let sessions: Vec<Session> = files
        .par_iter()
        .filter_map(|(dir, p)| {
            let meta = fs::metadata(p).ok()?;
            let mtime = meta.modified().ok();
            let mut s = match prev.get(p.as_path()) {
                Some(old) if old.size == meta.len() && old.mtime == mtime => (*old).clone(),
                _ => {
                    let mut s = parse_summary(dir, p).ok()?;
                    s.mtime = mtime;
                    s
                }
            };
            s.live = live.contains(&s.id);
            Some(s)
        })
        .collect();
    Ok(sessions)
}

/// Session ids of running Claude Code processes (from `sessions/<pid>.json`).
fn live_session_ids(claude_dir: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(dir) = fs::read_dir(claude_dir.join("sessions")) else {
        return out;
    };
    for e in dir.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(v) = fs::read_to_string(&p)
            .map_err(anyhow::Error::from)
            .and_then(|t| Ok(serde_json::from_str::<Value>(&t)?))
        else {
            continue;
        };
        let alive = match v.get("pid").and_then(Value::as_u64) {
            Some(pid) if cfg!(target_os = "linux") => Path::new(&format!("/proc/{pid}")).exists(),
            _ => true,
        };
        if alive
            && let Some(id) = v.get("sessionId").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
    }
    out
}

fn parse_ts(v: &Value) -> Option<DateTime<Utc>> {
    v.get("timestamp")?
        .as_str()?
        .parse::<DateTime<Utc>>()
        .ok()
}

fn parse_summary(project_dir: &str, path: &Path) -> Result<Session> {
    let size = fs::metadata(path)?.len();
    let id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut s = Session {
        id,
        path: path.to_path_buf(),
        project_dir: project_dir.to_string(),
        cwd: None,
        title: None,
        first_prompt: None,
        start: None,
        end: None,
        user_msgs: 0,
        assistant_msgs: 0,
        size,
        mtime: None,
        live: false,
        model: None,
        branch: None,
        version: None,
        input_tokens: 0,
        output_tokens: 0,
    };

    let mut seen_ids = std::collections::HashSet::new();
    let reader = BufReader::new(File::open(path)?);
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");

        if let Some(ts) = parse_ts(&v) {
            s.start = Some(s.start.map_or(ts, |t| t.min(ts)));
            s.end = Some(s.end.map_or(ts, |t| t.max(ts)));
        }

        match ty {
            "ai-title" => {
                if let Some(t) = v.get("aiTitle").and_then(Value::as_str) {
                    s.title = Some(t.to_string());
                }
            }
            "user" => {
                if s.cwd.is_none() {
                    s.cwd = v.get("cwd").and_then(Value::as_str).map(String::from);
                }
                if let Some(b) = v.get("gitBranch").and_then(Value::as_str) {
                    s.branch = Some(b.to_string());
                }
                if let Some(ver) = v.get("version").and_then(Value::as_str) {
                    s.version = Some(ver.to_string());
                }
                if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(text) = user_prompt_text(&v) {
                    s.user_msgs += 1;
                    if s.first_prompt.is_none()
                        && !text.starts_with("This session is being continued")
                    {
                        s.first_prompt = Some(one_line(&text));
                    }
                }
            }
            "assistant" => {
                if let Some(msg) = v.get("message") {
                    // One API response is split into one entry per content block; count it once.
                    let mid = msg.get("id").and_then(Value::as_str).unwrap_or("");
                    if mid.is_empty() || seen_ids.insert(mid.to_string()) {
                        s.assistant_msgs += 1;
                    } else {
                        continue;
                    }
                    if let Some(m) = msg.get("model").and_then(Value::as_str)
                        && !m.starts_with('<') {
                            s.model = Some(m.to_string());
                        }
                    if let Some(u) = msg.get("usage") {
                        let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                        s.input_tokens += g("input_tokens")
                            + g("cache_creation_input_tokens")
                            + g("cache_read_input_tokens");
                        s.output_tokens += g("output_tokens");
                    }
                }
            }
            _ => {}
        }
    }
    Ok(s)
}

/// Returns the text of a real user prompt (not tool results, command wrappers or reminders).
fn user_prompt_text(v: &Value) -> Option<String> {
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let t = text.trim();
    if t.is_empty()
        || t.starts_with("<command-")
        || t.starts_with("<local-command")
        || t.starts_with("<system-reminder")
        || t.starts_with("<bash-")
        || t.starts_with("Caveat:")
    {
        return None;
    }
    Some(t.to_string())
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Loads the full conversation of a session for display.
pub fn load_messages(path: &Path) -> Vec<Message> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let ts = parse_ts(&v);
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(text) = user_prompt_text(&v) {
                    out.push(Message { role: Role::User, timestamp: ts, text });
                } else if let Some(Value::Array(blocks)) =
                    v.get("message").and_then(|m| m.get("content"))
                {
                    for b in blocks {
                        if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let body = match b.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Array(a)) => a
                                    .iter()
                                    .filter_map(|x| x.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                _ => String::new(),
                            };
                            out.push(Message {
                                role: Role::Tool,
                                timestamp: ts,
                                text: format!("↳ {}", truncate(&one_line(&body), 200)),
                            });
                        }
                    }
                }
            }
            Some("assistant") => {
                let Some(Value::Array(blocks)) = v.get("message").and_then(|m| m.get("content"))
                else {
                    continue;
                };
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty() {
                                    out.push(Message {
                                        role: Role::Assistant,
                                        timestamp: ts,
                                        text: t.trim().to_string(),
                                    });
                                }
                        }
                        Some("tool_use") => {
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let input = b.get("input").map(tool_input_summary).unwrap_or_default();
                            out.push(Message {
                                role: Role::Tool,
                                timestamp: ts,
                                text: format!("⚙ {name}({})", truncate(&input, 160)),
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn tool_input_summary(input: &Value) -> String {
    for key in ["description", "command", "file_path", "pattern", "url", "query", "prompt"] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            return one_line(s);
        }
    }
    one_line(&input.to_string())
}

/// Deletes a session transcript and the per-session data Claude Code keeps elsewhere:
/// the sibling `<id>/` dir (subagent transcripts), `file-history/<id>`, `session-env/<id>`,
/// `tasks/<id>`, `debug/<id>.txt` and `todos/<id>*`. Returns how many paths were removed.
pub fn delete_session(claude_dir: &Path, s: &Session) -> Result<usize> {
    fs::remove_file(&s.path)?;
    let mut removed = 1;
    let mut extra = vec![
        s.path.with_extension(""),
        claude_dir.join("file-history").join(&s.id),
        claude_dir.join("session-env").join(&s.id),
        claude_dir.join("tasks").join(&s.id),
        claude_dir.join("debug").join(format!("{}.txt", s.id)),
    ];
    if let Ok(todos) = fs::read_dir(claude_dir.join("todos")) {
        extra.extend(
            todos
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(&s.id))
                .map(|e| e.path()),
        );
    }
    for p in extra {
        let res = if p.is_dir() {
            fs::remove_dir_all(&p)
        } else if p.exists() {
            fs::remove_file(&p)
        } else {
            continue;
        };
        if res.is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "K", "M", "G"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes}B")
    } else {
        format!("{v:.1}{}", UNITS[i])
    }
}

pub fn human_tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}
