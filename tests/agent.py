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

args = sys.argv[1:]
handler = json.loads(args[args.index("--settings") + 1])["hooks"]
session = args[args.index("--resume" if "--resume" in args else "--session-id") + 1]


def hook(event, **kw):
    cmd = handler[event][0]["hooks"][0]["command"]
    data = dict(hook_event_name=event, session_id=session, **kw)
    subprocess.run(shlex.split(cmd), input=json.dumps(data).encode(), check=True)


def status(state):
    print(f"\033]7501;app=claude-code:state={state}\a", end="", flush=True)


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
    if prompt != "silent":
        hook("Stop", prompt_id=hook_id, last_assistant_message=f"answer {prompt}")
    status("error" if prompt == "error" else "done")
