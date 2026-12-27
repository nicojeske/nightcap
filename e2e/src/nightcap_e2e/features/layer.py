"""The Vulkan layer Nightcap installs itself (Linux): a 32-bit Game is recorded like a 64-bit one; a Game
that holds a layer of an older protocol gives the warning "Restart <Game> to record it" and no Recording; and
replacing the layer while that Game runs (Nightcap restarting, as after an update) doesn't hurt it.

Both happen after the run's own Recording, with Nightcap still running. They are Nightcap's: with the
stand-in as recorder they are skipped.
"""

from __future__ import annotations

import shutil
import subprocess
import time
import traceback
from dataclasses import replace
from datetime import UTC, datetime

from .. import checks, fakeapp, nightcap
from ..checks import CHECKS, Evidence, Result, check, fail, ok, skip
from ..home import FAKE_GAME, FAKE_GAME32, STEAM

GAME_S = 20
OLD_GAME_S = 30
WARNING = f"Restart {FAKE_GAME.name} to record it"
SIZE = ("--size", "2560x1440", "--fps", "240")


def _scenario(r, key: str, run) -> None:
    """Runs `run(r)` into r.notes[key]; a scenario that breaks down fails its checks, not the whole run."""
    if r.recorder.name != "nightcap":
        return
    try:
        r.notes[key] = run(r)
    except Exception as e:  # noqa: BLE001
        (r.dir / f"{key}.txt").write_text(traceback.format_exc())
        r.notes[key] = {"error": f"{type(e).__name__}: {e}"}


def _recordings(r) -> list[str]:
    root = r.recorder.root()
    return sorted(p.name for p in root.glob("video/bg_*")) if root else []


def _install_game(r, game, exe) -> str:
    """Puts `exe` into the game's folder; returns its path inside."""
    path = f"{STEAM}/steamapps/common/{game.installdir}/fakeapp"
    shutil.copy2(exe, r.session.home / path)
    return f"{r.session.inside_home}/{path}"


# --- 32-bit -------------------------------------------------------------------------------------------


def _record_32bit(r) -> dict:
    exe = fakeapp.build(fakeapp.LINUX32, audio=False)
    app = _install_game(r, FAKE_GAME32, exe)
    s = r.session
    out = r.dir / "game32"
    out.mkdir()
    before = len(_recordings(r))
    launched = datetime.now(UTC)
    with open(r.dir / "logs/game32.log", "w") as log:
        game = s.steam_launch(
            FAKE_GAME32.appid, app, *SIZE, "--duration", str(GAME_S), "--no-audio",
            "--frame-log", f"{s.inside_home}/e2e/frames32.csv", runtime=True, stderr=log,
        )  # fmt: skip
        r.recorder.wait_recording(30)
        rc = game.wait(GAME_S + 120)
    exited = datetime.now(UTC)
    r.recorder.wait_finished(before + 1, timeout=180)
    shutil.copy2(s.home / "e2e/frames32.csv", out / "frames.csv")
    return {"rc": rc, "launched": launched, "exited": exited}


def _after_32bit(r) -> None:
    _scenario(r, "game32", _record_32bit)


def _evidence_32bit(ev: Evidence) -> Evidence:
    seen = ev.notes["game32"]
    if "evidence" not in seen:
        seen["evidence"] = replace(
            ev, dir=ev.dir / "game32", appid=FAKE_GAME32.appid, launched=seen["launched"],
            exited=seen["exited"], frame_log=ev.dir / "game32/frames.csv",
        )  # fmt: skip
    return seen["evidence"]


def _judge_32bit(original) -> None:
    """The 32-bit Game's Recording passes the same check as the 64-bit one's."""

    @check(f"game32.{original.name}", platforms=("linux",), after=_after_32bit)
    def judge(ev: Evidence) -> Result:
        seen = ev.notes.get("game32")
        if seen is None:
            return skip("only Nightcap is tried with a 32-bit Game")
        if "error" in seen:
            return fail(seen["error"])
        if seen["rc"] != 0:
            return fail(f"the 32-bit Game exited with {seen['rc']}")
        return original.judge(_evidence_32bit(ev))


for _original in [c for c in CHECKS if c.judge.__module__ == checks.__name__]:
    if _original.name.startswith(("recording.", "video.")):
        _judge_32bit(_original)


# --- an older layer, and replacing it under a running Game ------------------------------------------------


def _warned(r, timeout: float = 20) -> list[str]:
    """Waits for the warning about the old layer; returns the last warnings and fails on a Recording."""
    deadline = time.monotonic() + timeout
    warnings: list[str] = []
    while time.monotonic() < deadline:
        status = r.recorder.status()
        warnings = [w["title"] for w in status["warnings"]] if "warnings" in status else warnings
        if status.get("recording"):
            raise AssertionError(f"Nightcap records a Game that holds an older layer: {status['recording']}")
        if WARNING in warnings:
            return warnings
        time.sleep(0.2)
    return warnings


def _old_layer(r) -> dict:
    s, rec = r.session, r.recorder
    installed = s.home / nightcap.LAYER / "64" / nightcap.LIBRARY
    current = (s.home / nightcap.INSTALL / rec.bundled_layer / "64" / nightcap.LIBRARY).read_bytes()
    app = f"{s.inside_home}/{STEAM}/steamapps/common/{FAKE_GAME.installdir}/fakeapp"
    # as an install does it: by rename
    tmp = installed.with_suffix(".old")
    shutil.copy2(s.home / nightcap.OLD_LAYER, tmp)
    tmp.rename(installed)
    before = _recordings(r)
    with open(r.dir / "logs/game-old-layer.log", "w") as log:
        game = s.steam_launch(
            FAKE_GAME.appid, app, *SIZE, "--duration", str(OLD_GAME_S), "--no-audio",
            runtime=True, stdout=subprocess.DEVNULL, stderr=log,
        )  # fmt: skip
        seen = {"warned": _warned(r)}
        # Nightcap starts again, and so replaces the layer the running Game has loaded
        rec.stop()
        rec.start(s, r.dir / "logs/recorder-restart.log")
        rec.wait_ready()
        seen["reinstalled"] = installed.read_bytes() == current
        seen["alive_after"] = game.poll() is None
        seen["warned_again"] = _warned(r)
        time.sleep(3)
        seen["recording"] = rec.status().get("recording")
        seen["rc"] = game.wait(OLD_GAME_S + 120)
    seen["new_recordings"] = sorted(set(_recordings(r)) - set(before))
    return seen


def _after_old_layer(r) -> None:
    _scenario(r, "old_layer", _old_layer)


@check("layer.installed", platforms=("linux",))
def installed(ev: Evidence) -> Result:
    """The Game was recorded through the layer Nightcap put there itself: the session delivers none."""
    if "old_layer" not in ev.notes:
        return skip("the stand-in brings its own layer")
    if ev.recording is None:
        return fail("no Recording: the installed layer didn't deliver")
    return ok("recorded through the layer Nightcap installed")


@check("layer.older_protocol", platforms=("linux",), after=_after_old_layer)
def older_protocol(ev: Evidence) -> Result:
    seen = ev.notes.get("old_layer")
    if seen is None:
        return skip("only Nightcap installs a layer")
    if "error" in seen:
        return fail(seen["error"])
    if WARNING not in seen["warned"]:
        return fail(f"no warning {WARNING!r}: {seen['warned']}")
    if seen["recording"] or seen["new_recordings"]:
        return fail(f"recorded anyway: {seen['new_recordings']}")
    return ok(f"warned {WARNING!r}, no Recording")


@check("layer.replaced_while_running", platforms=("linux",), after=_after_old_layer)
def replaced(ev: Evidence) -> Result:
    seen = ev.notes.get("old_layer")
    if seen is None:
        return skip("only Nightcap installs a layer")
    if "error" in seen:
        return fail(seen["error"])
    problems = []
    if not seen["reinstalled"]:
        problems.append("Nightcap didn't put its layer back")
    if not seen["alive_after"] or seen["rc"] != 0:
        problems.append(f"the Game didn't survive (exit {seen['rc']})")
    if WARNING not in seen["warned_again"]:
        problems.append("the running Game, still holding the old layer, gave no warning after the restart")
    return fail("; ".join(problems)) if problems else ok("replaced by rename; the Game ran on and exited normally")
