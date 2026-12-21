"""MangoHud as the overhead run's frame-time logger: hidden, and started and stopped over its control socket.

MangoHud is a Vulkan layer that `MANGOHUD=1` turns on; Steam passes its environment to the games, Proton's
included. With `no_display` it draws nothing (so nothing of it lands in a recording), and it logs only when
told to through its control socket (`control=mangohud-%p`, an abstract socket per process): `:logging=1;`
starts a log, `:logging=0;` stops it and MangoHud answers `:LoggingFinished` once the CSV is written. That
makes the measured window exact, where `autostart_log` counts from the process start (map loads and shader
compiles vary) and a game killed mid-log never writes its file.

The CSV: two lines of system info, a header, then one row per frame (`log_interval=0`) with `frametime` (ms)
and `elapsed` (ns since the log started).
"""

from __future__ import annotations

import re
import socket
import time
from pathlib import Path

import numpy as np

SOCKET = re.compile(r"@mangohud-(\d+)$")


def env(output_folder: Path) -> dict[str, str]:
    return {
        "MANGOHUD": "1",
        "MANGOHUD_CONFIG": f"no_display,control=mangohud-%p,output_folder={output_folder},log_interval=0",
    }


def sockets() -> dict[str, int]:
    """Abstract socket name -> the pid in its name, for every MangoHud control socket listening."""
    out = {}
    try:
        lines = Path("/proc/net/unix").read_text().splitlines()[1:]
    except OSError:
        return out
    for line in lines:
        f = line.split()
        if len(f) >= 8 and f[5] == "01":  # 01: listening
            m = SOCKET.match(f[7])
            if m:
                out[f[7][1:]] = int(m.group(1))
    return out


def command(name: str, cmd: str, expect: str | None = None, timeout: float = 15) -> str:
    """Send one command (`:logging=1;`) to the socket `name`; with `expect`, wait for that reply."""
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(5)
    try:
        s.connect("\0" + name)
        s.recv(4096)  # the greeting: :MangoHudControlVersion=1;:DeviceName=...;
        s.sendall(cmd.encode())
        if not expect:
            return ""
        got, end = b"", time.monotonic() + timeout
        while expect.encode() not in got and time.monotonic() < end:
            try:
                chunk = s.recv(4096)
            except TimeoutError:
                continue
            if not chunk:
                break
            got += chunk
        if expect.encode() not in got:
            raise TimeoutError(f"MangoHud ({name}) didn't answer {expect!r} to {cmd!r}")
        return got.decode(errors="replace")
    finally:
        s.close()


def start_log(name: str) -> None:
    command(name, ":logging=1;")


def stop_log(name: str) -> None:
    command(name, ":logging=0;", expect=":LoggingFinished")


def frametimes(csv: Path) -> np.ndarray:
    """The frame times (ms) of a MangoHud log, without its first frame (begun before the log)."""
    lines = csv.read_text().splitlines()
    head = next(i for i, l in enumerate(lines) if l.startswith("fps,"))
    col = lines[head].split(",").index("frametime")
    ft = np.array([float(l.split(",")[col]) for l in lines[head + 1 :] if l.strip()])
    return ft[1:]


def stats(ft: np.ndarray) -> dict:
    """Average FPS (frames over time) and the 1 % low (the FPS of the 99th-percentile frame time)."""
    if len(ft) < 2:
        return {"frames": len(ft)}
    return {
        "frames": len(ft),
        "seconds": round(float(ft.sum()) / 1000, 2),
        "avg_fps": round(1000 / float(ft.mean()), 2),
        "low1_fps": round(1000 / float(np.percentile(ft, 99)), 2),
    }
