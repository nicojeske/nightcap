"""Markers: the Marker hotkey (`nightcap marker`, and on Windows the key Nightcap took over from Steam) and
achievement Markers from faked stats files, in the Recording's timeline; and Nightcap's own sound on no Track.

The fake Steam gets the user's `MarkerKey`, an achievement schema and a stats file. During the run the check
presses the Marker and unlocks an achievement, plus one from before the Recording. Two minutes after the Game
exited it presses again (ignored) and writes an unlock that happened during the Recording.

This module's name sorts first on purpose: its `after` hook has to run before the ones that restart Nightcap
(`layer`), which would forget the Recording that can still get a Marker."""

from __future__ import annotations

import json
import os
import struct
import time
from datetime import UTC, datetime, timedelta

import numpy as np

from .. import fakeapp
from ..checks import Evidence, Result, check, fail, needs_recording, ok, skip
from ..home import FAKE_GAME, STEAM
from ..recording import STREAMS

PRESS_AFTER_S = 8  # into the Game's run
LATE_S = 120
ACCOUNT = "1000"
APPID = FAKE_GAME.appid
MARKER_KEY = "KEY_PAD_MINUS"
NAMES = {0: ("ACH_EARLIER", "Long Ago"), 1: ("ACH_DURING", "Seen at Once"), 2: ("ACH_LATE", "Seen Late")}
# The tones of Nightcap's sound for a Marker (crates/app/src/feedback.rs)
BEEP_HZ = (1200, 1800)
BEEP_LEVEL = 0.08
BEEP_MS = 30


# --- Steam's files --------------------------------------------------------------------------------


def _text(key: str, value: str) -> bytes:
    return b"\x01" + key.encode() + b"\0" + value.encode() + b"\0"


def _tree(key: str, *entries: bytes) -> bytes:
    return b"\x00" + key.encode() + b"\0" + b"".join(entries) + b"\x08"


def schema() -> bytes:
    bits = [
        _tree(str(bit), _text("name", name), _tree("display", _tree("name", _text("english", title))))
        for bit, (name, title) in NAMES.items()
    ]
    return _tree(str(APPID), _tree("stats", _tree("1", _tree("bits", *bits)))) + b"\x08"


def stats(unlocked: dict[int, int]) -> bytes:
    """A `UserGameStats` file with `{bit: unix seconds}` unlocked."""
    times = [b"\x02" + str(bit).encode() + b"\0" + struct.pack("<I", at) for bit, at in unlocked.items()]
    return _tree("cache", _tree("1", _tree("AchievementTimes", *times))) + b"\x08"


def localconfig() -> bytes:
    recording = f'\t"GameRecording"\n\t{{\n\t\t"MarkerKey"\t\t"{MARKER_KEY}"\n\t}}\n'
    return f'"UserLocalConfigStore"\n{{\n{recording}}}\n'.encode()


STATS = f"appcache/stats/UserGameStats_{ACCOUNT}_{APPID}.bin"
SCHEMA = f"appcache/stats/UserGameStatsSchema_{APPID}.bin"
LOCALCONFIG = f"userdata/{ACCOUNT}/config/localconfig.vdf"


def _write(run, files: dict[str, bytes]) -> None:
    """Puts `{path under Steam's folder: content}` there, each through a rename as Steam does."""
    if run.platform == "windows":
        from ..vm import STEAM_DIR, write_files_script

        run.vm.ps(write_files_script({f"{STEAM_DIR}\\{p.replace('/', chr(92))}": d for p, d in files.items()}))
        return
    for path, data in files.items():
        file = run.session.home / STEAM / path
        file.parent.mkdir(parents=True, exist_ok=True)
        tmp = file.with_name(file.name + ".tmp")
        tmp.write_bytes(data)
        os.replace(tmp, file)


# --- the run --------------------------------------------------------------------------------------


def _prepare(r) -> None:
    if r.recorder.name != "nightcap":
        return
    earlier = int(time.time()) - 3600
    _write(r, {LOCALCONFIG: localconfig(), SCHEMA: schema(), STATS: stats({0: earlier})})


def _marker(r) -> tuple[datetime, datetime]:
    """Runs `nightcap marker`; returns the recorder's clock just before and just after."""
    if r.platform == "windows":
        now = "[DateTime]::UtcNow.ToString('o')"
        # piped: PowerShell doesn't wait for a windows-subsystem exe by itself
        out = r.vm.ps(f"{now}; & '{r.recorder.exe}' marker | Out-Null; {now}").stdout.split()
        return datetime.fromisoformat(out[0]), datetime.fromisoformat(out[1])
    before = datetime.now(UTC)
    r.session.run(r.recorder.exe, "marker")
    return before, datetime.now(UTC)


def _press_key(r) -> None:
    """The keypad's minus on the VM's keyboard, as the user presses it."""
    with r.vm.qmp() as q:
        q.call("send-key", {"keys": [{"type": "qcode", "data": "kp_subtract"}]})


def _setup_seen(r) -> dict:
    """What Nightcap made of Steam's MarkerKey: its setting and its warnings."""
    if r.platform == "windows":
        from ..nightcap import GUEST_ROAMING

        text = r.vm.ps(f"Get-Content -Raw '{GUEST_ROAMING}\\Nightcap\\settings.json'", check=False).stdout
    else:
        file = r.session.home / ".config/nightcap/settings.json"
        text = file.read_text() if file.exists() else ""
    settings = json.loads(text) if text.strip() else {}
    return {"settings": settings, "warnings": {w["id"]: w for w in r.recorder.status().get("warnings", [])}}


def _during(r) -> None:
    if r.recorder.name != "nightcap":
        return
    time.sleep(PRESS_AFTER_S)
    r.notes["marker_setup"] = _setup_seen(r)
    r.notes["marker_call"] = _marker(r)
    if r.platform == "windows":
        time.sleep(2)
        r.notes["marker_key"] = datetime.now(UTC)
        _press_key(r)
    time.sleep(2)
    unlocked = int(time.time())
    r.notes["unlocked"] = unlocked
    _write(r, {STATS: stats({0: unlocked - 3600, 1: unlocked})})


def _timelines(r) -> dict[str, str]:
    if r.platform == "windows":
        script = (
            f"$d = '{r.recorder.pointer()}\\timelines'; if (Test-Path $d) "
            "{ Get-ChildItem $d | ForEach-Object { $_.Name + '=' + (Get-Content -Raw $_.FullName).Trim() } }"
        )
        return dict(line.split("=", 1) for line in r.vm.ps(script).stdout.splitlines() if "=" in line)
    root = r.recorder.root()
    return {f.name: f.read_text().strip() for f in (root / "timelines").glob("*")} if root else {}


def _after(r) -> None:
    if r.recorder.name != "nightcap" or "unlocked" not in r.notes:
        return
    time.sleep(LATE_S)
    if r.recorder.status().get("recording") is None:
        before = _timelines(r)
        _marker(r)
        time.sleep(1)
        r.notes["idle_press"] = (before, _timelines(r))
    unlocked = r.notes["unlocked"]
    # happened in the Recording, but Steam's file says so only now
    _write(r, {STATS: stats({0: unlocked - 3600, 1: unlocked, 2: unlocked + 1})})
    time.sleep(3)


# --- the checks -----------------------------------------------------------------------------------


def _timeline(ev: Evidence) -> dict | None:
    name = ev.recording.path.name.removeprefix("bg_").replace("_", "", 1)
    file = ev.root / "timelines" / f"timeline_{name}.json"
    return json.loads(file.read_text()) if file.exists() else None


def _start(ev: Evidence) -> datetime:
    return datetime.fromisoformat(ev.recording.info["start"])


def _ms(ev: Evidence, at: datetime) -> float:
    return (at - _start(ev)) / timedelta(milliseconds=1)


@check("markers.setup", prepare=_prepare, during=_during, after=_after)
def setup(ev: Evidence) -> Result:
    """Steam's MarkerKey became Nightcap's setting; where the key can be bound at once, without a warning."""
    seen = ev.notes.get("marker_setup")
    if seen is None:
        return skip("not Nightcap")
    hotkey = seen["settings"].get("marker_hotkey")
    warning = seen["warnings"].get("marker-hotkey")
    d = {"marker_hotkey": hotkey, "warning": warning and warning["body"]}
    if hotkey != "PAD_MINUS":
        return fail(f"the Marker hotkey setting is {hotkey!r}, Steam's is {MARKER_KEY}", **d)
    # Windows binds it at once; a portal waits for the user, a desktop without one binds it itself
    if ev.platform == "windows" and warning:
        return fail("warned that the hotkey isn't set", **d)
    if warning and not warning.get("quiet"):
        return fail("the warning would turn the tray icon amber", **d)
    return ok(f"took {MARKER_KEY}" + (", waiting to be confirmed" if warning else ""), **d)


@check("markers.hotkey")
@needs_recording
def hotkey(ev: Evidence) -> Result:
    """`nightcap marker` (and on Windows the key itself) marks the Recording at the press."""
    if ev.notes.get("soak"):
        return skip("a soak trims the footage the Markers were set in")
    if "marker_call" not in ev.notes:
        return skip("no Marker was set")
    timeline = _timeline(ev)
    if timeline is None:
        return fail(f"no timeline file named after {ev.recording.path.name}")
    times = [int(e["time"]) for e in timeline["entries"] if e["type"] == "usermarker"]
    before, after = (_ms(ev, t) for t in ev.notes["marker_call"])
    want = 2 if "marker_key" in ev.notes else 1
    d = {"usermarkers_ms": times, "call_ms": [round(before), round(after)]}
    if len(times) != want:
        return fail(f"{len(times)} usermarker entries, want {want}", **d)
    if not before - 100 <= times[0] <= after + 100:
        return fail(f"the Marker is at {times[0]} ms, the call was at {before:.0f}..{after:.0f}", **d)
    if want == 2:
        key = _ms(ev, ev.notes["marker_key"])
        d["key_ms"] = round(key)
        if abs(times[1] - key) > 2000:
            return fail(f"the key's Marker is at {times[1]} ms, it was pressed at {key:.0f}", **d)
    if int(timeline["endtime"]) < max(int(e["time"]) for e in timeline["entries"]):
        return fail("endtime is before a Marker", **d)
    if timeline["starttime"] != "0" or int(timeline["daterecorded"]) != int(_start(ev).timestamp()):
        return fail("daterecorded or starttime don't match the Recording", **d)
    return ok(f"usermarker at {times[0]} ms (called at {before:.0f}..{after:.0f})", **d)


@check("markers.idle")
def idle(ev: Evidence) -> Result:
    """With no Recording a press changes nothing."""
    if "idle_press" not in ev.notes:
        return skip("no press while idle")
    before, after = ev.notes["idle_press"]
    if before != after:
        return fail("the timelines changed", before=before, after=after)
    return ok("ignored: no timeline file changed")


@check("markers.achievements")
@needs_recording
def achievements(ev: Evidence) -> Result:
    """The unlock during the run and the one Steam reports two minutes after the Game exited are Markers at
    their unlock times; the one from before the Recording isn't."""
    if ev.notes.get("soak"):
        return skip("a soak trims the footage the Markers were set in")
    if "unlocked" not in ev.notes:
        return skip("no achievement was unlocked")
    timeline = _timeline(ev) or {"entries": []}
    got = sorted(
        (int(e["time"]), e.get("achievement_name"), e.get("title"))
        for e in timeline["entries"]
        if e["type"] == "achievement"
    )
    start_ms = round(_start(ev).timestamp() * 1000)
    unlocked = ev.notes["unlocked"]
    want = [(max(at * 1000 - start_ms, 0), *NAMES[bit]) for bit, at in ((1, unlocked), (2, unlocked + 1))]
    d = {"achievements": got, "want": want}
    return ok("both, at their unlock times", **d) if got == want else fail("the achievement Markers differ", **d)


@check("markers.silent")
@needs_recording
def silent(ev: Evidence) -> Result:
    """The sound of a Marker, played during the Recording, is on no Track, the Mix included."""
    if "marker_call" not in ev.notes:
        return skip("no Marker was set")
    loudest = {}
    for k in range(1, 6):
        x = fakeapp.read_audio(ev.stream(k))
        for hz in BEEP_HZ:
            on = fakeapp.envelope(x, 48000, hz) > BEEP_LEVEL
            # the longest stretch, in ms, the tone was there
            edges = np.flatnonzero(np.diff(np.concatenate([[0], on.astype(np.int8), [0]])))
            longest = int((edges[1::2] - edges[::2]).max(initial=0))
            loudest[STREAMS[k]] = max(longest, loudest.get(STREAMS[k], 0))
    heard = {track: ms for track, ms in loudest.items() if ms >= BEEP_MS}
    if heard:
        return fail(f"Nightcap's sound is on {', '.join(heard)}", longest_ms=loudest)
    return ok("on no Track", longest_ms=loudest)
