#!/usr/bin/env python3
"""Capture an existing idle scratch agent's styled paint without starting anything."""

import argparse
import json
import pathlib
import re
import socket
import struct

LIMIT = 16 * 1024 * 1024


def exact(stream, count):
    data = bytearray()
    while len(data) < count:
        chunk = stream.read(count - len(data))
        if not chunk:
            raise RuntimeError("socket closed before first paint completed")
        data.extend(chunk)
    return bytes(data)


def reply(value, request_id):
    if value.get("id") != request_id or value.get("jsonrpc") != "2.0":
        raise RuntimeError(f"unexpected RPC response: {value}")
    if "error" in value:
        raise RuntimeError(f"RPC failed: {value['error']}")
    return value["result"]


def connect(path):
    peer = socket.socket(socket.AF_UNIX)
    peer.settimeout(5)
    peer.connect(str(path))
    return peer


def terminal_get(path, terminal):
    with connect(path) as peer, peer.makefile("rwb", buffering=0) as stream:
        request = {"jsonrpc": "2.0", "id": 1, "method": "terminal.get",
                   "params": {"terminal": terminal}}
        stream.write(json.dumps(request).encode() + b"\n")
        line = stream.readline(LIMIT + 1)
        if len(line) > LIMIT:
            raise RuntimeError("terminal.get exceeded capture limit")
        return reply(json.loads(line), 1)


def paint_end(data):
    """Skip string controls so a title cannot impersonate the paint boundary."""
    at = 0
    while at < len(data):
        if data[at] != 27:
            at += 1
            continue
        start = at
        if at + 1 == len(data):
            return None
        kind = data[at + 1]
        at += 2
        if kind == ord("["):
            while at < len(data) and not 0x40 <= data[at] <= 0x7e:
                at += 1
            if at == len(data):
                return None
            at += 1
            if data[start:at] in (b"\x1b[?9001h", b"\x1b[?9001l"):
                return at
        elif kind in (ord("]"), ord("P"), ord("_")):
            terminator = re.search(b"\x07|\x1b\\\\", data[at:])
            if terminator is None:
                return None
            at += terminator.end()
    return None


def capture(path, terminal):
    request = {"jsonrpc": "2.0", "id": 2, "method": "terminal.attach",
               "params": {"terminal": terminal, "observe": True, "history": 0,
                          "cols": 80, "rows": 24}}
    with connect(path) as peer, peer.makefile("rwb", buffering=0) as stream:
        stream.write(b'{"jsonrpc":"2.0","id":1,"method":"hello","params":{"framed":true}}\n')
        hello = reply(json.loads(stream.readline(LIMIT + 1)), 1)
        if hello.get("framed") is not True:
            raise RuntimeError("core did not enable framed mode")
        payload = json.dumps(request).encode()
        stream.write(struct.pack("<IBI", 0, 0, len(payload)) + payload)
        attached, paint, received = None, bytearray(), 0
        while True:
            channel, kind, length = struct.unpack("<IBI", exact(stream, 9))
            received += 9 + length
            if received > LIMIT:
                raise RuntimeError("observer exceeded capture limit")
            payload = exact(stream, length)
            if channel == 0 and kind == 0:
                value = json.loads(payload)
                if "id" not in value and "method" in value:
                    continue
                attached = reply(value, 2)
            elif attached and channel == attached["channel"] and kind == 0:
                paint.extend(payload)
                stream.write(struct.pack("<IBII", channel, 1, 4, length))
                end = paint_end(paint)
                if end is not None:
                    return request, attached, bytes(paint[:end]).decode("utf-8")
            else:
                raise RuntimeError(f"unexpected observer frame {channel}/{kind}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=pathlib.Path, required=True)
    parser.add_argument("--session", default="nd-spike")
    parser.add_argument("--terminal", required=True)
    parser.add_argument("--agent", choices=("claude-code", "codex"), required=True)
    parser.add_argument("--out", type=pathlib.Path, required=True)
    args = parser.parse_args()
    root = args.root.resolve(strict=True)
    if not str(root).startswith("/private/tmp/") or args.session in ("", "default"):
        parser.error("use an existing scratch root under /tmp and a non-default session")
    if not re.fullmatch(r"[A-Za-z0-9_-]+", args.session):
        parser.error("invalid scratch session")
    if not re.fullmatch(r"t[0-9a-z]+", args.terminal):
        parser.error("use a local terminal address")
    path = (root / "run/herdr-core" / f"{args.session}.sock").resolve(strict=True)
    if not path.is_relative_to(root):
        parser.error("socket must stay inside the scratch root")
    before = terminal_get(path, args.terminal)
    if (before.get("status") or {}).get("app") != args.agent:
        parser.error("the existing terminal does not report the requested agent")
    if (before.get("status") or {}).get("state") not in ("idle", "done"):
        parser.error("the existing agent must be idle or done")
    request, attached, paint = capture(path, args.terminal)
    after = terminal_get(path, args.terminal)
    sizes = [(item["cols"], item["rows"]) for item in (before, attached["terminal"], after)]
    record = {"agent": args.agent, "before": before, "request": request,
              "reply": attached, "paint": paint, "after": after,
              "size_unchanged": len(set(sizes)) == 1,
              "agent_remained_idle": all(
                  (item.get("status") or {}).get("app") == args.agent
                  and (item.get("status") or {}).get("state") in ("idle", "done")
                  for item in (before, attached["terminal"], after))}
    text = json.dumps(record, ensure_ascii=True, indent=2)
    for real, alias in ((str(root), "$ND_HC_ROOT"), (str(pathlib.Path.home()), "$HOME")):
        text = text.replace(real, alias)
    args.out.write_text(text + "\n")
    if not record["agent_remained_idle"]:
        raise RuntimeError("agent identity or idle state changed during capture")
    if not record["size_unchanged"]:
        raise RuntimeError(f"observer changed terminal dimensions: {sizes}")
    print(f"captured {args.agent}, {len(paint.encode())} paint bytes, unchanged {sizes[0]}")


if __name__ == "__main__":
    main()
