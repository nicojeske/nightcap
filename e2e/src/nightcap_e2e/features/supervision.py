"""A crash, a hang, sleep, logout or shutdown costs seconds of footage, not the evening (ADR 0003): a worker
that dies or hangs is replaced, a run is given up after three failures, the main process is restarted after a
crash (at most three times in ten minutes), and a Recording ends cleanly before sleep, logout and shutdown.

The scenarios run after the run's own Recording, under a Game of their own (`home.CRASH_GAME`), and end with
Nightcap running again for the checks after them. They are Nightcap's: with the stand-in as recorder they are
skipped. Sleep and shutdown are announced as the platform announces them: logind's signals from a fake logind on
the session's bus (`sandbox/fake-desktop`), and on Windows the messages Windows sends a top-level window.
"""

from __future__ import annotations

import json
import shutil
import time
import traceback
from dataclasses import replace

from ..checks import Evidence, Result, check, codecs, duration, fail, layout, ok, skip
from ..home import CRASH_GAME, E2E_DIR

APPID = CRASH_GAME.appid
# Footage a worker writes before something is done to it: a few chunks
RECORD_S = 8
GAME_S = 600
GAVE_UP = f"Recording {CRASH_GAME.name}: worker failed 3 times"
RESTARTED = "Nightcap restarted after a crash"
STOPPED = "Nightcap stopped after crashing"


def _until(what: str, done, timeout: float = 30, every: float = 0.2):
    """The first truthy `done()`."""
    deadline = time.monotonic() + timeout
    while True:
        if value := done():
            return value
        if time.monotonic() > deadline:
            raise TimeoutError(f"{what}: not within {timeout:.0f} s")
        time.sleep(every)


class Linux:
    def __init__(self, r):
        self.r, self.s, self.rec = r, r.session, r.recorder
        self.events = self.s.home / "e2e/desktop.jsonl"
        self.starts = 0

    # --- the fake logind and notification server ---------------------------------------------------

    @staticmethod
    def prepare(r) -> None:
        s = r.session
        shutil.copy2(E2E_DIR / "sandbox/fake-desktop", s.home / "e2e/fake-desktop")
        events = s.home / "e2e/desktop.jsonl"
        with open(r.dir / "logs/fake-desktop.log", "w") as log:
            s.popen("/usr/bin/python3", f"{s.inside_home}/e2e/fake-desktop", f"{s.inside_home}/e2e/desktop.jsonl",
                    stdout=log, stderr=log)  # fmt: skip
        _until("the fake desktop", lambda: events.exists() and '"ready"' in events.read_text())
        bus = s.run("bash", "-c", "echo $DBUS_SESSION_BUS_ADDRESS", capture_output=True, text=True).stdout.strip()
        # Nightcap finds logind on the system bus, which the session hasn't got
        r.recorder.env["DBUS_SYSTEM_BUS_ADDRESS"] = bus

    def noted(self, event: str) -> list[dict]:
        lines = self.events.read_text().splitlines()
        return [e for e in map(json.loads, lines) if e["event"] == event]

    def _announce(self, signal: str, start: bool) -> None:
        self.s.run("dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.login1",
                   "/org/freedesktop/login1", "de.nicojeske.nightcap.E2e.Announce", f"string:{signal}",
                   f"boolean:{str(start).lower()}", capture_output=True)  # fmt: skip

    def sleep(self) -> dict:
        released = len(self.noted("released"))
        self._announce("PrepareForSleep", True)
        _until("the inhibitor's release", lambda: len(self.noted("released")) > released, timeout=10)
        # released only once the Recording was written
        return {"finished_first": not self.unfinished() and not self.workers()}

    def wake(self) -> None:
        self._announce("PrepareForSleep", False)

    def shutdown(self) -> None:
        self._announce("PrepareForShutdown", True)

    def logout(self) -> None:
        """What a logout does: every process of the session is told to end."""
        self.s.run("pkill", "-TERM", "-f", f"{self.rec.process_pattern}( |$)", check=False)

    # --- processes -----------------------------------------------------------------------------------

    def _pids(self, args: str) -> list[int]:
        r = self.s.run("pgrep", "-f", f"{self.rec.process_pattern}{args}", check=False, capture_output=True, text=True)
        return [int(p) for p in r.stdout.split()]

    def workers(self) -> list[int]:
        return self._pids(" worker ")

    def mains(self) -> list[int]:
        return self._pids(" main( --restarted)?$")

    def processes(self) -> list[int]:
        return self._pids("( |$)")

    def kill(self, pid: int) -> None:
        self.s.run("kill", "-KILL", str(pid), check=False)

    def hang(self, pid: int) -> float:
        """Stops the process and waits for it to be gone; the seconds that took."""
        self.s.run("kill", "-STOP", str(pid))
        began = time.monotonic()
        _until("the stopped worker's end", lambda: pid not in self.workers(), timeout=40)
        return time.monotonic() - began

    # --- Nightcap and the Game -------------------------------------------------------------------

    def exit_code(self) -> int | None:
        """The supervisor's, once it has ended."""
        return self.rec.proc.poll()

    def start(self) -> None:
        self.rec.stop()
        self.starts += 1
        self.rec.start(self.s, self.r.dir / f"logs/recorder-supervision-{self.starts}.log")
        _until("Nightcap answering", self.rec.status)

    def launch(self):
        with open(self.r.dir / "logs/game-crash.log", "a") as log:
            return self.s.steam_launch(APPID, self.r.app, "--size", "1280x720", "--fps", "60", "--duration",
                                       str(GAME_S), "--no-audio", stderr=log)  # fmt: skip

    def end(self, game) -> None:
        # the launch's own marker: no other fakeapp has this argument
        self.s.run("pkill", "-KILL", "-f", f"fakeapp --size 1280x720 --fps 60 --duration {GAME_S}", check=False)
        game.wait(60)

    def unfinished(self) -> list[str]:
        root = self.rec.root()
        folders = root.glob(f"video/bg_{APPID}_*") if root else []
        return sorted(
            f.name for f in folders
            if not (f / "session.mpd").exists() or any(p.name.startswith(".") or p.name.endswith(".tmp")
                                                       for p in f.iterdir())
        )  # fmt: skip


class Windows:
    """The same, in the VM."""

    def __init__(self, r):
        self.r, self.vm, self.rec = r, r.vm, r.recorder

    @staticmethod
    def prepare(r) -> None:
        from ..vm import STEAM_DIR, ps_quote

        folder = f"{STEAM_DIR}\\steamapps\\common\\{CRASH_GAME.installdir}"
        r.vm.ps(f"Copy-Item {ps_quote(r.companion)} {ps_quote(folder + chr(92) + 'fakeapp.exe')}")

    def _message(self, *messages: tuple[int, int]) -> None:
        """Sends window messages to Nightcap's session window, from the desktop, and waits for each answer."""
        send = "".join(f"[void][W]::SendMessage($w, {m}, [IntPtr]{wp}, [IntPtr]::Zero);" for m, wp in messages)
        script = (
            "Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class W {"
            ' [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c,'
            ' string n); [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr w, int m,'
            " IntPtr a, IntPtr b); }';"
            "$w = [W]::FindWindow('NightcapSession', [NullString]::Value); if ($w -eq [IntPtr]::Zero) { throw 'no window' };"
            + send
        )
        import base64

        encoded = base64.b64encode(script.encode("utf-16-le")).decode()
        res = self.vm.console(f"powershell -NoProfile -EncodedCommand {encoded}", elevated=False, timeout=60)
        if res.rc:
            raise RuntimeError(f"sending to Nightcap failed: {res.output}")

    def sleep(self) -> dict:
        self._message((0x218, 0x4))  # WM_POWERBROADCAST, PBT_APMSUSPEND: answered once the Recording is written
        return {"finished_first": not self.unfinished() and not self.workers()}

    def wake(self) -> None:
        self._message((0x218, 0x12))  # PBT_APMRESUMEAUTOMATIC

    def shutdown(self) -> None:
        self._message((0x11, 0), (0x16, 1))  # WM_QUERYENDSESSION, WM_ENDSESSION

    logout = None  # Windows tells both the same way

    def _pids(self, pattern: str) -> list[int]:
        r = self.vm.ps(
            "Get-CimInstance Win32_Process -Filter \"Name='nightcap.exe'\" | "
            f"Where-Object {{ $_.CommandLine -match '{pattern}' }} | ForEach-Object {{ $_.ProcessId }}"
        )
        return [int(p) for p in r.stdout.split()]

    def workers(self) -> list[int]:
        return self._pids(r'nightcap\.exe"? worker ')

    def mains(self) -> list[int]:
        return self._pids(r'nightcap\.exe"? main( --restarted)?\s*$')

    def processes(self) -> list[int]:
        return self._pids(".")

    def kill(self, pid: int) -> None:
        self.vm.ps(f"Stop-Process -Id {pid} -Force", check=False)

    def hang(self, pid: int) -> float:
        r = self.vm.ps(
            "Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class N {"
            ' [DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr p); }\'\n'
            f"$p = Get-Process -Id {pid}; [void][N]::NtSuspendProcess($p.Handle)\n"
            "$sw = [Diagnostics.Stopwatch]::StartNew()\n"
            f"while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{\n"
            "  if ($sw.Elapsed.TotalSeconds -gt 40) { throw 'still there' }; Start-Sleep -Milliseconds 100 }\n"
            "$sw.Elapsed.TotalSeconds.ToString([Globalization.CultureInfo]::InvariantCulture)"
        )
        return float(r.stdout.strip())

    def exit_code(self) -> int | None:
        return self.rec.task.wait(1).rc if self.rec.task.done() else None

    def start(self) -> None:
        if not self.rec.task.done():
            self.rec.stop()
        self.rec.start(self.vm)
        _until("Nightcap answering", self.rec.status, timeout=60)

    def launch(self):
        from ..vm import STEAM_DIR

        exe = f"{STEAM_DIR}\\steamapps\\common\\{CRASH_GAME.installdir}\\fakeapp.exe"
        return self.vm.steam_launch(APPID, f'"{exe}" --size 1280x720 --fps 30 --duration {GAME_S}', elevated=False)

    def end(self, game) -> None:
        self.vm.ps(
            "Get-CimInstance Win32_Process -Filter \"Name='fakeapp.exe'\" | Where-Object "
            f"{{ $_.ExecutablePath -like '*{CRASH_GAME.installdir}*' }} | "
            "ForEach-Object { Stop-Process -Id $_.ProcessId -Force }"
        )
        game.wait(120)

    def unfinished(self) -> list[str]:
        root = self.rec.pointer()
        r = self.vm.ps(
            f"Get-ChildItem '{root}\\video' -Directory -Filter 'bg_{APPID}_*' | Where-Object {{\n"
            "  -not (Test-Path (Join-Path $_.FullName 'session.mpd')) -or\n"
            "  (Get-ChildItem $_.FullName -Force | Where-Object { $_.Name -like '.*' -or $_.Name -like '*.tmp' })\n"
            "} | ForEach-Object { $_.Name }"
        )
        return r.stdout.split()


DRIVERS = {"linux": Linux, "windows": Windows}


# --- the scenarios ------------------------------------------------------------------------------------


def _recording(d) -> bool:
    status = d.rec.status()
    return (status.get("recording") or {}).get("appid") == APPID


def _warnings(d) -> list[str]:
    return [w["title"] for w in d.rec.status().get("warnings", [])]


def _new_worker(d, old: list[int], timeout: float = 30) -> int:
    """A worker that isn't one of `old`, recording the Game."""

    def found():
        new = [p for p in d.workers() if p not in old]
        return new[0] if new and _recording(d) else None

    return _until("a new worker", found, timeout)


def _workers(d, game) -> dict:
    """One run of the Game: a worker killed, one hung, a sleep, and the third failure."""
    out: dict = {}
    first = _new_worker(d, [], timeout=60)
    time.sleep(RECORD_S)

    began = time.monotonic()
    d.kill(first)
    second = _new_worker(d, [first])
    out["killed"] = {"next_after_s": round(time.monotonic() - began, 1), "unfinished": d.unfinished()[:-1]}
    time.sleep(RECORD_S)

    took = d.hang(second)
    third = _new_worker(d, [first, second])
    out["hung"] = {"killed_after_s": round(took, 1)}
    time.sleep(RECORD_S)

    # what was there before (the Marker hotkey isn't set in e2e) isn't the sleep's doing
    before = _warnings(d)
    out["slept"] = d.sleep()
    time.sleep(4)
    out["slept"]["idle_while_asleep"] = not _recording(d) and not d.workers()
    out["slept"]["warnings"] = [w for w in _warnings(d) if w not in before]
    d.wake()
    fourth = _new_worker(d, [first, second, third])
    time.sleep(RECORD_S)

    d.kill(fourth)
    _until("the warning", lambda: GAVE_UP in _warnings(d), timeout=20)
    time.sleep(8)
    out["gave_up"] = {"workers": d.workers(), "recording": _recording(d), "warnings": _warnings(d),
                      "unfinished": d.unfinished()}  # fmt: skip
    return out


def _crashes(d, game) -> dict:
    """The main process killed four times."""
    out: dict = {}
    worker = _new_worker(d, [], timeout=60)
    out["warnings_at_next_run"] = _warnings(d)
    seen = [worker]
    for crash in range(1, 5):
        time.sleep(RECORD_S)
        main = d.mains()
        assert len(main) == 1, f"main processes: {main}"
        d.kill(main[0])
        if crash == 4:
            break
        _until("the old worker's end", lambda: seen[-1] not in d.workers(), timeout=10)
        seen.append(_new_worker(d, seen, timeout=60))
        if crash == 1:
            out["restarted"] = {"main": d.mains(), "warnings": _warnings(d), "unfinished": d.unfinished()[:-1],
                                "status": d.rec.status().get("recording")}  # fmt: skip
    code = _until("the supervisor's end", lambda: (c := d.exit_code()) is not None and (c,), timeout=60)[0]
    time.sleep(3)
    out["given_up"] = {"exit": code, "left": d.processes()}
    if isinstance(d, Linux):
        out["given_up"]["notified"] = [n["summary"] for n in d.noted("notify")]
    return out


def _clean_end(d, how, name: str) -> dict:
    """Nightcap told to end by `how`, while it records."""
    _new_worker(d, [], timeout=60)
    time.sleep(RECORD_S)
    how()
    code = _until(f"Nightcap's end at {name}", lambda: (c := d.exit_code()) is not None and (c,), timeout=60)[0]
    time.sleep(3)
    return {"exit": code, "left": d.processes(), "unfinished": d.unfinished()}


def _scenarios(r) -> None:
    if r.recorder.name != "nightcap":
        return
    d = r.notes["supervision_driver"]
    seen = r.notes["supervision"] = {}
    # a fresh Nightcap: its own restart budget, and none of the warnings of the checks before
    steps = []

    def run(key: str, step) -> None:
        game = None
        try:
            d.start()
            game = d.launch()
            seen[key] = step(game)
        except Exception as e:  # noqa: BLE001 - a scenario that breaks down fails its checks, not the run
            (r.dir / f"supervision-{key}.txt").write_text(traceback.format_exc())
            seen[key] = {"error": f"{type(e).__name__}: {e}"}
        finally:
            if game is not None:
                try:
                    d.end(game)
                except Exception as e:  # noqa: BLE001
                    steps.append(f"{key}: the Game didn't end: {e}")

    def ends(game) -> dict:
        out = {"shutdown": _clean_end(d, d.shutdown, "shutdown")}
        if d.logout is not None:
            d.start()
            out["logout"] = _clean_end(d, d.logout, "logout")
        return out

    run("workers", lambda game: _workers(d, game))
    run("crashes", lambda game: _crashes(d, game))
    run("ends", ends)
    seen["problems"] = steps
    try:
        d.start()  # for the checks after these; its start repairs what the crashes left
        seen["left_unfinished"] = d.unfinished()
    except Exception as e:  # noqa: BLE001
        seen["problems"].append(f"Nightcap didn't come back: {e}")


def _prepare(r) -> None:
    if r.recorder.name != "nightcap":
        return
    driver = DRIVERS[r.platform]
    driver.prepare(r)
    r.notes["supervision_driver"] = driver(r)


def _seen(ev: Evidence, scenario: str):
    seen = ev.notes.get("supervision")
    if seen is None:
        return None, skip("only Nightcap supervises")
    part = seen.get(scenario, {"error": "not run"})
    if "error" in part:
        return None, fail(part["error"])
    return part, None


def _verdict(problems: list[str], summary: str, **details) -> Result:
    return fail("; ".join(problems), **details) if problems else ok(summary, **details)


@check("supervision.worker_killed", prepare=_prepare, after=_scenarios)
def worker_killed(ev: Evidence) -> Result:
    part, out = _seen(ev, "workers")
    if out:
        return out
    seen = part["killed"]
    problems = [f"left unfinished: {seen['unfinished']}"] if seen["unfinished"] else []
    # the VM answers each question only after seconds
    limit = 10 if ev.platform == "linux" else 30
    if seen["next_after_s"] > limit:
        problems.append(f"the next worker recorded only after {seen['next_after_s']} s")
    return _verdict(problems, f"a new worker recorded {seen['next_after_s']} s after the kill", **seen)


@check("supervision.worker_hung", after=_scenarios)
def worker_hung(ev: Evidence) -> Result:
    part, out = _seen(ev, "workers")
    if out:
        return out
    seen = part["hung"]
    took = seen["killed_after_s"]
    # 10 s without a chunk, of which up to 3 s had passed when it stopped
    problems = [] if 6 <= took <= 16 else [f"killed after {took} s, want about 10"]
    return _verdict(problems, f"killed {took} s after it stopped, and replaced", **seen)


@check("supervision.sleep", after=_scenarios)
def sleep(ev: Evidence) -> Result:
    part, out = _seen(ev, "workers")
    if out:
        return out
    seen = part["slept"]
    problems = []
    if not seen["finished_first"]:
        problems.append("the PC could sleep before the Recording was written")
    if not seen["idle_while_asleep"]:
        problems.append("recording while asleep")
    if seen["warnings"]:
        problems.append(f"shown: {seen['warnings']}")
    return _verdict(problems, "the Recording ended before the sleep, and a new one started on wake", **seen)


@check("supervision.gave_up", after=_scenarios)
def gave_up(ev: Evidence) -> Result:
    part, out = _seen(ev, "workers")
    if out:
        return out
    seen = part["gave_up"]
    problems = []
    if seen["workers"] or seen["recording"]:
        problems.append("tried again after the third failure")
    if seen["unfinished"]:
        problems.append(f"left unfinished: {seen['unfinished']}")
    return _verdict(problems, f"given up after three failures, warned {GAVE_UP!r}", **seen)


@check("supervision.restarted", after=_scenarios)
def restarted(ev: Evidence) -> Result:
    part, out = _seen(ev, "crashes")
    if out:
        return out
    seen = part.get("restarted") or {}
    problems = []
    if len(seen.get("main", [])) != 1:
        problems.append(f"main processes after the crash: {seen.get('main')}")
    if RESTARTED not in seen.get("warnings", []):
        problems.append(f"no warning {RESTARTED!r}: {seen.get('warnings')}")
    if seen.get("unfinished"):
        problems.append(f"not repaired: {seen['unfinished']}")
    if GAVE_UP in part["warnings_at_next_run"]:
        problems.append("the given-up warning outlived Nightcap")
    return _verdict(problems, "restarted, repaired the Recording, recorded the Game again, and said so", **seen)


@check("supervision.crash_loop", after=_scenarios)
def crash_loop(ev: Evidence) -> Result:
    part, out = _seen(ev, "crashes")
    if out:
        return out
    seen = part["given_up"]
    problems = []
    if seen["left"]:
        problems.append(f"still running: {seen['left']}")
    if seen["exit"] == 0:
        problems.append("the supervisor ended as if all were well")
    if "notified" in seen and seen["notified"].count(STOPPED) != 1:
        problems.append(f"notifications: {seen['notified']}")
    return _verdict(problems, "the fourth crash in ten minutes ended Nightcap, with its notification", **seen)


@check("supervision.clean_end", after=_scenarios)
def clean_end(ev: Evidence) -> Result:
    """Logout and shutdown finish the Recording, and Nightcap isn't started again."""
    part, out = _seen(ev, "ends")
    if out:
        return out
    problems = []
    for name, seen in part.items():
        if seen["exit"] != 0:
            problems.append(f"{name}: exit {seen['exit']}")
        if seen["left"]:
            problems.append(f"{name}: still running {seen['left']}")
        if seen["unfinished"]:
            problems.append(f"{name}: left unfinished {seen['unfinished']}")
    return _verdict(problems, f"{' and '.join(part)}: the Recording finished, no restart", **part)


@check("supervision.recordings", after=_scenarios)
def recordings(ev: Evidence) -> Result:
    """Every Recording these cases left behind passes the checks on a Recording."""
    if ev.notes.get("supervision") is None:
        return skip("only Nightcap supervises")
    mine = [r for r in ev.all_recordings if r.appid == APPID]
    problems, found = [], {}
    for r in mine:
        one = replace(ev, appid=APPID, frame_log=None, dir=ev.dir / "supervision" / r.path.name)
        one.__dict__["recording"] = r
        results = {j.__name__: j(one) for j in (layout, codecs, duration)}
        problems += [f"{r.path.name} {n}: {x.summary}" for n, x in results.items() if x.status == "fail"]
        found[r.path.name] = results["duration"].summary
    # the four of the worker scenario, the four before a crash, and the two ended
    want = 9 + (ev.platform == "linux")
    if len(mine) < want:
        problems.append(f"{len(mine)} Recordings, want {want}")
    if ev.notes["supervision"].get("left_unfinished"):
        problems.append(f"left unfinished: {ev.notes['supervision']['left_unfinished']}")
    problems += ev.notes["supervision"].get("problems", [])
    return _verdict(problems, f"{len(mine)} Recordings, each whole", recordings=found)
