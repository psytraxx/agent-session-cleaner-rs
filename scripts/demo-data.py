#!/usr/bin/env python3
"""Generates fake Claude Code and Copilot CLI config dirs with made-up sessions, for
screenshots and demos.

Usage: scripts/demo-data.py <claude-dir> [<copilot-dir>]
Then:  COPILOT_HOME=<copilot-dir> agent-session-cleaner <claude-dir>
"""

import json
import os
import random
import sys
import uuid
from datetime import datetime, timedelta, timezone

random.seed(7)
HOME = os.path.expanduser("~")
NOW = datetime.now(timezone.utc)

SESSIONS = [
    ("workspace/esp32-weather-station", "main", "Fix I2C timeout when reading the BME280 sensor", 0.2),
    ("workspace/esp32-weather-station", "feat/deep-sleep", "Add deep sleep between measurements to save battery", 26),
    ("workspace/infra", "main", "Write a Terraform module for an S3 bucket with lifecycle rules", 3),
    ("workspace/infra", "ci/cache", "Speed up the Docker build in CI with layer caching", 50),
    ("workspace/agent-session-cleaner-rs", "main", "Build a TUI to browse and delete Claude Code sessions", 1),
    ("workspace/agent-session-cleaner-rs", "main", "Add a move dialog so sessions can be refiled to another folder", 8),
    ("workspace/blog", "draft/rust-tui", "Proofread my post about building TUIs with ratatui", 120),
    ("workspace/home-assistant", "main", "Why does my Zigbee motion sensor drop off the network?", 200),
    ("workspace/dotfiles", "main", "Convert my zsh aliases to fish abbreviations", 400),
    ("workspace/scratch", None, "Explain the difference between Rc and Arc", 700),
    ("workspace/esp32-led-matrix", "main", "Port the LED matrix driver from Arduino to ESP-IDF", 900),
    ("workspace/infra", "main", "Rotate the TLS certificates on the staging load balancer", 1500),
]

REPLIES = [
    "Let me look at the relevant code first.",
    "I found the cause. The fix is small, so I'll apply it and run the tests.",
    "Done. The tests pass and the change is ready for review.",
]
TOOLS = [
    ("Read", {"file_path": "src/main.rs"}),
    ("Bash", {"command": "cargo test", "description": "Run the test suite"}),
    ("Edit", {"file_path": "src/driver.rs"}),
    ("Grep", {"pattern": "timeout"}),
]


def encode(cwd: str) -> str:
    return "".join(c if c.isascii() and c.isalnum() else "-" for c in cwd)


def ts(t: datetime) -> str:
    return t.strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


def write_session(root: str, rel: str, branch, prompt: str, hours_ago: float) -> None:
    cwd = os.path.join(HOME, rel)
    sid = str(uuid.UUID(int=random.getrandbits(128)))
    d = os.path.join(root, "projects", encode(cwd))
    os.makedirs(d, exist_ok=True)
    t = NOW - timedelta(hours=hours_ago, minutes=random.randint(20, 90))
    common = {"cwd": cwd, "sessionId": sid, "version": "2.4.1"}
    if branch:
        common["gitBranch"] = branch
    lines = []

    def user(text):
        nonlocal t
        t += timedelta(seconds=random.randint(20, 300))
        lines.append({**common, "type": "user", "timestamp": ts(t),
                      "message": {"role": "user", "content": text}})

    def assistant(blocks):
        nonlocal t
        t += timedelta(seconds=random.randint(5, 60))
        lines.append({**common, "type": "assistant", "timestamp": ts(t), "message": {
            "id": "msg_" + uuid.uuid4().hex[:16], "role": "assistant",
            "model": "claude-sonnet-5-5", "content": blocks,
            "usage": {"input_tokens": random.randint(2_000, 40_000),
                      "cache_read_input_tokens": random.randint(10_000, 200_000),
                      "output_tokens": random.randint(200, 4_000)}}})

    def tool_result(text):
        nonlocal t
        lines.append({**common, "type": "user", "timestamp": ts(t), "message": {
            "role": "user", "content": [{"type": "tool_result", "tool_use_id": "x", "content": text}]}})

    user(prompt)
    for _ in range(random.randint(2, 12)):
        name, inp = random.choice(TOOLS)
        assistant([{"type": "text", "text": random.choice(REPLIES)},
                   {"type": "tool_use", "id": "x", "name": name, "input": inp}])
        tool_result("ok")
        if random.random() < 0.4:
            user(random.choice(["Looks good, continue.", "Can you also add a test?",
                                "Please keep the public API unchanged."]))
    assistant([{"type": "text", "text": REPLIES[-1]}])

    path = os.path.join(d, sid + ".jsonl")
    with open(path, "w") as f:
        for line in lines:
            f.write(json.dumps(line) + "\n")
    os.utime(path, (t.timestamp(), t.timestamp()))


COPILOT_SESSIONS = [
    ("workspace/infra", "main", "Add a GitHub Actions workflow that runs terraform plan", 5),
    ("workspace/esp32-weather-station", "main", "Explain the BME280 calibration registers", 30),
    ("workspace/blog", "main", "Fix the broken links in the RSS feed", 300),
]
COPILOT_TOOLS = [
    ("bash", {"command": "terraform plan", "description": "Run terraform plan"}),
    ("view", {"path": "src/main.rs"}),
    ("edit", {"path": "README.md"}),
]


def write_copilot_session(root: str, rel: str, branch, prompt: str, hours_ago: float) -> None:
    cwd = os.path.join(HOME, rel)
    sid = str(uuid.UUID(int=random.getrandbits(128)))
    d = os.path.join(root, "session-state", sid)
    os.makedirs(d, exist_ok=True)
    t = NOW - timedelta(hours=hours_ago, minutes=random.randint(20, 90))
    lines = []

    def event(ty, data):
        nonlocal t
        t += timedelta(seconds=random.randint(5, 120))
        lines.append({"type": ty, "id": str(uuid.uuid4()), "timestamp": ts(t), "data": data})

    event("session.start", {"sessionId": sid, "version": 1, "producer": "copilot-agent",
                            "copilotVersion": "1.0.124", "startTime": ts(t),
                            "selectedModel": "gpt-5.5",
                            "context": {"cwd": cwd, "branch": branch}})
    event("user.message", {"content": prompt})
    for i in range(random.randint(2, 8)):
        name, args = random.choice(COPILOT_TOOLS)
        call = f"call_{i}"
        event("assistant.message", {"messageId": str(uuid.uuid4()), "model": "gpt-5.5",
                                    "content": random.choice(REPLIES),
                                    "toolRequests": [{"toolCallId": call, "name": name,
                                                      "arguments": args}]})
        event("assistant.usage", {"model": "gpt-5.5",
                                  "inputTokens": random.randint(10_000, 120_000),
                                  "outputTokens": random.randint(200, 4_000)})
        event("tool.execution_complete", {"toolCallId": call, "success": True,
                                          "result": {"content": "ok"}})
    event("assistant.message", {"messageId": str(uuid.uuid4()), "model": "gpt-5.5",
                                "content": REPLIES[-1]})
    event("session.title_changed", {"title": prompt})

    path = os.path.join(d, "events.jsonl")
    with open(path, "w") as f:
        for line in lines:
            f.write(json.dumps(line) + "\n")
    os.utime(path, (t.timestamp(), t.timestamp()))


def main() -> None:
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    root = sys.argv[1]
    for args in SESSIONS:
        write_session(root, *args)
    print(f"wrote {len(SESSIONS)} sessions to {root}")
    if len(sys.argv) == 3:
        for args in COPILOT_SESSIONS:
            write_copilot_session(sys.argv[2], *args)
        print(f"wrote {len(COPILOT_SESSIONS)} Copilot sessions to {sys.argv[2]}")


if __name__ == "__main__":
    main()
