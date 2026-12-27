"""Steam recording on gives a warning while Nightcap keeps recording; a Skipped game is never recorded (on
Linux its layer doesn't even connect), and skipping the running Game ends its Recording at once, keeping the
footage.

Steam recording is on from before Nightcap starts, and switched off once the run's own Recording is finished;
then a Game that the settings file already skips is launched, and then one that is skipped while it runs
(`nightcap skip`, what the tray's "Don't record <Game>" does). All three are Nightcap's: skipped with the
stand-in.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import time
import traceback
from pathlib import Path

from ..checks import Evidence, Result, check, fail, ok, skip
from ..home import STEAM, FakeGame, acf, localconfig
from ..recording import probe

SKIPPED = FakeGame(4000003, "Nightcap Skipped Game", "NightcapSkippedGame")
SKIPPABLE = FakeGame(4000004, "Nightcap Skippable Game", "NightcapSkippableGame")
ACCOUNT = "123456"
WARNING = "Steam recording is still on"
SKIPPED_S = 12
SKIPPABLE_S = 30
SKIP_AFTER_S = 6  # into the Recording
ENDS_WITHIN_S = 5
SETTINGS = json.dumps({"skipped_games": [SKIPPED.appid]}, indent=2) + "\n"
CONNECTED = "a layer connected"


def _prepare(r) -> None:
    if r.recorder.name != "nightcap":
        return
    config = f"userdata/{ACCOUNT}/config/localconfig.vdf"
    if r.platform == "linux":
        home = r.session.home
        steam = home / STEAM
        for game in (SKIPPED, SKIPPABLE):
            (steam / f"steamapps/appmanifest_{game.appid}.acf").write_text(acf(game))
            folder = steam / "steamapps/common" / game.installdir
            folder.mkdir(parents=True)
            shutil.copy2(home / Path(r.app).relative_to(r.session.inside_home), folder / "fakeapp")
        (steam / config).parent.mkdir(parents=True, exist_ok=True)
        (steam / config).write_text(localconfig("1"))
        settings = home / ".config/nightcap/settings.json"
        settings.parent.mkdir(parents=True, exist_ok=True)
        settings.write_text(SETTINGS)
        return

    from ..nightcap import GUEST_ROAMING
    from ..vm import GUEST_DIR, STEAM_DIR, ps_quote, write_files_script

    files = {rf"{STEAM_DIR}\steamapps\appmanifest_{g.appid}.acf": acf(g).encode() for g in (SKIPPED, SKIPPABLE)}
    files[rf"{STEAM_DIR}\{config.replace('/', chr(92))}"] = localconfig("1").encode()
    files[rf"{GUEST_ROAMING}\Nightcap\settings.json"] = SETTINGS.encode()
    script = write_files_script(files)
    for game in (SKIPPED, SKIPPABLE):
        folder = rf"{STEAM_DIR}\steamapps\common\{game.installdir}"
        script += f"\nNew-Item -ItemType Directory -Force {ps_quote(folder)} | Out-Null"
        script += f"\nCopy-Item '{GUEST_DIR}\\apps\\fakeapp.exe' {ps_quote(folder + chr(92) + 'fakeapp.exe')}"
    r.vm.ps(script)


def _warnings(status: dict) -> list[str]:
    return [w["title"] for w in status.get("warnings", [])]


def _while_recording(r) -> None:
    if r.recorder.name == "nightcap":
        r.notes["steam_on"] = r.recorder.status()


def _switch_off(r) -> None:
    """Steam's recording is switched off, as Steam does it: a new file renamed over the old one."""
    text = localconfig("0")
    if r.platform == "linux":
        path = r.session.home / STEAM / f"userdata/{ACCOUNT}/config/localconfig.vdf"
        path.with_suffix(".tmp").write_text(text)
        path.with_suffix(".tmp").rename(path)
    else:
        from ..vm import STEAM_DIR, write_files_script

        r.vm.ps(write_files_script({rf"{STEAM_DIR}\userdata\{ACCOUNT}\config\localconfig.vdf": text.encode()}))
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        status = r.recorder.status()
        if status and WARNING not in _warnings(status):
            break
        time.sleep(0.5)
    r.notes["steam_off"] = r.recorder.status()


class _Launch:
    """A fake Steam launch of one of this module's games."""

    def __init__(self, r, game: FakeGame, seconds: int):
        self.r, self.seconds = r, seconds
        if r.platform == "linux":
            app = f"{r.session.inside_home}/{STEAM}/steamapps/common/{game.installdir}/fakeapp"
            with open(r.dir / f"logs/game-{game.appid}.log", "w") as log:
                self.process = r.session.steam_launch(
                    game.appid, app, "--size", "2560x1440", "--fps", "240", "--duration", str(seconds),
                    "--no-audio", runtime=True, stdout=subprocess.DEVNULL, stderr=log,
                )  # fmt: skip
        else:
            from ..vm import STEAM_DIR

            app = rf"{STEAM_DIR}\steamapps\common\{game.installdir}\fakeapp.exe"
            line = f'"{app}" --size 1280x720 --fps 30 --duration {seconds}'
            self.process = r.vm.steam_launch(game.appid, line, elevated=False)

    def running(self) -> bool:
        return self.process.poll() is None if self.r.platform == "linux" else not self.process.done()

    def watch(self, statuses: list[dict]) -> None:
        """Collects what Nightcap says until the game has ended."""
        deadline = time.monotonic() + self.seconds + 60
        while self.running() and time.monotonic() < deadline:
            statuses.append(self.r.recorder.status())
            time.sleep(0.5)
        self.process.wait(120)


def _connections(r) -> int | None:
    """How many layers Nightcap has taken, by its log (Linux)."""
    if r.platform != "linux":
        return None
    return Path(r.recorder.log.name).read_text(errors="replace").count(CONNECTED)


def _run_skipped(r) -> dict:
    before = _connections(r)
    statuses: list[dict] = []
    _Launch(r, SKIPPED, SKIPPED_S).watch(statuses)
    after = _connections(r)
    return {
        "answered": sum(1 for s in statuses if s),
        "recorded": [s["recording"] for s in statuses if s.get("recording")],
        "layers": None if before is None else after - before,
    }


def _run_skippable(r) -> dict:
    before = _connections(r)
    launch = _Launch(r, SKIPPABLE, SKIPPABLE_S)
    r.recorder.wait_recording(60)
    time.sleep(SKIP_AFTER_S)
    seen: dict = {"said": r.recorder.skip()}
    asked = time.monotonic()
    while r.recorder.status().get("recording") and time.monotonic() < asked + 30:
        time.sleep(0.2)
    seen["ended_after_s"] = round(time.monotonic() - asked, 1)
    seen["game_still_running"] = launch.running()
    statuses: list[dict] = []
    launch.watch(statuses)
    seen["recorded_again"] = [s["recording"] for s in statuses if s.get("recording")]
    after = _connections(r)
    seen["layers"] = None if before is None else after - before
    return seen


def _after(r) -> None:
    if r.recorder.name != "nightcap":
        return
    for key, step in (("steam", _switch_off), ("skipped", _run_skipped), ("skippable", _run_skippable)):
        try:
            seen = step(r)
            if seen is not None:
                r.notes[key] = seen
        except Exception as e:  # noqa: BLE001 - a scenario that breaks down fails its checks, not the run
            (r.dir / f"{key}.txt").write_text(traceback.format_exc())
            r.notes[key] = {"error": f"{type(e).__name__}: {e}"}


@check("steam.recording_warning", prepare=_prepare, during=_while_recording, after=_after)
def recording_warning(ev: Evidence) -> Result:
    if "steam_on" not in ev.notes:
        return skip("only Nightcap reads Steam's settings")
    on, off = ev.notes["steam_on"], ev.notes.get("steam_off")
    if WARNING not in _warnings(on):
        return fail(f"Steam recording is on, and status lists {_warnings(on)}")
    if not on.get("recording"):
        return fail("Nightcap didn't record while Steam recording was on")
    if off is None:
        return fail(ev.notes.get("steam", {}).get("error", "it was never switched off"))
    if not off or WARNING in _warnings(off):
        return fail(f"Steam recording is off, and status says {off}")
    return ok(f"{WARNING!r} while it records, gone once Steam recording is off")


@check("games.skipped", prepare=_prepare, after=_after)
def skipped_game(ev: Evidence) -> Result:
    seen = ev.notes.get("skipped")
    if seen is None:
        return skip("only Nightcap skips Games")
    if "error" in seen:
        return fail(seen["error"])
    folders = [r.path.name for r in ev.all_recordings if r.appid == SKIPPED.appid]
    if not seen["answered"]:
        return fail("Nightcap never answered while the game ran", **seen)
    if seen["recorded"] or folders:
        return fail(f"recorded anyway: {folders or seen['recorded']}", **seen)
    if seen["layers"]:
        return fail(f"the layer connected {seen['layers']} time(s) in the Skipped game", **seen)
    layer = "" if seen["layers"] is None else ", and its layer never connected"
    return ok(f"no Recording of the Skipped game{layer}", **seen)


@check("games.skip_running", prepare=_prepare, after=_after)
def skip_running(ev: Evidence) -> Result:
    seen = ev.notes.get("skippable")
    if seen is None:
        return skip("only Nightcap skips Games")
    if "error" in seen:
        return fail(seen["error"])
    mine = [r for r in ev.all_recordings if r.appid == SKIPPABLE.appid]
    if len(mine) != 1:
        return fail(f"{len(mine)} Recordings of the skipped game, want 1 that stays", **seen)
    seconds = probe(mine[0].stream_file(0, ev.analysis / str(SKIPPABLE.appid)))["format_duration"]
    seen = {**seen, "footage_s": round(seconds, 1)}
    if SKIPPABLE.name not in seen["said"]:
        return fail(f"nightcap skip said {seen['said']!r}", **seen)
    if seen["ended_after_s"] > ENDS_WITHIN_S or not seen["game_still_running"]:
        return fail(f"the Recording ended {seen['ended_after_s']} s after the skip", **seen)
    if seen["recorded_again"]:
        return fail("it was recorded again", **seen)
    # on Linux one connection: the layer doesn't come back once the Recording has ended
    if seen["layers"] not in (None, 1):
        return fail(f"the layer connected {seen['layers']} times, want 1", **seen)
    if not SKIP_AFTER_S / 2 <= seconds <= SKIP_AFTER_S + 15:
        return fail(f"{seconds:.1f} s of footage, skipped {SKIP_AFTER_S} s into it", **seen)
    return ok(f"ended {seen['ended_after_s']} s after the skip, {seconds:.1f} s of footage stay", **seen)
