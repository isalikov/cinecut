#!/usr/bin/env python3
"""Measure the MCP tool schemas (`tools/list`) in o200k tokens, as reported in README.

    python3 -m pip install tiktoken
    benchmarks/schema_tokens.py [target/release/cinecut-core]

The schema is serialized as compact JSON (`separators=(",", ":")`, non-ASCII escaped), the
same text a client receives, and counted with tiktoken's o200k_base encoding.
"""
import json
import subprocess
import sys

import tiktoken

binary = sys.argv[1] if len(sys.argv) > 1 else "target/release/cinecut-core"
requests = [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize",
     "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "schema_tokens", "version": "0"}}},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
]
out = subprocess.run(
    [binary, "mcp"],
    input="".join(json.dumps(r) + "\n" for r in requests),
    capture_output=True, text=True, timeout=60, check=True,
).stdout
tools = next(m["result"]["tools"] for m in map(json.loads, out.splitlines()) if m.get("id") == 2)
enc = tiktoken.get_encoding("o200k_base")


def count(value):
    return len(enc.encode(json.dumps(value, separators=(",", ":"))))


per_tool = ", ".join(f"{t['name']} {count(t)}" for t in sorted(tools, key=count, reverse=True))
print(f"tools/list: {count(tools)} o200k tokens ({per_tool})")
