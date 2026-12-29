#!/usr/bin/env python3
"""Minimal native TUI for exercising the real Core transport without a model."""
import json
import os
import shlex
import subprocess
import sys
import time
import tty
import uuid
from pathlib import Path

args = sys.argv[1:]
if "--no-daemon" in args:
    tty.setraw(0)
    if "KANTUTANI_SESSION" in os.environ:
        assert args.count("-c") == 4
        mode = "managed"
    else:
        assert not any(k.startswith("KANTUTANI_") for k in os.environ)
        mode = "interactive"
    print(f"{mode} {' '.join(args)} END\r", flush=True)
    print("\033]7501;app=codex:state=idle\a", end="", flush=True)
    sys.exit(0 if not os.read(0, 1) else 1)

agy = "--no-server" in args
if agy:
    handler = json.loads(Path(".agents/hooks.json").read_text())["kantutani"]
    session = str(uuid.uuid4())
else:
    handler = json.loads(args[args.index("--settings") + 1])["hooks"]
    session = args[args.index("--resume" if "--resume" in args else "--session-id") + 1]


def hook(event, **kw):
    if agy:
        cmd = handler[event][0]["command"]
        data = dict(hookEventName=event, conversationId=session, **kw)
    else:
        cmd = handler[event][0]["hooks"][0]["command"]
        data = dict(hook_event_name=event, session_id=session, **kw)
    subprocess.run(shlex.split(cmd), input=json.dumps(data).encode(), check=True)


def status(state):
    app = "antigravity" if agy else "claude-code"
    print(f"\033]7501;app={app}:state={state}\a", end="", flush=True)


tty.setraw(0)
hook("SessionStart")
print(f"session {session}\r", flush=True)
status("idle")
while True:
    buf = bytearray()
    while (b := os.read(0, 1)) not in (b"\r", b"\n"):
        if not b:
            sys.exit()
        buf.extend(b)
    prompt = buf.decode()
    print(f"received {prompt}\r", flush=True)
    if agy:
        hook("PreInvocation", lastUserInput=prompt)
        status("working")
        if prompt in ("cancel", "finish-on-esc", "block-on-esc"):
            assert os.read(0, 1) == b"\033"
            if prompt == "cancel":
                status("idle")  # agy omits Stop on Esc
                continue
            if prompt == "block-on-esc":
                status("blocked:kind=permission")
                assert os.read(0, 1) == b"y"
                status("working")
        hook("Stop", lastUserInput=prompt, terminationReason="NO_TOOL_CALL", fullyIdle=True)
        status("idle")
        continue
    hook_id = str(uuid.uuid4())
    status("working")
    hook("UserPromptSubmit", prompt_id=hook_id, prompt=prompt)
    if prompt == "block":
        status("blocked:kind=permission")
        if os.read(0, 1) != b"y":
            sys.exit(1)
        status("working")
    if prompt == "cancel":
        if os.read(0, 1) == b"\033":
            hook("Interrupt", prompt_id=hook_id)
            status("idle")
            continue
    time.sleep(2 if prompt == "slow" else .25)
    if prompt == "failure":
        hook("StopFailure", prompt_id=hook_id, error="mock failure")
        status("error")
        continue
    if prompt != "silent":
        hook("Stop", prompt_id=hook_id, last_assistant_message=f"answer {prompt}")
    status("error" if prompt == "error" else "done")
