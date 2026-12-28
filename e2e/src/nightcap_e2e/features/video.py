"""The video settings and what they make of a Game: Quality and AV1, HDR tone mapping, the colour tags, and a
PC without NVENC. All but the colour tags of the run's own Recording launch more Games after it, on Linux."""

from __future__ import annotations

import json
import subprocess
import time

import numpy as np

from .. import fakeapp
from ..checks import Evidence, Result, check, fail, ok, skip
from ..recording import Recording
from ..session import GAME_START_S
from . import again

SIZE = ("--size", "2560x1440", "--fps", "240", "--no-audio")
AV1_APPID, HDR_APPID, QUALITY_APPID, NVENC_APPID, FAST_APPID = 4000011, 4000012, 4000013, 4000014, 4000015
QUALITY_S = 15
# a Game presenting as fast as it goes: CS2 does several hundred frames a second
FAST = ("--size", "2560x1440", "--fps", "0", "--no-audio")
FAST_S = 20
MIN_FAST_FPS = 200
MAX_REPEATS = 0.005
# the Game itself stalled when it took this long for its next frame: nothing new to show
STALL_US = 10_000
VIDEO_FRAME_US = 1_000_000 // 60
NO_NVENC = "Nightcap can't record: no NVENC"
# what a game records of 2560x1440 at Standard: about 3 Mbit/s per megapixel
STANDARD_BPS = 2560 * 1440 * 3


def _settings(r, **video) -> None:
    """Puts `video` into Nightcap's settings file, as its window would."""
    path = r.session.home / ".config/nightcap/settings.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    settings = json.loads(path.read_text()) if path.exists() else {}
    path.write_text(json.dumps(settings | video))


def _av1(r) -> dict:
    _settings(r, codec="av1", quality="standard")
    try:
        return again.launch(r, "av1", AV1_APPID, r.app, 20, *SIZE)
    finally:
        _settings(r, codec="hevc")


def _hdr(r) -> dict:
    return again.launch(r, "hdr", HDR_APPID, r.app, 15, *SIZE, "--hdr")


def _quality(r) -> dict:
    """Three Recordings of footage that fills any bit rate. The quality is changed while the first two run."""
    plan = [("standard", "high"), ("high", "low"), ("low", "standard")]
    _settings(r, quality="standard")
    seen = {"rc": 0, "appid": QUALITY_APPID, "folders": []}
    for now, later in plan:

        def change(r, later=later):
            time.sleep(6)
            _settings(r, quality=later)

        before = set(again.recordings(r))
        one = again.launch(
            r, "quality", QUALITY_APPID, r.app, QUALITY_S, *SIZE, "--noise", "--patches", during=change
        )  # fmt: skip
        seen["rc"] = seen["rc"] or one["rc"]
        seen["folders"].append((now, sorted(set(again.recordings(r)) - before)))
    return seen


def _high_fps(r) -> dict:
    return again.launch(r, "high_fps", FAST_APPID, r.app, FAST_S, *FAST)


def _no_nvenc(r) -> dict:
    """Nightcap with an NVENC library that can't be loaded, which a later run finds mended."""
    s, rec = r.session, r.recorder
    broken = s.home / "e2e/broken-nvenc"
    broken.mkdir()
    (broken / "libnvidia-encode.so.1").write_bytes(b"")
    log = r.dir / "logs/recorder-no-nvenc.log"
    rec.stop()
    rec.start(s, log, env={"LD_LIBRARY_PATH": f"{s.inside_home}/e2e/broken-nvenc"})
    try:
        rec.wait_ready()
        before = again.recordings(r)
        seen = {"runs": []}
        for _ in range(2):
            run = {"warned": False}

            def watch(game, run=run):
                deadline = time.monotonic() + GAME_START_S
                while time.monotonic() < deadline and not run["warned"] and game.poll() is None:
                    run["warned"] = NO_NVENC in [w["title"] for w in rec.status().get("warnings", [])]
                    time.sleep(0.2)

            cmd = (r.app, *SIZE, "--duration", "10")
            with (
                open(r.dir / "logs/no-nvenc-game.log", "a") as out,
                again.running_game(s, NVENC_APPID, *cmd, runtime=True, stderr=out) as game,
            ):
                watch(game)
                game.wait(GAME_START_S + 30)
            run["status"] = rec.status()
            seen["runs"].append(run)
        time.sleep(1)
        seen["new_recordings"] = sorted(set(again.recordings(r)) - set(before))
        text = log.read_text(errors="replace")
        seen["attempts"] = text.count("no NVENC: this run")
        seen["notified"] = text.count(f"warning: {NO_NVENC}")
        (broken / "libnvidia-encode.so.1").unlink()
        mended = again.launch(r, "no_nvenc", NVENC_APPID, r.app, 14, *SIZE)
        seen["mended"] = {"rc": mended["rc"], "new": sorted(set(again.recordings(r)) - set(before))}
        seen["warnings_after"] = [w["title"] for w in rec.status().get("warnings", [])]
        return seen
    finally:
        rec.stop()
        rec.start(s, r.dir / "logs/recorder-after-nvenc.log")
        rec.wait_ready()


def _after(r) -> None:
    for key, run in (
        ("high_fps", _high_fps),
        ("av1", _av1),
        ("hdr", _hdr),
        ("quality", _quality),
        ("no_nvenc", _no_nvenc),
    ):
        again.scenario(r, key, run)


# --- colour --------------------------------------------------------------------------------------------


def patch_colours(rec: Recording, analysis) -> dict[str, np.ndarray]:
    """Each of fakeapp's colour patches as the footage shows it (RGB, read as BT.709), a few frames in."""
    w, h = 640, 360
    r = subprocess.run(
        ["ffmpeg", "-v", "error", "-ss", "4", "-i", rec.stream_file(0, analysis), "-frames:v", "5", "-vf",
         f"scale={w}:{h}:in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24", "-f", "rawvideo", "-"],
        capture_output=True, check=True,
    )  # fmt: skip
    frames = np.frombuffer(r.stdout, np.uint8).reshape(-1, h, w, 3)
    video = fakeapp.contract()["video"]
    (cols, rows), patches = video["grid"], video["patches"]
    top, bottom = patches["rows"]
    out = {}
    for p in patches["items"]:
        x0, x1 = (p["col"] + 0.5) * w / cols, (p["col"] + patches["width"] - 0.5) * w / cols
        y0, y1 = (top + 0.5) * h / rows, (bottom - 0.5) * h / rows
        out[p["name"]] = frames[:, int(y0) : int(y1), int(x0) : int(x1)].mean(axis=(0, 1, 2))
    return out


def _sdr_patches(colours: dict) -> list[str]:
    """The patches no brighter than SDR white, against what sRGB says they are."""
    problems = []
    for p in fakeapp.contract()["video"]["patches"]["items"]:
        if "srgb" in p and np.abs(colours[p["name"]] - p["srgb"]).max() > 8:
            problems.append(f"{p['name']} is {colours[p['name']].round().tolist()}, want {p['srgb']}")
    return problems


def _rounded(colours: dict) -> dict:
    return {k: v.round().tolist() for k, v in colours.items()}


def _seen(ev: Evidence, key: str):
    """(the scenario's notes, None), or (None, the Result that says why there are none)."""
    seen = ev.notes.get(key)
    if seen is None:
        return None, skip("only Nightcap has the video settings")
    if "error" in seen:
        return None, fail(seen["error"])
    if seen.get("rc"):
        return None, fail(f"the Game exited with {seen['rc']}")
    return seen, None


@check("video.hdr_colours", platforms=("linux",), after=_after)
def hdr_colours(ev: Evidence) -> Result:
    """HDR footage stays in range: what is no brighter than SDR white keeps its colour, white and the
    highlights roll off below the clip and stay apart, and a bright red stays red."""
    _, why = _seen(ev, "hdr")
    if why:
        return why
    rec = again.evidence_of(ev, "hdr").recording
    if rec is None:
        return fail("no Recording of the HDR Game")
    c = patch_colours(rec, ev.dir / "hdr/patches")
    problems = _sdr_patches(c)
    white, bright, peak = (c[n].mean() for n in ("white", "bright", "peak"))
    if not 225 <= white <= 248:
        problems.append(f"SDR white at 203 nits is {white:.0f}, want 225..248")
    if not (bright >= white + 4 and peak >= bright):
        problems.append(f"highlights aren't apart: {white:.0f}, {bright:.0f} (406 nits), {peak:.0f} (1000 nits)")
    r, g, b = c["peak_red"]
    if not (r >= 225 and g <= 45 and b <= 45):
        problems.append(f"the bright red is ({r:.0f}, {g:.0f}, {b:.0f})")
    d = _rounded(c)
    return fail("; ".join(problems), patches=d) if problems else ok(
        f"colours hold; white {white:.0f}, 406 nits {bright:.0f}, 1000 nits {peak:.0f}", patches=d
    )  # fmt: skip


@check("video.sdr_colours", platforms=("linux",), after=_after)
def sdr_colours(ev: Evidence) -> Result:
    """SDR footage keeps the game's colours (read as BT.709, as it says)."""
    _, why = _seen(ev, "quality")
    if why:
        return why
    mine = [r for r in ev.all_recordings if r.appid == QUALITY_APPID]
    if not mine:
        return fail("no Recording to judge")
    c = patch_colours(mine[0], ev.dir / "quality/patches")
    problems = _sdr_patches(c)
    d = _rounded(c)
    return fail("; ".join(problems), patches=d) if problems else ok("the patches keep their colours", patches=d)


# --- quality -------------------------------------------------------------------------------------------


def chunk_rates(rec: Recording) -> list[float]:
    """The video's bit rate in each whole chunk, the first left out (the rate control settles in it)."""
    return [f.stat().st_size * 8 / 3 for _, f in rec.chunks(0)[1:-1]]


@check("video.quality", platforms=("linux",), after=_after)
def quality(ev: Evidence) -> Result:
    """Low and High record about half and one and a half of Standard's video bit rate, and a change during a
    Recording leaves it as it was and applies to the next."""
    seen, why = _seen(ev, "quality")
    if why:
        return why
    by_name = {r.path.name: r for r in ev.all_recordings}
    rates, targets, problems = {}, {}, []
    for name, folders in seen["folders"]:
        if len(folders) != 1:
            return fail(f"{len(folders)} Recordings of the {name} run", folders=seen["folders"])
        rec = by_name[folders[0]]
        chunks = chunk_rates(rec)
        if len(chunks) < 3:
            return fail(f"the {name} Recording has only {len(chunks)} whole chunks to measure")
        rates[name] = float(np.mean(chunks))
        targets[name] = int(rec.mpd.find(".//{*}Representation").get("bandwidth"))
        # the quality was changed during the first chunks: the later ones still have the old rate
        if not 0.8 <= np.mean(chunks[1:]) / chunks[0] <= 1.2:
            problems.append(f"the {name} Recording changed its rate: {[round(x / 1e6, 1) for x in chunks]} Mbit/s")
    for name, factor in (("low", 0.5), ("standard", 1.0), ("high", 1.5)):
        if targets[name] != int(STANDARD_BPS * factor):
            problems.append(f"{name}: session.mpd says {targets[name]} bit/s, want {int(STANDARD_BPS * factor)}")
    for name, factor in (("low", 0.5), ("high", 1.5)):
        ratio = rates[name] / rates["standard"]
        if not 0.8 * factor <= ratio <= 1.2 * factor:
            problems.append(f"{name} records {ratio:.2f}x Standard's bit rate, want about {factor}x")
    d = {"mbit_s": {k: round(v / 1e6, 2) for k, v in rates.items()}, "targets": targets}
    if problems:
        return fail("; ".join(problems), **d)
    return ok("Low, Standard, High: " + ", ".join(f"{rates[n] / 1e6:.1f}" for n in ("low", "standard", "high"))
              + " Mbit/s; a change waited for the next Recording", **d)  # fmt: skip


def missed_frames(codes: list, rendered_us: np.ndarray) -> tuple[list[int], int]:
    """The footage frames that repeat the one before though the game had drawn another (indexes), and how many
    footage frames could have: those after a decodable one. `rendered_us` is when the game began each of its
    frames, by number. A stall that began within a video frame of the picture shown is the game's: what it drew
    just before the stall was too early for the next video frame."""
    missed, judged = [], 0
    for i in range(1, len(codes)):
        a, b = codes[i - 1], codes[i]
        if a is None or b is None:
            continue
        judged += 1
        f = a.frame
        if b.frame != f or f + 1 >= len(rendered_us):
            continue
        soon = np.searchsorted(rendered_us, rendered_us[f] + VIDEO_FRAME_US, side="right")
        if np.diff(rendered_us[f : soon + 1]).max() < STALL_US:
            missed.append(i)
    return missed, judged


@check("video.high_fps_repeats", platforms=("linux",), after=_after)
def high_fps_repeats(ev: Evidence) -> Result:
    """A Game that presents far above 60 fps gives nearly every video frame a new picture."""
    _, why = _seen(ev, "high_fps")
    if why:
        return why
    fast = again.evidence_of(ev, "high_fps")
    if fast.recording is None:
        return fail("no Recording of the uncapped Game")
    log = fast.frames
    if log is None or len(log) < 2 or not (log[:, 0] == np.arange(len(log))).all():
        return fail("no frame log of the uncapped Game")
    game_fps = (len(log) - 1) / ((log[-1, 1] - log[0, 1]) / 1e6)
    missed, judged = missed_frames(fast.video[1], log[:, 1])
    if not judged:
        return fail("no decodable video frames")
    share = len(missed) / judged
    d = {"game_fps": round(game_fps), "frames": judged, "missed": len(missed), "missed_share": round(share, 4),
         "at_frame": missed[:20]}  # fmt: skip
    said = f"{share:.2%} of {judged} frames repeat (game at {game_fps:.0f} fps)"
    if game_fps < MIN_FAST_FPS:
        return fail(f"the game only reached {game_fps:.0f} fps", **d)
    return fail(f"{said}, want < {MAX_REPEATS:.1%}", **d) if share >= MAX_REPEATS else ok(said, **d)


@check("video.av1_codecs", platforms=("linux",), after=_after)
def av1_codecs(ev: Evidence) -> Result:
    _, why = _seen(ev, "av1")
    if why:
        return why
    rec = again.evidence_of(ev, "av1").recording
    if rec is None:
        return fail("no Recording with AV1 chosen")
    codecs = rec.representations[0].codecs
    bandwidth = int(rec.mpd.find(".//{*}Representation").get("bandwidth"))
    if not codecs.startswith("av01.") or bandwidth != STANDARD_BPS * 7 // 10:
        return fail(f"codecs {codecs!r} at {bandwidth} bit/s, want av01 at {STANDARD_BPS * 7 // 10}")
    return ok(f"{codecs} at {bandwidth} bit/s")


@check("video.no_nvenc", platforms=("linux",), after=_after)
def no_nvenc(ev: Evidence) -> Result:
    """Without NVENC a run isn't recorded and says why, once; the next Game start tries again."""
    seen, why = _seen(ev, "no_nvenc")
    if why:
        return why
    problems = []
    if not all(r["warned"] for r in seen["runs"]):
        problems.append(f"no warning {NO_NVENC!r} in `nightcap status`")
    if seen["new_recordings"]:
        problems.append(f"recorded anyway: {seen['new_recordings']}")
    if seen["attempts"] != 2 or seen["notified"] != 1:
        problems.append(f"{seen['attempts']} attempts and {seen['notified']} notification(s), want 2 and 1")
    if seen["mended"]["rc"] or len(seen["mended"]["new"]) != 1:
        problems.append(f"the run after NVENC came back gave {seen['mended']['new']}")
    if NO_NVENC in seen["warnings_after"]:
        problems.append("the warning stayed after a Recording")
    return fail("; ".join(problems)) if problems else ok("no Recording, one warning, tried again at the next start")


# the Recordings of the AV1 and the HDR Game pass what every Recording passes
for _original in again.recording_checks():
    for _key in ("av1", "hdr"):
        again.judge_again(_key, _key, _original, _after)
