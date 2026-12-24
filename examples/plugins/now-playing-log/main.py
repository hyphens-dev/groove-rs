#!/usr/bin/env python3
"""Example groove-rs plugin: log playback events to play.log.

Protocol: host writes one JSON line to stdin, e.g.
{"type":"event","event":"track_changed","track":{"title":...,"artist":...}}
Events need no reply. Entry stays ["python3","main.py"] on Windows too:
the host falls back to python / py -3 there. stdin/stdout are UTF-8.
"""
import json
import sys
import time

def main() -> None:
    line = sys.stdin.readline()
    if not line.strip():
        return
    msg = json.loads(line)
    track = msg.get("track", {})
    stamp = time.strftime("%Y-%m-%d %H:%M:%S")
    with open("play.log", "a", encoding="utf-8") as f:
        f.write(f"{stamp} {msg.get('event')} {track.get('artist')} - {track.get('title')}\n")

if __name__ == "__main__":
    main()
