#!/usr/bin/env python3
"""Live probe of a SCRATCH herdr-core (hc) for Namedrop's hc adapter.

Standard library only. Talks JSON-RPC 2.0 straight to the scratch core's Unix
socket, so it can never start a core by accident; only `setup`/`start` go
through ./hcx, which pins every path inside ND_HC_ROOT.

  ND_HC_ROOT=/tmp/ndhc-$UID python3 -I probe.py setup        download + verify release builds
  ND_HC_ROOT=... python3 -I probe.py start                    start the scratch core (via hcx)
  ND_HC_ROOT=... python3 -I probe.py call terminal.list '{}'  one request, printed
  ND_HC_ROOT=... python3 -I probe.py record <scenario>... --out src/mux/hc/fixtures
  ND_HC_ROOT=... python3 -I probe.py stop                     stop the scratch core

Scenarios: identity, labels, events, send_shell, draft, missed, restart,
claude, codex, child, app, app_close. `app` and `app_close` open a scratch
Herdr app window for about 40 s. `claude`, `codex` and `child` start real
agents (Claude Code on the claude-personal
account, Codex on codex-personal) with their user hooks off, and keep each turn
to one tiny prompt. Fixtures are scrubbed: the real home becomes $HOME, the
scratch root $ND_HC_ROOT, the host name "host".
"""

import hashlib
import json
import os
import pathlib
import socket
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
HCX = HERE / "hcx"
SESSION = os.environ.get("ND_HC_SESSION", "nd-spike")
REAL_HOME = str(pathlib.Path.home().resolve())
RELEASES = "https://releases.herdr.dev"

CLAUDE = [f"{REAL_HOME}/.local/bin/claude", "--setting-sources", "project,local", "--permission-mode", "default"]
CLAUDE_ENV = {"HOME": REAL_HOME, "CLAUDE_CONFIG_DIR": f"{REAL_HOME}/.config/agent-accounts/claude-personal"}
CODEX = [
    f"{REAL_HOME}/.local/bin/codex",
    "--no-daemon",
    "-c", 'cli_auth_credentials_store="file"',
    "-c", "features.hooks=false",
    "-c", "notify=[]",
    "-c", 'sandbox_mode="read-only"',
    "-c", 'approvals_reviewer="user"',
]
CODEX_ENV = {
    "HOME": REAL_HOME,
    "CODEX_HOME": f"{REAL_HOME}/.config/agent-accounts/codex-personal",
    "CODEX_SQLITE_HOME": f"{REAL_HOME}/.codex",
}


def root() -> pathlib.Path:
    value = os.environ.get("ND_HC_ROOT")
    if not value:
        sys.exit("set ND_HC_ROOT (the scratch root hcx uses)")
    path = pathlib.Path(value).resolve()
    text = str(path)
    if not (text.startswith("/private/tmp/") or text.startswith("/private/var/folders/")):
        sys.exit(f"refusing ND_HC_ROOT={path}: use a scratch directory under /tmp")
    if SESSION in ("", "default"):
        sys.exit("refusing the default hc session")
    return path


def socket_path() -> str:
    path = root() / "run" / "herdr-core" / f"{SESSION}.sock"
    if not str(path.resolve()).startswith(str(root()) + "/"):
        sys.exit(f"socket {path} is outside the scratch root")
    return str(path)


def shrink(value):
    """Long runs of one character (the label-size probe) become "<N x>"."""
    if isinstance(value, str) and len(value) > 256 and len(set(value)) == 1:
        return f"<{len(value)} {value[0]}>"
    if isinstance(value, dict):
        return {k: shrink(v) for k, v in value.items()}
    if isinstance(value, list):
        return [shrink(v) for v in value]
    return value


def scrub(value):
    text = json.dumps(shrink(value))
    for real, alias in ((str(root()), "$ND_HC_ROOT"), (REAL_HOME, "$HOME")):
        text = text.replace(real, alias)
    host = socket.gethostname().split(".")[0].lower()
    if host:
        text = text.replace(host, "host")
    return json.loads(text)


class Recorder:
    """One JSONL fixture: {t, dir, conn, msg} per line, t in ms from the start."""

    def __init__(self, path):
        self.path = path
        self.start = time.time()
        self.lock = threading.Lock()
        self.lines = []

    def add(self, direction, conn, msg):
        line = {"t": int((time.time() - self.start) * 1000), "dir": direction, "conn": conn, "msg": msg}
        with self.lock:
            self.lines.append(line)

    def note(self, what, **data):
        self.add("note", "-", {"note": what, **data})

    def save(self):
        if not self.path:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self.lock, open(self.path, "w") as out:
            for line in self.lines:
                out.write(json.dumps(scrub(line), sort_keys=True) + "\n")


class Rpc:
    """A plain-mode JSON-RPC connection: one JSON message per line."""

    def __init__(self, recorder=None, name="api"):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            self.sock.connect(socket_path())
        except OSError:
            self.sock.close()
            raise
        self.file = self.sock.makefile("rwb")
        self.next_id = 1
        self.recorder = recorder
        self.name = name

    def call(self, method, params=None, timeout=200.0):
        request = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}}
        self.next_id += 1
        if self.recorder:
            self.recorder.add("send", self.name, request)
        self.sock.settimeout(timeout)
        self.file.write(json.dumps(request).encode() + b"\n")
        self.file.flush()
        while True:
            line = self.file.readline()
            if not line:
                raise ConnectionError("core closed the connection")
            reply = json.loads(line)
            if self.recorder:
                self.recorder.add("recv", self.name, reply)
            if reply.get("id") == request["id"]:
                return reply

    def ok(self, method, params=None, timeout=200.0):
        reply = self.call(method, params, timeout)
        if "error" in reply:
            raise RuntimeError(f"{method}: {reply['error']}")
        return reply["result"]

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


class Events(threading.Thread):
    """events.subscribe on its own connection; every message is kept and recorded."""

    def __init__(self, recorder, params=None, name="events"):
        super().__init__(daemon=True)
        self.rpc = Rpc(recorder, name)
        self.snapshot = self.rpc.ok("events.subscribe", params or {})
        self.messages = []
        self.closed = False
        self.start()

    def run(self):
        self.rpc.sock.settimeout(None)
        while True:
            try:
                line = self.rpc.file.readline()
            except (OSError, ValueError):
                break
            if not line:
                break
            msg = json.loads(line)
            self.messages.append(msg)
            if self.rpc.recorder:
                self.rpc.recorder.add("event", self.rpc.name, msg)
        self.closed = True

    def of(self, kind=None, terminal=None):
        out = []
        for m in self.messages:
            p = m.get("params", {})
            if kind and p.get("type", m.get("method")) != kind:
                continue
            if terminal and p.get("terminal") != terminal:
                continue
            out.append(m)
        return out

    def close(self):
        self.rpc.close()


def wait_for(fetch, test, timeout=60.0, every=0.25):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = fetch()
        if test(last):
            return last
        time.sleep(every)
    raise TimeoutError(f"condition not met in {timeout}s; last={json.dumps(last)[:400]}")


def state_of(rpc, address):
    t = rpc.ok("terminal.get", {"terminal": address})
    return (t.get("status") or {}).get("state")


def screen(rpc, address, lines=0):
    return rpc.ok("terminal.read", {"terminal": address, "lines": lines})["text"]


# --- setup -----------------------------------------------------------------


def fetch(url, dest):
    request = urllib.request.Request(url, headers={"User-Agent": "nd-hc-probe/1"})
    with urllib.request.urlopen(request, timeout=120) as response, open(dest, "wb") as out:
        out.write(response.read())


def setup(_args):
    base = root()
    dl = base / "dl"
    dl.mkdir(parents=True, exist_ok=True)
    for kind in ("core", "app"):
        version = os.environ.get(f"ND_HC_{kind.upper()}_VERSION")
        manifest_url = f"{kind}/{version}/manifest.json" if version else f"{kind}/latest.json"
        fetch(f"{RELEASES}/{manifest_url}", dl / f"{kind}.json")
        manifest = json.loads((dl / f"{kind}.json").read_text())
        target = manifest["targets"]["macos-aarch64"]
        archive = dl / f"{kind}-{manifest['version']}.tar.gz"
        fetch(target["url"], archive)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        if digest != target["sha256"]:
            sys.exit(f"{kind}: checksum mismatch {digest} != {target['sha256']}")
        unpack = dl / kind
        unpack.mkdir(exist_ok=True)
        with tarfile.open(archive) as tar:
            tar.extractall(unpack, filter="data")
        print(f"{kind} {manifest['version']} sha256 ok")
    (base / "bin").mkdir(exist_ok=True)
    core = base / "bin" / "herdr-core"
    core.write_bytes((dl / "core" / "herdr-core").read_bytes())
    core.chmod(0o755)
    if not (base / "bin" / "hc").exists():
        (base / "bin" / "hc").symlink_to("herdr-core")
    if not (base / "Herdr.app").exists():
        subprocess.run(["/bin/cp", "-R", str(dl / "app" / "Herdr.app"), str(base / "Herdr.app")], check=True)
    for d in ("home", "config", "state", "run", "app-home", "work/claude", "work/codex", "work/shell"):
        (base / d).mkdir(parents=True, exist_ok=True)


def hcx(*args, check=True):
    env = {"ND_HC_ROOT": str(root()), "ND_HC_SESSION": SESSION, "PATH": "/usr/bin:/bin"}
    return subprocess.run([str(HCX), *args], env=env, check=check, capture_output=True, text=True)


# --- scenarios ---------------------------------------------------------------


def run_terminal(rpc, argv=None, **params):
    params.setdefault("cwd", str(root() / "work" / "shell"))
    if argv is not None:
        params["argv"] = argv
    return rpc.ok("terminal.run", params)


def scenario_identity(rec):
    rpc = Rpc(rec)
    rec.note("hello and server.status: core id")
    rpc.call("hello", {"generation": 1})
    rpc.call("server.status")
    marker = root() / "work" / "shell" / "env.txt"
    t = run_terminal(rpc, line=f"env | sort > {marker}; exec sleep 600", name="envdump")
    wait_for(lambda: marker.exists() and marker.stat().st_size > 0, bool, 10)
    env = dict(line.split("=", 1) for line in marker.read_text().splitlines() if "=" in line)
    rec.note("environment of a terminal's program", address=t["address"],
             env={k: v for k, v in env.items() if k.startswith(("HC_", "TERM", "COLORTERM", "HOME", "PWD", "XDG_"))})
    rpc.call("terminal.get", {"terminal": t["address"]})
    rpc.call("terminal.list", {})
    rpc.call("terminal.get", {"terminal": "envdump"})
    rpc.call("terminal.get", {"terminal": "t999"})
    rpc.call("terminal.kill", {"terminal": t["address"]})
    rpc.close()


def scenario_labels(rec):
    rpc = Rpc(rec)
    ev = Events(rec)
    t = run_terminal(rpc, line="exec sleep 600", name="labels")
    a = t["address"]
    rpc.call("terminal.label", {"terminal": a, "labels": {"namedrop.name": "alpha", "namedrop.badge": "2 unread"}})
    rpc.call("terminal.label", {"terminal": a, "labels": {"namedrop.badge": ""}})
    for size in (1024, 4096, 65536, 1 << 20, 4 << 20):
        reply = rpc.call("terminal.label", {"terminal": a, "labels": {"namedrop.big": "x" * size}})
        rec.note(f"label value of {size} bytes", ok="result" in reply, error=reply.get("error"))
    rpc.call("terminal.label", {"terminal": a, "labels": {"namedrop.big": ""}})
    rpc.call("terminal.label", {"terminal": a, "labels": {"Bad Key": "v"}})
    rpc.call("terminal.label", {"terminal": a, "labels": {"k": "line1\nline2"}})
    rpc.call("terminal.list", {"labels": {"namedrop.name": "alpha"}})
    time.sleep(1)
    rpc.call("terminal.kill", {"terminal": a})
    time.sleep(1)
    ev.close()
    rpc.close()


def scenario_events(rec):
    rpc = Rpc(rec)
    ev = Events(rec)
    rec.note("lifecycle of a plain terminal: created, foreground, title, labels, finished, removed")
    t = run_terminal(rpc, line="printf '\\033]0;spike-title\\007'; sleep 2; exit 3", name="events")
    a = t["address"]
    rpc.call("terminal.label", {"terminal": a, "labels": {"namedrop.name": "ev"}})
    wait_for(lambda: rpc.ok("terminal.get", {"terminal": a}), lambda x: x["state"] == "finished", 15)
    rpc.call("terminal.rm", {"terminal": a})
    rec.note("a kept shell whose program is killed: lost then restarted")
    k = run_terminal(rpc, line="exec sleep 600", name="kept", keep=True)
    pid = rpc.ok("terminal.get", {"terminal": k["address"]})["pid"]
    if not isinstance(pid, int) or pid <= 1 or pid == os.getpid():
        sys.exit(f"refusing to kill pid {pid!r}")
    os.kill(pid, 9)
    time.sleep(3)
    rpc.call("terminal.get", {"terminal": k["address"]})
    rpc.call("terminal.kill", {"terminal": k["address"]})
    time.sleep(1)
    rec.note("doc events: doc.set on a test document, then subscribe with docs filter")
    rpc.call("doc.get", {"name": "nd-spike"})
    rpc.call("doc.set", {"name": "nd-spike", "value": {"a": 1}, "version": 0})
    rpc.call("doc.set", {"name": "nd-spike", "value": {"a": 2}, "version": 0})
    filtered = Events(rec, {"docs": ["nd-spike"], "labels": {"none": "none"}}, name="docs-only")
    rpc.call("doc.set", {"name": "nd-spike", "value": {"a": 3}, "version": 1})
    time.sleep(1)
    filtered.close()
    ev.close()
    rpc.close()


def scenario_send_shell(rec):
    rpc = Rpc(rec)
    t = run_terminal(rpc, argv=["/bin/cat"], name="cat")
    a = t["address"]
    time.sleep(1)
    rec.note("send into a non-reporting program (cat)")
    rpc.call("terminal.send", {"terminal": a, "text": "hello from probe"})
    rpc.call("terminal.send", {"terminal": a, "text": "one\ntwo"})
    rpc.call("terminal.send", {"terminal": a, "text": "gated", "if": "idle"})
    time.sleep(1)
    rec.note("screen after sends", text=screen(rpc, a))
    rpc.call("terminal.send", {"terminal": "t999", "text": "x"})
    rpc.call("terminal.kill", {"terminal": a})
    time.sleep(1)
    rpc.call("terminal.send", {"terminal": a, "text": "x"})
    rpc.close()


def settle(poll, a, timeout=180):
    return wait_for(lambda: state_of(poll, a), lambda s: s in ("idle", "done"), timeout, 0.5)


def blocked(poll, a, timeout=90):
    return wait_for(lambda: poll.ok("terminal.get", {"terminal": a}),
                    lambda g: (g.get("status") or {}).get("state") == "blocked", timeout, 0.5)


def scenario_agent(rec, which):
    argv, env, sub = (CLAUDE, CLAUDE_ENV, "claude") if which == "claude" else (CODEX, CODEX_ENV, "codex")
    rpc = Rpc(rec)
    poll = Rpc()  # unrecorded: status polling would drown the fixture
    ev = Events(rec)
    cwd = root() / "work" / sub
    cwd.mkdir(parents=True, exist_ok=True)
    t = run_terminal(rpc, argv=argv, env=env, cwd=str(cwd), name=sub)
    a = t["address"]
    rec.note(f"{which}: send if:idle right after start, before any 7501 report")
    rpc.call("terminal.send", {"terminal": a, "text": "reply with the word ping", "if": "idle"})
    wait_for(lambda: poll.ok("terminal.get", {"terminal": a}), lambda g: g.get("reported"), 60, 0.5)
    rpc.call("terminal.get", {"terminal": a})
    # Folder-trust dialogs. Claude's default choice is "No, exit": move down first.
    for _ in range(6):
        st = poll.ok("terminal.get", {"terminal": a}).get("status") or {}
        if st.get("state") in ("idle", "done"):
            break
        text = screen(poll, a)
        if st.get("state") == "blocked":
            rec.note("startup dialog", status=st, text=text)
            rpc.call("terminal.send", {"terminal": a, "text": "x", "if": "idle"})
            keys = ["down", "enter"] if "Yes, I trust this folder" in text else ["enter"]
            rpc.call("terminal.keys", {"terminal": a, "keys": keys})
        time.sleep(3)
    settle(poll, a, 60)
    time.sleep(2)
    rec.note("ready screen", text=screen(poll, a))
    rpc.call("terminal.get", {"terminal": a})

    rec.note(f"{which}: a person's unfinished draft (typed with terminal.keys), then send if:idle")
    rpc.call("terminal.keys", {"terminal": a, "keys": ["d", "r", "a", "f", "t", "space"]})
    t0 = time.time()
    rpc.call("terminal.send", {"terminal": a, "text": "reply with the word ok", "if": "idle"}, timeout=150)
    rec.note("send with a draft took", seconds=round(time.time() - t0, 1))
    settle(poll, a)
    rec.note("screen after draft send", text=screen(poll, a, 20))
    rpc.call("terminal.get", {"terminal": a})

    rec.note(f"{which}: after a turn the agent says done; send if:idle, then plain send")
    rpc.call("terminal.send", {"terminal": a, "text": "reply with the word pong", "if": "idle"})
    rpc.call("terminal.send", {"terminal": a, "text": "reply with the word pong"})
    settle(poll, a)
    rpc.call("terminal.get", {"terminal": a})

    rec.note(f"{which}: sends while working: if:idle must refuse; a plain send types anyway")
    rpc.call("terminal.send", {"terminal": a, "text": "write a 12 line poem about terminals"})
    wait_for(lambda: state_of(poll, a), lambda s: s == "working", 20, 0.2)
    rpc.call("terminal.send", {"terminal": a, "text": "this must not arrive", "if": "idle"})
    rpc.call("terminal.send", {"terminal": a, "text": "after the poem, reply with the word queued"})
    settle(poll, a)
    time.sleep(3)
    settle(poll, a)
    rec.note("screen after working sends", text=screen(poll, a, 40))

    rec.note(f"{which}: multi-line prompt as one draft")
    rpc.call("terminal.send", {"terminal": a, "text": "reply with the two words on the next lines, joined by a dash:\nred\nblue"})
    settle(poll, a)
    rec.note("screen after multi-line prompt", text=screen(poll, a, 20))

    rec.note(f"{which}: a permission dialog (blocked/kind), then send if:idle and plain send")
    rpc.call("terminal.send", {"terminal": a, "text": "use your shell tool to run exactly this command: touch perm-probe.txt"})
    try:
        blocked(poll, a)
        rpc.call("terminal.get", {"terminal": a})
        rec.note("dialog screen", text=screen(poll, a))
        rpc.call("terminal.send", {"terminal": a, "text": "x", "if": "idle"})
        rpc.call("terminal.send", {"terminal": a, "text": "x"})
        rpc.call("terminal.keys", {"terminal": a, "keys": ["esc"]})
        settle(poll, a, 60)
    except TimeoutError as e:
        rec.note("no blocked state seen", error=str(e)[:300], text=screen(poll, a))
    rpc.call("terminal.get", {"terminal": a})
    if which == "claude":
        rec.note("claude: a question dialog")
        rpc.call("terminal.send", {"terminal": a, "text": "Use the AskUserQuestion tool to ask me whether I prefer red or blue. Nothing else."})
        try:
            blocked(poll, a)
            rpc.call("terminal.get", {"terminal": a})
            rec.note("question screen", text=screen(poll, a))
            rpc.call("terminal.keys", {"terminal": a, "keys": ["esc"]})
            settle(poll, a, 60)
        except TimeoutError as e:
            rec.note("no question state seen", error=str(e)[:300], text=screen(poll, a))
    rec.note(f"{which}: interrupt while working")
    rpc.call("terminal.send", {"terminal": a, "text": "write a 40 line poem about terminals"})
    try:
        wait_for(lambda: state_of(poll, a), lambda s: s == "working", 20, 0.2)
    except TimeoutError:
        pass
    rpc.call("terminal.interrupt", {"terminal": a, "timeout": 5})
    settle(poll, a, 60)
    rpc.call("terminal.get", {"terminal": a})
    rpc.call("terminal.kill", {"terminal": a})
    time.sleep(2)
    rpc.call("terminal.get", {"terminal": a})
    ev.close()
    poll.close()
    rpc.close()


def scenario_restart(rec):
    rpc = Rpc(rec)
    t = run_terminal(rpc, line="exec sleep 600", name="survivor")
    a = t["address"]
    before = rpc.ok("terminal.get", {"terminal": a})
    ev = Events(rec)
    rec.note("server.restart with a subscriber attached")
    rpc.call("server.restart", {})
    rpc.close()
    wait_for(lambda: ev.closed, bool, 20)
    rec.note("subscriber connection closed", last=ev.messages[-1:] if ev.messages else None)
    deadline = time.time() + 20
    while True:
        try:
            rpc = Rpc(rec, "api2")
            break
        except OSError:
            if time.time() > deadline:
                raise
            time.sleep(0.25)
    rpc.call("server.status")
    after = rpc.ok("terminal.get", {"terminal": a})
    rec.note("address and pid across restart", before=[before["address"], before["pid"]], after=[after["address"], after["pid"]])
    ev2 = Events(rec, name="events2")
    rpc.call("terminal.label", {"terminal": a, "labels": {"after": "restart"}})
    time.sleep(1)
    rpc.call("terminal.kill", {"terminal": a})
    time.sleep(1)
    ev2.close()
    rpc.close()


def hc_from_inside(address, *args):
    """Run the scratch hc CLI as a process inside terminal `address` would:
    with its HC_TERMINAL_ID / HC_TERMINAL_SOCKET (how the CLI picks a parent)."""
    sock = socket_path()
    return hcx("--exec", "/usr/bin/env", f"HC_TERMINAL_ID={address}", f"HC_TERMINAL_SOCKET={sock}",
               str(root() / "bin" / "hc"), *args, check=False)


def scenario_child(rec):
    """Helpers started from inside an agent's terminal: default vs --no-parent."""
    rpc = Rpc(rec)
    poll = Rpc()
    ev = Events(rec)
    cwd = root() / "work" / "claude"
    a = run_terminal(rpc, argv=CLAUDE, env=CLAUDE_ENV, cwd=str(cwd), name="parent")["address"]
    wait_for(lambda: poll.ok("terminal.get", {"terminal": a}), lambda g: g.get("reported"), 60, 0.5)
    settle(poll, a, 60)
    rec.note("control: hc run --bg from inside the agent (default parent), child exits 1")
    out = hc_from_inside(a, "run", "--bg", "--json", "--name", "helper-default", "--", "sh", "-c", "sleep 2; exit 1")
    rec.note("hc run output", stdout=out.stdout, stderr=out.stderr)
    time.sleep(10)
    rpc.call("terminal.get", {"terminal": "helper-default"})
    rec.note("agent screen after the default child exited", text=screen(poll, a, 10))
    rec.note("hc run --bg --no-parent from inside the agent, child exits 1")
    out = hc_from_inside(a, "run", "--bg", "--json", "--no-parent", "--name", "helper-free", "--", "sh", "-c", "sleep 2; exit 1")
    rec.note("hc run output", stdout=out.stdout, stderr=out.stderr)
    out = hc_from_inside(a, "run", "--bg", "--json", "--no-parent", "--name", "helper-long", "--", "sleep", "600")
    rec.note("hc run output", stdout=out.stdout, stderr=out.stderr)
    out = hc_from_inside(a, "run", "--bg", "--json", "--name", "helper-dies", "--", "sleep", "600")
    rec.note("hc run output (default parent, long-lived)", stdout=out.stdout, stderr=out.stderr)
    time.sleep(10)
    rec.note("agent screen after the --no-parent child exited", text=screen(poll, a, 10))
    rpc.call("terminal.get", {"terminal": a})
    rec.note("end the agent: --no-parent helper must survive, default child must end")
    rpc.call("terminal.kill", {"terminal": a})
    time.sleep(3)
    rpc.call("terminal.get", {"terminal": "helper-long"})
    rpc.call("terminal.list", {"all": True})
    ev.close()
    poll.close()
    rpc.close()


def scenario_draft(rec):
    """A person's draft: keys typed through an attached client (`hc attach` in a
    pty) count as human; terminal.keys does not. Uses `cat`, so no agent turn."""
    import pty
    import select
    rpc = Rpc(rec)
    a = run_terminal(rpc, argv=["/bin/cat"], name="draft")["address"]
    pid, fd = pty.fork()
    if pid == 0:
        env = {"ND_HC_ROOT": str(root()), "ND_HC_SESSION": SESSION, "PATH": "/usr/bin:/bin", "TERM": "xterm-256color"}
        os.execve(str(HCX), [str(HCX), "attach", a], env)

    def drain(seconds):
        end = time.time() + seconds
        while time.time() < end:
            ready, _, _ = select.select([fd], [], [], 0.1)
            if ready:
                try:
                    os.read(fd, 65536)
                except OSError:
                    return

    drain(2)
    rec.note("a person types 'draft' (no Enter) in an attached client, then send")
    os.write(fd, b"draft")
    drain(0.5)
    t0 = time.time()
    sender = threading.Thread(target=lambda: rpc.call("terminal.send", {"terminal": a, "text": "from-namedrop"}, timeout=150))
    sender.start()
    while sender.is_alive():
        drain(0.5)
    rec.note("send behind a human draft took", seconds=round(time.time() - t0, 1), text=screen(Rpc(), a))
    rec.note("a person types 'abc' then clears it with ctrl+u, then send")
    os.write(fd, b"abc")
    drain(1)
    os.write(fd, b"\x15")
    drain(0.5)
    t0 = time.time()
    rpc.call("terminal.send", {"terminal": a, "text": "after-clear"}, timeout=150)
    rec.note("send after the draft was cleared took", seconds=round(time.time() - t0, 1), text=screen(Rpc(), a))
    os.write(fd, b"\x1c")  # ctrl+\ detaches
    drain(1)
    try:
        os.kill(pid, 15)
        os.waitpid(pid, 0)
    except OSError:
        pass
    rpc.call("terminal.kill", {"terminal": a})
    rpc.close()


def app(*args, timeout=30):
    """`herdr-app <args>` against the scratch app (through hcx); returns (rc, parsed-or-text)."""
    env = {"ND_HC_ROOT": str(root()), "ND_HC_SESSION": SESSION, "PATH": "/usr/bin:/bin"}
    out = subprocess.run([str(HCX), "--app", *args], env=env, capture_output=True, text=True, timeout=timeout)
    text = out.stdout.strip() or out.stderr.strip()
    try:
        return out.returncode, json.loads(text)
    except ValueError:
        return out.returncode, text


def app_do(rec, command, args=None):
    rc, reply = app("do", command, json.dumps(args or {}))
    rec.note(f"herdr-app do {command}", args=args or {}, rc=rc, reply=reply)
    return reply


SPIKE_MOD_JSON = '{ "place": "none", "title": "ND spike", "overlay": { "width": 520, "height": 300 },\n  "palette": [ { "title": "ND spike toast", "command": "ndspike.toast", "words": "namedrop" } ] }\n'

SPIKE_MOD_JS = '// Namedrop spike mod: renders namedrop.* labels and answers ndspike.<cmd>.\nimport { View, div } from "gpui-kit";\nimport { v_flex } from "gpui-base";\nimport { terminals, notify, nextCommand, theme, exec, appHome } from "herdr";\n\nexport default class NdSpike extends View {\n  init(_props, cx) {\n    this.got = [];\n    cx.spawn(async (cx) => {\n      for (;;) {\n        const c = await nextCommand();\n        this.got.push(c);\n        if (c === "toast") notify({ title: "Namedrop spike", body: "toast from ndspike.toast", level: "info", timeout: 8000 });\n        try { await exec("/bin/sh", ["-c", `echo "$1" >> "$2/ndspike-commands.log"`, "sh", c, appHome()]); } catch {}\n        cx.notify();\n      }\n    });\n  }\n\n  render(_cx) {\n    const t = theme();\n    let col = v_flex().id("ndspike").size_full().p(12).gap(4).bg(t.popover).text_color(t.foreground).text_size(12)\n      .child(div().child("ND spike: commands [" + this.got.join(",") + "]"));\n    for (const x of terminals()) {\n      const nd = Object.entries(x.labels ?? {}).filter(([k]) => k.startsWith("namedrop.") || k.startsWith("herdr.")).map(([k, v]) => `${k}=${v}`).join(" ");\n      col = col.child(div().child(`${x.address} ${nd}`));\n    }\n    return col;\n  }\n}\n'


def write_spike_mod():
    """The `ndspike` mod: draws namedrop.*/herdr.* labels, toasts on ndspike.toast."""
    folder = root() / "app-home" / "mods" / "ndspike"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "mod.json").write_text(SPIKE_MOD_JSON)
    (folder / "main.js").write_text(SPIKE_MOD_JS)
    return folder


def scenario_app(rec):
    """A scratch Herdr app window on the scratch core: labels, layout doc, tabs,
    peek overlay, a mod and its commands. Shows a window while it runs."""
    rpc = Rpc(rec)
    write_spike_mod()
    ev = Events(rec, {}, name="events")  # unfiltered: terminal and document events
    log = open(root() / "app.log", "w")
    env = {"ND_HC_ROOT": str(root()), "ND_HC_SESSION": SESSION, "PATH": "/usr/bin:/bin"}
    proc = subprocess.Popen([str(HCX), "--app"], env=env, stdout=log, stderr=log, start_new_session=True)
    try:
        wait_for(lambda: app("status")[0], lambda rc: rc == 0, 60, 1)
        time.sleep(3)
        rc, status = app("status")
        rec.note("herdr-app status at start", rc=rc, reply=status)
        rec.note("herdr-app ls at start", reply=app("ls")[1])
        rpc.call("terminal.list", {})
        rpc.call("doc.get", {"name": "herdr-app"})
        shell = str(root() / "work" / "shell")
        space = app_do(rec, "space.new", {"name": "nd-a", "folder": shell, "tab": "first"})
        time.sleep(2)
        tab2 = app_do(rec, "tab.new", {"name": "second", "folder": shell})
        time.sleep(2)
        rec.note("herdr-app ls after space.new and tab.new", reply=app("ls")[1])
        terms = rpc.ok("terminal.list", {})["terminals"]
        rpc.call("doc.get", {"name": "herdr-app"})
        rec.note("tab rename")
        app_do(rec, "tab.rename", {"id": tab2.get("tab") if isinstance(tab2, dict) else None, "name": "renamed"})
        time.sleep(2)
        rpc.call("terminal.list", {})
        rec.note("move a terminal: park, then keep it in a new tab")
        moving = tab2.get("terminal") if isinstance(tab2, dict) else None
        app_do(rec, "terminal.park", {"terminal": moving})
        time.sleep(2)
        rpc.call("terminal.get", {"terminal": moving})
        app_do(rec, "terminal.keep", {"terminal": moving, "place": "tab"})
        time.sleep(2)
        rpc.call("terminal.get", {"terminal": moving})
        rpc.call("doc.get", {"name": "herdr-app"})
        rec.note("peek a full-screen TUI (top) started headless, then check focus")
        tui = run_terminal(rpc, argv=["/usr/bin/top", "-l", "0", "-s", "2"], name="tui")["address"]
        time.sleep(1)
        app_do(rec, "terminal.peek", {"terminal": tui})
        time.sleep(2)
        rec.note("status with the peek open", reply=app("status")[1])
        app_do(rec, "terminal.send_key", {"keys": "q"})
        time.sleep(2)
        rpc.call("terminal.get", {"terminal": tui})
        rec.note("status after q to the focused terminal", reply=app("status")[1])
        app("shot", str(root() / "shot-peek.png"))
        app_do(rec, "overlay.close", {})
        rec.note("mod: herdr-app check, command while hidden, then shown")
        rc, check = app("check", str(root() / "app-home" / "mods" / "ndspike"))
        rec.note("herdr-app check ndspike", rc=rc, reply=check)
        app_do(rec, "ndspike.toast", {})
        time.sleep(2)
        app_do(rec, "mod.open", {"name": "ndspike"})
        time.sleep(2)
        first = terms[0]["address"] if terms else None
        if first:
            rpc.call("terminal.label", {"terminal": first, "labels": {"namedrop.name": "alpha", "namedrop.badge": "2 unread"}})
        app_do(rec, "ndspike.toast", {})
        time.sleep(2)
        rec.note("status with mod overlay and toast", reply=app("status")[1])
        app("shot", str(root() / "shot-mod.png"))
        log_file = root() / "app-home" / "ndspike-commands.log"
        rec.note("mod command log", text=log_file.read_text() if log_file.exists() else None)
        app_do(rec, "mod.open", {"name": "ndspike"})
        rec.note("close a tab, then the space")
        app_do(rec, "tab.close", {"id": tab2.get("tab") if isinstance(tab2, dict) else None, "confirmed": True})
        time.sleep(3)
        rpc.call("terminal.list", {"all": True})
        rpc.call("doc.get", {"name": "herdr-app"})
        app_do(rec, "space.close", {"id": space.get("space") if isinstance(space, dict) else None, "confirmed": True})
        time.sleep(3)
        rpc.call("terminal.list", {"all": True})
        rpc.call("doc.get", {"name": "herdr-app"})
        rec.note("herdr-app ls at end", reply=app("ls")[1])
    finally:
        try:
            app("do", "app.quit", "{}", timeout=10)
        except Exception:
            pass
        try:
            proc.wait(15)
        except subprocess.TimeoutExpired:
            proc.terminate()
        log.close()
        ev.close()
        rpc.close()


def scenario_missed(rec):
    """A subscriber that stops reading while events pour in gets `missed`."""
    rpc = Rpc(rec)
    slow = Rpc(None, "slow")
    snap = slow.ok("events.subscribe", {})
    rec.note("slow subscriber snapshot", seq=snap["seq"], terminals=len(snap["terminals"]))
    slow.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
    t = run_terminal(rpc, line="i=0; while [ $i -lt 20000 ]; do printf '\\033]0;t%d\\007' $i; i=$((i+1)); done; sleep 5", name="flood")
    time.sleep(12)
    slow.sock.settimeout(5)
    kinds, missed = {}, []
    try:
        while True:
            line = slow.file.readline()
            if not line:
                break
            msg = json.loads(line)
            kind = msg.get("method") + ":" + str(msg.get("params", {}).get("type"))
            kinds[kind] = kinds.get(kind, 0) + 1
            if msg.get("method") == "missed":
                params = msg.get("params", {})
                missed.append({"seq": params.get("seq"), "terminals": len(params.get("terminals", [])), "keys": sorted(params)})
                if len(missed) == 1:
                    rec.add("event", "slow", msg)
    except (socket.timeout, TimeoutError):
        pass
    rec.note("what the slow subscriber read", counts=kinds, missed=missed)
    rpc.call("terminal.kill", {"terminal": t["address"]})
    slow.close()
    rpc.close()


def scenario_app_close(rec):
    """Unfiltered subscriber (terminal + document events in one stream) while the
    app makes a space, two tabs and a split, then closes a tab and the space."""
    rpc = Rpc(rec)
    ev = Events(rec, {}, name="events")
    log = open(root() / "app.log", "a")
    env = {"ND_HC_ROOT": str(root()), "ND_HC_SESSION": SESSION, "PATH": "/usr/bin:/bin"}
    proc = subprocess.Popen([str(HCX), "--app"], env=env, stdout=log, stderr=log, start_new_session=True)
    try:
        wait_for(lambda: app("status")[0], lambda rc: rc == 0, 60, 1)
        time.sleep(2)
        shell = str(root() / "work" / "shell")
        space = app_do(rec, "space.new", {"name": "nd-b", "folder": shell, "tab": "one"})
        tab = app_do(rec, "tab.new", {"name": "two", "folder": shell})
        app_do(rec, "pane.split", {"direction": "right"})
        time.sleep(2)
        rpc.call("doc.get", {"name": "herdr-app"})
        rpc.call("terminal.list", {})
        rec.note("close tab two (two terminals)")
        app_do(rec, "tab.close", {"id": tab.get("tab"), "confirmed": True})
        time.sleep(3)
        rpc.call("terminal.list", {"all": True})
        rpc.call("doc.get", {"name": "herdr-app"})
        rec.note("close the space")
        app_do(rec, "space.close", {"id": space.get("space"), "confirmed": True})
        time.sleep(3)
        rpc.call("terminal.list", {"all": True})
    finally:
        try:
            app("do", "app.quit", "{}", timeout=10)
        except Exception:
            pass
        try:
            proc.wait(15)
        except subprocess.TimeoutExpired:
            proc.terminate()
        log.close()
        ev.close()
        rpc.close()


def reset():
    """Kill whatever an earlier (possibly failed) scenario left running."""
    rpc = Rpc()
    for t in rpc.ok("terminal.list", {})["terminals"]:
        rpc.call("terminal.kill", {"terminal": t["address"]})
    rpc.close()


SCENARIOS = {
    "identity": scenario_identity,
    "labels": scenario_labels,
    "events": scenario_events,
    "send_shell": scenario_send_shell,
    "claude": lambda rec: scenario_agent(rec, "claude"),
    "codex": lambda rec: scenario_agent(rec, "codex"),
    "restart": scenario_restart,
    "child": scenario_child,
    "draft": scenario_draft,
    "app": scenario_app,
    "missed": scenario_missed,
    "app_close": scenario_app_close,
}


def main(argv):
    if not argv:
        print(__doc__)
        return 2
    cmd, rest = argv[0], argv[1:]
    if cmd == "setup":
        setup(rest)
    elif cmd == "start":
        print(hcx("server", "start").stdout)
        print(json.dumps(Rpc().ok("server.status")))
    elif cmd == "stop":
        print(hcx("server", "stop", check=False).stdout)
    elif cmd == "call":
        params = json.loads(rest[1]) if len(rest) > 1 else {}
        print(json.dumps(Rpc().call(rest[0], params), indent=1))
    elif cmd == "record":
        out = pathlib.Path("fixtures")
        if "--out" in rest:
            i = rest.index("--out")
            out = pathlib.Path(rest[i + 1])
            rest = rest[:i] + rest[i + 2:]
        for name in rest:
            reset()
            rec = Recorder(out / f"{name}.jsonl")
            try:
                SCENARIOS[name](rec)
            except Exception as error:  # keep what was recorded; say what failed
                rec.note("scenario failed", error=repr(error))
                print(f"{name}: FAILED {error!r}", file=sys.stderr)
            finally:
                rec.save()
                print(f"{name}: {len(rec.lines)} lines -> {rec.path}")
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
