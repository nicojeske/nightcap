"""The Vulkan layer Nightcap installs itself (Linux): a 32-bit Game is recorded like a 64-bit one; a Game
that holds a layer of an older protocol gives the warning "Restart <Game> to record it" and no Recording; and
replacing the layer while that Game runs (Nightcap restarting, as after an update) doesn't hurt it.

Both happen after the run's own Recording, with Nightcap still running. They are Nightcap's: with the
stand-in as recorder they are skipped.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import time

from .. import fakeapp, nightcap
from ..checks import Evidence, Result, check, fail, ok, skip
from ..home import E2E_DIR, FAKE_GAME, FAKE_GAME32, SCENARIO_GAME, STEAM
from ..session import GAME_START_S
from . import again

GAME_S = 20
# long enough after the restart for the can't-capture warning (30 s), which such a Game mustn't get
OLD_GAME_S = 60
CANT_AFTER_S = 40
WARNING = f"Restart {FAKE_GAME.name} to record it"
CANT = f"Nightcap can't record {FAKE_GAME.name}"
SIZE = ("--size", "2560x1440", "--fps", "240")


def _install_game(r, game, exe) -> str:
    """Puts `exe` into the game's folder; returns its path inside."""
    path = f"{STEAM}/steamapps/common/{game.installdir}/fakeapp"
    shutil.copy2(exe, r.session.home / path)
    return f"{r.session.inside_home}/{path}"


# --- 32-bit -------------------------------------------------------------------------------------------


def _record_32bit(r) -> dict:
    exe = fakeapp.build(fakeapp.LINUX32, audio=False)
    app = _install_game(r, FAKE_GAME32, exe)
    args = (*SIZE, "--no-audio")
    return again.launch(r, "game32", FAKE_GAME32.appid, app, GAME_S, *args)


def _after_32bit(r) -> None:
    again.scenario(r, "game32", _record_32bit)


for _original in again.recording_checks():
    again.judge_again("game32", "game32", _original, _after_32bit)


# --- a layer that shows a window and never hands a frame over ---------------------------------------------

# What a swapchain in a format the layer can't share looks like to Nightcap: the layer says which window it
# shows and then nothing
STAND_IN = """
import os, socket, struct, time
uuid = bytes.fromhex("@UUID@")
def message(kind, width=0, height=0):
    words = (0x594C434E, @VERSION@, kind, os.getpid(), width, height, 0, 0, 0, 0, 0, 0)
    return struct.pack("=12IQq16s", *words, 0, 0, uuid)
end = time.monotonic() + @SECONDS@
while time.monotonic() < end:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    try:
        s.connect(b"\\0nightcap-layer-%010d" % os.getuid())
        s.send(message(1))
        s.send(message(5, 1920, 1080))
        s.settimeout(1)
        while time.monotonic() < end:
            try:
                if not s.recv(256):
                    break
            except TimeoutError:
                pass
    except OSError:
        time.sleep(1)
    s.close()
"""
NO_FRAMES_S = 50


def _no_frames(r) -> dict:
    s, rec = r.session, r.recorder
    listed = subprocess.run(["nvidia-smi", "-L"], capture_output=True, text=True, check=True).stdout
    uuid = re.search(r"UUID: GPU-([0-9a-f-]+)", listed)[1].replace("-", "")
    protocol = (E2E_DIR.parent / "crates/layer/src/protocol.rs").read_text()
    version = re.search(r"const VERSION: u32 = (\d+)", protocol)[1]
    script = STAND_IN.replace("@UUID@", uuid).replace("@VERSION@", version).replace("@SECONDS@", str(NO_FRAMES_S))
    (s.home / "e2e/no_frames.py").write_text(script)
    before = again.recordings(r)
    seen = {"bodies": [], "recording": []}
    cmd = ("python3", f"{s.inside_home}/e2e/no_frames.py")
    with (
        open(r.dir / "logs/game-no-frames.log", "w") as log,
        again.running_game(s, SCENARIO_GAME.appid, *cmd, stdout=subprocess.DEVNULL, stderr=log) as game,
    ):
        started = time.monotonic()
        while time.monotonic() - started < NO_FRAMES_S - 5 and game.poll() is None:
            status = rec.status()
            for w in status.get("warnings", []):
                if w["title"] == f"Nightcap can't record {SCENARIO_GAME.name}":
                    seen["bodies"].append((round(time.monotonic() - started), w["body"]))
            if status.get("recording"):
                seen["recording"].append(status["recording"])
            time.sleep(0.5)
        game.wait(120)
    seen["new_recordings"] = sorted(set(again.recordings(r)) - set(before))
    return seen


def _after_no_frames(r) -> None:
    again.scenario(r, "no_frames", _no_frames)


@check("layer.no_frames_warned", platforms=("linux",), after=_after_no_frames)
def no_frames(ev: Evidence) -> Result:
    """A Game whose layer shows a window and hands no frame over is warned about, though workers come and go."""
    seen = ev.notes.get("no_frames")
    if seen is None:
        return skip("only Nightcap has this layer protocol")
    if "error" in seen:
        return fail(seen["error"])
    if seen["recording"] or seen["new_recordings"]:
        return fail(f"recorded: {seen['new_recordings']}")
    if not seen["bodies"]:
        return fail("no can't-capture warning")
    at, body = seen["bodies"][0]
    if "renders through Vulkan" not in body:
        return fail(f"the warning says {body!r}")
    return ok(f"warned after {at} s: {body[:60]}…")


# --- an older layer, and replacing it under a running Game ------------------------------------------------


def _warned(r, game) -> list[str]:
    """Waits, while `game` runs, for the warning about its old layer; returns the last warnings and fails on a
    Recording."""
    deadline = time.monotonic() + GAME_START_S
    warnings: list[str] = []
    while time.monotonic() < deadline:
        status = r.recorder.status()
        warnings = [w["title"] for w in status["warnings"]] if "warnings" in status else warnings
        if status.get("recording"):
            raise AssertionError(f"Nightcap records a Game that holds an older layer: {status['recording']}")
        if WARNING in warnings or game.poll() is not None:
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
    before = again.recordings(r)
    cmd = (app, *SIZE, "--duration", str(OLD_GAME_S), "--no-audio")
    with (
        open(r.dir / "logs/game-old-layer.log", "w") as log,
        again.running_game(s, FAKE_GAME.appid, *cmd, runtime=True, stdout=subprocess.DEVNULL, stderr=log) as game,
    ):
        seen = {"warned": _warned(r, game)}
        # a Game that hasn't loaded the old layer yet would load the new one after the restart
        if WARNING not in seen["warned"]:
            raise AssertionError(f"no warning {WARNING!r} from the running Game: {seen['warned']}")
        # Nightcap starts again, and so replaces the layer the running Game has loaded
        rec.stop()
        rec.start(s, r.dir / "logs/recorder-restart.log")
        rec.wait_ready()
        seen["reinstalled"] = installed.read_bytes() == current
        seen["alive_after"] = game.poll() is None
        seen["warned_again"] = _warned(r, game)
        titles, until = set(), time.monotonic() + CANT_AFTER_S
        while time.monotonic() < until and game.poll() is None:
            titles.update(w["title"] for w in rec.status().get("warnings", []))
            time.sleep(0.5)
        seen["titles"] = sorted(titles)
        seen["recording"] = rec.status().get("recording")
        seen["rc"] = game.wait(OLD_GAME_S + 120)
    seen["new_recordings"] = sorted(set(again.recordings(r)) - set(before))
    return seen


def _after_old_layer(r) -> None:
    again.scenario(r, "old_layer", _old_layer)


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
    if seen["recording"] or seen["new_recordings"]:
        return fail(f"recorded anyway: {seen['new_recordings']}")
    if CANT in seen["titles"]:
        return fail(f"also warned {CANT!r}: {seen['titles']}")
    return ok(f"warned {WARNING!r} only, no Recording")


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
