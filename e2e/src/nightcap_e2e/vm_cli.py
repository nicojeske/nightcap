"""`e2e/vm`: build, start, use and stop the Windows 11 VM by hand.

e2e/vm build                          build the golden image from the ISO (~15 min)
e2e/vm up [--no-steam]                resume golden: clock set, helpers copied, fake Steam laid out
e2e/vm down                           stop it (the run's changes are discarded)
e2e/vm status
e2e/vm ssh [command]                  a PowerShell command line over SSH (session 0); none: interactive
e2e/vm put <host path>... <guest dir> copy files or directories in
e2e/vm get <guest path> <host path>   copy a file or directory out
e2e/vm run [--bg] [--timeout S] [--limited] -- <cmd.exe command line>
                                      run it on the desktop (console session), print output, exit with its code
e2e/vm launch [--appid N] [--bg] -- <cmd.exe command line>
                                      the same as a fake Steam launch of appid N
e2e/vm screenshot <file.ppm>
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
from pathlib import Path

from . import golden
from .home import FAKE_GAME
from .vm import USER, VM, VMError, building


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(
        prog="e2e/vm", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("build", help="build the golden image from the ISO")
    sp = sub.add_parser("up", help="resume the golden snapshot")
    sp.add_argument("--no-steam", action="store_true", help="no fake Steam")
    sub.add_parser("down", help="stop the VM")
    sub.add_parser("status", help="is it running?")
    sp = sub.add_parser("ssh", help="PowerShell over SSH")
    sp.add_argument("command", nargs=argparse.REMAINDER)
    sp = sub.add_parser("put", help="copy into the guest")
    sp.add_argument("paths", nargs="+")
    sp = sub.add_parser("get", help="copy out of the guest")
    sp.add_argument("remote")
    sp.add_argument("local")
    for name in ("run", "launch"):
        sp = sub.add_parser(name, help="run on the desktop" + (" as a fake Steam launch" if name == "launch" else ""))
        sp.add_argument("--bg", action="store_true", help="don't wait; print the task id")
        sp.add_argument("--timeout", type=float, default=600)
        if name == "run":
            sp.add_argument("--limited", action="store_true", help="not elevated")
        else:
            sp.add_argument("--appid", type=int, default=FAKE_GAME.appid)
        sp.add_argument("command", nargs=argparse.REMAINDER)
    sp = sub.add_parser("screenshot", help="the guest's screen as a PPM")
    sp.add_argument("file", type=Path)

    a = p.parse_args(argv)
    command = getattr(a, "command", None) or []
    if command and command[0] == "--":
        command = command[1:]
    vm = VM(steam=not getattr(a, "no_steam", False))
    try:
        match a.cmd:
            case "build":
                # Stop the build's VM on a signal too (the finally in build())
                for sig in (signal.SIGTERM, signal.SIGHUP):
                    signal.signal(sig, lambda n, _f: sys.exit(128 + n))
                print(json.dumps(golden.build(), indent=2))
            case "up":
                vm.up()
            case "down":
                vm.down()
            case "status":
                print("building" if building() else "running" if vm.running() else "stopped")
            case "ssh":
                cmd = ["ssh", *vm.ssh_args(), "-p", str(vm.ssh_port), f"{USER}@127.0.0.1", *command]
                if not command:
                    cmd.insert(1, "-t")
                return subprocess.run(cmd, check=False).returncode
            case "put":
                if len(a.paths) < 2:
                    p.error("put needs at least one host path and a guest directory")
                vm.put(*a.paths)
            case "get":
                vm.get(a.remote, a.local)
            case "run" | "launch":
                if not command:
                    p.error("no command given (put it after --)")
                line = " ".join(command)
                if a.cmd == "run":
                    r = vm.console(line, wait=not a.bg, timeout=a.timeout, elevated=not a.limited)
                else:
                    r = vm.steam_launch(a.appid, line, wait=not a.bg, timeout=a.timeout)
                if a.bg:
                    print(r.id)
                    return 0
                sys.stdout.write(r.output)
                return r.rc & 0xFF if r.rc else 0
            case "screenshot":
                shape = vm.screenshot(a.file).shape
                print(f"{a.file}: {shape[1]}x{shape[0]}")
        return 0
    except KeyboardInterrupt:
        return 130
    except (VMError, subprocess.SubprocessError, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    os.environ.setdefault("PYTHONUNBUFFERED", "1")
    sys.exit(main())
