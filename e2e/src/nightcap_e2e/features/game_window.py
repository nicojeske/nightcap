"""Which window is recorded, and when a Recording begins and ends: a helper window, a launcher, a minimized
window, a window that shows no picture for a while, a second Game, a window that goes away for good and (on
Windows) a windowed and an elevated Game.

Each is a run of its own of a fake Game, after the run's Recording and with Nightcap still running; the
judging reads what each left under the root and what `nightcap status` said meanwhile. They are Nightcap's:
with the stand-in as recorder they are skipped.
"""

from __future__ import annotations

import itertools
import json
import shutil
import subprocess
import time
import traceback
from datetime import UTC, datetime

from .. import fakeapp
from ..checks import Evidence, Result, check, fail, ok, skip
from ..home import ACCOUNT, SCENARIO_GAME, SECOND_GAME, STEAM, FakeGame
from ..recording import Recording, probe
from . import achievement_markers

# Linux: a light game, so that the checks' own runs don't starve each other
LINUX_SIZE = (1920, 1080)
WINDOWS_SIZE = (1280, 720)
TWO_MINUTES = 120


def _size(platform: str) -> tuple[int, int]:
    return LINUX_SIZE if platform == "linux" else WINDOWS_SIZE


class Game:
    """A fake Game launched through the fake Steam, on either platform."""

    def __init__(self, r, game: FakeGame, args: str, duration: float, name: str, elevated=False, second=""):
        """`second`: (Windows) the arguments of a second window the Game opens beside its own."""
        self.r, self.appid = r, game.appid
        w, h = _size(r.platform)
        fps = 60 if r.platform == "linux" else 30
        args = f"--size {w}x{h} --fps {fps} --duration {duration:g} {args}".split()
        self.deadline = duration + 180
        _install(r, game)
        if r.platform == "linux":
            s = r.session
            path = f"{STEAM}/steamapps/common/{game.installdir}/fakeapp"
            with open(r.dir / "logs" / f"game-{name}.log", "w") as log:
                self.process = s.steam_launch(
                    game.appid, f"{s.inside_home}/{path}", *args, runtime=True,
                    stdout=subprocess.DEVNULL, stderr=log,
                )  # fmt: skip
        else:
            from ..vm import STEAM_DIR

            folder = f"{STEAM_DIR}\\steamapps\\common\\{game.installdir}"
            exe = f"{folder}\\fakeapp.exe"
            line = f'"{exe}" {" ".join(args)}'
            if second:
                line = f'start /b "" "{exe}" {second} & {line}'
            self.process = r.vm.steam_launch(game.appid, line, elevated=elevated)
        self.launched = time.monotonic()
        self.launched_utc = datetime.now(UTC)

    def over(self) -> bool:
        return self.process.poll() is not None if self.r.platform == "linux" else self.process.done()

    def wait(self) -> None:
        self.process.wait(self.deadline)


def _install(r, game: FakeGame) -> None:
    """Puts fakeapp into the Game's own folder. Once per run: in the VM the copy takes long enough to matter
    to a check that times its launches."""
    done = r.notes.setdefault("installed_games", set())
    if game.appid in done:
        return
    if r.platform == "linux":
        path = r.session.home / STEAM / "steamapps/common" / game.installdir / "fakeapp"
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(fakeapp.build(), path)
    else:
        from ..vm import STEAM_DIR

        folder = f"{STEAM_DIR}\\steamapps\\common\\{game.installdir}"
        r.vm.ps(
            f"New-Item -ItemType Directory -Force '{folder}' | Out-Null\n"
            f"Copy-Item '{r.companion}' '{folder}\\fakeapp.exe' -Force"
        )
    done.add(game.appid)


def _folders(r) -> list[str]:
    if r.platform == "linux":
        root = r.recorder.root()
        return sorted(p.name for p in root.glob("video/bg_*")) if root else []
    listing = f"(Get-ChildItem '{r.recorder.pointer()}\\video' -Directory -Filter 'bg_*').Name"
    return sorted(r.vm.ps(listing, check=False).stdout.split())


def _watch(r, game: Game, at_s: float | None = None) -> list[dict]:
    """What `nightcap status` says while the Game runs (or until `at_s` seconds after its launch)."""
    seen = []
    deadline = game.launched + game.deadline
    while time.monotonic() < deadline and not game.over():
        t = time.monotonic() - game.launched
        if at_s is not None and t >= at_s:
            break
        status = r.recorder.status()
        if status:
            recording = status.get("recording")
            seen.append({
                "t": round(t, 1),
                "recording": recording and recording["appid"],
                "warnings": [f"{w['title']}: {w['body']}" for w in status.get("warnings", [])],
            })  # fmt: skip
        time.sleep(0.5)
    return seen


def _settle(r, timeout: float = 120) -> None:
    """Waits until Nightcap has written what it was recording."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        status = r.recorder.status()
        if status and status.get("recording") is None:
            time.sleep(1)
            return
        time.sleep(0.5)
    raise TimeoutError("Nightcap still records after the Game has gone")


def _scenario(key: str, run):
    """An `after` hook that runs `run(r)` into r.notes[key]; one that breaks down fails its check only."""

    def hook(r) -> None:
        if r.recorder.name != "nightcap":
            return
        try:
            before = set(_folders(r))
            seen = run(r)
            seen["folders"] = sorted(set(_folders(r)) - before)
            r.notes[key] = seen
        except Exception as e:  # noqa: BLE001
            (r.dir / f"{key}.txt").write_text(traceback.format_exc())
            r.notes[key] = {"error": f"{type(e).__name__}: {e}"}

    return hook


def _one_game(args: str, duration: float, name: str, **kw):
    def run(r) -> dict:
        game = Game(r, SCENARIO_GAME, args, duration, name, **kw)
        status = _watch(r, game)
        game.wait()
        _settle(r)
        return {"status": status, "launched": game.launched_utc}

    return run


# --- judging ----------------------------------------------------------------------------------------------


def _made(ev: Evidence, seen: dict) -> list[dict]:
    """The Recordings a scenario left, oldest first: appid, size, length and the folder."""
    out = []
    # by when each began: the folders are named bg_<appid>_<date>_<time>
    for folder in sorted(seen["folders"], key=lambda name: name.split("_", 2)[2]):
        rec = Recording(ev.root / "video" / folder)
        p = probe(rec.stream_file(0, ev.analysis / folder))
        out.append({
            "folder": folder,
            "appid": rec.appid,
            "size": (p["width"], p["height"]),
            "seconds": round(p["format_duration"], 1),
            "start": rec.start,
            "rec": rec,
        })  # fmt: skip
    return out


def _brief(made: list[dict]) -> list[str]:
    return [f"{m['folder']} {m['size'][0]}x{m['size'][1]} {m['seconds']} s" for m in made]


def _judged(key: str, judge):
    def check_fn(ev: Evidence) -> Result:
        seen = ev.notes.get(key)
        if seen is None:
            return skip("only Nightcap is asked which window it records")
        if "error" in seen:
            return fail(seen["error"])
        made = _made(ev, seen)
        problems = judge(ev, seen, made)
        d = {"recordings": _brief(made)}
        if problems:
            return fail(f"{'; '.join(problems)} (got {d['recordings']})", **d)
        return ok(", ".join(d["recordings"]) or "nothing recorded", **d)

    return check_fn


def _register(name: str, key: str, run, judge, platforms=("linux", "windows")) -> None:
    check(name, platforms=platforms, after=_scenario(key, run))(_judged(key, judge))


def _lasting(made: dict, low: float, high: float) -> list[str]:
    return [] if low <= made["seconds"] <= high else [f"{made['seconds']} s long, want {low:g} to {high:g}"]


def _count(made: list[dict], want: int) -> list[str]:
    return [] if len(made) == want else [f"{len(made)} Recordings, want {want}"]


# --- a helper window first -----------------------------------------------------------------------------------


def _helper(ev, seen, made) -> list[str]:
    if problems := _count(made, 1):
        return problems
    problems = []
    if made[0]["size"] != _size(ev.platform):
        problems.append(f"recorded at {made[0]['size']}, not the game window's {_size(ev.platform)}")
    # the helper is up for 6 of the 22 s
    return problems + _lasting(made[0], 10, 18)


_register("window.helper_ignored", "helper", _one_game("--helper 6 --no-audio", 22, "helper"), _helper)


# --- a launcher, then the game -------------------------------------------------------------------------------


def _launcher(ev, seen, made) -> list[str]:
    if problems := _count(made, 2):
        return problems
    launcher, game = made
    problems = []
    if launcher["size"] != (960, 540) or game["size"] != _size(ev.platform):
        problems.append(f"sizes {launcher['size']} then {game['size']}")
    # Steam's runtime container and the GPU take a few of the launcher's 12 s to start
    return problems + _lasting(launcher, 5, 17) + _lasting(game, 20, 32)


_register("window.launcher_switch", "launcher", _one_game("--launcher 12 --no-audio", 30, "launcher"), _launcher)


# --- minimized -------------------------------------------------------------------------------------------------


def _minimized(ev, seen, made) -> list[str]:
    if problems := _count(made, 1):
        return problems
    m = made[0]
    problems = _lasting(m, 25, 31)
    codes = fakeapp.decode_video(m["rec"].stream_file(0, ev.analysis / m["folder"]), ev.expect.decode_size)
    held = run = 1
    for a, b in itertools.pairwise(codes):
        run = run + 1 if a and b and a.frame == b.frame else 1
        held = max(held, run)
    if held < 8 * ev.expect.fps:
        problems.append(f"the last frame is held for {held / ev.expect.fps:.1f} s at most, minimized for 10 s")
    lengths = {k: probe(m["rec"].stream_file(k, ev.analysis / m["folder"]))["format_duration"] for k in range(6)}
    if max(lengths.values()) - min(lengths.values()) > 0.15:
        problems.append(f"the streams differ in length: {lengths}")
    tones = fakeapp.tones(fakeapp.read_audio(m["rec"].stream_file(2, ev.analysis / m["folder"])), 48000)
    pulses = len(tones["game"].onsets_ms) if "game" in tones else 0
    if pulses < m["seconds"] - 3:
        problems.append(f"the Game track has {pulses} pulses in {m['seconds']} s: it didn't go on")
    return problems


_register("window.minimized", "minimized", _one_game("--minimize-at 8 --minimize-for 10", 28, "minimized"), _minimized)


# --- no picture for a while: the warning, then a Recording ------------------------------------------------------

NO_PICTURE_S = 45


def _no_picture(ev, seen, made) -> list[str]:
    name = SCENARIO_GAME.name
    warned = [s for s in seen["status"] if any(name in w for w in s["warnings"])]
    problems = []
    if not warned:
        return [f"no warning about {name}"]
    first = warned[0]
    text = next(w for w in first["warnings"] if name in w)
    if ev.platform == "linux" and "doesn't render through Vulkan" not in text:
        problems.append(f"the warning says {text!r}")
    if not 28 <= first["t"] <= NO_PICTURE_S:
        problems.append(f"warned {first['t']} s after the launch, want about 30")
    recording = [s for s in seen["status"] if s["recording"]]
    if not recording:
        return problems + ["no Recording once the frames came"]
    if recording[0]["t"] < NO_PICTURE_S - 3:
        problems.append(f"recording {recording[0]['t']} s after the launch, before there was a picture")
    if any(name in w for s in recording[1:] for w in s["warnings"]):
        problems.append("the warning stayed once recording")
    return problems + _count(made, 1) + (_lasting(made[0], 12, 27) if made else [])


_register(
    "window.cant_capture",
    "no_picture",
    _one_game(f"--no-picture {NO_PICTURE_S} --no-audio", NO_PICTURE_S + 22, "no-picture"),
    _no_picture,
)


# --- a second Game during the first -------------------------------------------------------------------------------


def _run_two(r) -> dict:
    _install(r, SECOND_GAME)
    first = Game(r, SCENARIO_GAME, "--no-audio", 45, "first")
    _watch(r, first, at_s=12)
    second = Game(r, SECOND_GAME, "--no-audio", 14, "second")
    _watch(r, second)
    second.wait()
    _watch(r, first)
    first.wait()
    _settle(r)
    return {}


def _two_games(ev, seen, made) -> list[str]:
    appids = [m["appid"] for m in made]
    if appids != [SCENARIO_GAME.appid, SECOND_GAME.appid, SCENARIO_GAME.appid]:
        return [f"Recordings of {appids}, want the first Game, the second, the first again"]
    # the second Game is launched 12 s into the first, and takes longer to show in the VM
    return _lasting(made[0], 5, 25) + _lasting(made[1], 9, 16) + _lasting(made[2], 8, 22)


_register("detection.newest_game", "two_games", _run_two, _two_games)


# --- the window goes and doesn't come back ---------------------------------------------------------------------

DROPPED_AT = 10


def _run_dropped(r) -> dict:
    game = Game(r, SCENARIO_GAME, f"--drop-window-at {DROPPED_AT} --no-audio", DROPPED_AT + TWO_MINUTES + 30, "dropped")
    status = _watch(r, game)
    game.wait()
    _settle(r)
    return {"status": status}


def _dropped(ev, seen, made) -> list[str]:
    if problems := _count(made, 1):
        return problems
    ran = [s["t"] for s in seen["status"] if s["recording"]]
    idle_after = [s["t"] for s in seen["status"] if not s["recording"] and ran and s["t"] > ran[-1]]
    problems = []
    end = DROPPED_AT + TWO_MINUTES
    if not idle_after or not end - 5 <= idle_after[0] <= end + 15:
        problems.append(f"Nightcap stopped recording at {idle_after[:1]} s, want about {end}")
    return problems + _lasting(made[0], end - 10, end + 5)


_register("window.gone_two_minutes", "dropped", _run_dropped, _dropped)


# --- a second window while the first is black (Windows) ------------------------------------------------------


def _run_black_pair(r) -> dict:
    second = "--size 640x360 --fps 30 --duration 30 --no-picture 20 --no-audio"
    game = Game(r, SCENARIO_GAME, "--no-picture 20 --no-audio", 30, "black-pair", second=second)
    log = f"{r.recorder.pointer()}\\logs\\nightcap.log"
    switches = f"(Select-String -Path '{log}' -Pattern 'has another window now').Count"
    before = r.vm.ps(switches).stdout.strip()
    status = _watch(r, game)
    game.wait()
    _settle(r)
    return {"status": status, "switches": [before, r.vm.ps(switches).stdout.strip()]}


def _black_pair(ev, seen, made) -> list[str]:
    before, after = seen["switches"]
    problems = [] if before == after else [f"Nightcap switched windows {int(after or 0) - int(before or 0)} times"]
    if problems_count := _count(made, 1):
        return problems + problems_count
    if made[0]["size"] != WINDOWS_SIZE:
        problems.append(f"recorded at {made[0]['size']}, not the larger window")
    return problems


_register("window.black_beside_another", "black_pair", _run_black_pair, _black_pair, platforms=("windows",))


# --- another size: a new Recording, and each Marker in the Recording it happened in --------------------------

RESIZE_AT = 12


def _resized_size(platform: str) -> tuple[int, int]:
    return (1280, 720) if platform == "linux" else (960, 540)


def _run_resized(r) -> dict:
    appid = SCENARIO_GAME.appid
    stats = f"appcache/stats/UserGameStats_{ACCOUNT}_{appid}.bin"
    schema = f"appcache/stats/UserGameStatsSchema_{appid}.bin"
    achievement_markers._write(r, {schema: achievement_markers.schema(appid), stats: achievement_markers.stats({})})
    w, h = _resized_size(r.platform)
    game = Game(r, SCENARIO_GAME, f"--resize-at {RESIZE_AT} --resize-to {w}x{h} --no-audio", 30, "resized")
    status = _watch(r, game, at_s=RESIZE_AT + 8)
    achievement_markers._marker(r)
    unlocked = int(time.time())
    achievement_markers._write(r, {stats: achievement_markers.stats({1: unlocked})})
    status += _watch(r, game)
    game.wait()
    _settle(r)
    return {"status": status, "timelines": achievement_markers._timelines(r)}


def _resized(ev, seen, made) -> list[str]:
    if problems := _count(made, 2):
        return problems
    first, second = made
    problems = []
    want = _size(ev.platform), _resized_size(ev.platform)
    if (first["size"], second["size"]) != want:
        problems.append(f"sizes {first['size']} then {second['size']}, want {want[0]} then {want[1]}")
    marked = {}
    for name, m in (("first", first), ("second", second)):
        file = f"timeline_{m['folder'].removeprefix('bg_').replace('_', '', 1)}.json"
        entries = json.loads(seen["timelines"].get(file, '{"entries": []}'))["entries"]
        marked[name] = sorted(e["type"] for e in entries)
    if marked != {"first": [], "second": ["achievement", "usermarker"]}:
        problems.append(f"Markers {marked}, all are the second Recording's")
    return problems + _lasting(first, 5, 17) + _lasting(second, 12, 22)


_register("window.resized", "resized", _run_resized, _resized)


# --- a windowed Game (Windows): its picture without the title bar -------------------------------------------------


def _windowed(ev, seen, made) -> list[str]:
    if problems := _count(made, 1):
        return problems
    m = made[0]
    if m["size"] != WINDOWS_SIZE:
        return [f"recorded at {m['size']}, want the {WINDOWS_SIZE} inside the window's frame"]
    codes = fakeapp.decode_video(m["rec"].stream_file(0, ev.analysis / m["folder"]), ev.expect.decode_size)
    decoded = sum(c is not None for c in codes) / max(len(codes), 1)
    return [] if decoded > 0.8 else [f"only {decoded:.0%} of the frames decode"]


_register(
    "window.windowed", "windowed", _one_game("--windowed --no-audio", 15, "windowed"), _windowed, platforms=("windows",)
)


# --- an elevated Game (Windows) ---------------------------------------------------------------------------------


def _run_elevated(r) -> dict:
    # that the Game (run as `elevated`) and Nightcap (as not) really differ in this VM
    levels = {}
    for elevated in (True, False):
        out = r.vm.console("whoami /groups", elevated=elevated).output
        levels[elevated] = next((w for w in ("High", "Medium") if f"{w} Mandatory Level" in out), "?")
    return _one_game("", 20, "elevated", elevated=True)(r) | {"levels": [levels[True], levels[False]]}


def _elevated(ev, seen, made) -> list[str]:
    """Either it is recorded, sound and all, or Nightcap says that it runs as administrator."""
    if seen["levels"] != ["High", "Medium"]:
        return [f"the VM runs an elevated and a plain program at {seen['levels']}: this shows nothing"]
    said = [w for s in seen["status"] for w in s["warnings"] if "runs as administrator" in w]
    if said:
        return []
    if problems := _count(made, 1):
        return problems + ["and no warning that it runs as administrator"]
    m = made[0]
    tones = fakeapp.tones(fakeapp.read_audio(m["rec"].stream_file(2, ev.analysis / m["folder"])), 48000)
    return [] if "game" in tones else ["its sound isn't on the Game Track, and no warning says so"]


_register(
    "window.elevated_game",
    "elevated",
    _run_elevated,
    _elevated,
    platforms=("windows",),
)
