"""`e2e/overhead`: the real-desktop overhead run, on the owner's own desktop, Steam and games.

    e2e/overhead [--yes] [--benchmarks cs2,q2rtx] [--conditions off,steam,nightcap] [--rounds 3]
                 [--nightcap CMD --nightcap-root DIR] [--no-prime] [--warmup S] [--measure S]
    e2e/overhead --probe cs2|q2rtx|wukong  # one pass with Steam recording on, a screenshot every 5 s
    e2e/overhead --restore              # put back what a run that died hard left changed

Decided in "How much overhead may Nightcap add, and how is it measured?" (nicojeske/nightcap#13). Per
benchmark (the CS2 FPS Benchmark workshop map, Quake II RTX playing its demo; the Black Myth: Wukong Benchmark
Tool on request), 3 rounds of the conditions: recording off, Steam recording, Nightcap. Each pass launches the benchmark through Steam, waits
for its fixed sequence to start, gives it a 30 s warm-up and then logs 60 s of frame times with MangoHud. The
order inside each round needs the fewest Steam restarts: Steam recording is switched by closing Steam,
editing `localconfig.vdf` and starting it again. At the end the owner's setting is put back, and Steam is left
running or closed as it was found, also after a failure.

It takes the desktop over (games fullscreen, a virtual mouse clicking), so it asks first; `--yes` means the
owner has already said yes. It shares `e2e/run`'s lock, so no e2e run competes for the GPU.

Writes `$NC_E2E_ROOT/overhead/<UTC timestamp>/`: `checks.txt`, `report.md` (the tables), `report.json`, and
per pass the MangoHud log, a screenshot from the warm-up and the resources sampled. The budget, parity with
Steam recording ("Does the overhead budget hold, now that Steam recording costs CS2 8.6 %?", #23), is
informative: a miss is a `MISS` line and doesn't fail the run; what each condition costs against off is only
reported. Exits 0 if the run completed (every launch verified, every
condition seen to hold, Steam's setting restored), 1 if not, 2 if it couldn't start.
"""

from __future__ import annotations

import argparse
import itertools
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import traceback
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path

import numpy as np

from . import mangohud, metrics, realsteam
from .realsteam import Journal, Steam, log, running_games, wait_until
from .run import Lock
from .session import ROOT

OUT = ROOT / "overhead"
JOURNAL = Journal(OUT / "restore.json")
# MangoHud writes here, inside HOME: pressure-vessel shows games the home directory, not every mount
LOGS = Path.home() / ".cache/nightcap-overhead/mangohud"

# The budget (#13, #23): Nightcap no worse than Steam recording within the noise of the "off" runs (at least
# 1 %). What either costs against recording off is reported, not judged.
NOISE_FLOOR = 0.01
METRIC_NAMES = {"avg_fps": "avg FPS", "low1_fps": "1% low"}
# The footage rate both should come to (#24): Steam's default scales the video with the game's size, about
# 3 Mbit/s per megapixel at 60 fps; Nightcap's target depends on the codec and quality chosen, so it is read from
# the pass's Recording (`videoBitrate`, docs/format.md). Plus 128 kbit/s per audio track: Steam writes one,
# Nightcap the Mix and four Tracks (#11).
MBIT_PER_MEGAPIXEL = 3.0
AUDIO_KBIT = 128
AUDIO_TRACKS = {"steam": 1, "nightcap": 5}


def steam_video_bitrate(width: int, height: int) -> float:
    """The video bit rate of Steam's default at `width`x`height`, in bits per second."""
    return width * height / 1e6 * MBIT_PER_MEGAPIXEL * 1e6


def expected_gb_per_h(video_bitrate: float, audio_tracks: int) -> float:
    return (video_bitrate + audio_tracks * AUDIO_KBIT * 1e3) / 8 * 3600 / 1e9


def primary_output() -> tuple[int, int] | None:
    """The primary output's size in pixels (the benchmarks run fullscreen on it), or None if unknown."""
    try:
        out = subprocess.run(["kscreen-doctor", "-j"], capture_output=True, text=True, check=True, timeout=10)
        outputs = [o for o in json.loads(out.stdout)["outputs"] if o.get("enabled")]
        o = min(outputs, key=lambda o: o.get("priority") or 99)
        mode = next(m for m in o["modes"] if m["id"] == o["currentModeId"])
        return mode["size"]["width"], mode["size"]["height"]
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, StopIteration):
        return None


# --- benchmarks --------------------------------------------------------------------------------------


@dataclass
class Ctx:
    steam: Steam
    pass_dir: Path
    reaper: int
    launched: float  # monotonic
    notes: dict = field(default_factory=dict)


@dataclass
class Benchmark:
    name: str
    appid: int
    args: Callable[[Steam], list[str]]
    # waits until the fixed sequence starts (pressing what has to be pressed); returns that monotonic time
    ready: Callable[[Ctx], float]
    check: Callable[[Steam], str | None]  # what's missing to run it, or None
    window: str  # its window's caption (or class), to bring it to the front
    # MangoHud's log is started with its hotkey (Shift_L+F2, through the virtual keyboard) instead of its control
    # socket: for games whose first Vulkan instance takes the socket and a later one presents the frames
    # (DX12 under Proton: DXVK's DXGI, then vkd3d-proton), so the socket never answers
    hotkey_log: bool = False
    # Steam's recording gets its video from the Steam overlay; where the overlay delivers none, Steam opens a
    # recording session and writes nothing, so off vs steam compares two unrecorded conditions: the run's noise
    steam_records: bool = True
    prepare: Callable[[], None] | None = None  # before each launch
    # the game's console log, kept with each pass; `ended` is its line for "the sequence is over", which the
    # measured window must not have reached
    console: Path | None = None
    ended: str | None = None
    settings: dict[str, str] = field(default_factory=dict)  # quality settings the run fixes, for the report


CS2_APPID, CS2_WORKSHOP = 730, 3240880604
CS2_WINDOW = "Counter-Strike 2"
# CS2 rewrites game/csgo/console.log on each start with -condebug; this line says the map is loaded and playing
CS2_INGAME = re.compile(
    r"^(\d\d/\d\d \d\d:\d\d:\d\d) ChangeGameUIState: \S+ -> CSGO_GAME_UI_STATE_INGAME", re.MULTILINE
)


def _cs2_map(steam: Steam) -> str | None:
    """The map to start, as `map_workshop` wants it: the first of the item's `addoninfo.txt` maps. (The FPS
    Benchmark's is `de_dust2`, whose custom config sets the benchmark up and loads `benchmark_mainmap`.)"""
    d = steam.workshop_item(CS2_APPID, CS2_WORKSHOP)
    dirs = sorted(d.glob("*_dir.vpk")) if d else []
    info = vpk_read(dirs[0], "", "addoninfo", "txt") if dirs else None
    m = re.search(r'maps\s*=\s*\[\s*"([^"]+)"', info.decode(errors="replace")) if info else None
    return m.group(1) if m else None


def vpk_entries(path: Path) -> dict[tuple[str, str, str], tuple[int, int, int, bytes]]:
    """(folder, name, extension) -> (archive, offset, length, preload) for every file in a VPK (v1 or v2)
    directory. Archive 0x7FFF means the data follows the tree in the directory file itself."""
    data = path.read_bytes()
    version = int.from_bytes(data[4:8], "little")
    pos = header = 12 if version == 1 else 28
    tree = int.from_bytes(data[8:12], "little")
    out = {}

    def cstr() -> str:
        nonlocal pos
        end = data.index(b"\0", pos)
        s, pos = data[pos:end].decode(errors="replace"), end + 1
        return s

    def u(at: int, n: int) -> int:
        return int.from_bytes(data[at : at + n], "little")

    while ext := cstr():
        while folder := cstr():
            while name := cstr():
                preload, archive, offset, length = u(pos + 4, 2), u(pos + 6, 2), u(pos + 8, 4), u(pos + 12, 4)
                pos += 18
                if archive == 0x7FFF:
                    offset += header + tree
                out[(folder.strip(" "), name, ext)] = (archive, offset, length, data[pos : pos + preload])
                pos += preload
    return out


def vpk_read(dir_vpk: Path, folder: str, name: str, ext: str) -> bytes | None:
    e = vpk_entries(dir_vpk).get((folder, name, ext))
    if not e:
        return None
    archive, offset, length, preload = e
    src = dir_vpk if archive == 0x7FFF else dir_vpk.with_name(dir_vpk.name.replace("_dir.vpk", f"_{archive:03d}.vpk"))
    with open(src, "rb") as f:
        f.seek(offset)
        return preload + f.read(length)


def _cs2_args(steam: Steam) -> list[str]:
    return ["-novid", "-condebug", "+fps_max", "0", "+map_workshop", str(CS2_WORKSHOP), _cs2_map(steam) or ""]


def _cs2_console(steam: Steam) -> Path:
    inst = steam.installed(CS2_APPID)
    assert inst
    return inst / "game/csgo/console.log"


def ingame_since(console: str, since: datetime) -> bool:
    """Whether CS2's console shows the map in game at or after `since` (local time; the log has no year)."""
    for m in CS2_INGAME.finditer(console):
        t = datetime.strptime(f"{since.year}/{m.group(1)}", "%Y/%m/%d %H:%M:%S")
        if t > since.replace(microsecond=0) + timedelta(days=1):
            t = t.replace(year=since.year - 1)
        if t >= since.replace(microsecond=0):
            return True
    return False


def _cs2_ready(ctx: Ctx) -> float:
    path = _cs2_console(ctx.steam)
    since = ctx.notes["launched_at"]

    def ingame():
        keep_in_front(ctx, CS2_WINDOW)  # unfocused, CS2 minimizes its fullscreen window
        try:
            return ingame_since(path.read_text(errors="replace"), since)
        except OSError:
            return False

    if not wait_until(ingame, 240, 2):
        raise RuntimeError(f"CS2 didn't load the benchmark map within 240 s ({path} shows no {CS2_INGAME.pattern!r})")
    return time.monotonic()


def keep_in_front(ctx: Ctx, title: str) -> None:
    from . import kwin

    try:
        kwin.activate(title)
    except (subprocess.SubprocessError, RuntimeError) as e:
        ctx.notes.setdefault("activate_errors", []).append(str(e))


def _cs2_check(steam: Steam) -> str | None:
    if not steam.installed(CS2_APPID):
        return "CS2 (730) isn't fully installed"
    if not _cs2_map(steam):
        return f"the CS2 FPS Benchmark workshop map ({CS2_WORKSHOP}) isn't downloaded: subscribe to it in Steam"
    return None


WUKONG_APPID = 3132990
WUKONG_WINDOW = "b1-Win64-Shipping"
# The tool's screens before its flythrough, in desktop pixels on the owner's 5120x1440 primary output, pinned
# with `--probe wukong`. Each is recognized by a reference crop in refs/ (x, y, width, height of the crop):
# after a shader compile (about 100 s on the first start) the title asks to "Press Any Button", then the menu
# offers Benchmark, then a dialog asks to confirm it.
WUKONG_TITLE = (1165, 892, 280, 50)  # refs/wukong-title-press.png: press a key
WUKONG_MENU = (950, 625, 260, 50)  # refs/wukong-menu-benchmark.png: click the label
WUKONG_START = (1043, 648)
WUKONG_CONFIRM = (2110, 636, 900, 60)  # refs/wukong-confirm.png: click Confirm
WUKONG_CONFIRM_BUTTON = (2285, 845)
REFS = Path(__file__).parent / "refs"


def screen_matches(ref: Path, box: tuple[int, int, int, int], shot: Path, tolerance: float = 0.08) -> bool:
    """Whether a screenshot's `box` looks like `ref` (normalized RMSE below `tolerance`)."""
    x, y, w, h = box
    out = subprocess.run(["magick", str(shot), "-crop", f"{w}x{h}+{x}+{y}", "+repage", str(ref), "-metric", "RMSE",
                          "-compare", "-format", "%[distortion]", "info:"], capture_output=True, text=True,
                         check=False)  # fmt: skip
    try:
        return float(out.stdout.strip() or "1") < tolerance
    except ValueError:
        return False


def _wukong_ready(ctx: Ctx) -> float:
    """Walk the tool from its title to the flythrough: a screenshot every 3 s, and on each known screen the
    press it wants. Returns when Confirm has been clicked."""
    from .uinput import Input

    shot = ctx.pass_dir / "screen.png"
    steps: list[str] = ctx.notes.setdefault("wukong_screens", [])
    end = time.monotonic() + 400
    pressed = 0.0  # a second press would land on the menu (Benchmark) and then on the dialog (Confirm)
    with Input() as i:
        while time.monotonic() < end:
            keep_in_front(ctx, WUKONG_WINDOW)
            screenshot(shot)
            if screen_matches(REFS / "wukong-confirm.png", WUKONG_CONFIRM, shot):
                steps.append("confirm")
                i.click(*WUKONG_CONFIRM_BUTTON)
                return time.monotonic()
            if screen_matches(REFS / "wukong-menu-benchmark.png", WUKONG_MENU, shot):
                steps.append("menu")
                i.click(*WUKONG_START)
            elif time.monotonic() - pressed > 20 and screen_matches(
                REFS / "wukong-title-press.png", WUKONG_TITLE, shot
            ):
                steps.append("title")
                i.key("space")
                pressed = time.monotonic()
            time.sleep(3)
    raise RuntimeError(f"the Wukong benchmark tool didn't get to its flythrough within 400 s (last screen: {shot})")


def _wukong_check(steam: Steam) -> str | None:
    return None if steam.installed(WUKONG_APPID) else "the Black Myth: Wukong Benchmark Tool (3132990) isn't installed"


Q2RTX_APPID = 1089130
Q2RTX_WINDOW = "Quake II RTX"
# A homedir of its own, wiped before each launch: the launch line alone sets every setting, the owner's q2config.cfg
# stays as it is, and the console log is this launch's. Inside HOME, which pressure-vessel shows the game.
Q2RTX_HOME = Path.home() / ".cache/nightcap-overhead/q2rtx"
Q2RTX_CONSOLE = Q2RTX_HOME / "baseq2/logs/nc-overhead.log"
# pak0.pak's demo of the map "demo2" (Installation): 630 server frames at 10 Hz, 63 s of game time. At timescale 0.5
# it lasts 126 s, more than warm-up and window, so no reload falls into them (looping it would put a map load there).
# Every frame is still path-traced anew. Not `timedemo`: its length would depend on the frame rate.
Q2RTX_DEMO, Q2RTX_MAP = "q2demo1", "demo2"
# the line the renderer prints as the map's load starts; the demo plays a few seconds later, well inside the warm-up
Q2RTX_LOADING = re.compile(rf"\bloading {Q2RTX_MAP}\b")
Q2RTX_ENDED = "Demo finished"
Q2RTX_SETTINGS = {
    "vid_rtx": "1",
    "vid_fullscreen": "1",  # the first mode: "desktop", the primary output's size
    "vid_display": "0",
    "vid_vsync": "0",
    "r_maxfps": "0",  # uncapped (the engine's limit is 1000)
    "cl_async": "1",
    "cl_autopause": "0",
    "timescale": "0.5",
    "viewsize": "100",  # resolution scale, no dynamic scaling, no FSR
    "drs_enable": "0",
    "flt_fsr_enable": "0",
    "flt_enable": "1",
    "flt_taa": "2",
    "pt_num_bounce_rays": "1",
    "pt_reflect_refract": "2",
    "pt_caustics": "1",
    "gr_enable": "1",
    "bloom_enable": "1",
    "ray_tracing_api": "query",
    "sun_preset": "5",  # morning: a fixed sun, not the time of day
}


def _q2rtx_args(steam: Steam) -> list[str]:
    cvars = {"homedir": str(Q2RTX_HOME), "logfile_name": Q2RTX_CONSOLE.stem, "logfile_flush": "1", "logfile": "1"}
    sets = [a for k, v in (cvars | Q2RTX_SETTINGS).items() for a in ("+set", k, v)]
    return [*sets, "+demo", Q2RTX_DEMO]


def _q2rtx_prepare() -> None:
    shutil.rmtree(Q2RTX_HOME, ignore_errors=True)
    Q2RTX_CONSOLE.parent.mkdir(parents=True)


def _q2rtx_ready(ctx: Ctx) -> float:
    def loading():
        keep_in_front(ctx, Q2RTX_WINDOW)  # unfocused, it renders at 60 FPS at most
        try:
            return Q2RTX_LOADING.search(Q2RTX_CONSOLE.read_text(errors="replace"))
        except OSError:
            return False

    if not wait_until(loading, 180, 1):
        raise RuntimeError(f"Quake II RTX didn't load its demo within 180 s ({Q2RTX_CONSOLE} shows no "
                           f"{Q2RTX_LOADING.pattern!r})")  # fmt: skip
    return time.monotonic()


def _q2rtx_check(steam: Steam) -> str | None:
    inst = steam.installed(Q2RTX_APPID)
    return None if inst and (inst / "baseq2/pak0.pak").is_file() else "Quake II RTX (1089130) isn't fully installed"


def sequence_ended(console: Path, ended: str) -> bool:
    try:
        return ended in console.read_text(errors="replace")
    except OSError:
        return False


BENCHMARKS = {
    "cs2": Benchmark("cs2", CS2_APPID, _cs2_args, _cs2_ready, _cs2_check, CS2_WINDOW),
    "q2rtx": Benchmark(
        "q2rtx",
        Q2RTX_APPID,
        _q2rtx_args,
        _q2rtx_ready,
        _q2rtx_check,
        Q2RTX_WINDOW,
        prepare=_q2rtx_prepare,
        console=Q2RTX_CONSOLE,
        ended=Q2RTX_ENDED,
        settings=Q2RTX_SETTINGS,
    ),
    "wukong": Benchmark(
        "wukong",
        WUKONG_APPID,
        lambda s: [],
        _wukong_ready,
        _wukong_check,
        WUKONG_WINDOW,
        hotkey_log=True,
        steam_records=False,
    ),
}


# --- the plan ----------------------------------------------------------------------------------------


def steam_recording(cond: str) -> bool:
    return cond == "steam"


def plan(benchmarks: list[str], conditions: list[str], rounds: int) -> list[tuple[str, int, str]]:
    """(benchmark, round, condition) passes: every round holds each condition once, and starts with the
    conditions that need Steam's recording setting as the previous round left it, so each round switches it
    once at most. Inside a group the order alternates between rounds, so no condition always runs first."""
    on = [c for c in conditions if steam_recording(c)]
    off = [c for c in conditions if not steam_recording(c)]
    state: bool | None = None
    out, k = [], 0
    for b in benchmarks:
        for r in range(1, rounds + 1):
            g_on, g_off = (on, off) if k % 2 == 0 else (on[::-1], off[::-1])
            groups = [g_off, g_on] if state is False else [g_on, g_off]
            for g in groups:
                out += [(b, r, c) for c in g]
                if g:
                    state = steam_recording(g[0])
            k += 1
    return out


def switches(passes: list[tuple[str, int, str]]) -> int:
    states = [steam_recording(c) for _, _, c in passes]
    return sum(a != b for a, b in itertools.pairwise(states))


# --- a pass ------------------------------------------------------------------------------------------


def _game_sockets(ctx: Ctx) -> list[str]:
    """MangoHud control sockets of the game's processes (new since the launch)."""
    tree = set(realsteam.descendants(ctx.reaper))
    before = ctx.notes.get("sockets_before", set())
    socks = mangohud.sockets()
    mine = [n for n, pid in socks.items() if pid in tree]
    # in a pid namespace (pressure-vessel can make one) the pid in the name is the inner one
    return mine or [n for n in socks if n not in before]


def _start_logs(socks: list[str]) -> list[str]:
    """Start MangoHud's log over every socket at once; the ones that answer. A process that loads MangoHud
    but never presents a frame (a launcher, a web helper) accepts the connection and never greets."""
    from concurrent.futures import ThreadPoolExecutor

    def start(name: str) -> str | None:
        try:
            mangohud.start_log(name)
            return name
        except OSError:
            return None

    with ThreadPoolExecutor(len(socks)) as pool:
        live = [n for n in pool.map(start, socks) if n]
    if not live:
        raise RuntimeError(f"none of the {len(socks)} MangoHud sockets in the game answered")
    return live


def footage_bytes(dirs: list[Path], since: float, until: float | None = None) -> int:
    """Bytes of the files under `dirs` last written in [since, until] (wall clock): what a recorder wrote,
    untouched by its own trimming of old footage."""
    total = 0
    for d in dirs:
        for p, _, files in os.walk(d) if d.exists() else []:
            for f in files:
                try:
                    st = os.stat(os.path.join(p, f))
                except OSError:
                    continue
                if st.st_mtime >= since and (until is None or st.st_mtime <= until):
                    total += st.st_size
    return total


def target_bitrate(root: Path, since: float, until: float) -> int | None:
    """The video bit rate (bits per second) a Recording under `root` written in [since, until] names as its
    target, or None."""
    for meta in root.glob("video/*/nightcap.json"):
        if footage_bytes([meta.parent], since, until):
            try:
                return int(json.loads(meta.read_text())["videoBitrate"])
            except (OSError, ValueError, KeyError):
                continue
    return None


def recorded_since(videos: Path, appid: int, since: float) -> dict[str, int]:
    """Steam's recording folders of `appid` (`bg_<appid>_...` under `videos`) with footage written since `since`
    (wall clock): name -> bytes."""
    found = {d.name: footage_bytes([d], since) for d in sorted(videos.glob(f"bg_{appid}_*"))}
    return {name: n for name, n in found.items() if n}


def screenshot(path: Path) -> None:
    subprocess.run(["spectacle", "-b", "-n", "-f", "-o", str(path)], timeout=30, check=False,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)  # fmt: skip


@dataclass
class Nightcap:
    """The Nightcap condition: the command that starts it, run in a systemd scope (its cgroup is what the
    resources are read from), and the root its footage goes to."""

    cmd: str
    root: Path
    ready_s: float = 10
    unit: str | None = None
    n: int = 0

    def start(self, out: Path) -> str:
        self.n += 1
        # with the suffix: without it `systemctl show` looks for a service, and the sampler finds no cgroup
        self.unit = f"nc-overhead-nightcap-{os.getpid()}-{self.n}.scope"
        with open(out, "ab") as f:
            subprocess.Popen(["systemd-run", "--user", "--scope", "--quiet", "--collect", f"--unit={self.unit}",
                              "sh", "-c", self.cmd], env=realsteam.user_environment(), stdin=subprocess.DEVNULL,
                             stdout=f, stderr=subprocess.STDOUT, start_new_session=True)  # fmt: skip
        time.sleep(self.ready_s)
        return self.unit

    def stop(self) -> None:
        if self.unit:
            subprocess.run(["systemctl", "--user", "stop", self.unit], check=False, capture_output=True)
            self.unit = None


def run_pass(steam: Steam, bench: Benchmark, cond: str, pass_dir: Path, warmup: float, measure: float,
             nightcap: Nightcap | None = None, shots_every: float | None = None) -> dict:  # fmt: skip
    """One pass: launch, wait for the sequence, warm up, log `measure` seconds (if > 0), quit the game."""
    pass_dir.mkdir(parents=True, exist_ok=True)
    res: dict = {"benchmark": bench.name, "condition": cond, "load_before": os.getloadavg()}
    unit = nightcap.start(pass_dir / "nightcap.log") if cond == "nightcap" and nightcap else None
    sampler = metrics.Sampler(unit).start()
    ctx = Ctx(steam, pass_dir, 0, time.monotonic(), {"sockets_before": set(mangohud.sockets())})
    ctx.notes["launched_at"] = datetime.now()
    shooter = _Shooter(pass_dir, shots_every).start() if shots_every else None
    try:
        if bench.appid in running_games():
            raise RuntimeError(f"{bench.name} still runs from before: a launch now would only bring it forward")
        log(f"{bench.name} / {cond}: launching")
        if bench.prepare:
            bench.prepare()
        steam.launch(bench.appid, bench.args(steam))
        ctx.reaper = wait_until(lambda: running_games().get(bench.appid), 120, 0.5)
        if not ctx.reaper:
            raise RuntimeError(f"Steam didn't start {bench.name} ({bench.appid}) within 120 s")
        anchor = bench.ready(ctx)
        res["ready_after_s"] = round(anchor - ctx.launched, 1)
        log(f"{bench.name} / {cond}: sequence started after {res['ready_after_s']} s, warming up {warmup:.0f} s")
        time.sleep(max(0.0, anchor + warmup - 12 - time.monotonic()))
        keep_in_front(ctx, bench.window)
        time.sleep(max(0.0, anchor + warmup - 10 - time.monotonic()))
        if not shooter:
            screenshot(pass_dir / "warmup.png")
        time.sleep(max(0.0, anchor + warmup - time.monotonic()))
        if measure <= 0:
            return res
        for f in LOGS.glob("*.csv"):
            f.unlink()
        if bench.hotkey_log:
            from . import uinput

            keep_in_front(ctx, bench.window)
            with uinput.Input() as keys:
                time.sleep(0.5)
                wall0 = time.time()
                sampler.mark("start")
                keys.chord("shift_l", "f2")
                time.sleep(measure)
                keep_in_front(ctx, bench.window)
                keys.chord("shift_l", "f2")
                sampler.mark("end")
                wall1 = time.time()
            res["mangohud_logging"] = "hotkey"
            # MangoHud writes the CSV once the log stops
            wait_until(lambda: any(not f.name.endswith("_summary.csv") for f in LOGS.glob("*.csv")), 20)
            time.sleep(2)
        else:
            socks = _game_sockets(ctx)
            if not socks:
                raise RuntimeError(f"no MangoHud control socket in {bench.name}'s processes")
            wall0 = time.time()
            sampler.mark("start")
            socks = _start_logs(socks)
            res["mangohud_logging"] = f"socket ({len(socks)})"
            time.sleep(measure)
            for s in socks:
                mangohud.stop_log(s)
            sampler.mark("end")
            wall1 = time.time()
        if bench.ended and bench.console and sequence_ended(bench.console, bench.ended):
            raise RuntimeError(f"{bench.name}'s sequence was over before the window's end ({bench.ended!r} in "
                               f"{bench.console}): warm-up and window are too long for it")  # fmt: skip
        res["window"] = [wall0, wall1]
        logs = [f for f in LOGS.glob("*.csv") if not f.name.endswith("_summary.csv")]
        if not logs:
            raise RuntimeError(f"MangoHud wrote no log in {LOGS}")
        # one log per process that renders; the game's is the one with the most frames
        best = max(logs, key=lambda f: len(mangohud.frametimes(f)))
        shutil.move(best, pass_dir / "mangohud.csv")
        res |= mangohud.stats(mangohud.frametimes(pass_dir / "mangohud.csv"))
        res["resources"] = sampler.summary("start", "end")
        if problems := sampler.problems("start", "end"):
            res["sampler_problems"] = problems
        steam_dirs = [d for d in [realsteam.recordings_dir(steam.root)] if d.exists()]
        steam_bytes = footage_bytes([d for d in steam_dirs], wall0, wall1)
        res["steam_footage_mb"] = round(steam_bytes / 1e6, 1)
        res["steam_gb_per_h"] = round(steam_bytes / (wall1 - wall0) * 3600 / 1e9, 2)
        if nightcap:
            nc = footage_bytes([nightcap.root], wall0, wall1)
            res["nightcap_footage_mb"] = round(nc / 1e6, 1)
            res["nightcap_gb_per_h"] = round(nc / (wall1 - wall0) * 3600 / 1e9, 2)
            if target := target_bitrate(nightcap.root, wall0, wall1):
                res["nightcap_video_bitrate"] = target
        return res
    finally:
        if shooter:
            shooter.stop()
        if ctx.reaper:
            log(f"{bench.name} / {cond}: quitting the game")
            quit_game(bench, res)
            time.sleep(10)  # Proton's wineserver and Steam's bookkeeping wind down before the next launch
        sampler.stop()
        if bench.console and ctx.reaper and bench.console.is_file():
            shutil.copyfile(bench.console, pass_dir / "console.log")
        if nightcap:
            nightcap.stop()
        res |= {k: ctx.notes[k] for k in ("wukong_screens", "activate_errors") if ctx.notes.get(k)}
        (pass_dir / "pass.json").write_text(json.dumps(res, indent=2, default=str) + "\n")


def quit_game(bench: Benchmark, res: dict) -> None:
    """Kill the game's process tree and wait until Steam's reaper for it is gone. The reaper is looked up
    afresh each time: the one first seen at launch may have been a step before the game."""
    for attempt in range(3):
        reaper = running_games().get(bench.appid)
        if not reaper:
            return
        if attempt:
            # something started after kill_tree listed the tree (a crash handler, say), or the reaper
            # outlived its children: list it again and take the reaper down with it
            left = [realsteam.cmdline_of(p)[:80] for p in realsteam.descendants(reaper)]
            log(f"warning: {bench.name} still runs after SIGKILL ({'; '.join(left) or 'only the reaper'}); "
                "killing the reaper too")  # fmt: skip
            res.setdefault("quit_leftovers", []).extend(left or ["reaper"])
        realsteam.kill_tree(reaper, keep_root=not attempt, grace=20 if not attempt else 5)
        if wait_until(lambda: bench.appid not in running_games(), 20):
            return
    raise RuntimeError(f"{bench.name} still runs after three attempts to quit it")


class _Shooter:
    """A screenshot every few seconds (for `--probe`)."""

    def __init__(self, dir: Path, every: float):
        import threading

        self.dir, self.every, self._stop = dir, every, threading.Event()
        self._t = threading.Thread(target=self._loop, daemon=True)
        self.t0 = time.monotonic()

    def start(self):
        self._t.start()
        return self

    def _loop(self):
        while not self._stop.wait(self.every):
            screenshot(self.dir / f"shot-{time.monotonic() - self.t0:05.0f}s.png")

    def stop(self):
        self._stop.set()
        self._t.join(40)


# --- judging -----------------------------------------------------------------------------------------


def _median(results: list[dict], bench: str, cond: str, key: str) -> float | None:
    v = [r[key] for r in results if r["benchmark"] == bench and r["condition"] == cond and r.get(key) is not None]
    return float(np.median(v)) if v else None


def noise(results: list[dict], bench: str, key: str) -> float:
    """Run-to-run noise: the spread of the "off" runs relative to their median, at least 1 %."""
    v = [r[key] for r in results if r["benchmark"] == bench and r["condition"] == "off" and r.get(key)]
    if len(v) < 2:
        return NOISE_FLOOR
    return max(NOISE_FLOOR, (max(v) - min(v)) / float(np.median(v)))


def judge(results: list[dict], benchmarks: list[str], conditions: list[str],
          unrecorded: frozenset[str] = frozenset()) -> list[tuple[str, str, str, str]]:  # fmt: skip
    """The budget, per benchmark: (status, scope, check, summary). `parity.steam` is the one PASS / MISS line
    (informative); what each condition costs against off is a NOTE. `unrecorded`: benchmarks Steam doesn't record
    (see Benchmark.steam_records), where off vs steam is the run's noise and parity has nothing to judge against."""
    lines = []
    for b in benchmarks:
        med = {c: {k: _median(results, b, c, k) for k in METRIC_NAMES} for c in conditions}
        off = med.get("off", {})
        for c in [c for c in conditions if c != "off"]:
            parts = []
            for k, label in METRIC_NAMES.items():
                x, o = med[c][k], off.get(k)
                if x is None or not o:
                    parts.append(f"{label} n/a")
                    continue
                parts.append(f"{label} {x:.1f} vs {o:.1f} ({(x - o) / o * 100:+.1f} %)")
            noise_only = c == "steam" and b in unrecorded
            name = f"noise.{c}" if noise_only else f"cost.{c}"
            if any("n/a" in p for p in parts):
                lines.append(("SKIP", b, name, "; ".join(parts)))
            elif noise_only:
                lines.append(("NOTE", b, name, f"Steam doesn't record {b}, so this is off vs off: " + "; ".join(parts)))
            else:  # what recording costs against off: reported, not a budget
                lines.append(("NOTE", b, name, "; ".join(parts)))
        if b in unrecorded:
            lines.append(("SKIP", b, "parity.steam", f"Steam doesn't record {b}: no Steam recording to compare with"))
        elif "nightcap" in conditions and "steam" in conditions:
            parts, miss = [], False
            for k, label in METRIC_NAMES.items():
                x, s, n = med["nightcap"][k], med["steam"][k], noise(results, b, k)
                if x is None or s is None:
                    parts.append(f"{label} n/a")
                    continue
                miss |= x < s * (1 - n)
                parts.append(f"{label} {x:.1f} vs Steam {s:.1f} ({(x - s) / s * 100:+.1f} %, noise {n * 100:.1f} %)")
            status = "SKIP" if any("n/a" in p for p in parts) else "MISS" if miss else "PASS"
            lines.append((status, b, "parity.steam", "; ".join(parts)))
        else:
            lines.append(("SKIP", b, "parity.steam", "needs both the steam and the nightcap condition"))
    return lines


def settings_notes(benches: list[Benchmark]) -> list[tuple[str, str, str, str]]:
    return [("NOTE", b.name, "settings", " ".join(f"{k}={v}" for k, v in b.settings.items()))
            for b in benches if b.settings]  # fmt: skip


def footage_notes(results: list[dict], benches: list[Benchmark], output: tuple[int, int] | None) -> list[tuple]:
    """The footage rates, against what Steam's default comes to at `output`'s size and Nightcap's own target."""
    notes = []
    for b in benches:
        rates = [r["steam_gb_per_h"] for r in results if r["benchmark"] == b.name and r["condition"] == "steam"]
        if rates and not b.steam_records:
            notes.append(("NOTE", b.name, "footage.steam", ("Steam recording doesn't record it (no video from the "
                          f"Steam overlay): {np.mean(rates):.2f} GB/h")))  # fmt: skip
        elif rates:
            expected = "expected n/a: the primary output's size is unknown"
            if output:
                gbh = expected_gb_per_h(steam_video_bitrate(*output), AUDIO_TRACKS["steam"])
                expected = f"expected about {gbh:.1f} at {output[0]}x{output[1]}"
            notes.append(("NOTE", b.name, "footage.steam",
                          f"Steam recording wrote {np.mean(rates):.2f} GB/h ({expected})"))  # fmt: skip
        passes = [r for r in results if r["benchmark"] == b.name and r["condition"] == "nightcap"]
        rates = [r.get("nightcap_gb_per_h") for r in passes]
        if rates and None not in rates:
            expected = "expected n/a: no Recording names its target"
            if target := next((r["nightcap_video_bitrate"] for r in passes if "nightcap_video_bitrate" in r), None):
                gbh = expected_gb_per_h(target, AUDIO_TRACKS["nightcap"])
                expected = (f"expected about {gbh:.1f}: its target of {target / 1e6:.1f} Mbit/s of video and "
                            f"{AUDIO_TRACKS['nightcap']} audio tracks")  # fmt: skip
            notes.append(("NOTE", b.name, "footage.nightcap", f"Nightcap wrote {np.mean(rates):.2f} GB/h ({expected})"))
    return notes


def verify_conditions(results: list[dict], unrecorded: frozenset[str] = frozenset()) -> list[str]:
    """What contradicts a pass's condition: Steam recording must have written footage in its passes and only
    there (in none for the `unrecorded` benchmarks), and Nightcap in its own."""
    bad = []
    for r in results:
        if "steam_footage_mb" not in r:
            continue
        name = f"{r['benchmark']} r{r.get('round', '?')} {r['condition']}"
        wrote = r["steam_footage_mb"] > 0
        if (steam_recording(r["condition"]) and r["benchmark"] not in unrecorded) != wrote:
            bad.append(f"{name}: Steam recording {'wrote' if wrote else 'did not write'} {r['steam_footage_mb']} MB")
        if r["condition"] == "nightcap" and not r.get("nightcap_footage_mb"):
            bad.append(f"{name}: Nightcap wrote nothing to its root")
    return bad


def resources_line(results: list[dict]) -> tuple[str, str, str, str]:
    """The `resources.sampled` check: FAIL with what `Sampler.problems` found, pass by pass."""
    bad = [f"{r['benchmark']} r{r.get('round', '?')} {r['condition']}: {'; '.join(r['sampler_problems'])}"
           for r in results if r.get("sampler_problems")]  # fmt: skip
    return "FAIL" if bad else "PASS", "run", "resources.sampled", " | ".join(bad) or "every pass's resources sampled"


def tables(results: list[dict], benchmarks: list[str], conditions: list[str]) -> str:
    md = []
    for b in benchmarks:
        md += [f"## {b}", "", ("| condition | runs: avg FPS | median avg FPS | runs: 1% low | median 1% low | GPU % | NVENC % "
               "| footage GB/h | recorder CPU s/min | recorder RSS / VRAM MB |"), "|---|---|---|---|---|---|---|---|---|---|"]  # fmt: skip
        for c in conditions:
            rs = [r for r in results if r["benchmark"] == b and r["condition"] == c and "avg_fps" in r]
            if not rs:
                continue
            res = [r.get("resources") or {} for r in rs]

            def mean(key, src=res):
                v = [x[key] for x in src if x.get(key) is not None]
                return f"{np.mean(v):.1f}" if v else "–"

            gbh = "nightcap_gb_per_h" if c == "nightcap" else "steam_gb_per_h"
            rec = "–", "–"
            if c == "nightcap":
                rec = mean("cpu_s_per_min"), f"{mean('peak_rss_mb')} / {mean('peak_vram_mb')}"
            md.append(
                f"| {c} | {', '.join(f'{r["avg_fps"]:.1f}' for r in rs)} | {_median(results, b, c, 'avg_fps'):.1f} "
                f"| {', '.join(f'{r["low1_fps"]:.1f}' for r in rs)} | {_median(results, b, c, 'low1_fps'):.1f} "
                f"| {mean('gpu_util_pct')} | {mean('nvenc_util_pct')} | {mean(gbh, rs)} | {rec[0]} | {rec[1]} |"
            )
        md.append("")
    return "\n".join(md)


# --- the run -----------------------------------------------------------------------------------------


def close_and_journal(steam: Steam, lc: Path, appids: list[int], run: Path) -> str | None:
    """Journal what to put back, close Steam and return its recording setting. The setting is read only once Steam
    has closed: it rewrites localconfig.vdf on exit, so before that the file may be behind. Until then the journal
    holds no setting, and `restore` leaves it alone."""
    entry = {"localconfig": str(lc), "steam_was_running": steam.running(), "appids": appids, "run": str(run)}
    JOURNAL.write(entry)
    steam.shutdown()
    original = realsteam.record_mode(lc.read_text())
    JOURNAL.write(entry | {"record_mode": original})
    return original


def raise_on_signals() -> None:
    """SIGTERM and SIGHUP raise like a ^C does, so that the `finally` restoring Steam runs."""

    def on_signal(signum, _):
        raise KeyboardInterrupt(f"signal {signum}")

    for s in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(s, on_signal)


def restore(steam: Steam, journal: Journal | None = None) -> str | None:
    """Put back what the journal says the run changed. Returns what was restored, or None if nothing was due."""
    journal = journal or JOURNAL
    j = journal.read()
    if not j:
        return None
    for appid, reaper in running_games().items():
        if appid in j.get("appids", []):
            realsteam.kill_tree(reaper)
    steam.shutdown()
    mode = j.get("record_mode")
    if mode is not None:
        realsteam.set_record_mode(Path(j["localconfig"]), mode)
    if j.get("steam_was_running"):
        steam.start()
    journal.clear()
    running = f"Steam {'running' if j.get('steam_was_running') else 'closed'}"
    return running if mode is None else f"BackgroundRecordMode {mode}, {running}"


def preflight(steam: Steam, benches: list[Benchmark], nightcap: Nightcap | None) -> list[str]:
    problems = [p for b in benches if (p := b.check(steam))]
    for tool in ("mangohud", "spectacle", "kscreen-doctor", "systemd-run", "nvidia-smi"):
        if not shutil.which(tool):
            problems.append(f"{tool} isn't installed")
    if not os.access("/dev/uinput", os.W_OK):
        problems.append("/dev/uinput isn't writable (the virtual mouse needs it)")
    if running := running_games():
        problems.append(f"a game is running (appid {', '.join(map(str, running))}): quit it first")
    try:
        if realsteam.record_mode(realsteam.localconfig(steam.root).read_text()) is None:
            problems.append("localconfig.vdf has no GameRecording/BackgroundRecordMode: open Steam's Game Recording "
                            "settings once")  # fmt: skip
    except (OSError, RuntimeError) as e:
        problems.append(f"can't read Steam's localconfig.vdf: {e}")
    if nightcap and not nightcap.root.is_dir():
        problems.append(f"--nightcap-root {nightcap.root} isn't a folder")
    return problems


def estimate_min(passes: int, benches: int, restarts: int, warmup: float, measure: float, prime: bool) -> int:
    per_pass = 40 + warmup + measure + 20  # launch and load, the window, quitting
    return round((passes * per_pass + (benches * (per_pass + 60) if prime else 0) + restarts * 60) / 60)


DEFAULT_BENCHMARKS = "cs2,q2rtx"
PROBE_MEASURE = 10  # seconds of frame times a probe logs, to see MangoHud answer


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="e2e/overhead", description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)  # fmt: skip
    p.add_argument("--yes", action="store_true", help="the owner has said yes: don't ask")
    p.add_argument("--benchmarks", default=DEFAULT_BENCHMARKS)
    p.add_argument("--conditions", help="default off,steam, plus nightcap with --nightcap")
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--warmup", type=float, default=30)
    p.add_argument("--measure", type=float, default=60)
    p.add_argument("--no-prime", action="store_true", help="skip the unmeasured first launch per benchmark")
    p.add_argument("--nightcap", metavar="CMD", help="shell command that starts Nightcap (the nightcap condition)")
    p.add_argument("--nightcap-root", type=Path, help="Nightcap's root, for its footage rate")
    p.add_argument("--nightcap-ready", type=float, default=10, help="seconds Nightcap gets to start (default 10)")
    p.add_argument("--probe", choices=sorted(BENCHMARKS), help="one pass in the running Steam with "
                   "Steam recording on and a screenshot every 5 s: to pin down a launch line or a click, and see "
                   "what Steam records")  # fmt: skip
    p.add_argument("--restore", action="store_true", help="only put back what a broken run left changed")
    args = p.parse_args(argv)

    steam = Steam()
    benches = [BENCHMARKS[b] for b in args.benchmarks.split(",")]
    conditions = (args.conditions or ("off,steam,nightcap" if args.nightcap else "off,steam")).split(",")
    if bad := set(conditions) - {"off", "steam", "nightcap"}:
        p.error(f"unknown conditions: {', '.join(bad)}")
    if "nightcap" in conditions and not (args.nightcap and args.nightcap_root):
        p.error("the nightcap condition needs --nightcap and --nightcap-root")
    nightcap = Nightcap(args.nightcap, args.nightcap_root, args.nightcap_ready) if args.nightcap else None

    try:
        lock = Lock(ROOT / "run.lock", wait=False).__enter__()
    except SystemExit as e:
        print(e, file=sys.stderr)
        return 2
    try:
        if done := restore(steam):
            log(f"a previous run had left Steam changed; restored: {done}")
        if args.restore:
            return 0
        if args.probe:
            return probe(steam, BENCHMARKS[args.probe], args.warmup + args.measure)
        return measure_run(steam, benches, conditions, nightcap, args)
    finally:
        lock.__exit__(None, None, None)


def probe(steam: Steam, bench: Benchmark, seconds: float) -> int:
    """One pass with a screenshot every 5 s, Steam recording on: after `seconds` of the sequence it logs a few
    seconds of frame times (does MangoHud answer?), then says what Steam recorded. Steam is restarted with MangoHud
    and put back as it was afterwards, its recording setting too."""
    if problems := [x for x in [bench.check(steam)] if x] + [x for x in preflight(steam, [], None) if "game" in x]:
        print("\n".join(problems), file=sys.stderr)
        return 2
    d = OUT / f"probe-{bench.name}-{datetime.now(UTC):%Y%m%dT%H%M%SZ}"
    d.mkdir(parents=True)
    LOGS.mkdir(parents=True, exist_ok=True)
    lc = realsteam.localconfig(steam.root)
    raise_on_signals()
    since = None
    try:
        close_and_journal(steam, lc, [bench.appid], d)
        realsteam.set_record_mode(lc, "1")
        steam.start(mangohud.env(LOGS), d / "steam.log")
        time.sleep(20)
        since = time.time()
        res = run_pass(steam, bench, "probe", d, warmup=seconds, measure=PROBE_MEASURE, shots_every=5)
        print(json.dumps(res, indent=2, default=str))
    except BaseException as e:  # noqa: BLE001 - report it, restore Steam, then show what there is
        print(f"probe failed: {e!r}", file=sys.stderr)
    finally:
        log(f"restored: {restore(steam)}")
    if since:
        found = recorded_since(realsteam.recordings_dir(steam.root), bench.appid, since)
        line = ", ".join(f"{name} {n / 1e6:.1f} MB" for name, n in found.items())
        print(f"Steam recording: {line or f'wrote nothing for appid {bench.appid}'}")
    print(f"screenshots and logs: {d}")
    return 0


def measure_run(steam: Steam, benches: list[Benchmark], conditions: list[str], nightcap: Nightcap | None,
                args) -> int:  # fmt: skip
    if problems := preflight(steam, benches, nightcap):
        print("Can't start:\n  " + "\n  ".join(problems), file=sys.stderr)
        return 2
    passes = plan([b.name for b in benches], conditions, args.rounds)
    restarts = switches(passes) + 2
    minutes = estimate_min(len(passes), len(benches), restarts, args.warmup, args.measure, not args.no_prime)
    if not args.yes:
        print(f"This takes the desktop over for about {minutes} minutes: {len(passes)} benchmark passes "
              f"({', '.join(b.name for b in benches)} x {', '.join(conditions)} x {args.rounds} rounds), Steam closed "
              f"and restarted {restarts} times, a virtual mouse clicking. Steam recording is put back as it is now "
              "at the end. Keep the desktop idle meanwhile.")  # fmt: skip
        if input("Start? [y/N] ").strip().lower() not in ("y", "yes"):
            return 2

    started = datetime.now(UTC)
    dir = OUT / f"{started:%Y%m%dT%H%M%SZ}"
    dir.mkdir(parents=True)
    LOGS.mkdir(parents=True, exist_ok=True)
    log(f"run {dir} (about {minutes} min)")
    lc = realsteam.localconfig(steam.root)
    original = None
    raise_on_signals()

    results: list[dict] = []
    harness: list[tuple[str, str, str, str]] = []
    error = None
    env = mangohud.env(LOGS)
    state: bool | None = None

    def switch(on: bool) -> None:
        nonlocal state
        if state == on:
            return
        steam.shutdown()
        realsteam.set_record_mode(lc, "1" if on else "0")
        steam.start(env, dir / "steam.log")
        log("letting Steam settle for 20 s")
        time.sleep(20)
        state = on

    try:
        original = close_and_journal(steam, lc, [b.appid for b in benches], dir)
        bench_by_name = {b.name: b for b in benches}
        primed: set[str] = set()
        for b_name, rnd, cond in passes:
            b = bench_by_name[b_name]
            switch(steam_recording(cond))
            if not args.no_prime and b_name not in primed:
                log(f"{b_name}: priming (shader caches, first-run screens), not measured")
                run_pass(steam, b, "prime", dir / f"{b_name}-prime", args.warmup, 0)
                primed.add(b_name)
            r = run_pass(steam, b, cond, dir / f"{b_name}-r{rnd}-{cond}", args.warmup, args.measure, nightcap)
            r["round"] = rnd
            results.append(r)
            log(f"{b_name} r{rnd} {cond}: avg {r.get('avg_fps')} FPS, 1% low {r.get('low1_fps')}")
    except BaseException as e:  # noqa: BLE001 - a ^C or a signal must restore Steam too
        error = e
        (dir / "error.txt").write_text("".join(traceback.format_exception(e)))
        log(f"the run broke down: {e!r}; restoring Steam")
    finally:
        try:
            was_running = (JOURNAL.read() or {}).get("steam_was_running")
            restore(steam)
            now, running = realsteam.record_mode(lc.read_text()), steam.running()
            ok = original in (now, None) and running == bool(was_running)  # None: the run never read it
            harness.append(("PASS" if ok else "FAIL", "run", "steam.restored",
                            (f"BackgroundRecordMode {now} (was {original}), Steam {'running' if running else 'closed'} "
                            f"(was {'running' if was_running else 'closed'})")))  # fmt: skip
        except Exception as e:  # noqa: BLE001
            harness.append(("FAIL", "run", "steam.restored", f"restoring failed: {e!r}; run e2e/overhead --restore"))

    expected = len(passes)
    complete = [r for r in results if r.get("frames", 0) > 0.8 * args.measure * 20]  # at least 20 FPS throughout
    harness.insert(0, ("PASS" if error is None and len(complete) == expected else "FAIL", "run", "run.completes",
                       f"{len(complete)}/{expected} passes logged" + (f"; broke down: {error!r}" if error else "")))  # fmt: skip
    unrecorded = frozenset(b.name for b in benches if not b.steam_records)
    bad = verify_conditions(results, unrecorded)
    harness.append(("FAIL" if bad else "PASS", "run", "conditions.hold",
                    "; ".join(bad) or "Steam recording wrote footage in its passes and in no other"))  # fmt: skip
    harness.append(resources_line(results))
    for b in benches:
        rs = [r for r in results if r["benchmark"] == b.name]
        if rs:
            ready = [r["ready_after_s"] for r in rs if "ready_after_s" in r]
            harness.append(("PASS" if len(ready) == len(rs) else "FAIL", b.name, "launch",
                            f"sequence started {min(ready):.0f}-{max(ready):.0f} s after launch in {len(ready)} passes"
                            if ready else "never started"))  # fmt: skip
    budget = judge(results, [b.name for b in benches], conditions, unrecorded)
    output = primary_output()
    loads = [r["load_before"][0] for r in results if "load_before" in r]
    notes = [("NOTE", "run", "host load", (f"1-min load before the passes {min(loads):.1f}-{max(loads):.1f} on "
              f"{os.cpu_count()} threads; ananicy-cpp renices by name every 15 s"))] if loads else []  # fmt: skip
    notes += settings_notes(benches) + footage_notes(results, benches, output)

    lines = [f"{s:5} {scope:8} {name:18} {summary}" for s, scope, name, summary in harness + budget + notes]
    passed = all(s != "FAIL" for s, *_ in harness)
    lines.append(f"{'COMPLETED' if passed else 'FAILED'}: {dir}")
    (dir / "checks.txt").write_text("\n".join(lines) + "\n")
    (dir / "report.md").write_text(f"# Overhead run {started:%Y-%m-%d %H:%M} UTC\n\n```\n" + "\n".join(lines)
                                   + "\n```\n\n" + tables(results, [b.name for b in benches], conditions))  # fmt: skip
    (dir / "report.json").write_text(json.dumps({
        "started": started.isoformat(timespec="seconds"), "finished": datetime.now(UTC).isoformat(timespec="seconds"),
        "argv": sys.argv[1:], "primary_output": output, "conditions": conditions, "plan": passes,
        "steam_restarts": steam.starts,
        "benchmark_settings": {b.name: b.settings for b in benches if b.settings},
        "passes": results, "checks": [dict(zip(("status", "scope", "check", "summary"), x)) for x in harness + budget + notes],
        "passed": passed,
    }, indent=2, default=str) + "\n")  # fmt: skip
    print("\n".join(lines))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
