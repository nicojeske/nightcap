"""The Buffer: tiny limits (through the settings' environment variables) make Nightcap trim from the oldest
end, a nearly full disk makes it trim sooner and say so, and a root that isn't there stops recording without
footage landing anywhere else.

All of it happens after the run's own Recording: Nightcap is restarted with a root of each scenario's own,
and at the end with what it had before. They are Nightcap's: with the stand-in as recorder they are skipped.
"""

from __future__ import annotations

import contextlib
import json
import shutil
import time
from dataclasses import replace
from pathlib import Path

from .. import checks
from ..checks import CHECKS, Evidence, Result, check, fail, ok, skip
from ..home import FAKE_GAME, SMALL_DISK, FakeGame, acf
from ..recording import Recording, probe, recordings
from . import again

# three games of GAME_S s against a limit that holds one and a bit
GAME_S = 18
LENGTH_S = 24
LENGTH_APPIDS = (4000021, 4000022, 4000023)
SIZE_APPID, FLOOR_APPID, MISSING_APPID = 4000024, 4000025, 4000026
NOISE_S = 20
MARKS_S = (2, 15)  # into the first game: one in footage that is trimmed, one in footage that stays
FLOOR_TITLE = "Disk almost full: the Buffer is holding less than set"
FULL_TITLE = "Recording stopped: disk full"
MISSING_TITLE = "Buffer drive missing"


class Linux:
    """Nightcap and its games in the isolated session."""

    size_limit = 12_000_000
    lowered = 5_000_000

    def __init__(self, r):
        self.r, self.s = r, r.session
        self.restarts = 0

    def root(self, name: str) -> str:
        return f"{self.s.inside_home}/buffer/{name}"

    def host(self, path: str):
        return self.s.home / path.removeprefix(self.s.inside_home + "/")

    def restart(self, env: dict[str, str]) -> None:
        self.r.recorder.stop()
        self.restarts += 1
        log = self.r.dir / f"logs/recorder-buffer{self.restarts}.log"
        self.r.recorder.start(self.s, log, env=env)
        self.r.recorder.wait_ready()

    @contextlib.contextmanager
    def game(self, appid: int, seconds: int, noise: bool = False):
        args = ("--size", "2560x1440", "--fps", "120", "--no-audio", "--duration", str(seconds))
        with open(self.r.dir / f"logs/buffer-{appid}.log", "a") as log:
            cmd = (self.r.app, *args, *(("--noise",) if noise else ()))
            with again.running_game(self.s, appid, *cmd, runtime=True, stderr=log) as game:
                yield game

    def done(self, game, seconds: int) -> None:
        rc = game.wait(seconds + 120)
        if rc != 0:
            raise AssertionError(f"the Game exited with {rc}")

    def marker(self) -> None:
        self.s.run(self.r.recorder.exe, "marker")

    def snapshot(self, root: str, dest) -> None:
        """A copy of the root as it is now (through the session: a small disk is only seen inside)."""
        inside = f"{self.s.inside_home}/e2e/snapshot"
        self.s.run("rm", "-rf", inside)
        self.s.run("cp", "-r", root, inside)
        shutil.copytree(self.host(inside), dest)

    def rename(self, root: str, to: str) -> None:
        self.s.run("mv", root, to)

    def exists(self, path: str) -> bool:
        return self.s.run("test", "-e", path, check=False).returncode == 0

    def footage_elsewhere(self) -> list[str]:
        return sorted(str(p.relative_to(self.s.home)) for p in self.s.home.rglob("bg_*") if p.is_dir())


class Windows:
    """Nightcap and its games in the VM."""

    size_limit = 4_000_000
    lowered = 1_500_000

    def __init__(self, r):
        self.r, self.vm = r, r.vm
        self.restarts = 0
        self._install((*LENGTH_APPIDS, SIZE_APPID, MISSING_APPID))

    def _install(self, appids) -> None:
        """Nightcap finds a Game's processes by its install folder, so Steam has to have these Games: all
        installed where the fake game is."""
        from ..vm import STEAM_DIR, write_files_script

        games = (FakeGame(a, f"Nightcap Buffer Game {a}", FAKE_GAME.installdir) for a in appids)
        files = {f"{STEAM_DIR}\\steamapps\\appmanifest_{g.appid}.acf": acf(g).encode() for g in games}
        self.vm.ps(write_files_script(files))

    def root(self, name: str) -> str:
        from ..vm import GUEST_DIR

        return f"{GUEST_DIR}\\buffer\\{name}"

    def restart(self, env: dict[str, str]) -> None:
        self.r.recorder.stop()
        self.restarts += 1
        self.r.recorder.evidence(self.r.dir / f"logs/buffer{self.restarts}")
        self.r.recorder.start(self.vm, env=env)
        self.r.recorder.wait_ready()

    @contextlib.contextmanager
    def game(self, appid: int, seconds: int, noise: bool = False):
        line = f'"{self.r.app}" --size 1280x720 --fps 30 --duration {seconds}{" --noise" if noise else ""}'
        yield self.vm.steam_launch(appid, line, elevated=False)

    def done(self, game, seconds: int) -> None:
        res = game.wait(seconds + 300)
        if res.rc != 0:
            raise AssertionError(f"the Game exited with {res.rc}")

    def marker(self) -> None:
        self.vm.ps(f"& '{self.r.recorder.exe}' marker | Out-Null")

    def snapshot(self, root: str, dest) -> None:
        self.vm.get(root, dest)

    def rename(self, root: str, to: str) -> None:
        self.vm.ps(f"Move-Item '{root}' '{to}'")

    def exists(self, path: str) -> bool:
        return self.vm.ps(f"Test-Path '{path}'").stdout.strip() == "True"

    def footage_elsewhere(self) -> list[str]:
        script = (
            "Get-ChildItem 'C:\\nightcap\\buffer', \"$env:SystemDrive\\Users\\tester\\AppData\\Local\\Nightcap\" "
            "-Recurse -Directory -Filter 'bg_*' -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName }"
        )
        return sorted(self.vm.ps(script).stdout.split())


def _side(r):
    return Linux(r) if r.platform == "linux" else Windows(r)


def _titles(r) -> list[str]:
    return [w["title"] for w in r.recorder.status().get("warnings", [])]


def _wait_idle(r, timeout: float = 120) -> None:
    """Until no Game is recorded, and the Buffer was swept since."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        status = r.recorder.status()
        if status and status["recording"] is None:
            time.sleep(6)
            return
        time.sleep(0.5)
    raise TimeoutError("Nightcap didn't finish the Recording")


def _record(side, appid: int, seconds: int, noise: bool = False, during=None, warnings=None) -> None:
    """A Game run that is recorded; `warnings` collects what the status warns of meanwhile."""
    r = side.r
    with side.game(appid, seconds, noise) as game:
        r.recorder.wait_recording()
        if during:
            during()
        if warnings is not None:
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline and r.recorder.status().get("recording"):
                warnings.update(_titles(r))
                time.sleep(1)
        side.done(game, seconds)
    _wait_idle(r)


def _refused(side, appid: int, seconds: int = 10) -> dict:
    """A Game run that isn't recorded: what the status said while it ran."""
    r = side.r
    with side.game(appid, seconds) as game:
        time.sleep(seconds - 3)
        status = r.recorder.status()
        side.done(game, seconds)
    return {"recording": status.get("recording"), "warnings": [w["title"] for w in status.get("warnings", [])]}


def _snap(side, root: str, key: str) -> str:
    dest = side.r.dir / "buffer" / key
    dest.parent.mkdir(exist_ok=True)
    side.snapshot(root, dest)
    return str(dest)


def _length(side) -> dict:
    root = side.root("length")
    side.restart({"NIGHTCAP_ROOT": root, "NIGHTCAP_BUFFER_HOURS": str(LENGTH_S / 3600)})

    def mark():
        start = time.monotonic()
        for at in MARKS_S:
            time.sleep(max(0, start + at - time.monotonic()))
            side.marker()

    snaps = []
    for i, appid in enumerate(LENGTH_APPIDS):
        _record(side, appid, GAME_S, during=mark if i == 0 else None)
        snaps.append(_snap(side, root, f"length{i}"))
    return {"snapshots": snaps}


def _size(side) -> dict:
    root = side.root("size")
    side.restart({"NIGHTCAP_ROOT": root, "NIGHTCAP_BUFFER_GB": str(side.size_limit / 1e9)})
    _record(side, SIZE_APPID, NOISE_S, noise=True)
    trimmed = _snap(side, root, "size")
    # a lowered limit applies at once
    side.restart({"NIGHTCAP_ROOT": root, "NIGHTCAP_BUFFER_GB": str(side.lowered / 1e9)})
    time.sleep(6)
    return {"trimmed": trimmed, "lowered": _snap(side, root, "lowered"), "limits": (side.size_limit, side.lowered)}


def _floor(side) -> dict:
    disk = f"{side.s.inside_home}/{SMALL_DISK[0]}"
    root = f"{disk}/nightcap"
    side.restart({"NIGHTCAP_ROOT": root})
    seen: set[str] = set()
    _record(side, FLOOR_APPID, 40, noise=True, warnings=seen)
    out = {"warnings": sorted(seen), "snapshot": _snap(side, root, "floor")}
    # more than the Buffer can give back
    side.s.run("fallocate", "-l", "45M", f"{disk}/filler")
    out["full"] = _refused(side, FLOOR_APPID)
    side.s.run("rm", f"{disk}/filler")
    _record(side, FLOOR_APPID, 8)
    out["after"] = {"warnings": _titles(side.r), "snapshot": _snap(side, root, "floor-after")}
    return out


def _missing(side) -> dict:
    root = side.root("missing")
    away = root + "-away"
    side.restart({"NIGHTCAP_ROOT": root})
    _record(side, MISSING_APPID, 8)
    side.rename(root, away)
    before = side.footage_elsewhere()
    out = {"gone": _refused(side, MISSING_APPID)}
    out["elsewhere"] = [f for f in side.footage_elsewhere() if f not in before]
    out["made"] = side.exists(root)
    side.rename(away, root)
    _record(side, MISSING_APPID, 8)
    out["back"] = {"warnings": _titles(side.r), "snapshot": _snap(side, root, "missing")}
    return out


def _restore(side) -> None:
    """Nightcap as the run started it."""
    r = side.r
    r.recorder.stop()
    if r.platform == "linux":
        r.recorder.start(side.s, r.dir / "logs/recorder-restored.log")
    else:
        r.recorder.evidence(r.dir / "logs/buffer-last")
        r.recorder.start(side.vm)
    r.recorder.wait_ready()


def _after(r) -> None:
    if r.recorder.name != "nightcap":
        return
    side = _side(r)
    try:
        again.scenario(r, "buffer_length", lambda r: _length(side))
        again.scenario(r, "buffer_size", lambda r: _size(side))
        if r.platform == "linux":
            again.scenario(r, "buffer_floor", lambda r: _floor(side))
        again.scenario(r, "buffer_missing", lambda r: _missing(side))
    finally:
        _restore(side)


# --- judging ---------------------------------------------------------------------------------------


def _seen(ev: Evidence, key: str):
    seen = ev.notes.get(key)
    if seen is None:
        return None, skip("only Nightcap has a Buffer")
    if "error" in seen:
        return None, fail(seen["error"])
    return seen, None


def _held(path) -> dict[int, Recording]:
    return {r.appid: r for r in recordings(path)}


def _footage_s(rec: Recording) -> float:
    return rec.mpd_duration


def _bytes(rec: Recording) -> int:
    return sum(f.stat().st_size for k in range(6) for _, f in rec.chunks(k))


def _sound(ev: Evidence, snapshot: str, label: str) -> list[str]:
    """Every Recording of a snapshot passes the checks on a Recording's layout and codecs, and every stream is
    as long as its manifest says."""
    judges = {c.name: c.judge for c in CHECKS if c.judge.__module__ == checks.__name__}
    problems = []
    for rec in recordings(Path(snapshot)):
        mine = replace(ev, root=Path(snapshot), dir=ev.dir / "buffer" / f"{label}-{rec.path.name}", appid=rec.appid)
        # this one of the Game's Recordings (ev.recording is None where there are two)
        mine.__dict__["recording"] = rec
        for name in ("recording.layout", "recording.codecs"):
            result = judges[name](mine)
            if result.status != "pass":
                problems.append(f"{label}: {rec.path.name}: {name}: {result.summary}")
        for k in range(6):
            length = probe(mine.stream(k))["format_duration"] - rec.period_start
            if abs(length - rec.mpd_duration) > 0.5:
                problems.append(f"{label}: {rec.path.name}: stream {k} is {length:.2f} s, the manifest "
                                f"{rec.mpd_duration:.2f} s")  # fmt: skip
    return problems


@check("buffer.length", after=_after)
def length(ev: Evidence) -> Result:
    """Footage over the length limit goes from the oldest end, across Games: the oldest Recording shrinks,
    then its folder goes with its last segment, and its Markers go with their footage."""
    seen, why = _seen(ev, "buffer_length")
    if why:
        return why
    x, y, z = LENGTH_APPIDS
    after_x, after_y, after_z = (_held(Path(s)) for s in seen["snapshots"])
    problems = []
    for i, held in enumerate((after_x, after_y, after_z)):
        total = sum(map(_footage_s, held.values()))
        if total > LENGTH_S + 0.5:
            problems.append(f"after game {i + 1}: {total:.1f} s held, the limit is {LENGTH_S} s")
        problems += _sound(ev, seen["snapshots"][i], f"length{i}")
    if set(after_x) != {x} or set(after_y) != {x, y} or x in after_z or set(after_z) != {y, z}:
        problems.append(f"held after each game: {[sorted(h) for h in (after_x, after_y, after_z)]}")
    d = {"held_s": [{a: round(_footage_s(r), 1) for a, r in h.items()} for h in (after_x, after_y, after_z)]}
    if x in after_y:
        trimmed = after_y[x]
        first = trimmed.chunks(0)[0][0]
        if first == 1:
            problems.append("the first Recording wasn't trimmed from its start")
        if y in after_y and after_y[y].chunks(0)[0][0] != 1:
            problems.append("the newer Recording was trimmed while the older had footage")
        times = _markers(seen["snapshots"][1], trimmed)
        d["markers_ms"] = {"first": _markers(seen["snapshots"][0], after_x[x]) if x in after_x else [], "after": times}
        if len(d["markers_ms"]["first"]) != 2 or any(t < (first - 1) * 3000 for t in times) or len(times) != 1:
            problems.append(f"Markers after trimming to chunk {first}: {d['markers_ms']}")
    left = Path(seen["snapshots"][2])
    stamp = after_x[x].path.name.removeprefix("bg_").replace("_", "", 1) if x in after_x else ""
    if (left / "timelines" / f"timeline_{stamp}.json").exists():
        problems.append("the removed Recording's timeline is still there")
    if problems:
        return fail("; ".join(problems), **d)
    return ok(f"never more than {LENGTH_S} s held: oldest trimmed, then removed, with its Markers", **d)


def _markers(snapshot: str, rec: Recording) -> list[int]:
    stamp = rec.path.name.removeprefix("bg_").replace("_", "", 1)
    file = Path(snapshot) / "timelines" / f"timeline_{stamp}.json"
    return sorted(int(e["time"]) for e in json.loads(file.read_text())["entries"]) if file.exists() else []


@check("buffer.size", after=_after)
def size(ev: Evidence) -> Result:
    """Footage over the size limit goes from the oldest end, and a lowered limit applies at once."""
    seen, why = _seen(ev, "buffer_size")
    if why:
        return why
    problems, d = [], {}
    for key, limit in zip(("trimmed", "lowered"), seen["limits"], strict=True):
        held = list(_held(Path(seen[key])).values())
        total = sum(map(_bytes, held))
        d[key] = {"bytes": total, "limit": limit, "first_chunk": [r.chunks(0)[0][0] for r in held]}
        if not held or total > limit:
            problems.append(f"{key}: {total / 1e6:.1f} MB held in {len(held)} Recordings, the limit is "
                            f"{limit / 1e6:.1f} MB")  # fmt: skip
        elif held[0].chunks(0)[0][0] == 1:
            problems.append(f"{key}: nothing was trimmed from the start")
        problems += _sound(ev, seen[key], key)
    return fail("; ".join(problems), **d) if problems else ok("trimmed to the size limit, at once when lowered", **d)


@check("buffer.floor", platforms=("linux",))
def floor(ev: Evidence) -> Result:
    """On a disk near the 10 GB floor the oldest footage goes and the status warns; with nothing left to trim
    there is no Recording, until there is room again."""
    seen, why = _seen(ev, "buffer_floor")
    if why:
        return why
    problems = []
    if FLOOR_TITLE not in seen["warnings"]:
        problems.append(f"no floor warning: {seen['warnings']}")
    held = list(_held(Path(seen["snapshot"])).values())
    firsts = [r.chunks(0)[0][0] for r in held]
    if not firsts or firsts[0] == 1:
        problems.append(f"the oldest footage wasn't trimmed: first chunks {firsts}")
    problems += _sound(ev, seen["snapshot"], "floor")
    full = seen["full"]
    if full["recording"] or FULL_TITLE not in full["warnings"]:
        problems.append(f"with the disk full: {full}")
    after = recordings(Path(seen["after"]["snapshot"]))
    if not after:
        problems.append("no Recording once there was room again")
    d = {"warnings": seen["warnings"], "full": full, "first_chunks": firsts}
    return fail("; ".join(problems), **d) if problems else ok("trimmed for the floor and said so", **d)


@check("buffer.root_missing", after=_after)
def root_missing(ev: Evidence) -> Result:
    """With the root gone a Game isn't recorded, the status says so and nothing lands elsewhere; with it
    back the next Game is."""
    seen, why = _seen(ev, "buffer_missing")
    if why:
        return why
    problems = []
    gone = seen["gone"]
    if gone["recording"] or MISSING_TITLE not in gone["warnings"]:
        problems.append(f"with the root gone: {gone}")
    if seen["elsewhere"] or seen["made"]:
        problems.append(f"footage elsewhere: {seen['elsewhere']}, the root made anew: {seen['made']}")
    back = seen["back"]
    held = recordings(Path(back["snapshot"]))
    if len(held) != 2 or MISSING_TITLE in back["warnings"]:
        problems.append(f"after it was back: {[r.path.name for r in held]}, warnings {back['warnings']}")
    problems += _sound(ev, back["snapshot"], "missing")
    d = {"gone": gone, "elsewhere": seen["elsewhere"]}
    return fail("; ".join(problems), **d) if problems else ok("no Recording and no stray footage", **d)
