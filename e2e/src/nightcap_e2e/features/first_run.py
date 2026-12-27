"""The first-run checklist: screenshots of it with its items fine and with them left to do, a Done that nobody
pressed, and on Linux no portal dialog asked for by itself.

The harness can't read the window or press its buttons: the screenshots, in the run's `screenshots/`, are for a
person (they go into the ticket). Done and the items' words are the UI's unit tests'."""

from __future__ import annotations

import base64
import json
import time

from ..checks import Evidence, Result, check, fail, ok, skip, warn
from ..home import localconfig
from .achievement_markers import LOCALCONFIG, _write
from .single_instance import RUN_SCRIPT, _until, _windows

# The portal's methods that open, or lead up to, the desktop's shortcut dialog
ASKING = ("CreateSession", "BindShortcuts", "ConfigureShortcuts")
PORTAL_WATCH = "type='method_call',interface='org.freedesktop.portal.GlobalShortcuts'"
# Items below the warnings' cards are only in the picture with the whole screen for the window
MAXIMIZE = 'for (const w of workspace.windowList()) if (w.caption === "Nightcap") w.setMaximize(true, true);\n'
MAXIMIZE_WINDOWS = """
Add-Type -Name Win -Namespace Nc -MemberDefinition \
'[DllImport("user32.dll")] public static extern bool ShowWindow(System.IntPtr h, int how);'
Get-Process nightcap | Where-Object MainWindowHandle -ne 0 | ForEach-Object {
    [Nc.Win]::ShowWindow($_.MainWindowHandle, 3) | Out-Null
}
"""


def asked(monitor: str) -> list[str]:
    """The portal methods among `dbus-monitor`'s lines that lead to the shortcut dialog."""
    return [method for method in ASKING if f"member={method}" in monitor]


def todo_settings(settings: str) -> str:
    """Nightcap's settings with the checklist's items left to do: no Marker hotkey and no voice apps."""
    changed = json.loads(settings or "{}") | {"marker_hotkey": None, "marker_from_steam": False, "voice_apps": []}
    return json.dumps(changed)


# --- the run --------------------------------------------------------------------------------------


def _prepare(r) -> None:
    """Watches the portal from before Nightcap first starts."""
    if r.platform != "linux" or r.recorder.name != "nightcap":
        return
    file = open(r.dir / "logs/portal-monitor.log", "w")  # noqa: SIM115 - the monitor holds it
    r.notes["portal_monitor"] = r.session.popen("dbus-monitor", "--session", PORTAL_WATCH, stdout=file)
    file.close()


def _shoot(r, name: str) -> str | None:
    """Opens the window, takes the screen and returns the picture's name; None if there is none."""
    shots = r.dir / "screenshots"
    shots.mkdir(exist_ok=True)
    if r.platform == "windows":
        r.vm.console(f'"{r.recorder.exe}"', elevated=False, timeout=60)
        time.sleep(10)  # WebView2 takes a while the first time
        encoded = base64.b64encode(MAXIMIZE_WINDOWS.encode("utf-16-le")).decode()
        r.vm.console(f"powershell -NoProfile -EncodedCommand {encoded}", elevated=False, timeout=60)
        time.sleep(3)
        file = shots / f"windows-{name}.ppm"
        r.vm.screenshot(file)
        return file.name if file.exists() else None
    s = r.session
    s.run(r.recorder.exe, check=False, capture_output=True, timeout=30)
    if not _until(lambda: _windows(s) == 1):
        return None
    (s.home / "e2e/maximize.js").write_text(MAXIMIZE)
    time.sleep(3)
    s.run("bash", "-c", RUN_SCRIPT, "max", f"{s.inside_home}/e2e/maximize.js", capture_output=True, check=False)
    time.sleep(3)
    taken = s.home / f"e2e/{name}.png"
    s.run("spectacle", "-b", "-n", "-f", "-o", f"{s.inside_home}/e2e/{name}.png", check=False,
          capture_output=True, timeout=30)  # fmt: skip
    if not taken.exists():
        return None
    file = shots / f"linux-{name}.png"
    file.write_bytes(taken.read_bytes())
    return file.name


def _settings(r, text: str | None = None) -> str:
    """Nightcap's settings file: written if `text` is given, and what it held before."""
    if r.platform == "windows":
        from ..nightcap import GUEST_ROAMING
        from ..vm import write_files_script

        path = f"{GUEST_ROAMING}\\Nightcap\\settings.json"
        before = r.vm.ps(f"if (Test-Path '{path}') {{ Get-Content -Raw '{path}' }}").stdout
        if text is not None:
            r.vm.ps(write_files_script({path: text.encode()}))
        return before
    file = r.session.home / ".config/nightcap/settings.json"
    before = file.read_text() if file.exists() else ""
    if text is not None:
        file.write_text(text)
    return before


def _start(r, log: str, env: dict[str, str] | None = None) -> None:
    if r.platform == "windows":
        r.recorder.start(r.vm, env)
    else:
        r.recorder.start(r.session, r.dir / "logs" / log, env)
    r.recorder.wait_ready()


def _after(r) -> None:
    rec = r.recorder
    if rec.name != "nightcap":
        return
    seen = r.notes["first_run"] = {"shots": []}
    if r.platform == "linux":
        r.notes["portal_monitor"].terminate()
        seen["monitor"] = (r.dir / "logs/portal-monitor.log").read_text(errors="replace")

    # Steam recording off, Steam's key, a voice chat playing, NVENC there. The run's other checks switch Steam
    # recording off too, but maybe only after this one
    _write(r, {LOCALCONFIG: localconfig("0").encode()})
    _until(lambda: "steam-recording" not in [w["id"] for w in rec.status().get("warnings", [])])
    if r.platform == "linux":
        with open(r.dir / "logs/first-run-voice.log", "w") as log:
            voice = r.session.popen(r.companion, "--role", "voice", "--duration", "60", stderr=log)
    seen["shots"].append(_shoot(r, "fine"))
    if r.platform == "linux":
        voice.terminate()
    seen["settings"] = before = _settings(r)

    # and everything left to do
    rec.stop()
    env = None
    if r.platform == "linux":
        broken = r.session.home / "e2e/first-run-nvenc"
        broken.mkdir(exist_ok=True)
        (broken / "libnvidia-encode.so.1").write_bytes(b"")
        env = {"LD_LIBRARY_PATH": f"{r.session.inside_home}/e2e/first-run-nvenc"}
    _settings(r, todo_settings(before))
    _write(r, {LOCALCONFIG: localconfig("1").encode()})
    try:
        _start(r, "recorder-first-run.log", env)
        seen["warnings"] = [w["id"] for w in rec.status().get("warnings", [])]
        seen["shots"].append(_shoot(r, "todo"))
    finally:
        rec.stop()
        _settings(r, before or "{}")
        _write(r, {LOCALCONFIG: localconfig("0").encode()})
        _start(r, "recorder-after-first-run.log")


# --- the checks -----------------------------------------------------------------------------------


@check("first_run.checklist", prepare=_prepare, after=_after)
def checklist(ev: Evidence) -> Result:
    """The checklist is still to be done after a run nobody touched it in; its screenshots are taken."""
    seen = ev.notes.get("first_run")
    if seen is None:
        return skip("not Nightcap")
    d = {"shots": seen["shots"], "warnings": seen.get("warnings")}
    if json.loads(seen["settings"] or "{}").get("checklist_done"):
        return fail("the checklist is done with, and nobody pressed Done", **d)
    if "steam-recording" not in (seen.get("warnings") or []):
        return fail("with Steam recording on there is no warning, so its item would be ticked", **d)
    if None in seen["shots"]:
        return warn("a screenshot of the checklist is missing", **d)
    return ok(f"not done with; screenshots {', '.join(seen['shots'])}", **d)


@check("first_run.no_dialog", platforms=("linux",))
def no_dialog(ev: Evidence) -> Result:
    """Nightcap asks the desktop's portal for nothing before "Confirm with KDE"."""
    seen = ev.notes.get("first_run")
    if seen is None:
        return skip("not Nightcap")
    monitor = seen["monitor"]
    # dbus-monitor's own first lines: without them it watched nothing
    if "member=Name" not in monitor:
        return fail("the portal wasn't watched", monitor=monitor[:500])
    requests = asked(monitor)
    if requests:
        return fail(f"asked the portal for {', '.join(requests)} unasked", requests=requests)
    return ok("no shortcut session or dialog was asked for")
