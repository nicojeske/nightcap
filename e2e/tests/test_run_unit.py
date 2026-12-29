"""e2e/run's pure parts, without a session or the VM: reading a Recording, the checks, the regression
comparison, the runs folder and the lock."""

import json
import subprocess
import time
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from nightcap_e2e import checks, fakeapp, metrics, recording
from nightcap_e2e import run as R
from nightcap_e2e.checks import EXPECT, Evidence
from nightcap_e2e.features import late_voice as late_voice_feature
from nightcap_e2e.features import video as video_feature

APPID = 4000001


def evidence(tmp_path: Path, root: Path | None, launched: datetime, platform: str = "linux", **notes) -> Evidence:
    return Evidence(platform, tmp_path / "run", root, str(root), APPID, launched, launched + timedelta(seconds=20),
                    None, EXPECT[platform], notes)  # fmt: skip


def dash_recording(root: Path, name: str, seconds: int = 7, video: tuple[str, ...] = ("libx264",)) -> Path:
    """A small Recording in the decided layout, from ffmpeg's test sources (not fakeapp's content)."""
    folder = root / "video" / name
    folder.mkdir(parents=True)
    inputs = ["-f", "lavfi", "-i", f"testsrc2=size=320x180:rate=60:duration={seconds}"]
    for hz in (600, 600, 2200, 1000, 1500):
        inputs += ["-f", "lavfi", "-i", f"sine=frequency={hz}:sample_rate=48000:duration={seconds}"]
    subprocess.run(
        ["ffmpeg", "-v", "error", *inputs, *[a for k in range(6) for a in ("-map", str(k))],
         "-c:v", *video, "-g", "180", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ac", "2", "-ar", "48000",
         "-f", "dash", "-seg_duration", "3", "-use_template", "1", "-use_timeline", "0",
         "-init_seg_name", "init-stream$RepresentationID$.m4s",
         "-media_seg_name", "chunk-stream$RepresentationID$-$Number%05d$.m4s",
         "-adaptation_sets", " ".join(f"id={k},streams={'v' if k == 0 else k}" for k in range(6)),
         str(folder / "session.mpd")],
        check=True,
    )  # fmt: skip
    info = {"format": 1, "nightcap": "test", "appid": APPID, "game": "Nightcap Fake Game",
            "start": "2026-12-20T17:00:00.000Z", "streams": {str(k): v for k, v in recording.STREAMS.items()}}  # fmt: skip
    (folder / "nightcap.json").write_text(json.dumps(info))
    return folder


# --- reading a Recording ----------------------------------------------------------------------


def test_iso_duration():
    assert recording.iso_duration("PT17.4S") == pytest.approx(17.4)
    assert recording.iso_duration("PT1H2M3S") == 3723
    with pytest.raises(ValueError):
        recording.iso_duration("17 s")


def test_recording_name_and_chunks(tmp_path):
    d = tmp_path / "video" / f"bg_{APPID}_20261220_172802"
    d.mkdir(parents=True)
    for n in (2, 10, 1):
        (d / f"chunk-stream3-{n:05d}.m4s").write_bytes(b"")
    (d / "chunk-stream3-00004.m4s.tmp").write_bytes(b"")
    r = recording.recordings(tmp_path)[0]
    assert r.appid == APPID and r.start == datetime(2026, 12, 20, 17, 28, 2, tzinfo=UTC)
    assert [n for n, _ in r.chunks(3)] == [1, 2, 10] and r.chunks(0) == []
    assert recording.Recording(tmp_path / "bg_1_2026").appid is None


# --- the checks on a Recording on disk ---------------------------------------------------------


def test_layout_and_codecs_pass_on_the_decided_layout(tmp_path):
    root = tmp_path / "root"
    dash_recording(root, f"bg_{APPID}_20261220_170000")
    ev = evidence(tmp_path, root, datetime(2026, 12, 20, 16, 59, 59, tzinfo=UTC))
    assert checks.found(ev).status == "pass"
    assert checks.pointer(ev).status == "pass"
    res = checks.layout(ev)
    assert res.status == "pass", res.summary
    assert res.details["chunks"] == {k: 3 for k in range(6)}
    assert checks.codecs(ev).status == "pass"


def test_layout_fails_on_a_missing_stream_and_a_suffix(tmp_path):
    root = tmp_path / "root"
    folder = dash_recording(root, f"bg_{APPID}_20261220_170000")
    for f in folder.glob("*stream4*"):
        f.unlink()
    ev = evidence(tmp_path, root, datetime(2026, 12, 20, 16, 59, 59, tzinfo=UTC))
    res = checks.layout(ev)
    assert res.status == "fail" and "init-stream4" in res.summary
    folder.rename(folder.with_name(folder.name + "_1"))  # SteamReplay skips suffixed folders
    ev = evidence(tmp_path, root, datetime(2026, 12, 20, 16, 59, 59, tzinfo=UTC))
    assert checks.found(ev).status == "fail"


def test_found_wants_one_recording_named_after_the_launch(tmp_path):
    root = tmp_path / "root"
    (root / "video" / f"bg_{APPID}_20261220_170005").mkdir(parents=True)
    launched = datetime(2026, 12, 20, 17, 0, 3, tzinfo=UTC)
    assert checks.found(evidence(tmp_path, root, launched)).status == "pass"
    assert checks.found(evidence(tmp_path, root, launched + timedelta(minutes=5))).status == "fail"
    (root / "video" / f"bg_{APPID}_20261220_170105").mkdir()
    assert checks.found(evidence(tmp_path, root, launched)).status == "fail"
    assert checks.pointer(evidence(tmp_path, None, launched)).status == "fail"


def test_checks_without_a_recording_skip(tmp_path):
    ev = evidence(tmp_path, tmp_path, datetime.now(UTC))
    results = dict(checks.judge(ev))
    assert results["recording.found"].status == "fail"
    assert results["video.gaps"].status == "skip" and results["av.sync"].status == "skip"


def judged(tmp_path, root, check):
    return check(evidence(tmp_path, root, datetime(2026, 12, 20, 16, 59, 59, tzinfo=UTC)))


def edit(path: Path, old: str, new: str, count: int = -1) -> None:
    text = path.read_text()
    assert old in text
    path.write_text(text.replace(old, new, count))


def test_layout_holds_a_trimmed_recording_to_its_first_chunk(tmp_path):
    root = tmp_path / "root"
    folder = dash_recording(root, f"bg_{APPID}_20261220_170000")
    for f in folder.glob("chunk-stream*-00001.m4s"):
        f.unlink()
    mpd = folder / "session.mpd"
    edit(mpd, 'startNumber="1"', 'startNumber="2"')
    res = judged(tmp_path, root, checks.layout)
    assert res.status == "fail" and "Period start" in res.summary
    edit(mpd, 'start="PT0.0S"', 'start="PT3.0S"')
    res = judged(tmp_path, root, checks.layout)
    assert res.status == "pass", res.summary
    head, _, tail = mpd.read_text().rpartition('startNumber="2"')  # only the last representation
    mpd.write_text(f'{head}startNumber="1"{tail}')
    res = judged(tmp_path, root, checks.layout)
    assert res.status == "fail" and "representation 5: startNumber 1" in res.summary


@pytest.mark.parametrize(
    ("change", "complaint"),
    [({"format": 2}, "format 2"), ({"start": "2026-12-20T17:00:09.000Z"}, "start")],
)
def test_layout_fails_on_nightcap_json_against_the_contract(tmp_path, change, complaint):
    root = tmp_path / "root"
    f = dash_recording(root, f"bg_{APPID}_20261220_170000") / "nightcap.json"
    f.write_text(json.dumps(json.loads(f.read_text()) | change))
    res = judged(tmp_path, root, checks.layout)
    assert res.status == "fail" and complaint in res.summary


@pytest.mark.parametrize(
    ("video", "codecs_attr", "status"),
    [
        (("libsvtav1", "-preset", "12"), None, "pass"),
        (("libx265", "-tag:v", "hvc1"), None, "fail"),  # the contract wants hev1
        (("libx265", "-tag:v", "hev1"), "hev1.1.6.L60.90", "pass"),
        (("libx265", "-tag:v", "hev1"), "", "fail"),  # ffmpeg's own manifest leaves it empty
    ],
)
def test_codecs_wants_hevc_as_hev1_or_av1_with_a_codecs_string(tmp_path, video, codecs_attr, status):
    root = tmp_path / "root"
    folder = dash_recording(root, f"bg_{APPID}_20261220_170000", video=video)
    if codecs_attr:
        edit(folder / "session.mpd", 'mimeType="video/mp4" codecs=""', f'mimeType="video/mp4" codecs="{codecs_attr}"')
    res = judged(tmp_path, root, checks.codecs)
    assert res.status == status, res.summary


# --- the checks on footage, with the decoding stubbed -----------------------------------------


def stubbed(tmp_path, platform="linux", frames=None, game_ms=None, fps=60, tones=None, log=None) -> Evidence:
    ev = evidence(tmp_path, tmp_path, datetime.now(UTC), platform)
    n = len(frames)
    codes = [fakeapp.FrameCode(int(f), int(g), False) for f, g in zip(frames, game_ms, strict=True)]
    ev.__dict__["recording"] = object()  # cached_property: the stub stands in for a Recording
    ev.__dict__["video"] = (np.arange(n) / fps, codes)
    ev.__dict__["tones"] = tones or {}
    ev.__dict__["audio_starts"] = {1: 0.0, 2: 0.0}
    ev.__dict__["frames"] = log
    return ev


def tone(role, phase=0.0, level=0.25, bad=0, partial=0):
    return fakeapp.Tone(role, level, np.arange(10) * 1000.0, phase, bad, partial)


def test_av_sync_sign_and_size(tmp_path):
    # Footage frame i (at i/60 s) shows game time 1000 ms + i/60 s: the picture is 1000 ms "ahead"
    n = 600
    t_ms = np.arange(n) * 1000 / 60
    for phase, lag in ((50.0, 50.0), (980.0, -20.0)):
        # The Game track has the game's t = 0 at track time 1000 + phase (mod 1000): sound later by phase
        ev = stubbed(tmp_path, frames=np.arange(n), game_ms=1000 + t_ms, tones={2: {"game": tone("game", phase)}})
        res = checks.sync(ev)
        assert res.details["audio_lag_ms"] == pytest.approx(lag, abs=1)
        assert res.status == ("fail" if abs(lag) > EXPECT["linux"].sync_ms else "pass")


def test_gaps_count_unshown_game_frames_not_game_stalls(tmp_path):
    # The game draws every 10 ms but stalls 400 ms after frame 50; the footage shows every frame...
    rendered = np.arange(100) * 10.0
    rendered[51:] += 400
    log = np.stack([np.arange(100), (rendered * 1000).astype(int), np.zeros(100, int)], axis=1)
    shown = np.arange(100)
    ev = stubbed(tmp_path, frames=shown, game_ms=rendered, log=log)
    assert checks.gaps(ev).status == "pass"  # the stall was the game's
    # ... and now the footage misses frames 60..79: 200 ms of drawn game unshown
    keep = np.r_[0:60, 80:100]
    ev = stubbed(tmp_path, frames=shown[keep], game_ms=rendered[keep], log=log)
    res = checks.gaps(ev)
    assert res.status == "fail" and res.details["missing_ms"] == [pytest.approx(200, abs=1)]


def test_tracks_and_mix(tmp_path):
    own = {2: {"game": tone("game")}, 3: {"mic": tone("mic")}, 4: {"voice": tone("voice")}, 5: {"other": tone("other")}}
    mix = {1: {r: tone(r) for r in ("game", "mic", "voice", "other")}}
    ev = stubbed(tmp_path, frames=[0], game_ms=[0], tones=own | mix)
    assert checks.tracks(ev).status == "pass" and checks.mix(ev).status == "pass"
    leaky = own | mix | {4: {"voice": tone("voice"), "game": tone("game")}}
    assert "also holds" in checks.tracks(stubbed(tmp_path, frames=[0], game_ms=[0], tones=leaky)).summary
    quiet = own | mix | {3: {"mic": tone("mic", level=0.1)}}
    assert checks.tracks(stubbed(tmp_path, frames=[0], game_ms=[0], tones=quiet)).status == "fail"


def test_continuity_allows_vm_stalls_only_on_windows(tmp_path):
    t = {2: {"game": tone("game", bad=1)}, 3: {"mic": tone("mic", partial=3)}, 4: {}, 5: {"other": tone("other")}}
    assert checks.continuity(stubbed(tmp_path, frames=[0], game_ms=[0], tones=t)).status == "fail"
    win = stubbed(tmp_path, "windows", frames=[0], game_ms=[0], tones=t)
    assert checks.continuity(win).status == "warn"
    t[2]["game"] = tone("game", bad=3)
    assert checks.continuity(stubbed(tmp_path, "windows", frames=[0], game_ms=[0], tones=t)).status == "fail"


def test_continuity_only_warns_when_fakeapp_itself_underran(tmp_path):
    t = {2: {"game": tone("game", bad=4)}, 3: {"mic": tone("mic")}, 4: {}, 5: {"other": tone("other")}}
    ev = stubbed(tmp_path, frames=[0], game_ms=[0], tones=t)
    assert checks.continuity(ev).status == "fail"
    ev.notes["fixture_underruns"] = {"game": 2, "voice": 0, "other": 0}
    r = checks.continuity(ev)
    assert r.status == "warn" and "underran" in r.summary
    ev.notes["fixture_underruns"] = {"game": 0, "other": 3}  # a different role underran: no excuse
    assert checks.continuity(ev).status == "fail"


# --- a recorder that writes only the Mix -------------------------------------------------------


def mix_only(tmp_path, tones, **kw):
    ev = stubbed(tmp_path, frames=kw.pop("frames", [0]), game_ms=kw.pop("game_ms", [0]), tones=tones)
    ev.notes["tracks"] = ["mix"]
    return ev


def test_checks_for_tracks_the_recorder_doesnt_write_skip(tmp_path):
    ev = mix_only(tmp_path, {1: {"game": tone("game")}, 2: {}, 3: {}, 4: {}, 5: {}})
    assert checks.tracks(ev).status == "skip" and checks.mix(ev).status == "skip"


def test_continuity_is_judged_on_the_mix_without_tracks(tmp_path):
    # what plays on the default output is in its monitor; the mic isn't
    heard = {r: tone(r) for r in ("game", "voice", "other")}
    assert checks.continuity(mix_only(tmp_path, {1: heard})).status == "pass"
    assert checks.continuity(mix_only(tmp_path, {1: heard | {"voice": tone("voice", bad=1)}})).status == "fail"
    missing = checks.continuity(mix_only(tmp_path, {1: {"game": tone("game"), "other": tone("other")}}))
    assert missing.status == "fail" and "voice" in missing.summary


def test_av_sync_counts_from_where_trimmed_audio_starts(tmp_path):
    n = 600
    t_ms = np.arange(n) * 1000 / 60
    ev = stubbed(tmp_path, frames=np.arange(n), game_ms=1000 + t_ms, tones={2: {"game": tone("game", 0.0)}})
    # the video starts at 3 s, the audio at its first AAC frame there, 8 ms later: a pulse 992 ms into the track
    # is in step with the picture
    ev.__dict__["video"] = (3 + ev.video[0], ev.video[1])
    ev.__dict__["audio_starts"] = {2: 3.008}
    ev.__dict__["tones"] = {2: {"game": tone("game", 992.0)}}
    assert checks.sync(ev).details["audio_lag_ms"] == pytest.approx(0, abs=1)


def test_av_sync_is_judged_against_the_mix_without_tracks(tmp_path):
    n = 600
    t_ms = np.arange(n) * 1000 / 60
    ev = mix_only(tmp_path, {1: {"game": tone("game", 20.0)}}, frames=np.arange(n), game_ms=1000 + t_ms)
    res = checks.sync(ev)
    assert res.status == "pass" and res.details["audio_lag_ms"] == pytest.approx(20, abs=1)


@pytest.mark.parametrize(
    ("platform", "asked", "breaks", "want"),
    [
        ("linux", None, None, "nightcap"),
        ("linux", "standin", None, "standin"),
        ("linux", None, "drop-frames", "standin"),  # only the stand-in can be broken on purpose
        ("windows", None, None, "nightcap"),
        ("windows", None, "drop-frames", "standin"),
    ],
)
def test_recorder_choice(platform, asked, breaks, want):
    assert R.recorder_name(platform, asked, breaks) == want


@pytest.mark.parametrize(("platform", "breaks"), [("linux", "drop-frames"), ("windows", "drop-frames")])
def test_recorder_choice_refuses_what_cant_be(platform, breaks):
    with pytest.raises(ValueError):
        R.recorder_name(platform, "nightcap", breaks)


def test_decodes_allows_a_short_blank_lead_in(tmp_path):
    ev = stubbed(tmp_path, frames=np.arange(100), game_ms=np.arange(100) * 16)
    codes = ev.video[1]
    ev.__dict__["video"] = (ev.video[0], [None] * 5 + codes[5:])
    assert checks.decodes(ev).status == "pass"
    ev.__dict__["video"] = (ev.video[0], codes[:50] + [None] + codes[51:])
    assert checks.decodes(ev).status == "fail"


# --- regression numbers ---------------------------------------------------------------------


def test_compare_with_baseline():
    base = {"recorder_cpu_s_per_min": 6.0, "recorder_peak_rss_mb": 480, "layer_cost_us_p50": 15}
    assert metrics.compare(base, base)[0] == "pass"
    assert metrics.compare(base | {"recorder_cpu_s_per_min": 7.5}, base)[0] == "warn"  # +25 %
    status, lines, _ = metrics.compare(base | {"recorder_cpu_s_per_min": 9.5}, base)
    assert status == "fail" and "recorder_cpu_s_per_min" in lines[0]
    # Worse by less than the noise floor: fine, however large the ratio
    assert metrics.compare(base | {"layer_cost_us_p50": 40}, base)[0] == "pass"
    # A baseline near zero is judged against the floor, not divided by
    assert metrics.compare(base | {"layer_cost_us_p50": 250}, base | {"layer_cost_us_p50": -3})[0] == "fail"
    assert metrics.compare({}, base)[0] == "pass"  # nothing measured: nothing judged


def test_frame_times_skip_the_warm_up(tmp_path):
    csv = tmp_path / "f.csv"
    rows = [f"{i},{i * 4000},{5000 if i < 500 else 100}" for i in range(2000)]  # slow first 2 s
    csv.write_text("frame,t_us,work_us\n" + "\n".join(rows))
    a = metrics.frame_times(csv)
    assert a[0, 0] >= 2_000_000 and (a[:, 1] == 100).all()


# --- the runs folder and the lock ----------------------------------------------------------------


def test_prune_keeps_the_newest(tmp_path, monkeypatch):
    monkeypatch.setattr(R, "RUNS", tmp_path)
    names = [f"202612{d:02d}T120000Z" for d in range(1, 6)]
    for n in names:
        (tmp_path / n).mkdir()
    (tmp_path / "keepme").mkdir()
    R.prune(2)
    assert sorted(p.name for p in tmp_path.iterdir()) == sorted([*names[-2:], "keepme"])


def test_one_run_at_a_time(tmp_path):
    with R.Lock(tmp_path / "run.lock", wait=False), pytest.raises(SystemExit, match="another e2e run"):
        R.Lock(tmp_path / "run.lock", wait=False).__enter__()
    with R.Lock(tmp_path / "run.lock", wait=False):
        pass


# --- feature hooks ----------------------------------------------------------------------------


@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_hooks_of_a_check_run_only_on_its_platforms(platform):
    R.load_features()
    for kind in ("prepare", "during", "after"):
        others = {getattr(c, kind) for c in checks.CHECKS if platform not in c.platforms}
        assert not set(R.hooks(kind, platform)) & (others - {None})


def test_a_repeat_counts_only_when_the_game_had_drawn_another_frame():
    rendered = np.concatenate([np.arange(21) * 2_000, 70_000 + np.arange(20) * 2_000])  # it stalled after frame 20

    def shows(*frames):
        return [None if f is None else fakeapp.FrameCode(f, 0, False) for f in frames]

    # frame 18 was drawn just before the stall: the frames after it were too early for the next video frame
    assert video_feature.missed_frames(shows(None, 0, 0, 18, 18, 20, 20, 21, 40, 40), rendered) == ([2], 8)


def soak(tmp_path, *minutes: tuple[float, float]) -> checks.Result:
    """soak.memory of a recorder with these (RSS, swap) MB at minute 10, 11, ..."""
    series = [(600 + 60 * i, rss, swap) for i, (rss, swap) in enumerate(minutes)]
    return checks.soak_memory(evidence(tmp_path, None, datetime.now(UTC), soak=True, memory_series=series))


def test_soak_memory_counts_what_was_swapped_out(tmp_path):
    # part of the recorder swapped out: RSS falls, nothing grew
    res = soak(tmp_path, (500, 0), (360, 140), (365, 140))
    assert res.status == "pass", res.summary
    assert res.details["growth_mb"] == 5 and res.details["peak_swap_mb"] == 140
    # and growth that RSS alone would hide
    res = soak(tmp_path, (500, 0), (360, 140), (390, 140))
    assert res.status == "fail" and res.details["growth_mb"] == 30, res.summary
    # swapped out already when the check starts
    assert soak(tmp_path, (360, 140), (505, 0)).status == "pass"


def test_samples_are_split_into_rss_and_swap_and_written_as_they_come(tmp_path, monkeypatch):
    monkeypatch.setattr(metrics, "_gpu", lambda: (None, {}, None))
    monkeypatch.setattr(Path, "read_text", lambda self, *a, **k: "Name:\tx\nVmRSS:\t 2048 kB\nVmSwap:\t 1024 kB\n")
    assert metrics._memory_kb(1) == (2048, 1024)
    monkeypatch.undo()
    monkeypatch.setattr(metrics, "_gpu", lambda: (None, {}, None))
    log = tmp_path / "samples.jsonl"
    sampler = metrics.Sampler(None, interval=0.01, log=log).start()
    sampler.mark("game_start")
    deadline = time.monotonic() + 5
    while len(sampler.samples) < 3 and time.monotonic() < deadline:
        time.sleep(0.01)
    seen = [json.loads(line) for line in log.read_text().splitlines()]  # before stop()
    sampler.stop()
    assert any(line.get("mark") == "game_start" for line in seen)
    assert {"t", "rss_mb", "swap_mb"} <= seen[-1].keys()


def late(tmp_path, monkeypatch, *, started, trimmed, onsets_s, end, platform="linux") -> checks.Result:
    """audio.late_voice: the app `started` s into a Recording whose footage runs from `trimmed` to `end` s, its
    pulses `onsets_s` into that footage."""
    start = datetime(2026, 12, 20, 17, 0, tzinfo=UTC)
    ev = evidence(tmp_path, tmp_path, start, platform, late_voice_started=start + timedelta(seconds=started))
    ev.__dict__["recording"] = SimpleNamespace(info={"start": start.isoformat()}, period_start=trimmed)
    voice = fakeapp.Tone("voice", 0.25, np.array(onsets_s) * 1000, 0, 0, 0)
    ev.__dict__["tones"] = {4: {"voice": voice}}
    monkeypatch.setattr(Evidence, "stream", lambda self, k: tmp_path / "stream0.mp4")
    # ffprobe gives the stream's end, counted from the Recording's start
    monkeypatch.setattr(late_voice_feature, "probe", lambda path: {"format_duration": end})
    return late_voice_feature.late_voice(ev)


def test_late_voice_on_a_trimmed_recording(tmp_path, monkeypatch):
    def judged(started, onsets_s):
        return late(tmp_path, monkeypatch, started=started, trimmed=7080, onsets_s=onsets_s, end=7198.4)

    res = judged(7185, np.arange(105.3, 118))
    assert res.status == "pass", res.summary
    assert (res.details["first_pulse_s"], res.details["last_pulse_s"]) == (7185.3, 7197.3)
    assert judged(7185, np.arange(90.0, 118)).status == "fail"  # before the app started
    assert judged(7185, np.arange(110.0, 118)).status == "fail"  # late
    assert judged(7185, np.arange(105.3, 110)).status == "fail"  # ends early
    # started before the footage that is left: it has to be there from the footage's start
    res = judged(4, np.arange(0.4, 118))
    assert res.status == "pass" and "trimmed off" in res.summary, res.summary
    res = judged(4, np.arange(20.4, 118))
    assert res.status == "fail" and "footage starts at 7080.0 s" in res.summary


@pytest.mark.parametrize(("platform", "after_s", "status"), [("linux", 2, "pass"), ("linux", 5, "fail"),
                                                             ("windows", 5, "pass"), ("windows", -1, "fail")])  # fmt: skip
def test_late_voice_on_a_whole_recording(tmp_path, monkeypatch, platform, after_s, status):
    res = late(tmp_path, monkeypatch, started=10, trimmed=0, onsets_s=np.arange(10 + after_s, 60), end=60,
               platform=platform)  # fmt: skip
    assert res.status == status and "footage_from_s" not in res.details, res.summary
