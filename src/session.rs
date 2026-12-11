use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use serde_json::Value;

use crate::copilot;

/// The coding agent a session belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Claude,
    Copilot,
}

impl Source {
    /// Short name, also the agent's command.
    pub fn name(self) -> &'static str {
        match self {
            Source::Claude => "claude",
            Source::Copilot => "copilot",
        }
    }

    /// Name of the program, for messages.
    pub fn app(self) -> &'static str {
        match self {
            Source::Claude => "Claude Code",
            Source::Copilot => "Copilot CLI",
        }
    }

    pub fn resume_command(self, id: &str) -> String {
        format!("{} --resume {id}", self.name())
    }
}

/// Summary of one session transcript: a Claude Code `projects/<dir>/<id>.jsonl`, or a
/// Copilot CLI `session-state/<id>/events.jsonl` (see `copilot`).
#[derive(Debug, Clone)]
pub struct Session {
    pub source: Source,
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
    /// A Claude Code or Copilot CLI process is currently running this session.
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
            None if self.project_dir.is_empty() => "—".into(),
            None => self.project_dir.clone(),
        }
    }

    pub fn last_active(&self) -> Option<DateTime<Utc>> {
        self.end.or(self.start)
    }

    /// An empty session, to be filled in by a parser.
    pub(crate) fn new(source: Source, id: String, path: &Path, size: u64) -> Self {
        Session {
            source,
            id,
            path: path.to_path_buf(),
            project_dir: String::new(),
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
        }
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

/// Where each agent keeps its sessions.
#[derive(Debug, Clone)]
pub struct DataDirs {
    /// Claude Code's config dir: the first argument, `$CLAUDE_CONFIG_DIR` or `~/.claude`.
    pub claude: PathBuf,
    /// Copilot CLI's config dir: `$COPILOT_HOME` or `~/.copilot`.
    pub copilot: PathBuf,
}

impl DataDirs {
    pub fn from_env() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let claude = std::env::args()
            .nth(1)
            .or_else(|| std::env::var("CLAUDE_CONFIG_DIR").ok())
            .map_or_else(|| home.join(".claude"), PathBuf::from);
        let copilot =
            std::env::var("COPILOT_HOME").map_or_else(|_| home.join(".copilot"), PathBuf::from);
        DataDirs { claude, copilot }
    }
}

/// Loads every session of both agents; an agent whose folder does not exist is skipped.
/// Sessions in `prev` whose file is unchanged (same size and mtime) are reused instead of
/// re-parsed, so frequent reloads stay cheap.
pub fn load_all(dirs: &DataDirs, prev: &[Session]) -> Result<Vec<Session>> {
    let prev: HashMap<&Path, &Session> = prev.iter().map(|s| (s.path.as_path(), s)).collect();
    let projects = dirs.claude.join("projects");
    let copilot_state = dirs.copilot.join(copilot::STATE_DIR);
    ensure!(
        projects.is_dir() || copilot_state.is_dir(),
        "found neither {} nor {}",
        projects.display(),
        copilot_state.display()
    );
    let live = live_session_ids(&dirs.claude);
    // (source, project dir name, transcript)
    let mut files = Vec::new();
    if projects.is_dir() {
        for entry in fs::read_dir(&projects)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            for f in fs::read_dir(entry.path())?.flatten() {
                let p = f.path();
                if p.extension().is_some_and(|e| e == "jsonl") && p.is_file() {
                    files.push((Source::Claude, dir_name.clone(), p));
                }
            }
        }
    }
    if copilot_state.is_dir() {
        files.extend(
            copilot::transcripts(&copilot_state)?
                .into_iter()
                .map(|p| (Source::Copilot, String::new(), p)),
        );
    }
    let sessions: Vec<Session> = files
        .par_iter()
        .filter_map(|(source, dir, p)| {
            let meta = fs::metadata(p).ok()?;
            let mtime = meta.modified().ok();
            let mut s = match prev.get(p.as_path()) {
                Some(old) if old.size == meta.len() && old.mtime == mtime => (*old).clone(),
                _ => {
                    let mut s = match source {
                        Source::Claude => parse_summary(dir, p),
                        Source::Copilot => copilot::parse_summary(p),
                    }
                    .ok()?;
                    s.mtime = mtime;
                    s
                }
            };
            s.live = match source {
                Source::Claude => live.contains(&s.id),
                Source::Copilot => copilot::is_live(p),
            };
            Some(s)
        })
        .collect();
    Ok(sessions)
}

/// Whether process `pid` is running. Only checked on Linux; elsewhere assumed to be.
pub(crate) fn pid_alive(pid: u64) -> bool {
    !cfg!(target_os = "linux") || Path::new(&format!("/proc/{pid}")).exists()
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
        let alive = v.get("pid").and_then(Value::as_u64).is_none_or(pid_alive);
        if alive && let Some(id) = v.get("sessionId").and_then(Value::as_str) {
            out.insert(id.to_string());
        }
    }
    out
}

pub(crate) fn parse_ts(v: &Value) -> Option<DateTime<Utc>> {
    v.get("timestamp")?.as_str()?.parse::<DateTime<Utc>>().ok()
}

fn parse_summary(project_dir: &str, path: &Path) -> Result<Session> {
    let size = fs::metadata(path)?.len();
    let id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut s = Session::new(Source::Claude, id, path, size);
    s.project_dir = project_dir.to_string();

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
                // Prefer the folder the session is filed under over others it worked in.
                if let Some(cwd) = v.get("cwd").and_then(Value::as_str) {
                    let is_root = |c: &str| encode_project_dir(c) == project_dir;
                    match &s.cwd {
                        None => s.cwd = Some(cwd.to_string()),
                        Some(cur) if cur != cwd && !is_root(cur) && is_root(cwd) => {
                            s.cwd = Some(cwd.to_string())
                        }
                        _ => {}
                    }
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
                        && !m.starts_with('<')
                    {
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

pub(crate) fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Loads the full conversation of a session for display.
pub fn load_messages(path: &Path, source: Source) -> Vec<Message> {
    if source == Source::Copilot {
        return copilot::load_messages(path);
    }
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
                    out.push(Message {
                        role: Role::User,
                        timestamp: ts,
                        text,
                    });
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
                                && !t.trim().is_empty()
                            {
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

pub(crate) fn tool_input_summary(input: &Value) -> String {
    for key in [
        "description",
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "prompt",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            return one_line(s);
        }
    }
    one_line(&input.to_string())
}

/// Deletes a session transcript and the per-session data Claude Code keeps elsewhere:
/// the sibling `<id>/` dir (subagent transcripts), `file-history/<id>`, `session-env/<id>`,
/// `tasks/<id>`, `debug/<id>.txt` and `todos/<id>*`. A Copilot CLI session is deleted by
/// `copilot::delete_session`. Returns how many paths were removed.
pub fn delete_session(dirs: &DataDirs, s: &Session) -> Result<usize> {
    if s.source == Source::Copilot {
        return copilot::delete_session(s);
    }
    let claude_dir = &dirs.claude;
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

/// Directory name under `projects/` that Claude Code uses for a working directory
/// (it counts UTF-16 units, as JavaScript does). Names over `MAX_PROJECT_DIR` additionally
/// get truncated and hashed by Claude Code, which is not reproduced here.
fn encode_project_dir(cwd: &str) -> String {
    cwd.encode_utf16()
        .map(|u| match u8::try_from(u) {
            Ok(b) if b.is_ascii_alphanumeric() => b as char,
            _ => '-',
        })
        .collect()
}

const MAX_PROJECT_DIR: usize = 200;

/// Resolves a typed folder (`~` allowed) to the absolute path Claude Code would see as its cwd.
fn resolve_folder(input: &str) -> Result<String> {
    let input = input.trim();
    let path = match input.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => dirs::home_dir()
            .context("no home directory")?
            .join(rest.trim_start_matches('/')),
        _ => PathBuf::from(input),
    };
    ensure!(path.is_absolute(), "enter an absolute path (or ~/…)");
    let path = fs::canonicalize(&path).with_context(|| format!("{}", path.display()))?;
    ensure!(path.is_dir(), "{} is not a folder", path.display());
    Ok(path
        .to_str()
        .context("folder name is not valid UTF-8")?
        .to_string())
}

/// Moves a session to another, existing working directory, so `claude --resume` finds it there.
/// Refiles the transcript and its sibling `<id>/` dir and updates the recorded `cwd`s; the
/// conversation itself is left untouched. Returns the resolved new folder.
/// Only for Claude Code: Copilot CLI resumes a session from any folder.
pub fn move_session(claude_dir: &Path, s: &Session, target: &str) -> Result<String> {
    ensure!(
        s.source == Source::Claude,
        "only Claude Code sessions can be moved"
    );
    let new_cwd = resolve_folder(target)?;
    let old_cwd = s.cwd.as_deref().context("session has no recorded folder")?;
    // The list may be stale by now, so check again.
    ensure!(
        !live_session_ids(claude_dir).contains(&s.id),
        "session is running in Claude Code; exit it first"
    );
    let dir_name = encode_project_dir(&new_cwd);
    ensure!(dir_name.len() <= MAX_PROJECT_DIR, "folder path is too long");

    let new_dir = claude_dir.join("projects").join(&dir_name);
    let new_path = new_dir.join(format!("{}.jsonl", s.id));
    let (old_side, new_side) = (s.path.with_extension(""), new_path.with_extension(""));
    // Different folders can share a project dir (`a_b` and `a-b`): then only the cwds change.
    let refile = new_path != s.path;
    if !refile && new_cwd == old_cwd {
        bail!("session is already in that folder");
    }
    if refile {
        for p in [&new_path, &new_side] {
            ensure!(!p.exists(), "{} already exists", p.display());
        }
    }

    // Until the final rename, a failure leaves the session usable in its old place.
    if old_side.is_dir() {
        rewrite_cwds_in_dir(&old_side, old_cwd, &new_cwd)?;
    }
    create_private_dir(&new_dir)?;
    if !refile {
        rewrite_cwds(&s.path, &new_path, old_cwd, &new_cwd)?;
        return Ok(new_cwd);
    }
    let move_side = old_side.is_dir();
    if move_side {
        fs::rename(&old_side, &new_side)?;
    }
    let res = rewrite_cwds(&s.path, &new_path, old_cwd, &new_cwd).and_then(|()| {
        fs::remove_file(&s.path).map_err(|e| {
            let _ = fs::remove_file(&new_path);
            e.into()
        })
    });
    if let Err(e) = res {
        if move_side {
            fs::rename(&new_side, &old_side)
                .with_context(|| format!("{e}; could not restore {}", old_side.display()))?;
        }
        return Err(e);
    }
    Ok(new_cwd)
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    Ok(b.create(dir)?)
}

fn rewrite_cwds_in_dir(dir: &Path, old: &str, new: &str) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        if e.file_type()?.is_dir() {
            rewrite_cwds_in_dir(&p, old, new)?;
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            rewrite_cwds(&p, &p, old, new)?;
        }
    }
    Ok(())
}

/// Writes transcript `src` to `dst` (may be the same file) with each entry's `cwd` moved from
/// `old` to `new`. All other lines are copied byte for byte; permissions and mtime are kept.
fn rewrite_cwds(src: &Path, dst: &Path, old: &str, new: &str) -> Result<()> {
    let meta = fs::metadata(src)?;
    let data = fs::read(src)?;
    let mut out = Vec::with_capacity(data.len());
    for line in data.split_inclusive(|&b| b == b'\n') {
        match rewrite_line(line, old, new) {
            Some(l) => {
                out.extend(l);
                if line.ends_with(b"\n") {
                    out.push(b'\n');
                }
            }
            None => out.extend_from_slice(line),
        }
    }
    let tmp = dst.with_extension("jsonl.tmp");
    let write = || -> Result<()> {
        // Copy first so the file never has wider permissions than the original.
        fs::copy(src, &tmp)?;
        fs::write(&tmp, &out)?;
        File::options()
            .write(true)
            .open(&tmp)?
            .set_modified(meta.modified()?)?;
        Ok(fs::rename(&tmp, dst)?)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn rewrite_line(line: &[u8], old: &str, new: &str) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(line).ok()?;
    let cwd = v.get("cwd")?.as_str()?;
    let rest = cwd.strip_prefix(old)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let moved = format!("{new}{rest}");
    v["cwd"] = Value::String(moved);
    serde_json::to_vec(&v).ok()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway `.claude` dir plus `old`/`new` work folders, removed on drop.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("cc-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Fixture(fs::canonicalize(root).unwrap())
        }
        fn folder(&self, name: &str) -> String {
            let p = self.0.join(name);
            fs::create_dir_all(&p).unwrap();
            p.to_str().unwrap().to_string()
        }
        fn claude(&self) -> PathBuf {
            self.0.join("claude")
        }
        /// Files session `id` under `cwd`, with a subagent transcript.
        fn session(&self, cwd: &str) -> Session {
            let dir = self.claude().join("projects").join(encode_project_dir(cwd));
            fs::create_dir_all(dir.join("id/subagents")).unwrap();
            fs::write(dir.join("id.jsonl"), transcript(cwd)).unwrap();
            fs::write(dir.join("id/subagents/a.jsonl"), transcript(cwd)).unwrap();
            self.load()
        }
        fn load(&self) -> Session {
            let dirs = DataDirs {
                claude: self.claude(),
                copilot: self.0.join("copilot"),
            };
            let mut all = load_all(&dirs, &[]).unwrap();
            assert_eq!(all.len(), 1);
            all.remove(0)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Covers: another folder first, the root, a subfolder, a sibling sharing the prefix,
    /// the path inside message text, a broken line, and no trailing newline.
    fn transcript(cwd: &str) -> String {
        [
            r#"{"type":"user","cwd":"/elsewhere","message":{"content":"hi"}}"#.to_string(),
            format!(r#"{{"type":"user","z":1,"cwd":"{cwd}","a":{{"cwd":"{cwd}"}},"message":{{"content":"see {cwd}/x"}}}}"#),
            format!(r#"{{"type":"user","cwd":"{cwd}/sub"}}"#),
            format!(r#"{{"type":"user","cwd":"{cwd}-other"}}"#),
            "{broken".to_string(),
            r#"{ "type": "ai-title",  "aiTitle": "T" }"#.to_string(),
        ]
        .join("\n")
    }

    fn expected(old: &str, new: &str) -> String {
        transcript(old)
            .replace(
                &format!(r#""z":1,"cwd":"{old}""#),
                &format!(r#""z":1,"cwd":"{new}""#),
            )
            .replace(&format!("{old}/sub"), &format!("{new}/sub"))
    }

    #[test]
    fn encodes_like_claude_code() {
        assert_eq!(
            encode_project_dir("/mnt/Videos/_you.tube"),
            "-mnt-Videos--you-tube"
        );
        assert_eq!(encode_project_dir("/ü/😀"), "-----");
    }

    #[test]
    fn moves_session_and_subagents() {
        let fx = Fixture::new("move");
        let (old, new) = (fx.folder("old"), fx.folder("new"));
        let s = fx.session(&old);
        assert_eq!(s.cwd.as_deref(), Some(old.as_str()));

        assert_eq!(
            move_session(&fx.claude(), &s, &format!("{new}/")).unwrap(),
            new
        );

        let moved = fx.load();
        assert_eq!(moved.cwd.as_deref(), Some(new.as_str()));
        assert_eq!(moved.project_dir, encode_project_dir(&new));
        assert_eq!(moved.mtime, s.mtime);
        assert!(!s.path.with_extension("").exists());
        let side = moved.path.with_extension("").join("subagents/a.jsonl");
        for p in [&moved.path, &side] {
            assert_eq!(fs::read_to_string(p).unwrap(), expected(&old, &new));
        }
    }

    #[test]
    fn moves_between_folders_sharing_a_project_dir() {
        let fx = Fixture::new("same");
        let (old, new) = (fx.folder("a_b"), fx.folder("a-b"));
        let s = fx.session(&old);
        move_session(&fx.claude(), &s, &new).unwrap();
        assert_eq!(fs::read_to_string(&s.path).unwrap(), expected(&old, &new));
        assert!(s.path.with_extension("").is_dir());
    }

    #[test]
    fn refuses_without_touching_the_session() {
        let fx = Fixture::new("refuse");
        let (old, new) = (fx.folder("old"), fx.folder("new"));
        let s = fx.session(&old);
        let claude = fx.claude();
        assert!(move_session(&claude, &s, &old).is_err());
        assert!(move_session(&claude, &s, "relative").is_err());
        assert!(move_session(&claude, &s, &format!("{new}/missing")).is_err());

        let sessions = claude.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let pid = std::process::id();
        let record = format!(r#"{{"pid":{pid},"sessionId":"id"}}"#);
        fs::write(sessions.join("1.json"), record).unwrap();
        assert!(move_session(&claude, &s, &new).is_err());
        fs::remove_dir_all(&sessions).unwrap();

        let taken = claude.join("projects").join(encode_project_dir(&new));
        fs::create_dir_all(&taken).unwrap();
        fs::write(taken.join("id.jsonl"), "keep").unwrap();
        assert!(move_session(&claude, &s, &new).is_err());
        assert_eq!(fs::read_to_string(taken.join("id.jsonl")).unwrap(), "keep");
        assert_eq!(fs::read_to_string(&s.path).unwrap(), transcript(&old));
    }
}
