"""Bring a game's window to the front on KWin, through a one-off KWin script over D-Bus.

A game launched from the command line comes without an activation token, so KWin's focus-stealing prevention
leaves it behind whatever window is active (an inactive fullscreen window sits in the normal layer). The
overhead run needs the game in front, as a player would have it, and the Wukong click needs it there too.
A KWin script may activate any window, so `activate(title)` loads one that un-minimizes and activates the
first normal window whose caption or class is `title`, else contains it (case ignored: a terminal named after the
game must not win over the game). Not by pid: a game in
pressure-vessel has a pid namespace of its own, and its window carries the inner pid.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile

SCRIPT = """
const title = %s.toLowerCase();
const names = (w) => [w.caption, w.resourceClass, w.resourceName].map((n) => String(n).toLowerCase());
const windows = workspace.windowList().filter((w) => w.normalWindow);
const w = windows.find((w) => names(w).includes(title)) || windows.find((w) => names(w).some((n) => n.includes(title)));
if (w) {
    w.minimized = false;
    workspace.activeWindow = w;
}
"""


def _call(*args: str, env: dict | None = None) -> str:
    return subprocess.run(["dbus-send", "--session", "--print-reply", "--dest=org.kde.KWin", *args],
                          capture_output=True, text=True, check=True, timeout=10, env=env).stdout  # fmt: skip


def activate(title: str, env: dict | None = None) -> None:
    """Activate (raise and focus) the first normal window named `title`, else like it. No error if there's none yet."""
    name = f"nightcap-activate-{os.getpid()}"
    with tempfile.NamedTemporaryFile("w", suffix=".js", delete=False) as f:
        f.write(SCRIPT % json.dumps(title))
    try:
        out = _call("/Scripting", "org.kde.kwin.Scripting.loadScript", f"string:{f.name}", f"string:{name}", env=env)
        m = re.search(r"int32 (-?\d+)", out)
        if not m or int(m.group(1)) < 0:
            raise RuntimeError(f"KWin didn't load the activation script: {out.strip()}")
        _call(f"/Scripting/Script{m.group(1)}", "org.kde.kwin.Script.run", env=env)
    finally:
        try:
            _call("/Scripting", "org.kde.kwin.Scripting.unloadScript", f"string:{name}", env=env)
        except subprocess.CalledProcessError:
            pass
        os.unlink(f.name)
