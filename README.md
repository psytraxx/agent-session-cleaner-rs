# agent-session-cleaner

[![CI](https://github.com/psytraxx/agent-session-cleaner-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/psytraxx/agent-session-cleaner-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A terminal UI for browsing, reading, deleting and moving your
[Claude Code](https://claude.com/claude-code) sessions, and for browsing, reading
and deleting your [GitHub Copilot CLI](https://github.com/github/copilot-cli)
sessions.

Claude Code keeps every conversation as a JSONL transcript under
`~/.claude/projects/`, along with extra per-session data in other folders. Over
time this grows large. agent-session-cleaner lists every session with its project,
size, message count, token usage and when it was last active. You can read a
conversation, delete sessions you no longer need, or move a session to another
folder so that `claude --resume` finds it there.

![Session list with details pane](docs/sessions.png)

![Conversation view](docs/conversation.png)

GitHub Copilot CLI keeps its sessions under `~/.copilot/session-state/`. They
appear in the same list, marked `copilot` in the Agent column, and you can read
and delete them the same way. Filter with `/copilot` to see only them.

![A Copilot CLI conversation](docs/copilot.png)

## Features

- **List every session** across all projects, sorted by last activity, size,
  message count or project.
- **Filter** the list as you type.
- **Read a conversation** inside the app, with user, assistant and tool messages.
- **Delete a session** and the data Claude Code keeps for it elsewhere: the
  subagent transcripts, `file-history/`, `session-env/`, `tasks/`, `debug/` and
  `todos/`.
- **Move a session** to another existing folder. The transcript is refiled
  and its recorded working directory is updated. The conversation itself is
  not changed.
- **Live reload**: the list updates as sessions change. Sessions that are
  still running in Claude Code or Copilot CLI are detected and cannot be
  deleted or moved.
- **Copilot CLI sessions**: listed, readable and deletable like Claude Code
  sessions. Deleting removes the session's folder under `session-state/`, as
  Copilot CLI itself does. They cannot be moved, because
  `copilot --resume <id>` works from any folder.

## Installation

### Prebuilt binaries

Each [release](https://github.com/psytraxx/agent-session-cleaner-rs/releases) has
binaries for Linux on x86_64 and arm64 (aarch64). They need glibc 2.39 or
later, for example Ubuntu 24.04, Debian 13 or Fedora 40. On older systems,
[build from source](#from-source).

To install the latest release into `~/.local/bin`:

```sh
repo=psytraxx/agent-session-cleaner-rs
tag=$(curl -fsSLo /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest" | sed 's|.*/||')
asset="agent-session-cleaner-$tag-$(uname -m)-unknown-linux-gnu"
curl -fsSLO "https://github.com/$repo/releases/download/$tag/$asset.tar.gz"
curl -fsSLO "https://github.com/$repo/releases/download/$tag/$asset.sha256"
sha256sum -c "$asset.sha256"
tar xzf "$asset.tar.gz"
install -Dm755 agent-session-cleaner ~/.local/bin/agent-session-cleaner
```

The `sha256sum -c` step checks the download against its published checksum.
Make sure `~/.local/bin` is on your `PATH`. To update, run the same commands
again.

With the GitHub CLI, you can download and check a release this way:

```sh
gh release download -R psytraxx/agent-session-cleaner-rs -p "*$(uname -m)*"
sha256sum -c agent-session-cleaner-*.sha256
tar xzf agent-session-cleaner-*.tar.gz
install -Dm755 agent-session-cleaner ~/.local/bin/agent-session-cleaner
```

### From source

You need Rust 1.88 or later (edition 2024).

```sh
cargo install --git https://github.com/psytraxx/agent-session-cleaner-rs
```

## Usage

```sh
agent-session-cleaner              # uses $CLAUDE_CONFIG_DIR, or ~/.claude
agent-session-cleaner /path/to/.claude
```

Copilot CLI sessions are read from `$COPILOT_HOME`, or `~/.copilot`. Either
folder can be missing.

### Keys

**Session list**

| Key                 | Action                              |
| ------------------- | ----------------------------------- |
| `↑`/`↓`, `k`/`j`    | Move the selection                  |
| `PgUp`/`PgDn`       | Move the selection by a page        |
| `g`/`G`, `Home`/`End` | Jump to the first or last session |
| `Enter`, `l`        | Open the conversation               |
| `/`                 | Filter the list                     |
| `s`                 | Change the sort order               |
| `r`                 | Reload                              |
| `d`, `Del`          | Delete the session (asks to confirm) |
| `m`                 | Move the session to another folder (Claude Code only) |
| `q`, `Esc`          | Quit (`Esc` clears the filter first) |

**Conversation view**

| Key                   | Action                       |
| --------------------- | ---------------------------- |
| `↑`/`↓`, `k`/`j`      | Scroll                       |
| `PgUp`/`PgDn`, `Space` | Scroll by a page            |
| `g`/`G`               | Jump to the top or bottom    |
| `n`/`p`               | Open the next or previous session |
| `d`, `m`              | Delete or move this session  |
| `q`, `Esc`, `h`, `←`  | Back to the list             |

**Move dialog**: type an absolute path (or `~/…`), then press `Enter`.
`Ctrl-W` deletes the last path component, `Ctrl-U` clears the field, and
`Esc` cancels.

## Caution

Deleting a session cannot be undone. Make a backup of `~/.claude` and
`~/.copilot` if you are unsure. Exit a session in Claude Code before you move it.

## Development

```sh
cargo run
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

The screenshots above use made-up sessions. To regenerate them, run
`scripts/screenshots.sh` (needs `tmux` and `rsvg-convert`).

### Releases

To make a release, set `version` in `Cargo.toml`, commit, then tag and push.
The tag must be `v` plus that version:

```sh
git tag v0.2.0
git push origin v0.2.0
```

The release workflow creates a GitHub release with notes generated from the
commits and PRs since the last tag. It attaches binaries for Linux
(x86_64 and arm64), each with a SHA-256 checksum.

## License

[MIT](LICENSE)
