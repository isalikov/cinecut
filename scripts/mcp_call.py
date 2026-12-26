#!/usr/bin/env python3
"""Minimal MCP stdio client for Cinecut (standard library only).

Spawns `cinecut-core mcp`, performs the initialize handshake, runs one or more tool calls, prints
each text result, saves every image content block to --images, and appends a transcript
line per call to --transcript. Used for the agent demo and for manual exploration.

    scripts/mcp_call.py --bin target/release/cinecut-core --root demo --project demo/edit.cinecut \
        --images demo/out/img '{"tool":"watch","args":{"target":"alpha","n":12}}'
"""
import argparse
import base64
import json
import os
import subprocess
import sys
import time


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default="target/release/cinecut-core")
    ap.add_argument("--root", required=True)
    ap.add_argument("--project")
    ap.add_argument("--images", default=None, help="directory for returned images")
    ap.add_argument("--transcript", default=None, help="JSONL transcript file")
    ap.add_argument("calls", nargs="+", help='JSON objects: {"tool": ..., "args": {...}}')
    a = ap.parse_args()

    cmd = [a.bin, "mcp", "--root", a.root]
    if a.project:
        cmd += ["--project", a.project]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    next_id = [0]

    def request(method, params):
        next_id[0] += 1
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": next_id[0], "method": method, "params": params}) + "\n")
        proc.stdin.flush()
        line = proc.stdout.readline()
        if not line:
            raise SystemExit("server closed the connection")
        return json.loads(line)

    init = request("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "mcp_call.py", "version": "0.1"}})
    proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
    proc.stdin.flush()
    print(f"# server {init['result']['serverInfo']['name']} {init['result']['serverInfo']['version']} protocol {init['result']['protocolVersion']}")

    status = 0
    for raw in a.calls:
        call = json.loads(raw)
        t0 = time.time()
        resp = request("tools/call", {"name": call["tool"], "arguments": call.get("args", {})})
        ms = int((time.time() - t0) * 1000)
        if "error" in resp:
            print(f"## {call['tool']} -> JSON-RPC error {resp['error']}")
            status = 1
            continue
        res = resp["result"]
        saved = []
        print(f"## {call['tool']} {json.dumps(call.get('args', {}))} ({ms} ms){' [isError]' if res.get('isError') else ''}")
        for block in res["content"]:
            if block["type"] == "text":
                print(block["text"])
            elif block["type"] == "image" and a.images:
                os.makedirs(a.images, exist_ok=True)
                ext = "png" if block["mimeType"] == "image/png" else "jpg"
                path = os.path.join(a.images, f"{int(time.time() * 1000)}-{len(saved) + 1}.{ext}")
                with open(path, "wb") as f:
                    f.write(base64.b64decode(block["data"]))
                saved.append(path)
                print(f"[image {block['mimeType']} -> {path}]")
        if res.get("isError"):
            status = 1
        if a.transcript:
            with open(a.transcript, "a") as f:
                f.write(json.dumps({"tool": call["tool"], "args": call.get("args", {}), "ms": ms, "isError": res.get("isError", False),
                                    "text": next((b["text"] for b in res["content"] if b["type"] == "text"), ""), "images": saved}) + "\n")
    proc.stdin.close()
    proc.wait(timeout=30)
    return status


if __name__ == "__main__":
    sys.exit(main())
