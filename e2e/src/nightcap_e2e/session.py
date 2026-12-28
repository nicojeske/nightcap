"""An isolated Linux session for Nightcap's e2e checks.

A session is a bubblewrap sandbox with a private HOME (holding a fake Steam), a
private /run/user/$UID and its own pid, network, IPC and UTS namespaces. Inside
run a private D-Bus, a headless KWin compositing on the NVIDIA GPU, the KDE
portal, and a private PipeWire with a default null sink (`nc-speakers`) and a
virtual mic (`nc-mic`). None of the owner's sockets exist inside, and nothing
of the session is visible outside.

Every process of a session lives in the systemd slice `nc-e2e-<name>.slice`:
the sandbox in the scope `nc-session-<name>.scope`, each `exec` in a scope of
its own. Stopping the slice kills all of it. A session survives the process
that started it, so a crashed harness leaves it running; it is stopped by the
next `up` of the same name, by `down --all`, or after `RuntimeMaxSec` (2 h).

Everything runs at idle CPU weight, `nice 19` and idle IO priority.
"""

from __future__ import annotations

import getpass
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Self

from . import home as home_mod
from .home import FAKE_GAME, SLR_NAME, STEAM, FakeGame

ROOT = Path(os.environ.get("NC_E2E_ROOT", "/mnt/ssd2tb/nightcap-e2e"))
SLR_SOURCE = Path(os.environ.get("NC_SLR_SOURCE", Path.home() / ".local/share/Steam/steamapps/common" / SLR_NAME))
SANDBOX_DIR = home_mod.E2E_DIR / "sandbox"
ALL_SLICE = "nc-e2e.slice"
# How long a launched Game may take until Nightcap records it. Quiet, it takes a few seconds; with the host
# busy building, pressure-vessel at idle priority alone takes more than 30 s. Only a guard against a hang:
# how soon the Recording starts is recording.duration's to judge, in the Game's own time.
GAME_START_S = 120
# A '-' in a slice name means nesting, so names are kept to [a-z0-9]
NAME = re.compile(r"[a-z0-9]{1,32}")
# The host environment that is let into the sandbox; everything else is cleared
KEEP_ENV = ("PATH", "USER", "LOGNAME", "LANG", "LANGUAGE", "TZ", "TERM")
LOW_PRIORITY = ["-p", "CPUWeight=idle", "-p", "IOWeight=10"]
# nice adds to the caller's niceness; 40 clamps to 19 from wherever it starts
NICE = ["nice", "-n", "40", "ionice", "-c", "3"]
# Runs inside, under `env -i`: load the session's environment, then the command
EXEC_SCRIPT = 'rt=$1 cwd=$2; shift 2; . "$rt/session.env"; cd "${cwd:-$HOME}" || exit 125; exec env -- "$@"'


class SessionError(RuntimeError):
    pass


def _systemctl(*args: str, check: bool = False) -> subprocess.CompletedProcess:
    return subprocess.run(["systemctl", "--user", *args], capture_output=True, text=True, check=check)


def running_sessions() -> list[str]:
    out = _systemctl("list-units", "--plain", "--no-legend", "--state=active", "nc-session-*.scope").stdout
    return [line.split()[0].removeprefix("nc-session-").removesuffix(".scope") for line in out.splitlines() if line]


def down_all() -> None:
    """Stop every session, and every exec still running in one."""
    _systemctl("stop", ALL_SLICE)


@dataclass
class Session:
    name: str
    root: Path = ROOT
    width: int = 1920
    height: int = 1080
    # A directory with a Vulkan layer's manifests and libraries (see home.install_layer)
    layer: Path | None = None
    games: list[FakeGame] = field(default_factory=lambda: [FAKE_GAME])
    # Extra binds into the sandbox: (host path, path inside)
    binds: list[tuple[str, str]] = field(default_factory=list)
    # Small file systems of their own: (path under HOME, size in bytes), for a disk that fills up
    tmpfs: list[tuple[str, int]] = field(default_factory=list)
    ro_binds: list[tuple[str, str]] = field(default_factory=list)
    slr_source: Path = SLR_SOURCE
    max_runtime: str = "2h"
    ready_timeout: float = 30.0

    def __post_init__(self) -> None:
        if not NAME.fullmatch(self.name):
            raise SessionError(f"session name {self.name!r}: use 1-32 of [a-z0-9]")
        self.uid = os.getuid()
        self.inside_home = f"/home/{getpass.getuser()}"
        self.dir = self.root / "sessions" / self.name
        self.home = self.dir / "home"
        self.log = self.dir / "log"
        self.slice = f"nc-e2e-{self.name}.slice"
        self.unit = f"nc-session-{self.name}.scope"
        self.cache = self.root / "cache"

    # --- lifecycle -------------------------------------------------------

    def running(self) -> bool:
        return _systemctl("is-active", "--quiet", self.unit).returncode == 0

    def up(self) -> Self:
        """Start the session in the background and wait until it is ready.

        A session of the same name still running (say, from a crashed run) is
        stopped first. The HOME and the logs are rebuilt from scratch.
        """
        if self.running():
            print(f"session {self.name} was still running: stopping it", file=sys.stderr)
        self.down()
        t0 = time.monotonic()
        shutil.rmtree(self.log, ignore_errors=True)
        self.log.mkdir(parents=True)
        runtime_binds = home_mod.lay_out(
            self.home,
            self.inside_home,
            cache=self.cache,
            slr_source=self.slr_source,
            games=self.games,
            layer=self.layer,
        )
        cmd = [
            "systemd-run", "--user", "--scope", "--quiet", "--expand-environment=no", "--collect",
            f"--unit={self.unit}", f"--slice={self.slice}",
            f"--description=Nightcap isolated session {self.name}",
            *LOW_PRIORITY, "-p", f"RuntimeMaxSec={self.max_runtime}", "--",
            *NICE, "bwrap", *self._bwrap_args(runtime_binds), "/run/nc/sandbox/inner",
        ]  # fmt: skip
        with open(self.log / "scope.log", "wb") as out:
            proc = subprocess.Popen(
                cmd, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT, start_new_session=True
            )
        ready = self.log / "ready"
        deadline = time.monotonic() + self.ready_timeout
        while not ready.exists():
            if proc.poll() is not None:
                self.down()
                raise SessionError(f"session {self.name} died during startup: {self._log_tail()}")
            if time.monotonic() > deadline:
                self.down()
                raise SessionError(
                    f"session {self.name} not ready after {self.ready_timeout:.0f} s: {self._log_tail()}"
                )
            time.sleep(0.05)
        print(f"session {self.name} up in {time.monotonic() - t0:.2f} s", file=sys.stderr)
        return self

    def down(self) -> None:
        """Stop the session and everything run in it. The HOME and logs stay."""
        _systemctl("stop", self.slice)
        (self.log / "ready").unlink(missing_ok=True)

    def __enter__(self) -> Self:
        return self.up()

    def __exit__(self, *exc) -> None:
        self.down()

    # --- running things inside -------------------------------------------

    def command(
        self, *cmd: str, env: dict[str, str] | None = None, cwd: str | None = None, unit: str | None = None
    ) -> list[str]:
        """The host command line that runs `cmd` inside the session.

        It enters the sandbox's namespaces with the session's environment
        (D-Bus, Wayland, PipeWire) plus `env`, in `cwd` (default: HOME), in a
        scope of its own inside the session's slice: named `unit` (a `.scope`
        name, so its cgroup can be read while it runs), else systemd's choice.
        """
        if not cmd:
            raise SessionError("no command")
        pairs = [f"{k}={v}" for k, v in (env or {}).items()]
        return [
            "systemd-run", "--user", "--scope", "--quiet", "--expand-environment=no", "--collect", f"--slice={self.slice}",
            *([f"--unit={unit}"] if unit else []), *LOW_PRIORITY, "--", *NICE,
            "nsenter", "-t", str(self._init_pid()), "--user", "--preserve-credentials",
            "--mount", "--pid", "--net", "--ipc", "--uts", "--",
            "env", "-i", "bash", "--noprofile", "--norc", "-c", EXEC_SCRIPT, "nc-exec",
            f"/run/user/{self.uid}", cwd or "", *pairs, *cmd,
        ]  # fmt: skip

    def run(self, *cmd: str, env=None, cwd=None, unit=None, check: bool = True, **kw) -> subprocess.CompletedProcess:
        return subprocess.run(self.command(*cmd, env=env, cwd=cwd, unit=unit), check=check, **kw)

    def popen(self, *cmd: str, env=None, cwd=None, unit=None, **kw) -> subprocess.Popen:
        return subprocess.Popen(self.command(*cmd, env=env, cwd=cwd, unit=unit), **kw)

    def steam_launch_command(
        self, appid: int, *cmd: str, install: bool = False, runtime: bool = False
    ) -> tuple[list[str], dict[str, str]]:
        """What a fake Steam launch of `cmd` as `appid` runs inside, and its env.

        Like Steam, the game runs under `reaper SteamLaunch AppId=<id> --` with
        SteamAppId, SteamGameId and SteamOverlayGameId set. `runtime` runs it
        through SteamLinuxRuntime_sniper (pressure-vessel). `install` adds
        `Install=1`, which marks an install step, not a game start.
        """
        steam = f"{self.inside_home}/{STEAM}"
        head = [f"{steam}/ubuntu12_32/reaper", "SteamLaunch", f"AppId={appid}"]
        if install:
            head.append("Install=1")
        if runtime:
            cmd = (f"{steam}/steamapps/common/{SLR_NAME}/run", "--", *cmd)
        env = {k: str(appid) for k in ("SteamAppId", "SteamGameId", "SteamOverlayGameId")}
        return [*head, "--", *cmd], env

    def steam_launch(self, appid: int, *cmd: str, install=False, runtime=False, env=None, **kw) -> subprocess.Popen:
        argv, steam_env = self.steam_launch_command(appid, *cmd, install=install, runtime=runtime)
        return self.popen(*argv, env={**steam_env, **(env or {})}, **kw)

    def stop_exec(self, unit: str) -> None:
        """Kill what was started as `unit`, with everything it started; nothing to do if it has ended."""
        _systemctl("stop", unit)

    # --- internals -------------------------------------------------------

    def _bwrap_args(self, runtime_binds: list[tuple[str, str]]) -> list[str]:
        uid, home = self.uid, self.inside_home
        args = [
            "--unshare-pid", "--unshare-net", "--unshare-ipc", "--unshare-uts", "--unshare-cgroup-try",
            "--new-session",
            "--ro-bind", "/", "/",
            "--dev", "/dev",
            "--proc", "/proc",
            "--tmpfs", "/tmp",
            # Hides the host's /run/user/$UID (D-Bus, Wayland, PipeWire, portal) and the system bus
            "--tmpfs", "/run",
            "--tmpfs", "/home",
            "--bind", str(self.home), home,
            # Mount points must sit on a tmpfs: bwrap can't create them under the read-only /
            "--bind", str(self.log), "/run/nc/log",
            "--ro-bind", str(SANDBOX_DIR), "/run/nc/sandbox",
            "--dir", f"/run/user/{uid}", "--chmod", "0700", f"/run/user/{uid}",
            "--hostname", "nc-session",
            "--clearenv",
            "--setenv", "HOME", home,
            "--setenv", "XDG_RUNTIME_DIR", f"/run/user/{uid}",
            "--setenv", "NC_WIDTH", str(self.width),
            "--setenv", "NC_HEIGHT", str(self.height),
        ]  # fmt: skip
        for k in KEEP_ENV:
            if k in os.environ:
                args += ["--setenv", k, os.environ[k]]
        # udev database, so libdrm/libinput can enumerate the GPU
        if Path("/run/udev").is_dir():
            args += ["--ro-bind", "/run/udev", "/run/udev"]
        args += [a for d in _nvidia_devices() for a in ("--dev-bind", d, d)]
        for host, inside in runtime_binds + self.binds:
            args += ["--bind", host, inside]
        for host, inside in self.ro_binds:
            args += ["--ro-bind", host, inside]
        for path, size in self.tmpfs:
            args += ["--size", str(size), "--tmpfs", f"{home}/{path}"]
        return args

    def _init_pid(self) -> int:
        """The sandbox's pid 1, as a host pid.

        The scope has no MainPID, so this is the oldest process in the scope's
        cgroup that lives in another pid namespace.
        """
        cg = _systemctl("show", "-p", "ControlGroup", "--value", self.unit).stdout.strip()
        procs = Path(f"/sys/fs/cgroup{cg}/cgroup.procs")
        if not cg or not procs.exists():
            raise SessionError(f"session {self.name} not running")
        mine = os.readlink("/proc/self/ns/pid")
        for pid in sorted(int(p) for p in procs.read_text().split()):
            try:
                if os.readlink(f"/proc/{pid}/ns/pid") != mine:
                    return pid
            except OSError:
                continue
        raise SessionError(f"session {self.name} not running")

    def _log_tail(self, lines: int = 15) -> str:
        parts = []
        for f in sorted(self.log.glob("*.log")):
            text = f.read_text(errors="replace").strip().splitlines()[-lines:]
            if text:
                parts.append(f"--- {f.name}\n" + "\n".join(text))
        return "see " + str(self.log) + ("\n" + "\n".join(parts) if parts else "")


def _nvidia_devices() -> list[str]:
    """/dev/nvidia*, plus the NVIDIA render node and its card (not an iGPU's)."""
    devs = sorted(str(d) for d in Path("/dev").glob("nvidia*"))
    for node in sorted(Path("/sys/class/drm").glob("renderD*")):
        try:
            vendor = (node / "device/vendor").read_text().strip()
        except OSError:
            continue
        if vendor == "0x10de":
            devs.append(f"/dev/dri/{node.name}")
            devs += sorted(f"/dev/dri/{c.name}" for c in (node / "device/drm").glob("card*"))
    return devs
