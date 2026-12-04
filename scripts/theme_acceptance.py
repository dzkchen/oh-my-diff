# /// script
# dependencies = ["pyte==0.8.2"]
# ///
import argparse
import json
import os
from pathlib import Path
import sys
import time

import pyte

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.client_acceptance import Host, store_with
from scripts.pty_session import ROOT, Session, call, environment, fresh, git, provider


def check(binaries, remote):
    base = fresh("theme")
    repo, store = base / "repo", base / "store"
    repo.mkdir()
    git(repo, "init", "-q")
    (repo / "sidebar-check.txt").write_text("SIDEBAR_FIXTURE_FILE\n")
    git(repo, "add", "sidebar-check.txt")
    git(repo, "commit", "-qm", "fixture")
    names = ("omd_logo", "omd_mods", "omd_monitor", "omd_statusline", "omd_theme", "omd_tool_lines", "omd_update")
    mods = ROOT / "mods/first-party"
    store_with(binaries / "omd-mod", store, [mods / name for name in names])
    server, url = provider()
    host = None
    session = None
    results = {}
    try:
        env = environment(base, binaries, repo, store, url)
        env.update(COLORTERM="truecolor", TERM_PROGRAM="Orca", XDG_CONFIG_HOME=str(base / "config"),
                   XDG_DATA_HOME=str(base / "data"), XDG_CACHE_HOME=str(base / "cache"))
        for key in ("NO_COLOR", "FORCE_COLOR"):
            env.pop(key, None)
        call([binaries / "omd-mod", "settings", store, mods / "omd_update", '{"checks":"off"}'], repo, env)
        config = Path(env["CODEX_HOME"]) / "config.toml"
        config.write_text(config.read_text().replace("[features]", "[features]\ntui_workspace = true")
                          .replace("[tui]", '[tui]\nfullscreen_transcript = true\nalternate_screen = "always"')
                          + '\n[tui.keymap.global]\nfocus_sidebar_tabs = "f8"\nhide_pane = "f9"\n')
        binary = binaries / "codex"
        args = ("--no-daemon",)
        if remote:
            host = Host(binary, repo, env, base / "host.sock", base / "host.log")
            args = ("--remote", f"unix://{host.socket}")
        session = Session(binary, repo, env, columns=107, rows=55, args=args)
        screen = pyte.Screen(107, 55)
        stream = pyte.ByteStream(screen)
        screen.write_process_input = lambda value: os.write(session.master, value.encode())
        consumed = 0

        def pump(on_frame=None):
            nonlocal consumed
            session.pump(0.08)
            if on_frame:
                end_marker = b"\x1b[?2026l"
                start = max(0, consumed - len(end_marker) + 1)
                while (end := session.raw.find(end_marker, start)) >= 0:
                    start = end + len(end_marker)
                    stream.feed(bytes(session.raw[consumed:start]))
                    consumed = start
                    on_frame()
            stream.feed(bytes(session.raw[consumed:]))
            consumed = len(session.raw)

        def wait(label, predicate, seconds=25):
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline and session.process.poll() is None:
                pump()
                if predicate():
                    return
            raise AssertionError(f"{label}: see {base}")

        def submit(text):
            session.type(text, 0.05)
            session.keys(b"\r", 0.1)

        def scene(columns):
            colors = [screen.buffer[y][x].bg for y in range(18, 28) for x in columns]
            return colors.count("default") == 0 and len(set(colors)) > 3

        def sustained(label, columns):
            wait(label, lambda: scene(columns))
            deadline = time.monotonic() + 2
            frames = 0

            def check_frame():
                nonlocal frames
                if not scene(columns):
                    raise AssertionError(f"{label} lost its background on frame {frames + 1}: {base}")
                frames += 1

            while time.monotonic() < deadline:
                pump(check_frame)
                if session.process.poll() is not None:
                    raise AssertionError(f"{label} exited early: {base}")
            if not frames:
                raise AssertionError(f"{label} produced no complete terminal frame: {base}")
            results[label] = frames

        wait("mod startup", lambda: "mod on" in " ".join(screen.display) or "mods on" in " ".join(screen.display), seconds=90)
        submit("Read [fixture](./sidebar-check.txt)")
        wait("first conversation", lambda: "FIXTURE_DONE" in " ".join(screen.display))
        submit("/theme jelly")
        sustained("main conversation", range(4, 100))
        session.keys(b"\x1b[19~", 0.1)
        wait("file in sidebar chooser", lambda: any("sidebar-check.txt" in line[70:] for line in screen.display))
        session.keys(b"\x1b[B", 0.1)
        session.keys(b"\r", 0.1)
        wait("file contents in sidebar", lambda: any("SIDEBAR_FIXTURE_FILE" in line[70:] for line in screen.display))
        sustained("main beside file", range(4, 55))
        session.keys(b"\x1b[20~", 0.1)
        sustained("main after file", range(4, 100))
        submit("/side child fixture")
        wait("child in sidebar", lambda: any("child fixture" in line[70:] for line in screen.display))
        sustained("side conversation", range(77, 101))
        session.keys(b"\x1b[20~", 0.1)
        sustained("main after child", range(4, 100))
        screen.resize(lines=70, columns=200)
        session.resize(200, 70)
        new_columns = range(115, 195)
        wait("fresh pixels beyond original width", lambda: any(
            len({screen.buffer[y][x].bg for x in new_columns} - {"default"}) > 3 for y in range(18, 28)
        ))
        sustained("widened conversation", new_columns)
    finally:
        print(f"{base} {json.dumps(results)}", flush=True)
        if session:
            session.close(base / "trace")
        if host:
            host.stop()
        server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Check Jelly in ordinary conversations, file sidebars and side chats with a local mock provider.")
    parser.add_argument("--binaries", type=Path, required=True)
    parser.add_argument("--remote", action="store_true", help="attach to a separate local app-server over a private socket")
    args = parser.parse_args()
    check(args.binaries.resolve(), args.remote)
