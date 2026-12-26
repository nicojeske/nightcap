"""A virtual mouse and keyboard through /dev/uinput, to click a benchmark's Start button on the real desktop.

No input tool to install (the owner chose this over ydotool): the user can write /dev/uinput (an ACL on
CachyOS). The mouse is an absolute pointer, like QEMU's tablet, so a click lands where it's aimed without
pointer acceleration in the way. KWin maps its 0..32767 range onto the whole desktop: the bounding box of all
outputs (`desktop()` reads it from kscreen-doctor). The devices exist only while the `with` block runs.
"""

from __future__ import annotations

import fcntl
import os
import re
import struct
import subprocess
import time
from typing import Self

EV_SYN, EV_KEY, EV_ABS = 0x00, 0x01, 0x03
SYN_REPORT = 0
ABS_X, ABS_Y = 0x00, 0x01
BTN_LEFT, BTN_RIGHT, BTN_MIDDLE = 0x110, 0x111, 0x112
KEYS = {"esc": 1, "enter": 28, "space": 57, "tab": 15, "up": 103, "down": 108, "left": 105, "right": 106,
        "shift_l": 42, "f2": 60}  # fmt: skip
ABS_MAX = 32767

UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_ABSBIT = 0x40045564, 0x40045565, 0x40045567
UI_DEV_CREATE, UI_DEV_DESTROY = 0x5501, 0x5502
UI_DEV_SETUP = 0x405C5503  # struct uinput_setup: input_id (4 x u16), name[80], ff_effects_max (u32)
UI_ABS_SETUP = 0x401C5504  # struct uinput_abs_setup: u16 code, input_absinfo (6 x s32)
BUS_VIRTUAL = 0x06


def desktop() -> tuple[int, int, int, int]:
    """(x, y, width, height) of the whole desktop: the bounding box of the enabled outputs."""
    out = subprocess.run(["kscreen-doctor", "-o"], capture_output=True, text=True, check=True).stdout
    out = re.sub(r"\x1b\[[0-9;]*m", "", out)
    boxes = [tuple(map(int, m)) for m in re.findall(r"Geometry: (-?\d+),(-?\d+) (\d+)x(\d+)", out)]
    if not boxes:
        raise RuntimeError("kscreen-doctor shows no output geometry")
    x0, y0 = min(b[0] for b in boxes), min(b[1] for b in boxes)
    x1, y1 = max(b[0] + b[2] for b in boxes), max(b[1] + b[3] for b in boxes)
    return x0, y0, x1 - x0, y1 - y0


def to_abs(x: float, y: float, box: tuple[int, int, int, int]) -> tuple[int, int]:
    bx, by, bw, bh = box
    return round((x - bx) * ABS_MAX / (bw - 1)), round((y - by) * ABS_MAX / (bh - 1))


class _Device:
    def __init__(self, name: str, keys: list[int], absolute: bool):
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_KEY)
        for k in keys:
            fcntl.ioctl(self.fd, UI_SET_KEYBIT, k)
        if absolute:
            fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_ABS)
            for axis in (ABS_X, ABS_Y):
                fcntl.ioctl(self.fd, UI_SET_ABSBIT, axis)
                fcntl.ioctl(self.fd, UI_ABS_SETUP, struct.pack("HHiiiiii", axis, 0, 0, 0, ABS_MAX, 0, 0, 0))
        fcntl.ioctl(self.fd, UI_DEV_SETUP, struct.pack("HHHH80sI", BUS_VIRTUAL, 0x4E43, 0x0001, 1,
                                                        name.encode(), 0))  # fmt: skip
        fcntl.ioctl(self.fd, UI_DEV_CREATE)

    def emit(self, type_: int, code: int, value: int) -> None:
        os.write(self.fd, struct.pack("qqHHi", 0, 0, type_, code, value))

    def sync(self) -> None:
        self.emit(EV_SYN, SYN_REPORT, 0)

    def close(self) -> None:
        try:
            fcntl.ioctl(self.fd, UI_DEV_DESTROY)
        finally:
            os.close(self.fd)


class Input:
    """`with Input() as i: i.click(x, y); i.key("enter")`: x and y in desktop pixels (KWin's logical layout)."""

    def __enter__(self) -> Self:
        self.box = desktop()
        self.mouse = _Device("nightcap-e2e mouse", [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE], absolute=True)
        self.keyboard = _Device("nightcap-e2e keyboard", list(KEYS.values()), absolute=False)
        time.sleep(1.0)  # the compositor has to pick the new devices up
        return self

    def __exit__(self, *exc) -> None:
        self.mouse.close()
        self.keyboard.close()

    def move(self, x: float, y: float) -> None:
        ax, ay = to_abs(x, y, self.box)
        self.mouse.emit(EV_ABS, ABS_X, ax)
        self.mouse.emit(EV_ABS, ABS_Y, ay)
        self.mouse.sync()

    def click(self, x: float, y: float, button: int = BTN_LEFT) -> None:
        # a game may only see a click after the pointer moved onto its window: move, nudge, settle, click
        self.move(x - 2, y)
        time.sleep(0.1)
        self.move(x, y)
        time.sleep(0.3)
        for v in (1, 0):
            self.mouse.emit(EV_KEY, button, v)
            self.mouse.sync()
            time.sleep(0.08)

    def key(self, name: str) -> None:
        self.chord(name)

    def chord(self, *names: str) -> None:
        """Press the keys in order, hold them together, let go in reverse (`chord("shift_l", "f2")`)."""
        for name in names:
            self.keyboard.emit(EV_KEY, KEYS[name], 1)
            self.keyboard.sync()
            time.sleep(0.05)
        time.sleep(0.1)
        for name in reversed(names):
            self.keyboard.emit(EV_KEY, KEYS[name], 0)
            self.keyboard.sync()
            time.sleep(0.05)
