"""The real-desktop overhead run's pure parts, without Steam, games or the desktop: the recording setting in
localconfig.vdf, the restore journal, the pass order, MangoHud's log, the budget and the condition checks."""

import json
import os
import shutil
import signal
import subprocess
import time
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from nightcap_e2e import mangohud, metrics, overhead, realsteam, uinput

LOCALCONFIG = """"UserLocalConfigStore"
{
\t"Broadcast"
\t{
\t\t"BackgroundRecordMode"\t\t"7"
\t}
\t"GameRecording"
\t{
\t\t"BackgroundRecordMode"\t\t"1"
\t\t"VideoBitRate"\t\t"preset_default"
\t\t"MarkerKey"\t\t"KEY_PAD_MINUS"
\t}
}
"""


def test_the_recording_setting_is_read_and_switched_inside_game_recording_only():
    assert realsteam.record_mode(LOCALCONFIG) == "1"
    off = realsteam.with_record_mode(LOCALCONFIG, "0")
    assert realsteam.record_mode(off) == "0"
    assert '"Broadcast"\n\t{\n\t\t"BackgroundRecordMode"\t\t"7"' in off  # another block's key of the same name
    assert off.replace('"BackgroundRecordMode"\t\t"0"', '"BackgroundRecordMode"\t\t"1"') == LOCALCONFIG
    with pytest.raises(ValueError):
        realsteam.with_record_mode('"UserLocalConfigStore"\n{\n}\n', "0")


def test_set_record_mode_keeps_the_rest_of_the_file_and_its_mode(tmp_path: Path):
    f = tmp_path / "localconfig.vdf"
    f.write_text(LOCALCONFIG)
    f.chmod(0o755)
    realsteam.set_record_mode(f, "0")
    assert realsteam.record_mode(f.read_text()) == "0"
    assert f.stat().st_mode & 0o777 == 0o755
    assert not list(tmp_path.glob("*.nc-tmp"))


def test_the_account_is_the_most_recent_login(tmp_path: Path):
    (tmp_path / "config").mkdir()
    (tmp_path / "config/loginusers.vdf").write_text(
        '"users"\n{\n\t"76561198000000001"\n\t{\n\t\t"AccountName"\t\t"a"\n\t\t"MostRecent"\t\t"0"\n\t}\n'
        '\t"76561198075727628"\n\t{\n\t\t"AccountName"\t\t"b"\n\t\t"MostRecent"\t\t"1"\n\t}\n}\n'
    )
    assert realsteam.account_id(tmp_path) == "115461900"


class FakeSteam:
    def __init__(self):
        self.calls = []

    def shutdown(self):
        self.calls.append("shutdown")

    def start(self, *a, **k):
        self.calls.append("start")


def test_restore_puts_the_setting_back_and_steam_as_it_was(tmp_path: Path):
    f = tmp_path / "localconfig.vdf"
    f.write_text(realsteam.with_record_mode(LOCALCONFIG, "0"))
    j = realsteam.Journal(tmp_path / "restore.json")
    j.write({"localconfig": str(f), "record_mode": "1", "steam_was_running": True, "appids": []})
    steam = FakeSteam()
    assert overhead.restore(steam, j)
    assert realsteam.record_mode(f.read_text()) == "1"
    assert steam.calls == ["shutdown", "start"]
    assert j.read() is None and overhead.restore(steam, j) is None

    j.write({"localconfig": str(f), "record_mode": "0", "steam_was_running": False, "appids": []})
    steam = FakeSteam()
    overhead.restore(steam, j)
    assert steam.calls == ["shutdown"]  # Steam was closed: it stays closed
    assert realsteam.record_mode(f.read_text()) == "0"


class UnsavedSteam(FakeSteam):
    """A running Steam whose user switched recording off without Steam having written that yet: it does on exit."""

    def __init__(self, lc: Path):
        super().__init__()
        self.lc, self.up, self.root = lc, True, lc.parent

    def running(self):
        return self.up

    def shutdown(self):
        super().shutdown()
        if self.up and "start" not in self.calls:
            realsteam.set_record_mode(self.lc, "0")
        self.up = False

    def start(self, *a, **k):
        super().start()
        self.up = True


@pytest.fixture
def desk(tmp_path: Path, monkeypatch):
    """A probe's surroundings, all fake: no Steam, no games, no real journal."""
    lc = tmp_path / "localconfig.vdf"
    lc.write_text(LOCALCONFIG)  # says "1" until Steam exits
    monkeypatch.setattr(overhead, "JOURNAL", realsteam.Journal(tmp_path / "restore.json"))
    monkeypatch.setattr(overhead, "OUT", tmp_path / "out")
    monkeypatch.setattr(overhead, "LOGS", tmp_path / "logs")
    monkeypatch.setattr(overhead, "preflight", lambda *a: [])
    monkeypatch.setattr(overhead, "running_games", dict)
    monkeypatch.setattr(overhead, "recorded_since", lambda *a: {})
    monkeypatch.setattr(overhead.mangohud, "env", lambda *a: {})
    monkeypatch.setattr(overhead.realsteam, "localconfig", lambda *a: lc)
    monkeypatch.setattr(overhead.realsteam, "recordings_dir", lambda *a: tmp_path)
    monkeypatch.setattr(overhead.time, "sleep", lambda s: None)
    before = {s: signal.getsignal(s) for s in (signal.SIGTERM, signal.SIGHUP)}
    yield lc
    for s, h in before.items():
        signal.signal(s, h)


BENCH = SimpleNamespace(name="q2rtx", appid=1089130, check=lambda steam: None)


def test_a_probe_puts_back_what_steam_wrote_on_exit(desk: Path, monkeypatch, capsys):
    during = []

    def run_pass(*a, **k):
        during.append(realsteam.record_mode(desk.read_text()))
        return {}

    monkeypatch.setattr(overhead, "run_pass", run_pass)
    steam = UnsavedSteam(desk)
    overhead.probe(steam, BENCH, 1)
    assert during == ["1"]
    assert realsteam.record_mode(desk.read_text()) == "0" and steam.up
    assert overhead.JOURNAL.read() is None
    assert "restored: BackgroundRecordMode 0, Steam running" in capsys.readouterr().err


def test_a_terminated_probe_restores(desk: Path, monkeypatch):
    signal.signal(signal.SIGTERM, lambda *a: None)  # without the probe's own handler the pass goes on
    finished = []

    def run_pass(*a, **k):
        os.kill(os.getpid(), signal.SIGTERM)
        finished.append(True)
        return {}

    monkeypatch.setattr(overhead, "run_pass", run_pass)
    overhead.probe(UnsavedSteam(desk), BENCH, 1)
    assert not finished
    assert realsteam.record_mode(desk.read_text()) == "0"


def test_a_run_that_dies_while_closing_steam_leaves_the_setting_alone(desk: Path):
    class Stuck(UnsavedSteam):
        def shutdown(self):
            raise KeyboardInterrupt

    with pytest.raises(KeyboardInterrupt):
        overhead.close_and_journal(Stuck(desk), desk, [1089130], desk.parent)
    steam = UnsavedSteam(desk)
    assert overhead.restore(steam) == "Steam running"
    assert realsteam.record_mode(desk.read_text()) == "0"  # what Steam wrote, not the stale "1"
    assert steam.calls == ["shutdown", "start"]


@pytest.mark.parametrize("conditions", [["off", "steam"], ["off", "steam", "nightcap"]])
def test_the_plan_switches_steam_recording_at_most_once_per_round(conditions):
    passes = overhead.plan(["cs2", "wukong"], conditions, 3)
    assert len(passes) == 2 * 3 * len(conditions)
    for b in ("cs2", "wukong"):
        for r in (1, 2, 3):
            assert sorted(c for bb, rr, c in passes if (bb, rr) == (b, r)) == sorted(conditions)
    assert overhead.switches(passes) <= 6
    # no condition always runs first in its group
    firsts = {
        next(c for bb, rr, c in passes if (bb, rr) == (b, r) and c != "steam") for b in ("cs2",) for r in (1, 2, 3)
    }
    assert len(firsts) == len(conditions) - 1


def mangohud_csv(path: Path, frametimes_ms: list[float]) -> Path:
    rows = ["os,cpu,gpu", "CachyOS,cpu,gpu", "fps,frametime,cpu_load,elapsed"]
    t = 0
    for ft in frametimes_ms:
        t += int(ft * 1e6)
        rows.append(f"{1000 / ft:.3f},{ft},10,{t}")
    path.write_text("\n".join(rows) + "\n")
    return path


def test_mangohud_log_gives_average_fps_and_the_1_percent_low(tmp_path: Path):
    ft = [50.0] + [4.0] * 990 + [10.0] * 10  # a first frame from before the log, 1 % of frames at 10 ms
    s = mangohud.stats(mangohud.frametimes(mangohud_csv(tmp_path / "x.csv", ft)))
    assert s["frames"] == 1000
    assert s["avg_fps"] == pytest.approx(1000 / np.mean([4.0] * 990 + [10.0] * 10), abs=0.01)
    assert 100 <= s["low1_fps"] <= 250


def test_mangohud_env_hides_the_hud_and_logs_every_frame(tmp_path: Path):
    cfg = mangohud.env(tmp_path)["MANGOHUD_CONFIG"].split(",")
    assert {"no_display", "control=mangohud-%p", "log_interval=0", f"output_folder={tmp_path}"} <= set(cfg)


def results(off, steam, nightcap=None, bench="cs2"):
    out = []
    for cond, runs in (("off", off), ("steam", steam), ("nightcap", nightcap)):
        for avg, low in runs or []:
            out.append({"benchmark": bench, "condition": cond, "avg_fps": avg, "low1_fps": low})
    return out


def lines(rs, conditions):
    return {name: (status, summary) for status, _, name, summary in overhead.judge(rs, ["cs2"], conditions)}


def test_without_nightcap_steam_is_the_reference_and_the_budget_is_skipped():
    rs = results(off=[(400, 200), (404, 202), (398, 199)], steam=[(380, 180), (382, 181), (379, 178)])
    j = lines(rs, ["off", "steam"])
    assert j["cost.steam"][0] == "NOTE" and "(-5.0 %" in j["cost.steam"][1]
    assert j["parity.steam"][0] == "SKIP"


def test_nightcap_meets_the_budget_within_the_noise_of_the_off_runs():
    off = [(400, 200), (404, 202), (398, 199)]  # avg spread 1.5 %, 1% low spread 1.5 %
    rs = results(off, steam=[(390, 190)] * 3, nightcap=[(386, 188)] * 3)  # -1.0 % vs Steam: within the noise
    j = lines(rs, ["off", "steam", "nightcap"])
    assert j["parity.steam"][0] == "PASS"
    assert j["cost.nightcap"][0] == "NOTE" and "(-3.5 %" in j["cost.nightcap"][1]


def test_nightcap_misses_parity_beyond_the_noise_and_its_cost_against_off_is_only_reported():
    off = [(400, 200), (401, 200), (400, 201)]  # spread under 1 %: the 1 % floor applies
    rs = results(off, steam=[(395, 198)] * 3, nightcap=[(375, 196)] * 3)
    j = lines(rs, ["off", "steam", "nightcap"])
    assert j["parity.steam"][0] == "MISS"  # -5 % vs Steam
    assert j["cost.nightcap"][0] == "NOTE" and "(-6.2 %" in j["cost.nightcap"][1]  # past the old 5 % ceiling
    assert overhead.noise(rs, "cs2", "avg_fps") == overhead.NOISE_FLOOR
    assert not any("ceiling" in name or "ceiling" in summary for name, (_, summary) in j.items())


def test_the_expected_footage_rate_is_the_video_and_the_audio_tracks():
    # Steam's default on the ultrawide: 22 Mbit/s; the 2026-12-26 run measured 10.4 GB/h
    assert overhead.expected_gb_per_h(overhead.steam_video_bitrate(5120, 1440), 1) == pytest.approx(10.0, abs=0.1)
    # Nightcap's AV1 Standard target there, with its five Tracks
    assert overhead.expected_gb_per_h(15_482_880, 5) == pytest.approx(7.26, abs=0.01)


def test_the_target_is_read_from_the_recording_the_pass_wrote(tmp_path):
    def recording(name: str, meta: dict, written: float):
        folder = tmp_path / "video" / name
        folder.mkdir(parents=True)
        (folder / "nightcap.json").write_text(json.dumps(meta))
        (folder / "chunk-stream0-00001.m4s").write_bytes(b"x")
        for f in folder.iterdir():
            os.utime(f, (written, written))

    recording("bg_730_old", {"videoBitrate": 22_118_400}, 100)
    recording("bg_730_new", {"videoBitrate": 15_482_880}, 1030)
    assert overhead.target_bitrate(tmp_path, 1000, 1060) == 15_482_880
    assert overhead.target_bitrate(tmp_path, 2000, 2060) is None
    recording("bg_730_bare", {}, 3000)  # an earlier build's
    assert overhead.target_bitrate(tmp_path, 2990, 3060) is None


def test_footage_notes_name_the_expectation():
    benches = [overhead.Benchmark("cs2", 730, lambda s: [], lambda c: 0.0, lambda s: None, "x")]
    rs = [
        {"benchmark": "cs2", "condition": "steam", "steam_gb_per_h": 10.4},
        {"benchmark": "cs2", "condition": "nightcap", "steam_gb_per_h": 0, "nightcap_gb_per_h": 7.6,
         "nightcap_video_bitrate": 15_482_880},
    ]  # fmt: skip
    notes = {n[2]: n[3] for n in overhead.footage_notes(rs, benches, (5120, 1440))}
    assert notes["footage.steam"] == "Steam recording wrote 10.40 GB/h (expected about 10.0 at 5120x1440)"
    assert notes["footage.nightcap"] == (
        "Nightcap wrote 7.60 GB/h (expected about 7.3: its target of 15.5 Mbit/s of video and 5 audio tracks)"
    )
    assert "expected n/a" in overhead.footage_notes(rs, benches, None)[0][3]
    del rs[1]["nightcap_video_bitrate"]
    assert "expected n/a" in overhead.footage_notes(rs, benches, (5120, 1440))[1][3]


def test_conditions_hold_only_when_steam_wrote_footage_in_its_passes_alone():
    good = [
        {"benchmark": "cs2", "round": 1, "condition": "off", "steam_footage_mb": 0},
        {"benchmark": "cs2", "round": 1, "condition": "steam", "steam_footage_mb": 90.5},
        {"benchmark": "cs2", "round": 1, "condition": "nightcap", "steam_footage_mb": 0, "nightcap_footage_mb": 88},
    ]
    assert overhead.verify_conditions(good) == []
    bad = [
        {"benchmark": "cs2", "round": 2, "condition": "off", "steam_footage_mb": 12},
        {"benchmark": "cs2", "round": 2, "condition": "steam", "steam_footage_mb": 0},
        {"benchmark": "cs2", "round": 2, "condition": "nightcap", "steam_footage_mb": 0, "nightcap_footage_mb": 0},
    ]
    assert len(overhead.verify_conditions(bad)) == 3


def test_footage_counts_only_files_written_in_the_window(tmp_path: Path):
    old, new = tmp_path / "bg_730_1/chunk-old.m4s", tmp_path / "bg_730_1/chunk-new.m4s"
    old.parent.mkdir()
    old.write_bytes(b"x" * 1000)
    new.write_bytes(b"x" * 500)
    now = time.time()
    os.utime(old, (now - 100, now - 100))
    assert overhead.footage_bytes([tmp_path, tmp_path / "missing"], now - 10) == 500


def test_the_virtual_mouse_maps_desktop_pixels_onto_its_range():
    box = (0, 0, 5120, 2520)
    assert uinput.to_abs(0, 0, box) == (0, 0)
    assert uinput.to_abs(5119, 2519, box) == (uinput.ABS_MAX, uinput.ABS_MAX)
    x, y = uinput.to_abs(2560, 720, box)
    assert abs(x - uinput.ABS_MAX / 2) < 5 and abs(y - 720 / 2519 * uinput.ABS_MAX) < 2


def test_cs2_counts_as_in_game_only_from_this_launch_on():
    from datetime import datetime

    log = (
        "12/21 01:34:14 ChangeGameUIState: CSGO_GAME_UI_STATE_INVALID -> CSGO_GAME_UI_STATE_MAINMENU\n"
        "12/21 01:34:37 ChangeGameUIState: CSGO_GAME_UI_STATE_LOADINGSCREEN -> CSGO_GAME_UI_STATE_INGAME\n"
    )
    assert overhead.ingame_since(log, datetime(2026, 12, 21, 1, 34, 30))
    assert not overhead.ingame_since(log, datetime(2026, 12, 21, 1, 35, 0))
    assert overhead.ingame_since(log.replace("12/21", "12/31"), datetime(2027, 1, 1, 0, 0, 0)) is False


def test_only_the_reaper_itself_counts_as_the_game():
    reaper = b"/home/u/.local/share/Steam/steamrt64/reaper\x00SteamLaunch\x00AppId=730\x00--\x00cs2.sh\x00"
    client = b"steam-runtime-launch-client\x00--alongside-steam\x00--\x00" + reaper
    assert realsteam.REAPER.search(reaper).group(1) == b"730"
    assert realsteam.REAPER.search(client) is None


def test_protons_install_script_step_is_not_the_game(monkeypatch):
    head = b"/home/u/.local/share/Steam/steamrt64/reaper\x00SteamLaunch\x00AppId=3132990\x00--\x00proton\x00"
    procs = {
        10: head + b"run\x00C:\\legacycompat\\iscriptevaluator.exe\x00evaluatorscript_3132990.vdf\x00",
        11: head + b"waitforexitandrun\x00b1_benchmark.exe\x00",
    }
    monkeypatch.setattr(realsteam, "_pids", lambda: list(procs))
    monkeypatch.setattr(realsteam, "_cmdline", procs.__getitem__)
    assert realsteam.running_games() == {3132990: 11}
    del procs[11]
    assert realsteam.running_games() == {}


def test_a_benchmark_steam_does_not_record_counts_as_noise_not_as_steams_cost():
    rs = [
        {
            "benchmark": "wukong",
            "round": 1,
            "condition": "off",
            "steam_footage_mb": 0,
            "avg_fps": 56.8,
            "low1_fps": 16.7,
        },
        {
            "benchmark": "wukong",
            "round": 1,
            "condition": "steam",
            "steam_footage_mb": 0,
            "avg_fps": 56.3,
            "low1_fps": 17.2,
        },
    ]
    unrecorded = frozenset({"wukong"})
    assert overhead.verify_conditions(rs, unrecorded) == []
    assert len(overhead.verify_conditions(rs)) == 1
    [line] = [x for x in overhead.judge(rs, ["wukong"], ["off", "steam"], unrecorded) if "steam" in x[2]][:1]
    assert line[:3] == ("NOTE", "wukong", "noise.steam")
    assert "-0.9 %" in line[3] and "ceiling" not in line[3]


def test_nightcap_is_not_judged_on_a_benchmark_steam_does_not_record_only_its_cost_reported():
    rs = results(off=[(56.8, 16.7)] * 3, steam=[(56.3, 17.2)] * 3, nightcap=[(52.0, 15.0)] * 3, bench="wukong")
    j = {name: (st, summ) for st, _, name, summ in overhead.judge(rs, ["wukong"], ["off", "steam", "nightcap"],
                                                                  frozenset({"wukong"}))}  # fmt: skip
    assert j["parity.steam"][0] == "SKIP" and "doesn't record wukong" in j["parity.steam"][1]
    assert j["cost.nightcap"][0] == "NOTE" and "(-8.5 %" in j["cost.nightcap"][1]
    assert j["noise.steam"][0] == "NOTE"
    assert {st for st, _ in j.values()} <= {"NOTE", "SKIP"}


def test_q2rtx_is_the_default_gpu_benchmark_and_wukong_stays_selectable():
    assert overhead.DEFAULT_BENCHMARKS == "cs2,q2rtx"
    assert {"cs2", "q2rtx", "wukong"} <= set(overhead.BENCHMARKS)


def test_q2rtx_starts_its_demo_with_every_setting_and_its_own_homedir():
    bench = overhead.BENCHMARKS["q2rtx"]
    args = bench.args(None)
    assert args[-2:] == ["+demo", "q2demo1"]
    sets = {args[i + 1]: args[i + 2] for i in range(0, len(args) - 2, 3) if args[i] == "+set"}
    assert len(sets) == (len(args) - 2) / 3
    assert sets["homedir"] == str(overhead.Q2RTX_HOME) and sets["logfile"] == "1"
    assert bench.console == overhead.Q2RTX_HOME / "baseq2/logs" / f"{sets['logfile_name']}.log"
    assert bench.settings.items() <= sets.items()
    assert sets["vid_vsync"] == "0" and sets["r_maxfps"] == "0" and sets["vid_fullscreen"] == "1"


def test_q2rtx_the_demo_outlasts_warmup_and_window():
    demo_s = 63.0 / float(overhead.Q2RTX_SETTINGS["timescale"])
    assert demo_s > 30 + 60 + overhead.PROBE_MEASURE


def test_q2rtx_sequence_markers_in_the_console_log(tmp_path: Path):
    log = tmp_path / "console.log"
    assert not overhead.sequence_ended(log, overhead.Q2RTX_ENDED)
    log.write_text("[2026-12-28 02:28] Execing q2rtx.cfg\n[2026-12-28 02:28] loading demo2\n")
    assert overhead.Q2RTX_LOADING.search(log.read_text())
    assert not overhead.Q2RTX_LOADING.search("[2026-12-28 02:28] loading demo20\n")
    assert not overhead.sequence_ended(log, overhead.Q2RTX_ENDED)
    log.write_text(log.read_text() + "[2026-12-28 02:29] Demo finished\n")
    assert overhead.sequence_ended(log, overhead.Q2RTX_ENDED)


def test_a_probe_lists_only_the_games_recordings_written_since(tmp_path: Path):
    now = time.time()
    for name, age in (("bg_1089130_old", 100), ("bg_1089130_new", 0), ("bg_730_new", 0)):
        f = tmp_path / name / "chunk.m4s"
        f.parent.mkdir()
        f.write_bytes(b"x" * 700)
        os.utime(f, (now - age, now - age))
    assert overhead.recorded_since(tmp_path, 1089130, now - 10) == {"bg_1089130_new": 700}


def test_the_report_records_the_fixed_quality_settings():
    notes = overhead.settings_notes([overhead.BENCHMARKS["cs2"], overhead.BENCHMARKS["q2rtx"]])
    [(status, bench, name, text)] = notes
    assert (status, bench, name) == ("NOTE", "q2rtx", "settings") and "vid_vsync=0" in text


def _user_systemd() -> bool:
    if not shutil.which("systemd-run"):
        return False
    return subprocess.run(["systemctl", "--user", "show-environment"], capture_output=True, check=False).returncode == 0


@pytest.mark.skipif(not _user_systemd(), reason="needs systemd --user")
def test_what_the_nightcap_condition_starts_is_sampled_and_stopped(tmp_path: Path):
    nightcap = overhead.Nightcap("while :; do :; done & sleep 60", tmp_path, ready_s=0.5)
    unit = nightcap.start(tmp_path / "nightcap.log")
    try:
        sampler = metrics.Sampler(unit, interval=0.2).start()
        sampler.mark("start")
        time.sleep(1.5)
        sampler.mark("end")
        sampler.stop()
    finally:
        nightcap.stop()
    got = sampler.summary("start", "end")
    assert got["cpu_s_per_min"] > 1, got
    assert got["peak_rss_mb"] > 0, got
    active = subprocess.run(["systemctl", "--user", "is-active", "--quiet", unit], check=False)
    assert active.returncode != 0


def _sample(sampler: metrics.Sampler, seconds: float = 0.5) -> None:
    sampler.start()
    sampler.mark("start")
    time.sleep(seconds)
    sampler.mark("end")
    sampler.stop()


def test_a_recorder_that_cant_be_sampled_is_a_problem_and_the_gpu_is_still_sampled(monkeypatch):
    monkeypatch.setattr(metrics, "_gpu", lambda: (12.0, {}, 40.0))
    monkeypatch.setattr(metrics, "_systemctl_show", lambda unit, prop: "")  # what it says of a unit it doesn't know
    sampler = metrics.Sampler("gone.scope", interval=0.05)
    _sample(sampler)
    got = sampler.summary("start", "end")
    assert (got["gpu_util_pct"], got["nvenc_util_pct"]) == (40.0, 12.0)
    assert got["cpu_s_per_min"] is got["peak_rss_mb"] is got["peak_vram_mb"] is None
    [problem] = sampler.problems("start", "end")
    assert "gone.scope" in problem and "no control group" in problem


def test_a_sampler_that_raises_or_gets_nothing_from_nvidia_smi_says_so(monkeypatch):
    def boom():
        raise PermissionError("nvidia-smi: not allowed")

    monkeypatch.setattr(metrics, "_gpu", boom)
    sampler = metrics.Sampler(None, interval=0.05)
    _sample(sampler)
    assert "nvidia-smi: not allowed" in "; ".join(sampler.problems("start", "end"))

    monkeypatch.setattr(metrics, "_gpu", lambda: (None, {}, None))
    sampler = metrics.Sampler(None, interval=0.05)
    _sample(sampler)
    [problem] = sampler.problems("start", "end")
    assert "GPU load" in problem


def test_a_pass_whose_resources_werent_sampled_fails_the_run_and_names_why():
    good = {"benchmark": "cs2", "round": 1, "condition": "off"}
    bad = {"benchmark": "cs2", "round": 2, "condition": "nightcap", "sampler_problems": ["no GPU load"]}
    assert overhead.resources_line([good])[0] == "PASS"
    status, scope, check, summary = overhead.resources_line([good, bad])
    assert (status, scope, check) == ("FAIL", "run", "resources.sampled")
    assert summary == "cs2 r2 nightcap: no GPU load"
