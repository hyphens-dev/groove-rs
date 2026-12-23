#!/usr/bin/env python3
"""Example groove-rs lyrics plugin.

Host sends {"type":"request","id":1,"method":"lyrics","track":{...}}.
Reply one JSON line: {"id":1,"result":{"lyrics":"[00:01.00]..."}}
or {"id":1,"result":null} when you have nothing.
This demo looks for lyrics/<title>.lrc next to itself; a real plugin
would query its own source. Keep it fast: host timeout is 5 seconds.
"""
import json
import os
import sys

def main() -> None:
    msg = json.loads(sys.stdin.readline() or "{}")
    title = (msg.get("track") or {}).get("title", "")
    safe = "".join(c for c in title if c not in '\\/:*?"<>|')
    path = os.path.join("lyrics", safe + ".lrc")
    result = None
    if safe and os.path.isfile(path):
        with open(path, encoding="utf-8", errors="replace") as f:
            result = {"lyrics": f.read()}
    print(json.dumps({"id": msg.get("id", 1), "result": result}, ensure_ascii=False))

if __name__ == "__main__":
    main()
