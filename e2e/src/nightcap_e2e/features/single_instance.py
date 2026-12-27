"""A second launch shows the settings window of the Nightcap that runs: still one main process, and the
Recording goes on, with the window open and after it is closed again."""

from __future__ import annotations

import subprocess
import time

from ..checks import Evidence, check, fail, ok, skip

# KWin closes the window as its close button would
CLOSE = 'for (const w of workspace.windowList()) if (w.normalWindow && w.caption === "Nightcap") w.closeWindow();\n'
KWIN = "dbus-send --session --print-reply --dest=org.kde.KWin"
RUN_SCRIPT = f"""
n=$({KWIN} /Scripting org.kde.kwin.Scripting.loadScript "string:$1" "string:nc-e2e-close" | awk '/int32/ {{print $2}}')
{KWIN} "/Scripting/Script$n" org.kde.kwin.Script.run
{KWIN} /Scripting org.kde.kwin.Scripting.unloadScript string:nc-e2e-close
"""


def _pids(s, pattern: str) -> list[str]:
    return s.run("pgrep", "-f", pattern, check=False, capture_output=True, text=True).stdout.split()


def _windows(s) -> int:
    """How many windows Nightcap shows: each has a web process of its own."""
    return len(_pids(s, "WebKitWebProcess"))


def _until(done, timeout: float = 20) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if done():
            return True
        time.sleep(0.2)
    return False


def second_launch(run):
    rec, s = run.recorder, run.session
    if run.platform != "linux" or rec.name != "nightcap":
        return
    seen = run.notes["second_launch"] = {"before": rec.status().get("recording")}
    seen["windows_before"] = _windows(s)
    try:
        seen["exit"] = s.run(rec.exe, check=False, capture_output=True, timeout=30).returncode
    except subprocess.TimeoutExpired:
        seen["exit"] = None
    seen["opened"] = _until(lambda: _windows(s) == 1)
    # the main process: Nightcap without arguments (the workers have some)
    seen["mains"] = len(_pids(s, f"^{rec.exe}$"))
    time.sleep(5)  # recording with the window open
    (s.home / "e2e/close.js").write_text(CLOSE)
    s.run("bash", "-c", RUN_SCRIPT, "close", f"{s.inside_home}/e2e/close.js", capture_output=True, check=False)
    seen["closed"] = _until(lambda: _windows(s) == 0)
    seen["after"] = rec.status().get("recording")


@check("shell.single_instance", platforms=("linux",), during=second_launch)
def single_instance(ev: Evidence):
    seen = ev.notes.get("second_launch")
    if seen is None:
        return skip("only Nightcap has a window")
    game = lambda r: r and r["appid"]  # noqa: E731
    good = (
        seen["exit"] == 0
        and seen["mains"] == 1
        and seen["windows_before"] == 0
        and seen["opened"]
        and seen["closed"]
        and game(seen["before"]) == game(seen["after"]) == ev.appid
    )
    summary = (
        f"second launch exit {seen['exit']}, {seen['mains']} main process(es), window opened {seen['opened']}, "
        f"closed {seen['closed']}, still recording {bool(seen['after'])}"
    )
    return (ok if good else fail)(summary, **seen)
