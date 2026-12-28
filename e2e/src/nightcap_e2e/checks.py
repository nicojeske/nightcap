"""The checks e2e/run judges a run by, and how a feature adds its own.

A check judges only what a user could observe: the files under Nightcap's root (found through the pointer
file), the footage in them, and what fakeapp drew and played (its contract, its frame log). Each returns a
Result: `pass`, `fail` (the run fails), `warn` (reported, doesn't fail) or `skip`.

**Adding a feature check** (a PRD build issue does this): write a function taking the run's `Evidence` and
returning a `Result`, register it with `@check("area.name")`, and if the feature needs something done during
the run, give the check `prepare` (before the recorder starts: e.g. write files into the fake Steam),
`during` (while the game runs and the recorder records: e.g. call `nightcap marker` at a known frame) and/or
`after` (once that Recording is finished, the recorder still running: e.g. launch another Game) hooks.
They only run on the check's platforms. All get the live `Run` (see run.py) and may stash what they need
on `run.notes`. Put feature checks in their own module under `nightcap_e2e/features/`; run.py imports every
module there. See e2e/README.md.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from datetime import datetime, timedelta
from functools import cached_property
from pathlib import Path

import numpy as np

from . import fakeapp
from .recording import (
    FORMAT_VERSION,
    INIT_NAME,
    MEDIA_NAME,
    STREAMS,
    TRACK_ROLES,
    Recording,
    bitstream_colours,
    packet_times,
    probe,
    recordings,
)

# --- results and the registry -------------------------------------------------------------------


@dataclass
class Result:
    status: str  # pass | fail | warn | skip
    summary: str
    details: dict = field(default_factory=dict)


def ok(summary: str, **details) -> Result:
    return Result("pass", summary, details)


def fail(summary: str, **details) -> Result:
    return Result("fail", summary, details)


def warn(summary: str, **details) -> Result:
    return Result("warn", summary, details)


def skip(summary: str, **details) -> Result:
    return Result("skip", summary, details)


@dataclass
class Check:
    name: str
    judge: Callable[[Evidence], Result]
    platforms: tuple[str, ...] = ("linux", "windows")
    # Optional hooks into the run, for feature checks: prepare(run) before the recorder starts,
    # during(run) while the game runs and is being recorded, after(run) once that Recording is finished
    # (the recorder still runs: e.g. launch another Game)
    prepare: Callable | None = None
    during: Callable | None = None
    after: Callable | None = None


CHECKS: list[Check] = []


def check(name: str, platforms: tuple[str, ...] = ("linux", "windows"), prepare=None, during=None, after=None):
    def register(fn: Callable[[Evidence], Result]) -> Callable[[Evidence], Result]:
        if any(c.name == name for c in CHECKS):
            raise ValueError(f"check {name!r} registered twice")
        CHECKS.append(Check(name, fn, platforms, prepare, during, after))
        return fn

    return register


# --- what each platform should give ----------------------------------------------------------------


@dataclass(frozen=True)
class Expect:
    fps: int  # the footage's frame rate
    startup_s: float  # most time from the game's first frame to the footage's first frame
    max_gap_ms: float  # most game time between two consecutive footage frames
    min_new: float  # least share of footage frames that show a game frame the previous one didn't
    sync_ms: float  # most A/V offset either way
    level_tol: float = 0.25  # a tone's level may be this far (relative) from the contract's amplitude
    audio_glitches: int = 0  # irregular pulses per Track that only warn (more fail)
    decode_size: tuple[int, int] = (640, 360)


# Nightcap writes 60 fps on both (docs/format.md).
# Linux: fakeapp at 240 fps captured at 60: every footage frame is a new game frame, 16.7 ms apart. The
# session runs at idle priority on a shared desktop, so a hitch of a few frames happens; a gap is longer.
# Windows VM: fakeapp at 30 fps, WGC on a GPU-less VM jitters (the spike: max interval ~78 ms, ~9 % repeats).
# Nightcap's 60 fps footage of it shows each game frame twice, so at most half its frames are new ones; the
# stand-in records at 30.
# The VM runs at idle priority, so a busy host stalls it now and then: every playback stream in it underruns
# at once (fakeapp's sound shifts, 100-250 ms) and the game stops drawing for a while. A stall in the game's
# drawing isn't a gap (video.gaps reads the frame log); a stall or two in its sound only warns.
EXPECT = {
    "linux": Expect(fps=60, startup_s=5, max_gap_ms=100, min_new=0.97, sync_ms=45),
    "windows": Expect(fps=60, startup_s=15, max_gap_ms=200, min_new=0.35, sync_ms=80, audio_glitches=2),
}
WINDOWS_STANDIN_EXPECT = replace(EXPECT["windows"], fps=30, min_new=0.7)


# --- the evidence a run hands the checks ------------------------------------------------------------


@dataclass
class Evidence:
    platform: str
    dir: Path  # runs/<ts>/<platform>: the checks may write analysis there
    root: Path | None  # a copy of Nightcap's root (None: the pointer file was missing)
    pointer: str | None  # what the pointer file says
    appid: int
    launched: datetime  # UTC, when the fake Steam launch started
    exited: datetime  # UTC, when the game had exited
    frame_log: Path | None
    expect: Expect
    notes: dict = field(default_factory=dict)  # from feature hooks

    @cached_property
    def all_recordings(self) -> list[Recording]:
        return recordings(self.root) if self.root else []

    @cached_property
    def recording(self) -> Recording | None:
        mine = [r for r in self.all_recordings if r.appid == self.appid]
        return mine[0] if len(mine) == 1 else None

    @property
    def analysis(self) -> Path:
        return self.dir / "analysis"

    def stream(self, k: int) -> Path:
        assert self.recording
        return self.recording.stream_file(k, self.analysis)

    @cached_property
    def frames(self) -> np.ndarray | None:
        """fakeapp's frame log: rows of (frame, t_us, work_us)."""
        if not self.frame_log or not self.frame_log.exists():
            return None
        return np.loadtxt(self.frame_log, delimiter=",", skiprows=1, dtype=np.int64, ndmin=2)

    @cached_property
    def video(self) -> tuple[np.ndarray, list[fakeapp.FrameCode | None]]:
        """The footage's frame times (s) and what each frame shows."""
        f = self.stream(0)
        codes = fakeapp.decode_video(f, self.expect.decode_size)
        times = np.array(packet_times(f))
        if len(times) != len(codes):  # shouldn't happen; fall back to the nominal rate
            times = np.arange(len(codes)) / self.expect.fps
        self._save("video.json", {"frames": len(codes), "run": fakeapp.frame_run(codes).__dict__})
        return times, codes

    @cached_property
    def audio_starts(self) -> dict[int, float]:
        """Where the Mix and the Game track start (s): of a trimmed Recording at their first AAC frame there,
        up to 21 ms after the video."""
        return {k: float(probe(self.stream(k))["start_time"]) for k in (1, 2)}

    @cached_property
    def tones(self) -> dict[int, dict[str, fakeapp.Tone]]:
        out = {}
        for k in range(1, 6):
            x = fakeapp.read_audio(self.stream(k))
            out[k] = fakeapp.tones(x, 48000)
        self._save(
            "tones.json",
            {STREAMS[k]: {r: _tone_json(t) for r, t in found.items()} for k, found in out.items()},
        )
        return out

    def _save(self, name: str, data) -> None:
        self.analysis.mkdir(parents=True, exist_ok=True)
        (self.analysis / name).write_text(json.dumps(data, indent=2, default=str))


def _tone_json(t: fakeapp.Tone) -> dict:
    return {"level": round(t.level, 4), "pulses": len(t.onsets_ms), "phase_ms": t.phase_ms,
            "bad_intervals": t.bad_intervals, "partial": t.partial}  # fmt: skip


def needs_recording(fn: Callable[[Evidence], Result]) -> Callable[[Evidence], Result]:
    def wrapped(ev: Evidence) -> Result:
        if ev.recording is None:
            return skip("no Recording to judge")
        return fn(ev)

    wrapped.__name__ = fn.__name__
    return wrapped


# --- the Recording on disk ----------------------------------------------------------------------------


@check("recording.pointer")
def pointer(ev: Evidence) -> Result:
    if ev.pointer is None:
        return fail("no pointer file naming Nightcap's root")
    if ev.root is None or not (ev.root / "video").is_dir():
        return fail(f"the pointer file names {ev.pointer}, which has no video/ folder")
    return ok(f"names {ev.pointer}")


@check("recording.found")
def found(ev: Evidence) -> Result:
    recs = ev.all_recordings
    mine = [r for r in recs if r.appid == ev.appid]
    names = [r.path.name for r in recs]
    if len(mine) != 1:
        return fail(f"{len(mine)} Recordings for appid {ev.appid}, want 1", folders=names)
    r = mine[0]
    if r.start is None:
        return fail(f"{r.path.name} isn't bg_<appid>_<YYYYMMDD_HHMMSS>")
    # The name is the UTC time of the first chunk: after the launch, within the startup time
    lo = ev.launched.replace(microsecond=0) - timedelta(seconds=2)
    hi = ev.launched + timedelta(seconds=ev.expect.startup_s + 10)
    if not lo <= r.start <= hi:
        return fail(f"{r.path.name}: named {r.start:%H:%M:%S} UTC, launched {ev.launched:%H:%M:%S.%f} UTC")
    late = (r.start - ev.launched).total_seconds()
    return ok(f"{r.path.name} ({late:+.1f} s after the launch)", folders=names)


@check("recording.layout")
@needs_recording
def layout(ev: Evidence) -> Result:
    r = ev.recording
    problems = []
    counts = {}
    for k in range(6):
        if not (r.path / f"init-stream{k}.m4s").exists():
            problems.append(f"no init-stream{k}.m4s")
        nums = [n for n, _ in r.chunks(k)]
        counts[k] = len(nums)
        if nums and nums != list(range(nums[0], nums[0] + len(nums))):
            problems.append(f"stream {k}: chunk numbers not contiguous")
    if len(set(counts.values())) > 1 or not counts.get(0):
        problems.append(f"chunks per stream differ or are missing: {counts}")
    # a finished Recording has none (docs/format.md); the muxer's own manifest starts with a "."
    extra = [f.name for f in r.path.iterdir() if f.name.endswith(".tmp") or f.name.startswith(".")]
    if extra:
        problems.append(f"leftover temp files: {extra}")
    try:
        reps = r.representations
        if [x.id for x in reps] != list(range(6)):
            problems.append(f"session.mpd has representations {[x.id for x in reps]}, want 0..5")
        for x in reps:
            if x.timescale and abs(x.duration / x.timescale - 3) > 0.01:
                problems.append(f"representation {x.id}: segments of {x.duration / x.timescale} s, want 3")
            if x.init != INIT_NAME or x.media != MEDIA_NAME:
                problems.append(f"representation {x.id}: Steam's segment names expected, got {x.init} / {x.media}")
        if r.mpd.get("type") != "static":
            problems.append(f"session.mpd type={r.mpd.get('type')}, want static for a finished Recording")
        first = min((n for n, _ in r.chunks(0)), default=1)
        for x in reps:
            if x.start_number != first:
                problems.append(f"representation {x.id}: startNumber {x.start_number}, but the first chunk is {first}")
        if abs(r.period_start - (first - 1) * 3) > 0.001:
            problems.append(f"Period start {r.period_start} s, want {(first - 1) * 3} s for first chunk {first}")
    except (OSError, ValueError) as e:  # ET.ParseError is a ValueError
        problems.append(f"session.mpd: {e}")
    info = r.info
    if info is None:
        problems.append("no nightcap.json")
    else:
        for key in ("format", "nightcap", "appid", "game", "start", "streams"):
            if key not in info:
                problems.append(f"nightcap.json lacks {key!r}")
        if info.get("format") != FORMAT_VERSION:
            problems.append(f"nightcap.json format {info.get('format')}, want {FORMAT_VERSION}")
        # to the second, `start` is the folder name's time
        if r.start and not str(info.get("start")).startswith(f"{r.start:%Y-%m-%dT%H:%M:%S}."):
            problems.append(f"nightcap.json start {info.get('start')} isn't the folder's {r.start:%H:%M:%S} UTC")
        if info.get("appid") != ev.appid:
            problems.append(f"nightcap.json appid {info.get('appid')}, want {ev.appid}")
        if {str(k): v for k, v in STREAMS.items()} != info.get("streams"):
            problems.append(f"nightcap.json streams {info.get('streams')}, want {STREAMS}")
    if problems:
        return fail("; ".join(problems), chunks=counts)
    return ok(f"6 streams x {counts[0]} chunks of 3 s, session.mpd and nightcap.json in order", chunks=counts)


# The video codecs docs/format.md allows (H.264 from e2e builds only), with their sample entry
VIDEO_CODECS = {"hevc": "hev1", "av1": "av01", "h264": "avc1"}


@check("recording.codecs")
@needs_recording
def codecs(ev: Evidence) -> Result:
    problems, seen = [], {}
    declared = {x.id: x.codecs for x in ev.recording.representations}
    for k in range(6):
        p = probe(ev.stream(k))
        seen[STREAMS[k]] = {x: p.get(x) for x in ("codec_name", "profile", "sample_rate", "channels", "r_frame_rate")}
        if k == 0:
            prefix = VIDEO_CODECS.get(p.get("codec_name"))
            if prefix is None:
                problems.append(f"video is {p.get('codec_name')}")
            elif p.get("codec_tag_string") != prefix:
                problems.append(f"video is tagged {p.get('codec_tag_string')}, want {prefix}")
            elif not declared.get(0, "").startswith(f"{prefix}."):
                problems.append(f"session.mpd says video codecs={declared.get(0)!r}, want {prefix}.…")
            num, _, den = (p.get("r_frame_rate") or "0/1").partition("/")
            if abs(int(num) / int(den or 1) - ev.expect.fps) > 0.5:
                problems.append(f"video at {p.get('r_frame_rate')} fps, want {ev.expect.fps}")
        elif (p.get("codec_name"), p.get("profile"), p.get("sample_rate"), p.get("channels")) != (
            "aac",
            "LC",
            "48000",
            2,
        ):
            problems.append(f"{STREAMS[k]}: {p.get('codec_name')} {p.get('profile')} {p.get('sample_rate')} Hz "
                            f"{p.get('channels')} ch, want AAC LC 48000 Hz stereo")  # fmt: skip
        if k and declared.get(k) != "mp4a.40.2":
            problems.append(f"session.mpd says {STREAMS[k]} codecs={declared.get(k)!r}, want mp4a.40.2")
    return fail("; ".join(problems), streams=seen) if problems else ok("video + 5 x AAC-LC 48 kHz stereo", streams=seen)


@check("recording.duration")
@needs_recording
def duration(ev: Evidence) -> Result:
    """The footage covers the game from shortly after its first frame to its last, and every stream is as
    long as the video."""
    # of a trimmed Recording (--soak) the streams' timestamps start where the footage does
    trimmed = ev.recording.period_start
    durs = {STREAMS[k]: probe(ev.stream(k))["format_duration"] - trimmed for k in range(6)}
    v = durs["video"]
    problems = [f"{n} is {d:.2f} s, the video {v:.2f} s" for n, d in durs.items() if abs(d - v) > 0.15]
    if abs(ev.recording.mpd_duration - v) > 0.5:
        problems.append(f"session.mpd says {ev.recording.mpd_duration:.1f} s, the video is {v:.2f} s")
    _, codes = ev.video
    shown = [c.time_ms for c in codes if c]
    details = {"streams_s": durs}
    if ev.frames is not None and shown:
        first_game, last_game = ev.frames[0, 1] / 1000, ev.frames[-1, 1] / 1000
        late, early = shown[0] - first_game, last_game - shown[-1]
        details |= {"first_frame_late_ms": late, "stopped_early_ms": early}
        if late > ev.expect.startup_s * 1000 and not trimmed:
            problems.append(f"the footage starts {late / 1000:.1f} s after the game's first frame")
        if early > 1000:
            problems.append(f"the footage ends {early / 1000:.1f} s before the game's last frame")
        summary = f"{v:.1f} s; starts {late / 1000:.2f} s into the game, ends {early / 1000:.2f} s before its end"
    else:
        summary = f"{v:.1f} s (no frame log to compare with)"
    return fail("; ".join(problems), **details) if problems else ok(summary, **details)


# --- video -------------------------------------------------------------------------------------------


@check("video.decodes")
@needs_recording
def decodes(ev: Evidence) -> Result:
    """Every frame shows a whole game frame, in order. Before the game's first present a captured window
    shows whatever it was created with (on Windows, white), so a short lead-in of those is allowed."""
    _, codes = ev.video
    if not codes:
        return fail("no video frames")
    lead = next((i for i, c in enumerate(codes) if c), len(codes))
    run = fakeapp.frame_run(codes[lead:])
    d = run.__dict__ | {"lead_in": lead}
    problems = []
    if lead > 2 * ev.expect.fps:
        problems.append(f"the first {lead} frames don't decode")
    if run.undecodable or run.backwards:
        problems.append(f"{run.undecodable} of {len(codes) - lead} frames don't decode, {run.backwards} go backwards")
    if problems:
        return fail("; ".join(problems), **d)
    lead_note = f" (after {lead} blank lead-in frames)" if lead else ""
    return ok(f"all {len(codes) - lead} frames decode{lead_note}, game frames {run.first}..{run.last}", **d)


def _steps(ev: Evidence):
    times, codes = ev.video
    pairs = [(t, c) for t, c in zip(times, codes, strict=True) if c]
    if len(pairs) < 2:
        return None
    t = np.array([p[0] for p in pairs])
    game_ms = np.array([p[1].time_ms for p in pairs], float)
    frame = np.array([p[1].frame for p in pairs])
    return t, game_ms, frame


@check("video.frame_rate")
@needs_recording
def frame_rate(ev: Evidence) -> Result:
    """The footage runs at the expected rate, and nearly every footage frame is a new game frame."""
    s = _steps(ev)
    if s is None:
        return fail("fewer than 2 decodable frames")
    t, _, frame = s
    span = t[-1] - t[0]
    rate = (len(t) - 1) / span if span > 0 else 0
    new = float((np.diff(frame) > 0).mean())
    d = {"footage_fps": round(rate, 2), "new_frame_share": round(new, 4)}
    problems = []
    if abs(rate - ev.expect.fps) > 0.02 * ev.expect.fps:
        problems.append(f"footage at {rate:.2f} fps, want {ev.expect.fps}")
    if new < ev.expect.min_new:
        problems.append(f"only {new:.1%} of frames show a new game frame (want >= {ev.expect.min_new:.0%})")
    if ev.frames is not None and len(ev.frames) > 1:
        gspan = (ev.frames[-1, 1] - ev.frames[0, 1]) / 1e6
        d["game_fps"] = round((len(ev.frames) - 1) / gspan, 1) if gspan > 0 else None
    summary = f"{rate:.2f} fps, {new:.1%} new game frames" + (
        f" (game at {d['game_fps']} fps)" if "game_fps" in d else ""
    )
    return fail("; ".join(problems), **d) if problems else ok(summary, **d)


@check("video.gaps")
@needs_recording
def gaps(ev: Evidence) -> Result:
    """No stretch of the game is missing: between two consecutive footage frames, the game frames the
    footage didn't show cover at most max_gap_ms of game time. Judged by fakeapp's frame code and frame log,
    not by the footage's cadence: if the game itself stalls (the VM does, under host load), nothing is
    missing, because there was nothing to show."""
    s = _steps(ev)
    if s is None:
        return fail("fewer than 2 decodable frames")
    t, game_ms, frame = s
    log = ev.frames
    if log is not None and len(log) and (log[:, 0] == np.arange(len(log))).all():
        rendered_ms = log[:, 1] / 1000

        def missing(i: int) -> float:  # game time from the first unshown frame to the next shown one
            f1, f2 = frame[i], frame[i + 1]
            if f2 <= f1 + 1 or f2 >= len(rendered_ms):
                return 0.0
            return float(rendered_ms[f2] - rendered_ms[f1 + 1])

        step = np.array([missing(i) for i in range(len(frame) - 1)])
        basis = "unshown game frames (frame log)"
    else:
        step = np.diff(game_ms)
        basis = "game time between frames (no frame log)"
    bad = np.flatnonzero(step > ev.expect.max_gap_ms)
    worst = float(step.max()) if len(step) else 0.0
    d = {"basis": basis, "max_missing_ms": round(worst, 1), "p99_missing_ms": round(float(np.percentile(step, 99)), 1),
         "max_game_step_ms": float(np.diff(game_ms).max()), "gaps": len(bad),
         "at_s": [round(float(t[i]), 2) for i in bad[:20]], "missing_ms": [round(float(step[i]), 1) for i in bad[:20]]}  # fmt: skip
    if len(bad):
        return fail(f"{len(bad)} gaps over {ev.expect.max_gap_ms:.0f} ms (worst {worst:.0f} ms missing, "
                    f"at {d['at_s'][0]:.1f} s)", **d)  # fmt: skip
    return ok(f"no gaps: at most {worst:.0f} ms of game time unshown between frames", **d)


BT709 = {"color_range": "tv", "color_space": "bt709", "color_transfer": "bt709", "color_primaries": "bt709"}


@check("video.colour_tags")
@needs_recording
def colour_tags(ev: Evidence) -> Result:
    """The bitstream says what the container says: BT.709, limited range."""
    if ev.notes.get("recorder") != "nightcap":
        return skip("the stand-in encodes RGB, which NVENC turns into BT.601")
    tags = bitstream_colours(ev.stream(0))
    wrong = {k: tags.get(k) for k, v in BT709.items() if tags.get(k) != v}
    if wrong:
        return fail(f"the bitstream says {wrong}, want BT.709 in the limited range", tags=tags)
    return ok("the bitstream says BT.709, limited range", tags=tags)


# --- audio -------------------------------------------------------------------------------------------


def _level_ok(ev: Evidence, level: float) -> bool:
    amp = fakeapp.contract()["audio"]["amplitude"]
    return abs(level - amp) <= ev.expect.level_tol * amp


def _unwritten(ev: Evidence) -> list[str]:
    """The four Tracks the recorder under test doesn't write (its adapter declares what it writes)."""
    written = ev.notes.get("tracks")
    return [] if written is None else [STREAMS[k] for k, role in TRACK_ROLES.items() if role not in written]


def _needs_tracks(fn: Callable[[Evidence], Result]) -> Callable[[Evidence], Result]:
    def wrapped(ev: Evidence) -> Result:
        missing = _unwritten(ev)
        return skip(f"the recorder writes no {', '.join(missing)} Track") if missing else fn(ev)

    wrapped.__name__ = fn.__name__
    return wrapped


@check("audio.tracks")
@needs_recording
@_needs_tracks
def tracks(ev: Evidence) -> Result:
    """Each Track holds its own source's tone, at the level it was played, and nothing else."""
    problems, d = [], {}
    for k, role in TRACK_ROLES.items():
        found = ev.tones[k]
        d[STREAMS[k]] = {r: round(t.level, 3) for r, t in found.items()}
        if role not in found:
            problems.append(f"{STREAMS[k]} track lacks the {role} tone")
        elif not _level_ok(ev, found[role].level):
            problems.append(f"{STREAMS[k]} track: {role} tone at {found[role].level:.3f}")
        extra = set(found) - {role}
        if extra:
            problems.append(f"{STREAMS[k]} track also holds {sorted(extra)}")
    return fail("; ".join(problems), levels=d) if problems else ok("each Track holds exactly its own tone", levels=d)


@check("audio.mix")
@needs_recording
@_needs_tracks
def mix(ev: Evidence) -> Result:
    found = ev.tones[1]
    want = set(TRACK_ROLES.values())
    d = {r: round(t.level, 3) for r, t in found.items()}
    problems = []
    if set(found) != want:
        problems.append(f"the Mix holds {sorted(found)}, want {sorted(want)}")
    problems += [f"{r} at {t.level:.3f} in the Mix" for r, t in found.items() if not _level_ok(ev, t.level)]
    return fail("; ".join(problems), levels=d) if problems else ok("the Mix holds all four tones", levels=d)


@check("audio.continuity")
@needs_recording
def continuity(ev: Evidence) -> Result:
    """No dropouts: every Track's pulses keep their period, and only the first and last can be cut. In the
    VM a host stall makes every playback stream underrun at once; up to `audio_glitches` per Track warn.
    A Track whose source (fakeapp) reported underruns of its own only warns: the gap was in what it played.

    For a recorder without the four Tracks, the Mix is judged instead: the pulses of everything that plays on
    the default output (the mic doesn't)."""
    worst, d = 0, {}
    excused = {r: n for r, n in ev.notes.get("fixture_underruns", {}).items() if n}
    if _unwritten(ev):
        sources = {role: (1, role) for role in TRACK_ROLES.values() if role != "mic"}
    else:
        sources = {STREAMS[k]: (k, role) for k, role in TRACK_ROLES.items()}
    roles, absent = {}, []
    for name, (k, role) in sources.items():
        t = ev.tones[k].get(role)
        if t is None:
            if k == 1:
                absent.append(role)
            continue  # audio.tracks reports it
        glitches = t.bad_intervals + max(t.partial - 2, 0)
        if role not in excused:
            worst = max(worst, glitches)
        roles[name] = role
        d[name] = {"pulses": len(t.onsets_ms), "bad_intervals": t.bad_intervals, "partial": t.partial,
                   "at_s": [round(float(t.onsets_ms[i]) / 1000, 2) for i in
                            np.flatnonzero(np.abs(np.diff(t.onsets_ms) - 1000) > 2)][:10]}  # fmt: skip
    if absent:
        return fail(f"the Mix lacks the {', '.join(absent)} tone", **d)
    glitchy = {n: x for n, x in d.items() if x["bad_intervals"] or x["partial"] > 2}
    lines = [f"{n}: {x['bad_intervals']} irregular intervals, {x['partial']} cut pulses" for n, x in glitchy.items()]
    load = ev.notes.get("host_load")
    if excused:
        d["fixture_underruns"] = excused
    if worst > ev.expect.audio_glitches:
        return fail("; ".join(lines), **d)
    if glitchy:
        why = []
        if worst:
            why.append(f"within {ev.expect.audio_glitches} per Track")
        if excused.keys() & {roles[n] for n in glitchy}:
            why.append(f"fakeapp itself underran: {excused}")
        return warn("; ".join(lines) + f" ({'; '.join(why)}; host load {load})", **d)
    return ok(f"no dropouts in {'the Mix' if _unwritten(ev) else 'any Track'}", **d)


@check("av.sync")
@needs_recording
def sync(ev: Evidence) -> Result:
    """Picture and Game track agree on the game's clock (the Mix, for a recorder without the Tracks).

    Each footage frame shows the game time it was rendered at, so the video says which game time plays at
    footage time t (median over frames). The Game track's pulses say the same for the sound (where the game's
    t = 0 falls, mod the pulse period). The difference is the A/V offset: positive means the sound lags."""
    s = _steps(ev)
    k = 1 if _unwritten(ev) else 2
    game = ev.tones[k].get("game")
    if s is None or game is None or game.phase_ms is None:
        return skip(f"needs decodable video and the game tone in the {STREAMS[k]} track")
    t, game_ms, frame = s
    first = np.concatenate([[True], np.diff(frame) > 0])  # the first footage frame showing each game frame
    video_offset = float(np.median(game_ms[first] - t[first] * 1000))  # game time - footage time
    period = fakeapp.contract()["audio"]["pulse"]["period_ms"]
    audio_offset = -(ev.audio_starts[k] * 1000 + game.phase_ms)  # game time - footage time, mod period
    lag = (video_offset - audio_offset + period / 2) % period - period / 2
    d = {"audio_lag_ms": round(lag, 1), "video_offset_ms": round(video_offset, 1), "phase_ms": game.phase_ms}
    if abs(lag) > ev.expect.sync_ms:
        return fail(f"sound {'lags' if lag > 0 else 'leads'} picture by {abs(lag):.0f} ms "
                    f"(limit {ev.expect.sync_ms:.0f})", **d)  # fmt: skip
    return ok(f"sound {'lags' if lag > 0 else 'leads'} picture by {abs(lag):.0f} ms", **d)


def judge(ev: Evidence, extra: list[Check] | None = None) -> list[tuple[str, Result]]:
    out = []
    for c in CHECKS + (extra or []):
        if ev.platform not in c.platforms:
            continue
        try:
            res = c.judge(ev)
        except Exception as e:  # noqa: BLE001 - a crashing check is a failed check, not a crashed run
            res = Result("fail", f"the check crashed: {type(e).__name__}: {e}")
        out.append((c.name, res))
    return out


# --- regression numbers (Linux) -------------------------------------------------------------------------


@check("regression.overhead", platforms=("linux",))
def regression(ev: Evidence) -> Result:
    from . import metrics

    m = ev.notes.get("metrics")
    if not m:
        return skip("no regression numbers from this run")
    base = ev.notes.get("baseline")
    shown = {k: m.get(k) for k in ("recorder_cpu_s_per_min", "recorder_peak_rss_mb", "layer_cost_us_p50")}
    if base is None:
        return skip(f"no baseline yet (e2e/run linux --update-baseline writes one); this run: {shown}", metrics=m)
    status, lines, details = metrics.compare(m, base)
    summary = "; ".join(lines) if lines else f"within 20 % of the baseline: {shown}"
    return Result(status, summary, {"metrics": details})


@check("soak.memory", platforms=("linux",))
def soak_memory(ev: Evidence) -> Result:
    """With --soak: the recorder's memory, swapped out or not (RSS + swap), grows less than 20 MB after its first
    10 minutes."""
    series = ev.notes.get("memory_series")
    if not ev.notes.get("soak"):
        return skip("not a soak run (--soak)")
    later = [(t, rss + swap, swap) for t, rss, swap in series or [] if t >= 600]
    if len(later) < 2:
        return fail("the soak ran less than 10 minutes")
    _, at_10min, swap_at_10min = later[0]
    growth = max(m for _, m, _ in later) - at_10min
    d = {"memory_at_10min_mb": round(at_10min, 1), "swap_at_10min_mb": swap_at_10min,
         "peak_swap_mb": max(s for _, _, s in later), "growth_mb": round(growth, 1)}  # fmt: skip
    if growth >= 20:
        return fail(f"RSS + swap grew {growth:.0f} MB after the first 10 minutes", **d)
    return ok(f"RSS + swap grew {growth:.1f} MB after the first 10 minutes", **d)
