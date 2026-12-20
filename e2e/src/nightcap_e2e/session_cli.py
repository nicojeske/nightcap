"""`e2e/session`: start, use and stop isolated Linux sessions by hand.

e2e/session up <name> [--layer DIR] [--size WxH] [--bind HOST:INSIDE] [--ro-bind HOST:INSIDE]
e2e/session exec <name> [-e K=V] [-C DIR] -- <cmd...>
e2e/session launch <name> [--appid N] [--install] [--runtime] -- <cmd...>
e2e/session run <name> [up options] -- <cmd...>     up, exec, down (also on a signal)
e2e/session down <name> | --all
e2e/session status
"""

from __future__ import annotations

import argparse
import signal
import subprocess
import sys
from pathlib import Path

from .home import FAKE_GAME
from .session import Session, SessionError, down_all, running_sessions


def _bind(spec: str) -> tuple[str, str]:
    host, sep, inside = spec.partition(":")
    if not sep or not host or not inside:
        raise argparse.ArgumentTypeError(f"{spec!r}: use HOST:INSIDE")
    return host, inside


def _size(spec: str) -> tuple[int, int]:
    try:
        w, h = spec.lower().split("x")
        return int(w), int(h)
    except ValueError:
        raise argparse.ArgumentTypeError(f"{spec!r}: use WIDTHxHEIGHT") from None


def _env(spec: str) -> tuple[str, str]:
    k, sep, v = spec.partition("=")
    if not sep or not k:
        raise argparse.ArgumentTypeError(f"{spec!r}: use KEY=VALUE")
    return k, v


def _session(a: argparse.Namespace) -> Session:
    kw = {}
    if getattr(a, "size", None):
        kw["width"], kw["height"] = a.size
    return Session(
        a.name,
        layer=getattr(a, "layer", None),
        binds=getattr(a, "bind", None) or [],
        ro_binds=getattr(a, "ro_bind", None) or [],
        **kw,
    )


def _terminate_on_signals() -> None:
    def handler(signum, _frame):
        raise SystemExit(128 + signum)

    for s in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(s, handler)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(
        prog="e2e/session", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = p.add_subparsers(dest="cmd", required=True)

    def up_options(sp):
        sp.add_argument("--layer", type=Path, help="Vulkan layer dir: manifests (*.json) + libraries")
        sp.add_argument("--size", type=_size, help="virtual output size, default 1920x1080")
        sp.add_argument("--bind", type=_bind, action="append", help="writable bind HOST:INSIDE")
        sp.add_argument("--ro-bind", type=_bind, action="append", help="read-only bind HOST:INSIDE")

    def exec_options(sp):
        sp.add_argument("-e", "--env", type=_env, action="append", default=[], help="KEY=VALUE")
        sp.add_argument("-C", "--cwd", help="working directory inside (default: HOME)")
        sp.add_argument("command", nargs=argparse.REMAINDER)

    sp = sub.add_parser("up", help="start a session")
    sp.add_argument("name")
    up_options(sp)

    sp = sub.add_parser("exec", help="run a command inside a session")
    sp.add_argument("name")
    exec_options(sp)

    sp = sub.add_parser("launch", help="fake-Steam-launch a command inside a session")
    sp.add_argument("name")
    sp.add_argument("--appid", type=int, default=FAKE_GAME.appid)
    sp.add_argument("--install", action="store_true", help="add Install=1 (not a game start)")
    sp.add_argument("--runtime", action="store_true", help="run through SteamLinuxRuntime_sniper")
    exec_options(sp)

    sp = sub.add_parser("run", help="up, run a command, down")
    sp.add_argument("name")
    up_options(sp)
    exec_options(sp)

    sp = sub.add_parser("down", help="stop a session")
    g = sp.add_mutually_exclusive_group(required=True)
    g.add_argument("name", nargs="?")
    g.add_argument("--all", action="store_true", help="stop every session")

    sub.add_parser("status", help="list running sessions")

    a = p.parse_args(argv)
    command = getattr(a, "command", None)
    if command and command[0] == "--":
        command = command[1:]
    if a.cmd in ("exec", "launch", "run") and not command:
        p.error("no command given (put it after --)")

    try:
        if a.cmd == "status":
            for name in running_sessions():
                print(name)
            return 0
        if a.cmd == "down":
            down_all() if a.all else _session(a).down()
            return 0
        s = _session(a)
        if a.cmd == "up":
            s.up()
            return 0
        env = dict(a.env)
        if a.cmd == "exec":
            return s.run(*command, env=env, cwd=a.cwd, check=False).returncode
        if a.cmd == "launch":
            return s.steam_launch(a.appid, *command, install=a.install, runtime=a.runtime, env=env, cwd=a.cwd).wait()
        # run
        _terminate_on_signals()
        with s:
            return s.run(*command, env=env, cwd=a.cwd, check=False).returncode
    except KeyboardInterrupt:
        return 130
    except SessionError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
