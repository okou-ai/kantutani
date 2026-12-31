"""Black-box tests on real hc with an isolated HOME and HC_SESSION."""
import concurrent.futures
from contextlib import contextmanager
import json
import os
from pathlib import Path
import pty
import select
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

BIN = str(Path(sys.argv[1]).resolve())
HC = shutil.which("hc")
AGENT = str(Path(__file__).with_name("agent.py").resolve())
assert HC


def run(*args, code=0):
    p = subprocess.run([BIN, *args], capture_output=True, text=True, env=env, timeout=20)
    assert p.returncode == code, (args, p.returncode, p.stdout, p.stderr)
    return json.loads(p.stdout or p.stderr)


def hc(*args):
    subprocess.run([HC, *args], env=env, check=True, timeout=15, stdout=subprocess.DEVNULL)


def expect(leader, text):
    buf = b""
    deadline = time.monotonic() + 6
    while text not in buf:
        assert time.monotonic() < deadline, buf[-300:]
        if select.select([leader], [], [], .25)[0]:
            buf += os.read(leader, 8192)


@contextmanager
def view(observe=False):
    leader, managed = pty.openpty()
    args = [BIN, "attach", "review"] + (["--observe"] if observe else [])
    with subprocess.Popen(args, stdin=managed, stdout=managed, stderr=managed, env=env) as p:
        os.close(managed)
        try:
            expect(leader, b"session ")
            yield leader
            os.write(leader, b"\x1c")  # Ctrl+backslash
            assert p.wait(timeout=5) == 0
        finally:
            os.close(leader)
            if p.poll() is None:
                p.kill()


def shared_input():
    with view() as first:
        with view() as second, view(observe=True) as observer:
            os.write(first, b"left\r")
            expect(second, b"received left")
            os.write(second, b"right\r")
            expect(first, b"received right")
            assert run("prompt", "review", "watching")["answer"] == "answer watching"
            expect(observer, b"received watching")
        os.write(first, b"alone\r")
        expect(first, b"received alone")


def interrupt_agy(text):
    rid = run("prompt", "search", text, "--no-wait")["request_id"]
    deadline = time.monotonic() + 5
    while run("status", "search")["status"]["state"] != "working":
        assert time.monotonic() < deadline
    assert run("cancel", "search")["outcome"] == "stopped"
    return rid


def agy_cancel():
    print("Antigravity cancellation without a Stop hook")
    project = Path(env["HOME"]) / "agy-test"
    (project / ".agents").mkdir(parents=True)
    (project / ".agents/hooks.json").write_text(json.dumps(run("agy-hooks")))
    run("start", "agy", "--name", "search", "--bin", AGENT, "--cwd", project)
    rid = interrupt_agy("cancel")
    result = run("wait", "search", "--request-id", rid, "--timeout", "2", code=1)
    assert (result["phase"], result["reason"]) == ("failed", "interrupted")
    assert run("prompt", "search", "next", "--timeout", "5")["phase"] == "completed"
    assert run("prompt", "search", "cancel", "--request-id", rid, code=1) == result
    print("Antigravity normal completion and permission prompt racing Esc")
    interrupt_agy("finish-on-esc")
    assert run("wait", "search", "--timeout", "5")["phase"] == "completed"
    interrupt_agy("block-on-esc")
    assert run("wait", "search", "--timeout", "5", code=2)["phase"] == "blocked"
    hc("keys", "search", "y")
    assert run("wait", "search", "--timeout", "5")["phase"] == "completed"
    run("stop", "search")


def interactive_codex():
    print("Interactive launch, native picker and migration of a saved Codex ID")
    run("start", "codex", "--interactive", "--name", "native", "--bin", AGENT)
    hc("wait", "native", "--timeout", "5")
    assert "interactive --no-daemon END" in run("read", "native")["text"]
    assert "interactive session" in run("prompt", "native", "bad", code=1)["error"]
    assert run("status", "native")["request"] is None
    run("stop", "native")
    run("resume", "native")
    hc("wait", "native", "--timeout", "5")
    assert "interactive --no-daemon resume END" in run("read", "native")["text"]
    run("stop", "native")

    saved = str(uuid.uuid4())
    run("start", "codex", "--name", "old", "--bin", AGENT, "--resume", saved)
    hc("wait", "old", "--timeout", "5")
    assert "managed" in run("read", "old")["text"]
    run("stop", "old")
    run("resume", "--interactive", "old")
    hc("wait", "old", "--timeout", "5")
    assert f"interactive --no-daemon resume {saved} END" in run("read", "old")["text"]
    run("stop", "old")


def test():
    run("start", "claude", "--name", "review", "--bin", AGENT)
    info = run("recover", "review")
    assert run("ls")[0]["address"] == info["address"]
    run("resume", "review", code=1)
    run("prompt", "review", "/quit", code=1)
    print("Concurrent writers, replay, request ID conflict")
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        answers = list(pool.map(lambda q:run("prompt","review",q), ["a","b","c","d"]))
    assert [a["answer"] for a in answers] == ["answer "+c for c in "abcd"], answers
    assert len({a["native_turn"] for a in answers}) == 4
    rid = answers[0]["request_id"]
    assert run("prompt", "review", "a", "--request-id", rid) == answers[0]
    assert run("wait","review","--request-id",rid) == answers[0]
    run("prompt", "review", "changed", "--request-id", rid, code=1)
    assert run("read", "review")["text"].count("received a") == 1
    print("Interactive attach, detach and read-only viewer")
    shared_input()
    print("Blocked, cancel, uncertain, error")
    r = run("prompt","review","block",code=2)
    assert r["phase"] == "blocked"
    run("prompt","review","unrelated",code=1)
    hc("keys","review","y")
    assert run("wait","review")["answer"] == "answer block"
    with view():
        run("prompt", "review", "cancel", "--no-wait")
        run("cancel", "review")
        assert run("wait", "review", code=1)["reason"] == "interrupted"
    r = run("prompt","review","silent","--timeout","2",code=2)
    assert r["phase"] == "timeout"
    run("abandon","review",str(uuid.uuid4()),code=1)
    run("abandon","review",r["request_id"])
    print("Claude consecutive errors and recovery on the same terminal")
    first = run("prompt", "review", "error", code=1)
    assert first["phase"] == "failed"
    second = run("prompt", "review", "failure", code=1)
    assert second["reason"] == "mock failure"
    assert run("prompt", "review", "recovered")["answer"] == "answer recovered"
    assert run("wait", "review", "--request-id", first["request_id"], code=1) == first
    assert run("prompt", "review", "failure", "--request-id", second["request_id"], code=1) == second
    run("stop","review")
    print("Concurrent resume launches only one replacement")
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        resumes = list(pool.map(lambda _: subprocess.run(
            [BIN, "resume", "review"], capture_output=True, env=env, timeout=20
        ), range(2)))
    assert sorted(p.returncode for p in resumes) == [0, 1], resumes
    winner = next(p for p in resumes if p.returncode == 0)
    resumed = json.loads(winner.stdout)
    assert b"already live" in next(p for p in resumes if p.returncode == 1).stderr
    assert resumed["native_id"] == info["native_id"]
    assert resumed["address"] != info["address"]
    assert run("list")[0]["address"] == resumed["address"]
    # A late SessionStart on the previous PTY must not mark the new one conflicted.
    subprocess.run([BIN, "hook"], check=True, timeout=5,
                   input=json.dumps({"hook_event_name": "SessionStart", "session_id": "old"}).encode(),
                   env=dict(env, KANTUTANI_SESSION="review", HC_TERMINAL_ID=info["address"]))
    assert not run("status", "review")["conflict"]
    print("Core restart, detached work and identity checks")
    r = run("prompt","review","slow","--no-wait")
    hc("server","restart")
    assert run("wait","review","--request-id",r["request_id"])["answer"] == "answer slow"
    hc("label","review","kantutani=other")
    assert "identity mismatch" in run("stop","review",code=1)["error"]
    assert "identity mismatch" in run("prompt","review","bad",code=1)["error"]
    agy_cancel()
    interactive_codex()


def extended_address():
    print("Core addresses beyond t19")
    noop = shutil.which("true")
    assert noop
    for _ in range(19):
        hc("run", noop)
    # t1b is Core's twentieth address.
    result = run("start", "codex", "--interactive", "--name", "wide", "--bin", AGENT)
    assert result["address"] == "t1b", result
    hc("wait", "wide", "--timeout", "5")
    # Simulate the persisted state left behind by a lost terminal.run reply.
    state = Path(env["XDG_STATE_HOME"]) / "kantutani/wide/session.json"
    record = json.loads(state.read_text())
    record["address"] = None
    state.write_text(json.dumps(record))
    assert run("recover", "wide")["address"] == result["address"]
    assert "interactive" in run("read", "wide")["text"]
    run("stop", "wide")
    print("PASS")


with tempfile.TemporaryDirectory(prefix="kt-",dir="/tmp") as home:
    env = dict(HOME=home, HC_SESSION="test", PATH=os.environ["PATH"],
               XDG_RUNTIME_DIR=home, XDG_CONFIG_HOME=home, XDG_STATE_HOME=home,
               SHELL="/bin/sh", LANG="C.UTF-8", KANTUTANI_HC=HC)
    for case in [test, extended_address]:
        env["HC_SESSION"] = case.__name__
        env["XDG_STATE_HOME"] = str(Path(home) / case.__name__)
        try:
            case()
        finally:
            hc("server", "stop")
