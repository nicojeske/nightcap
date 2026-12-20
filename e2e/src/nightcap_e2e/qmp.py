"""A minimal client for QEMU's machine protocol (QMP) on a unix socket."""

from __future__ import annotations

import json
import socket
from pathlib import Path
from typing import Any, Self

import numpy as np


class QMPError(RuntimeError):
    pass


class QMP:
    def __init__(self, path: Path, timeout: float = 120.0):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(timeout)
        self.sock.connect(str(path))
        self.f = self.sock.makefile("rw")
        json.loads(self.f.readline())  # greeting
        self.call("qmp_capabilities")

    def call(self, cmd: str, args: dict | None = None) -> Any:
        self.f.write(json.dumps({"execute": cmd, **({"arguments": args} if args else {})}) + "\n")
        self.f.flush()
        while True:
            line = self.f.readline()
            if not line:
                raise QMPError(f"{cmd}: QEMU closed the monitor")
            r = json.loads(line)
            if "return" in r:
                return r["return"]
            if "error" in r:
                raise QMPError(f"{cmd}: {r['error'].get('desc', r['error'])}")
            # anything else is an asynchronous event

    def hmp(self, command: str) -> str:
        """A human monitor command (`savevm`, `info status`, ...). Errors come back as text."""
        return self.call("human-monitor-command", {"command-line": command})

    def key(self, key: str) -> None:
        self.call("send-key", {"keys": [{"type": "qcode", "data": key}]})

    def close(self) -> None:
        self.f.close()
        self.sock.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *exc) -> None:
        self.close()


def read_ppm(path: Path) -> np.ndarray:
    """A binary PPM (P6, maxval 255), as QEMU's screendump writes it, as an HxWx3 uint8 array."""
    data = path.read_bytes()
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos : pos + 1].isspace():
            pos += 1
        if data[pos : pos + 1] == b"#":
            pos = data.index(b"\n", pos) + 1
            continue
        end = pos
        while not data[end : end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    magic, w, h, maxval = fields[0], int(fields[1]), int(fields[2]), int(fields[3])
    if magic != b"P6" or maxval != 255:
        raise ValueError(f"{path}: not a P6 PPM with maxval 255")
    pixels = np.frombuffer(data, dtype=np.uint8, count=w * h * 3, offset=pos + 1)
    return pixels.reshape(h, w, 3)
