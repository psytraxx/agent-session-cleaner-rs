# agent-session-cleaner

A ratatui TUI for browsing, deleting and moving Claude Code sessions stored under
`~/.claude` (or `$CLAUDE_CONFIG_DIR`, or a directory passed as the first argument),
and for browsing and deleting GitHub Copilot CLI sessions under `~/.copilot/session-state`
(or `$COPILOT_HOME`).

## Layout

- `src/main.rs`: the app state (`App`), key handling per `Mode`, and drawing.
- `src/session.rs`: reading transcripts (`load_all`, `load_messages`), `delete_session`,
  `move_session`, and the unit tests. It dispatches on `Source` to `copilot.rs`.
- `src/copilot.rs`: reading, live detection (`inuse.<pid>.lock`) and deleting Copilot CLI
  sessions (`session-state/<id>/events.jsonl`), with its unit tests.
- `scripts/screenshots.sh`: regenerates `docs/*.png` from made-up data (`scripts/demo-data.py`).
- `.github/workflows/ci.yml`: fmt, clippy and tests on Linux.
- `.github/workflows/release.yml`: builds binaries and creates a release when a `v*` tag is pushed.

## Before every push

Run all three, and push only when every one passes:

```sh
cargo fmt --all
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

CI runs the same checks (with `cargo fmt --check`) and fails on any warning.

## Conventions

- Rust edition 2024, MSRV 1.88 (let-chains are used).
- Commit messages follow Conventional Commits (`feat:`, `fix:`, `chore:`, ...).
- Never run the app or tests against the real `~/.claude` or `~/.copilot`. Tests use temp dirs, and
  demos use `scripts/demo-data.py`. Deleting and moving sessions change user data and
  cannot be undone.
- Deleting must also clean up the per-session data Claude Code keeps outside
  `projects/` (see `delete_session`). Keep that list in sync with Claude Code.
- Dependency updates come from Renovate (`renovate.json`).
