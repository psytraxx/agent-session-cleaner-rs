#!/usr/bin/env bash
# Regenerates the README screenshots in docs/ from made-up demo sessions.
# Needs: tmux, python3, rsvg-convert (librsvg).
set -euo pipefail

cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'tmux kill-session -t cc-shot 2>/dev/null || true; rm -rf "$tmp"' EXIT

cargo build --release --quiet
python3 -I scripts/demo-data.py "$tmp/claude" "$tmp/copilot" >/dev/null

tmux new-session -d -s cc-shot -x 130 -y 22 \
  "TERM=xterm-256color COLORTERM=truecolor COPILOT_HOME=$tmp/copilot ./target/release/agent-session-cleaner $tmp/claude"
sleep 1.5

shot() {
  tmux capture-pane -e -p -t cc-shot | python3 -I scripts/ansi2svg.py >"$tmp/$1.svg"
  rsvg-convert --zoom 2 "$tmp/$1.svg" -o "docs/$1.png"
}

mkdir -p docs
shot sessions
tmux send-keys -t cc-shot Enter
sleep 1
shot conversation
tmux send-keys -t cc-shot Escape
sleep 0.5
tmux send-keys -t cc-shot / c o p i l o t Enter Enter
sleep 1
shot copilot
echo "wrote docs/sessions.png docs/conversation.png docs/copilot.png"
