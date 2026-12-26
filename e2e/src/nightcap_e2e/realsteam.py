"""The owner's real Steam, as the real-desktop overhead run drives it (`e2e/overhead`, `overhead.py`).

Only the overhead run touches the real Steam: it closes it, switches Steam recording in `localconfig.vdf`,
starts it again with MangoHud in its environment (Steam passes it to the games), launches games and kills
them. Steam rewrites `localconfig.vdf` when it exits, so the file is edited only while Steam is closed.
Before the first edit the original setting goes into a journal (`$NC_E2E_ROOT/overhead/restore.json`), so a
run that dies hard is put right by the next one, or by `e2e/overhead --restore`.
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import time
from collections.abc import Callable
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path

STEAM_ROOT = Path.home() / ".local/share/Steam"
STEAMID64_BASE = 76561197960265728
# Linux: every game Steam launches runs under `reaper SteamLaunch AppId=<id> -- ...` (found for
# "How to detect a Steam game starting and stopping, with its appid and processes?")
# The reaper's own command line starts with it; steam-runtime-launch-client carries the same words further on
REAPER = re.compile(rb"^[^\x00]*/reaper\x00SteamLaunch\x00AppId=(\d+)\x00")
# Before a Proton game, Steam runs the game's install script under a reaper of its own for a second or two
INSTALL_SCRIPT = b"iscriptevaluator.exe"


def log(msg: str) -> None:
    import sys

    print(f"[overhead {datetime.now():%H:%M:%S}] {msg}", file=sys.stderr, flush=True)


# --- localconfig.vdf ---------------------------------------------------------------------------------

_MODE = re.compile(r'("GameRecording"\s*\{[^{}]*?"BackgroundRecordMode"\s+")(\d+)(")', re.DOTALL)


def record_mode(text: str) -> str | None:
    """`GameRecording/BackgroundRecordMode` in a localconfig.vdf ("1": record in the background, "0": off)."""
    m = _MODE.search(text)
    return m.group(2) if m else None


def with_record_mode(text: str, mode: str) -> str:
    if record_mode(text) is None:
        raise ValueError("no GameRecording/BackgroundRecordMode in localconfig.vdf")
    return _MODE.sub(lambda m: m.group(1) + mode + m.group(3), text, count=1)


def account_id(steam_root: Path = STEAM_ROOT) -> str:
    """The logged-in account's userdata folder: the most recent user in loginusers.vdf."""
    text = (steam_root / "config/loginusers.vdf").read_text(errors="replace")
    users = re.findall(r'"(7656\d{13})"\s*\{([^{}]*)\}', text)
    if not users:
        raise RuntimeError("no user in config/loginusers.vdf")
    recent = [sid for sid, body in users if re.search(r'"mostrecent"\s+"1"', body, re.IGNORECASE)]
    return str(int((recent or [users[0][0]])[0]) - STEAMID64_BASE)


def localconfig(steam_root: Path = STEAM_ROOT) -> Path:
    return steam_root / "userdata" / account_id(steam_root) / "config/localconfig.vdf"


def recordings_dir(steam_root: Path = STEAM_ROOT) -> Path:
    """Where Steam's background recording writes `bg_<appid>_<local time>/` folders."""
    text = localconfig(steam_root).read_text(errors="replace")
    m = re.search(r'"BackgroundRecordPath"\s+"([^"]+)"', text)
    base = Path(m.group(1)) if m else steam_root / "userdata" / account_id(steam_root) / "gamerecordings"
    return base / "video"


def set_record_mode(path: Path, mode: str) -> None:
    text = path.read_text()
    if record_mode(text) == mode:
        return
    tmp = path.with_suffix(".vdf.nc-tmp")
    tmp.write_text(with_record_mode(text, mode))
    os.chmod(tmp, path.stat().st_mode & 0o7777)
    tmp.replace(path)


@dataclass
class Journal:
    """What the run changed and must put back: the recording setting, and whether Steam was running."""

    path: Path

    def read(self) -> dict | None:
        try:
            return json.loads(self.path.read_text())
        except (OSError, ValueError):
            return None

    def write(self, data: dict) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.write_text(json.dumps(data, indent=2) + "\n")

    def clear(self) -> None:
        self.path.unlink(missing_ok=True)


# --- processes ---------------------------------------------------------------------------------------


def _cmdline(pid: int) -> bytes:
    try:
        return Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return b""


def cmdline_of(pid: int) -> str:
    """A process's command line as text, for logs ('' once it's gone)."""
    return _cmdline(pid).replace(b"\x00", b" ").decode(errors="replace").strip()


def _pids() -> list[int]:
    return [int(p) for p in os.listdir("/proc") if p.isdigit()]


def _ppid(pid: int) -> int:
    try:
        stat = Path(f"/proc/{pid}/stat").read_text()
        return int(stat.rsplit(")", 1)[1].split()[1])
    except (OSError, ValueError, IndexError):
        return 0


def descendants(root: int) -> list[int]:
    children: dict[int, list[int]] = {}
    for p in _pids():
        children.setdefault(_ppid(p), []).append(p)
    out, todo = [], [root]
    while todo:
        for c in children.get(todo.pop(), []):
            out.append(c)
            todo.append(c)
    return out


def running_games() -> dict[int, int]:
    """appid -> reaper pid, for every game Steam runs (not counting Proton's install-script step)."""
    games = {}
    for p in _pids():
        cmd = _cmdline(p)
        m = REAPER.search(cmd)
        if m and INSTALL_SCRIPT not in cmd:
            games[int(m.group(1))] = p
    return games


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return Path(f"/proc/{pid}").exists() and "zombie" not in _status(pid)


def _status(pid: int) -> str:
    try:
        return next(l for l in Path(f"/proc/{pid}/status").read_text().splitlines() if l.startswith("State:"))
    except (OSError, StopIteration):
        return ""


def wait_until(cond: Callable[[], object], timeout: float, interval: float = 0.5):
    end = time.monotonic() + timeout
    while True:
        v = cond()
        if v or time.monotonic() >= end:
            return v
        time.sleep(interval)


def kill_tree(root: int, keep_root: bool = True, grace: float = 20) -> None:
    """SIGTERM a process tree (the game under a reaper), then SIGKILL what's left after `grace` seconds."""
    pids = descendants(root) + ([] if keep_root else [root])
    for sig in (signal.SIGTERM, signal.SIGKILL):
        for p in pids:
            try:
                os.kill(p, sig)
            except (ProcessLookupError, PermissionError):
                pass
        left = list(pids)
        if wait_until(lambda left=left: not any(_alive(p) for p in left), grace if sig == signal.SIGTERM else 10):
            return
        pids = [p for p in pids if _alive(p)]


# --- Steam -------------------------------------------------------------------------------------------


def user_environment() -> dict[str, str]:
    """The user manager's environment, which the desktop starts apps with: not this harness's own."""
    out = subprocess.run(["systemctl", "--user", "show-environment"], capture_output=True, text=True, check=True)
    env = {}
    for line in out.stdout.splitlines():
        k, _, v = line.partition("=")
        if k:
            env[k] = v.strip("'") if v.startswith("'") else v
    return env


class Steam:
    """Closing, starting and launching through the owner's Steam client."""

    def __init__(self, root: Path = STEAM_ROOT):
        self.root = root
        self.starts = 0

    def pid(self) -> int | None:
        try:
            pid = int((Path.home() / ".steam/steam.pid").read_text().strip())
        except (OSError, ValueError):
            return None
        return pid if _alive(pid) and Path(f"/proc/{pid}/comm").read_text().strip() == "steam" else None

    def running(self) -> bool:
        return self.pid() is not None

    def _cmd(self, *args: str, env: dict | None = None, out=subprocess.DEVNULL) -> subprocess.Popen:
        return subprocess.Popen(["steam", *args], env=env or user_environment(), stdout=out, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL, start_new_session=True)  # fmt: skip

    def shutdown(self, timeout: float = 90) -> None:
        pid = self.pid()
        if pid is None:
            return
        log("closing Steam")
        self._cmd("-shutdown").wait(30)
        if not wait_until(lambda: not _alive(pid), timeout):
            log("Steam didn't close: SIGTERM")
            kill_tree(pid, keep_root=False, grace=20)
        # its helpers (steamwebhelper, the runtime's launcher service) go with it
        wait_until(lambda: not any(b"steamwebhelper" in _cmdline(p) for p in _pids()), 30)
        time.sleep(2)

    def start(self, extra_env: dict[str, str] | None = None, log_file: Path | None = None,
              timeout: float = 180) -> None:  # fmt: skip
        """Start Steam in a systemd scope of its own (so it outlives this harness), with the desktop's environment
        plus `extra_env`, and wait until it has logged on."""
        env = user_environment() | (extra_env or {})
        self.starts += 1
        unit = f"nc-overhead-steam-{os.getpid()}-{self.starts}"
        since = datetime.now().replace(microsecond=0)
        log(f"starting Steam{' with ' + ', '.join(extra_env) if extra_env else ''}")
        out = open(log_file, "ab") if log_file else subprocess.DEVNULL  # noqa: SIM115 - Steam keeps writing to it
        subprocess.Popen(["systemd-run", "--user", "--scope", "--quiet", "--collect", f"--unit={unit}",
                          "steam", "-silent"], env=env, stdout=out, stderr=subprocess.STDOUT,
                         stdin=subprocess.DEVNULL, start_new_session=True)  # fmt: skip
        if log_file:
            out.close()  # the child has its own copy
        if not wait_until(lambda: self.logged_on_since(since), timeout, 1):
            raise RuntimeError(f"Steam didn't log on within {timeout:.0f} s")

    def logged_on_since(self, since: datetime) -> bool:
        try:
            lines = (self.root / "logs/connection_log.txt").read_text(errors="replace").splitlines()[-200:]
        except OSError:
            return False
        for line in reversed(lines):
            m = re.match(r"\[(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)\] \[Logged On", line)
            if m and datetime.fromisoformat(m.group(1)) >= since:
                return True
        return False

    def launch(self, appid: int, args: list[str]) -> None:
        """Launch a game through the running Steam, with launch arguments (`steam -applaunch`, the command-line
        form of `steam://rungameid/<appid>//<args>`)."""
        self._cmd("-applaunch", str(appid), *args).wait(30)

    def installed(self, appid: int) -> Path | None:
        """The game's install folder, if Steam has it fully installed."""
        for lib in self.libraries():
            acf = lib / f"steamapps/appmanifest_{appid}.acf"
            if acf.exists():
                text = acf.read_text(errors="replace")
                flags = re.search(r'"StateFlags"\s+"(\d+)"', text)
                inst = re.search(r'"installdir"\s+"([^"]+)"', text)
                if flags and int(flags.group(1)) == 4 and inst:  # 4: fully installed, nothing pending
                    return lib / "steamapps/common" / inst.group(1)
        return None

    def libraries(self) -> list[Path]:
        text = (self.root / "steamapps/libraryfolders.vdf").read_text(errors="replace")
        return [Path(p) for p in re.findall(r'"path"\s+"([^"]+)"', text)]

    def workshop_item(self, appid: int, item: int) -> Path | None:
        for lib in self.libraries():
            d = lib / f"steamapps/workshop/content/{appid}/{item}"
            if d.is_dir() and any(d.iterdir()):
                return d
        return None
