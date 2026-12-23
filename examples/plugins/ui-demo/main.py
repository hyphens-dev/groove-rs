#!/usr/bin/env python3
"""示例插件：演示 UI 与新能力。协议见 PLUGIN_PROTOCOL.md。"""
import json
import sys


def reply(result):
    print(json.dumps({"id": 1, "result": result}, ensure_ascii=False))


def main():
    line = sys.stdin.readline()
    if not line:
        return
    msg = json.loads(line)
    if msg.get("type") == "event":
        if msg.get("event") == "scrobble":
            track = msg.get("track") or {}
            with open("scrobble.log", "a", encoding="utf-8") as f:
                f.write(f"{track.get('artist','')} - {track.get('title','')} "
                        f"played={msg.get('played_secs', 0):.0f}s\n")
        return
    method = msg.get("method")
    track = msg.get("track") or {}
    if method == "themes":
        reply({"themes": [{
            "name": "落日橙", "dark": True,
            "colors": {"accent": "#ff7a1a", "accent_hover": "#ff9440",
                       "bg": "#17110d", "surface": "#2a2019",
                       "text": "#f7ede4", "text_secondary": "#b8a696"}}]})
    elif method == "eq_presets":
        reply({"presets": [
            {"name": "人声靠前", "bands": [-2, 0, 4, 3, 1], "preamp": -2},
            {"name": "低频加强", "bands": [6, 4, 0, -1, 0], "preamp": -3}]})
    elif method == "now_playing_info":
        reply({"text": f"格式 {track.get('format','')} · 示例插件附加信息",
               "tags": ["示例", track.get("format", "")]})
    elif method == "badge":
        reply({"text": "UI演示"})
    elif method == "metadata":
        reply({"genre": "示例流派"})
    else:
        reply(None)


if __name__ == "__main__":
    main()
