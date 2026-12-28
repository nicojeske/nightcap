"""`e2e/run`: Nightcap's end-to-end run, on Linux (the isolated session) and Windows (the VM).

    e2e/run linux|windows|all [--duration S] [--fast] [--installer SETUP] [--appimage APPIMAGE] [--break B] [--soak] [--update-baseline] [--keep N]

Per platform: start the session or the VM, deliver the recorder, start it, run the voice-chat and music
fake apps and the mic, fake a Steam launch of fakeapp's game, let it run, wait for the recorder to finish
the Recording, pull Nightcap's root back and judge it (`checks.py`). Each run writes
`$NC_E2E_ROOT/runs/<UTC timestamp>/`: `checks.txt` (a line per check), `report.json`, and per platform the
footage (`root/`), the logs and the analysis. Only the newest runs are kept (20 by default). Exits 1 if any
check fails, 2 if the run couldn't start (another run holds the lock, bad arguments).

The recorder is Nightcap; `--recorder standin` picks the stand-in (`nightcap-standin`) instead
(e2e/README.md, "Adding a recorder").
`--break drop-track:voice` or `--break drop-frames` breaks the stand-in on purpose, to see the checks catch it.
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import importlib
import json
import os
import pkgutil
import re
import shutil
import subprocess
import sys
import time
import traceback
from collections.abc import Iterator
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path

from . import checks, fakeapp, metrics, nightcap, standin
from .checks import EXPECT, WINDOWS_STANDIN_EXPECT, Evidence, Result
from .home import FAKE_GAME, FAKE_GAMES, SMALL_DISK
from .session import ROOT, Session

RUNS = ROOT / "runs"
CACHE = ROOT / "cache"
RUN_NAME = re.compile(r"\d{8}T\d{6}Z")
APPID = FAKE_GAME.appid
LINUX_GAME_DIR = f".local/share/Steam/steamapps/common/{FAKE_GAME.installdir}"
# Decided in "How much overhead may Nightcap add, and how is it measured?": fixed 2560x1440 at 240 fps
LINUX_GAME = ("--size", "2560x1440", "--fps", "240")
# The VM's compositor tops out at about 43 fps, and WGC there jitters: 720p at 30 fps
WINDOWS_GAME = ("--size", "1280x720", "--fps", "30")
IDLE_S = 10  # the recorder idling with no game, for its idle numbers
# A soak runs with tiny Buffer limits, so that trimming runs all the time
SOAK_ENV = {"NIGHTCAP_BUFFER_HOURS": str(2 / 60), "NIGHTCAP_BUFFER_GB": "64"}
REST_OF_RUN_S = 2 * 3600  # how long the session may live besides the game: what starts before it and the feature checks
LAYER_OFF_S = 12  # fakeapp alone with NIGHTCAP_DISABLE=1, for frame times without the layer


def log(msg: str) -> None:
    print(f"[e2e {datetime.now():%H:%M:%S}] {msg}", file=sys.stderr, flush=True)


@dataclass
class Run:
    """One platform's run, as the hooks of feature checks see it."""

    platform: str
    dir: Path
    args: argparse.Namespace
    recorder: object = None
    session: Session | None = None
    vm: object = None
    app: str = ""  # the fake game's path, as the platform sees it
    companion: str = ""  # the fake app the other apps run from (not the game's copy, where it matters)
    notes: dict = field(default_factory=dict)


# --- the lock and the runs folder -------------------------------------------------------------------


class Lock:
    """One run at a time (the session name, the VM and the GPU are shared)."""

    def __init__(self, path: Path, wait: bool):
        self.path, self.wait = path, wait

    def __enter__(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.f = open(self.path, "a+")
        try:
            fcntl.flock(self.f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            self.f.seek(0)
            holder = self.f.read().strip() or "?"
            if not self.wait:
                raise SystemExit(f"another e2e run holds {self.path} ({holder}); --wait waits for it") from None
            log(f"waiting for the run holding the lock ({holder})")
            fcntl.flock(self.f, fcntl.LOCK_EX)
        self.f.seek(0)
        self.f.truncate()
        self.f.write(f"pid {os.getpid()} since {datetime.now():%H:%M:%S}\n")
        self.f.flush()
        return self

    def __exit__(self, *exc):
        self.f.truncate(0)
        fcntl.flock(self.f, fcntl.LOCK_UN)
        self.f.close()


def prune(keep: int) -> None:
    runs = sorted(d for d in RUNS.iterdir() if d.is_dir() and RUN_NAME.fullmatch(d.name)) if RUNS.exists() else []
    for d in runs[:-keep] if keep > 0 else []:
        shutil.rmtree(d, ignore_errors=True)


def recorder_name(platform: str, asked: str | None, breaks: str | None) -> str:
    """Which recorder a platform's run tests."""
    name = asked or ("standin" if breaks else "nightcap")
    if name == "nightcap" and breaks:
        raise ValueError("--break breaks the stand-in, not Nightcap")
    return name


# --- Linux ------------------------------------------------------------------------------------------


def run_linux(r: Run) -> Evidence:
    a = r.args
    if recorder_name("linux", a.recorder, a.breaks) == "nightcap":
        rec = nightcap.LinuxNightcap(CACHE, appimage=a.appimage)
    else:
        rec = standin.LinuxStandin(CACHE, fps=EXPECT["linux"].fps, breaks=a.breaks or "", expect_seconds=a.duration)
    r.recorder = rec
    r.notes["soak"] = a.soak
    r.notes["tracks"], r.notes["recorder"] = sorted(rec.tracks), rec.name
    log("linux: building fakeapp and the recorder")
    exe = fakeapp.build()
    rec.provision()
    logs = r.dir / "logs"
    logs.mkdir(parents=True)
    with (
        contextlib.ExitStack() as files,
        Session(
            "e2erun",
            layer=rec.layer(),
            games=FAKE_GAMES,
            width=2560,
            height=1440,
            tmpfs=[SMALL_DISK],
            max_runtime=f"{a.duration + REST_OF_RUN_S}s",
        ) as s,
    ):

        def logfile(name: str):
            return files.enter_context(open(logs / name, "w"))

        r.session = s
        game_dir = s.home / LINUX_GAME_DIR
        game_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(exe, game_dir / "fakeapp")  # under the Steam library, so pressure-vessel sees it
        r.app = r.companion = app = f"{s.inside_home}/{LINUX_GAME_DIR}/fakeapp"
        ev_dir = s.home / "e2e"
        ev_dir.mkdir()
        ev_in = f"{s.inside_home}/e2e"
        rec.deliver(s)
        for prepare in hooks("prepare", "linux"):
            prepare(r)

        rec.start(s, logs / "recorder.log", **({"env": SOAK_ENV} if a.soak and rec.name == "nightcap" else {}))
        sampler = metrics.Sampler(rec.unit, log=r.dir / "samples.jsonl").start()
        files.callback(sampler.stop)  # also after a run that broke down
        rec.wait_ready()
        log(f"linux: recorder up; {IDLE_S} s idle, then {LAYER_OFF_S} s of fakeapp without the layer")
        sampler.mark("idle_start")
        time.sleep(IDLE_S)
        sampler.mark("idle_end")
        s.run(app, *LINUX_GAME, "--duration", str(LAYER_OFF_S), "--no-audio", "--frame-log", f"{ev_in}/frames-off.csv",
              env={"NIGHTCAP_DISABLE": "1"}, stdout=subprocess.DEVNULL, stderr=logfile("game-off.log"),
              timeout=LAYER_OFF_S + 60)  # fmt: skip

        # The world the game runs in: a voice chat and a music player already playing, someone at the mic
        extra = a.duration + 60
        bg = [
            s.popen(app, "--role", role, "--duration", str(extra), stderr=logfile(f"{role}.log"))
            for role in ("voice", "other")
            if role not in r.notes.get("late_roles", [])  # a feature check starts it during the run
        ]
        subprocess.run([exe, "tone", "--role", "mic", "--seconds", str(extra), "--out", ev_dir / "mic.wav"], check=True)
        bg.append(s.popen("pw-play", "-P", "{ node.name=nc-e2e-mic node.autoconnect=false }", f"{ev_in}/mic.wav",
                          stderr=logfile("mic.log")))  # fmt: skip
        _link(s, "nc-e2e-mic:output_FL", "nc-mic:input_MONO")  # one channel, or the mic doubles
        time.sleep(1)

        log(f"linux: fake Steam launch of fakeapp for {a.duration} s")
        launched = datetime.now(UTC)
        game = s.steam_launch(
            APPID, app, *LINUX_GAME, "--duration", str(a.duration), "--frame-log", f"{ev_in}/frames.csv",
            runtime=True, stderr=logfile("game.log"),
        )  # fmt: skip
        with _salvage(rec, logs / "recorder"):
            rec.wait_recording()
            sampler.mark("game_start")
            for during in hooks("during", "linux"):
                during(r)
            rc = game.wait(a.duration + 120)
            exited = datetime.now(UTC)
            sampler.mark("game_end")
            # a feature check may end the measured stretch early (it does something that isn't recording's cost)
            if "measure_until" in r.notes:
                sampler.marks["game_end"] = r.notes["measure_until"]
            log(f"linux: game exited ({rc}); waiting for the Recording")
            rec.wait_finished(1, timeout=180)
        sampler.mark("finished")
        for p in bg:
            p.terminate()
        sampler.stop()
        with _salvage(rec, logs / "recorder"):
            for after in hooks("after", "linux"):
                after(r)
        rec.stop()

        rec.evidence(logs / "recorder")
        shutil.copytree(s.log, logs / "session", dirs_exist_ok=True)
        r.notes["fixture_underruns"] = {
            role: (logs / f"{role}.log").read_text(errors="replace").count("skipped ahead")
            for role in ("game", "voice", "other")
            if (logs / f"{role}.log").exists()
        }
        for f in ("frames.csv", "frames-off.csv"):
            if (ev_dir / f).exists():
                shutil.copy2(ev_dir / f, r.dir / f)
        root = rec.root()
        if root and root.exists():
            shutil.copytree(root, r.dir / "root")
        pointer = rec.pointer()
        if rec.name == "nightcap":
            log("linux: uninstalling")
            r.notes["uninstall"] = rec.uninstall(s, logs / "recorder-uninstall.log", lambda: _loader_log(s, app))
        if rc != 0:
            r.notes["game_rc"] = rc

    m = metrics.collect(sampler, r.dir / "frames.csv", r.dir / "frames-off.csv")
    r.notes["metrics"] = m
    r.notes["memory_series"] = sampler.memory_series("game_start", "game_end")
    (r.dir / "metrics.json").write_text(json.dumps({"metrics": m, "marks": sampler.marks,
                                                     "samples": [s.__dict__ for s in sampler.samples]}, indent=1))  # fmt: skip
    base = metrics.baseline_path("linux", rec.name)
    if a.update_baseline:
        metrics.write_baseline(base, m, r.dir.parent.name)
        log(f"linux: wrote the baseline {base}")
    r.notes["baseline"] = json.loads(base.read_text())["metrics"] if base.exists() else None
    return Evidence("linux", r.dir, r.dir / "root" if pointer else None, pointer, APPID, launched, exited,
                    r.dir / "frames.csv", EXPECT["linux"], r.notes)  # fmt: skip


def _loader_log(s: Session, app: str) -> str:
    """A short Game started by the fake Steam, and what the Vulkan loader says about the layers it loads."""
    game = s.run(
        app, *LINUX_GAME, "--duration", "2", "--no-audio",
        env={"SteamAppId": str(APPID), "VK_LOADER_DEBUG": "layer"},
        check=False, capture_output=True, text=True, timeout=60,
    )  # fmt: skip
    return game.stderr


@contextlib.contextmanager
def _salvage(rec, dest: Path) -> Iterator[None]:
    """If the run breaks down here, still keep the recorder's logs: they say why."""
    try:
        yield
    except BaseException:
        try:
            rec.evidence(dest)
        except Exception as e:  # noqa: BLE001 - the first error is the one to report
            log(f"could not keep the recorder's logs: {e}")
        raise


def _link(s: Session, out: str, inp: str, tries: int = 50) -> None:
    for _ in range(tries):
        if s.run("pw-link", out, inp, check=False, capture_output=True).returncode == 0:
            return
        time.sleep(0.1)
    raise RuntimeError(f"could not link {out} -> {inp}")


# --- Windows ----------------------------------------------------------------------------------------


def run_windows(r: Run) -> Evidence:
    from .vm import GUEST_DIR, STEAM_DIR, VM

    a = r.args
    if recorder_name("windows", a.recorder, a.breaks) == "nightcap":
        rec, expect = nightcap.WindowsNightcap(CACHE, fast=a.fast, installer=a.installer), EXPECT["windows"]
    else:
        expect = WINDOWS_STANDIN_EXPECT
        rec = standin.WindowsStandin(CACHE, fps=expect.fps, breaks=a.breaks or "", expect_seconds=a.duration)
    r.recorder = rec
    r.notes["tracks"], r.notes["recorder"] = sorted(rec.tracks), rec.name
    log("windows: cross-building fakeapp and the recorder")
    exe = fakeapp.build(fakeapp.WINDOWS)
    rec.provision()
    logs = r.dir / "logs"
    logs.mkdir(parents=True)
    with VM(games=FAKE_GAMES) as vm:
        r.vm = vm
        game_dir = f"{STEAM_DIR}\\steamapps\\common\\{FAKE_GAME.installdir}"
        inbox = f"{GUEST_DIR}\\in"
        # The other apps run from outside the Steam library: they are not the game's
        apps = f"{GUEST_DIR}\\apps"
        vm.ps(f"New-Item -ItemType Directory -Force '{inbox}', '{game_dir}', '{apps}' | Out-Null")
        vm.put(exe, inbox)
        vm.ps(f"Copy-Item '{inbox}\\fakeapp.exe' '{game_dir}\\fakeapp.exe'\n"
              f"Copy-Item '{inbox}\\fakeapp.exe' '{apps}\\fakeapp.exe'")  # fmt: skip
        r.app = app = f"{game_dir}\\fakeapp.exe"
        r.companion = other = f"{apps}\\fakeapp.exe"
        rec.deliver(vm)
        for prepare in hooks("prepare", "windows"):
            prepare(r)

        rec.start(vm)
        rec.wait_ready()
        extra = a.duration + 120
        bg = [
            vm.console(f'"{other}" --role {role}{opts} --duration {extra}', wait=False, elevated=False)
            for role, opts in (("voice", ""), ("other", ""), ("mic", ' --device "CABLE Input"'))
            if role not in r.notes.get("late_roles", [])  # a feature check starts it during the run
        ]
        frames = f"{GUEST_DIR}\\run\\frames.csv"
        log(f"windows: fake Steam launch of fakeapp for {a.duration} s")
        launched = datetime.now(UTC)
        # as the desktop user, like a game Steam starts (and like Nightcap)
        task = vm.steam_launch(
            APPID, f'"{app}" {" ".join(WINDOWS_GAME)} --duration {a.duration} --frame-log "{frames}"', elevated=False
        )
        with _salvage(rec, logs / "recorder"):
            rec.wait_recording(60)
            for during in hooks("during", "windows"):
                during(r)
            res = task.wait(a.duration + 300)
            exited = datetime.now(UTC)
            log(f"windows: game exited ({res.rc}); waiting for the Recording")
            rec.wait_finished(1, timeout=300)
            for after in hooks("after", "windows"):
                after(r)
            rec.stop()
        del bg  # they end with the VM

        rec.evidence(logs / "recorder")
        try:
            vm.get(frames, r.dir / "frames.csv")
        except Exception as e:  # noqa: BLE001
            log(f"windows: no frame log: {e}")
        pointer = rec.pointer()
        if pointer:
            rec.pull_root(r.dir / "root")
        if getattr(rec, "installer", None):
            log("windows: uninstalling")
            r.notes["uninstall"] = rec.uninstall()
        if res.rc != 0:
            r.notes["game_rc"] = res.rc
    return Evidence("windows", r.dir, r.dir / "root" if pointer else None, pointer, APPID, launched, exited,
                    r.dir / "frames.csv", expect, r.notes)  # fmt: skip


# --- checks, hooks, the report ------------------------------------------------------------------------


def load_features() -> None:
    """Import every module in nightcap_e2e/features/: feature checks register themselves."""
    from . import features

    for m in pkgutil.iter_modules(features.__path__):
        importlib.import_module(f"{features.__name__}.{m.name}")


def hooks(kind: str, platform: str) -> list:
    """The `kind` hooks of the platform's checks; one that several checks share appears once."""
    return list(dict.fromkeys(h for c in checks.CHECKS if platform in c.platforms and (h := getattr(c, kind))))


PLATFORMS = {"linux": run_linux, "windows": run_windows}


def run_platform(platform: str, dir: Path, args) -> dict:
    r = Run(platform, dir, args)
    dir.mkdir(parents=True)
    t0 = time.monotonic()
    load0 = os.getloadavg()[0]
    try:
        ev = PLATFORMS[platform](r)
        # How busy the host was (the 1-minute load average before and after): context for jitter
        r.notes["host_load"] = f"{load0:.1f} -> {os.getloadavg()[0]:.1f} on {os.cpu_count()} threads"
        log(f"{platform}: analysing")
        results = checks.judge(ev)
        error = None
    except Exception as e:  # noqa: BLE001 - a run that breaks down is a failed run, with its traceback
        error = f"{type(e).__name__}: {e}"
        (dir / "error.txt").write_text(traceback.format_exc())
        log(f"{platform}: the run broke down: {error}")
        results = [("run.completes", Result("fail", error))]
    return {
        "passed": all(res.status != "fail" for _, res in results),
        "error": error,
        "seconds": round(time.monotonic() - t0, 1),
        "checks": [
            {"name": n, "status": res.status, "summary": res.summary, "details": res.details} for n, res in results
        ],
        "metrics": r.notes.get("metrics"),
        "host_load": r.notes.get("host_load"),
    }


def _busy(load: str) -> str:
    """A hint when the host was saturated: the run is at idle priority, so its timing checks suffer."""
    try:
        peak = max(float(x) for x in load.split(" on ")[0].split(" -> "))
    except ValueError:
        return ""
    cpus = os.cpu_count() or 1
    return (
        " (the host was saturated: timing checks may fail for that; rerun when it's quieter)"
        if peak > cpus * 0.75
        else ""
    )


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(
        prog="e2e/run", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    p.add_argument("platform", choices=["linux", "windows", "all"])
    p.add_argument("--duration", type=int, default=60, help="seconds the fake game runs (default 60)")
    p.add_argument("--fast", action="store_true", help="Windows: copy the bare binary instead of installing")
    p.add_argument("--installer", type=Path, metavar="SETUP",
                   help="Windows: install this setup.exe, then put the VM's libx264 binary over its own")  # fmt: skip
    p.add_argument("--appimage", type=Path, help="Linux: test this AppImage instead of the loose binaries")
    p.add_argument("--recorder", choices=["nightcap", "standin"], help="default: nightcap on Linux")
    p.add_argument("--break", dest="breaks", metavar="B",
                   help="break the stand-in on purpose: drop-track:<game|mic|voice|other> and/or drop-frames")  # fmt: skip
    p.add_argument("--soak", action="store_true", help="Linux: a 2 h run (unless --duration) checking memory growth")
    p.add_argument("--update-baseline", action="store_true", help="Linux: this run's numbers become the baseline")
    p.add_argument("--keep", type=int, default=20, help="runs to keep (default 20)")
    p.add_argument("--wait", action="store_true", help="wait for another run instead of giving up")
    args = p.parse_args(argv)
    if args.installer and args.fast:
        p.error("--installer installs: it can't be --fast")
    if args.soak and "--duration" not in " ".join(argv if argv is not None else sys.argv):
        args.duration = 2 * 3600
    if args.duration < 15:
        p.error("--duration: at least 15 s")
    platforms = ["linux", "windows"] if args.platform == "all" else [args.platform]
    try:
        recorders = {plat: recorder_name(plat, args.recorder, args.breaks) for plat in platforms}
    except ValueError as e:
        p.error(str(e))
    load_features()

    try:
        lock = Lock(ROOT / "run.lock", args.wait).__enter__()
    except SystemExit as e:
        print(e, file=sys.stderr)
        return 2
    try:
        started = datetime.now(UTC)
        dir = RUNS / f"{started:%Y%m%dT%H%M%SZ}"
        while dir.exists():
            time.sleep(1)
            started = datetime.now(UTC)
            dir = RUNS / f"{started:%Y%m%dT%H%M%SZ}"
        dir.mkdir(parents=True)
        log(f"run {dir}")
        report = {"started": started.isoformat(timespec="seconds"), "argv": sys.argv[1:] if argv is None else argv,
                  "recorders": recorders, "platforms": {}}  # fmt: skip
        for plat in platforms:
            report["platforms"][plat] = run_platform(plat, dir / plat, args)
        report["finished"] = datetime.now(UTC).isoformat(timespec="seconds")
        report["passed"] = all(x["passed"] for x in report["platforms"].values())
        (dir / "report.json").write_text(json.dumps(report, indent=2, default=str) + "\n")
        lines = []
        for plat, res in report["platforms"].items():
            for c in res["checks"]:
                lines.append(f"{c['status'].upper():5} {plat:8} {c['name']:22} {c['summary']}")
            if res.get("host_load"):
                lines.append(f"{'NOTE':5} {plat:8} {'host load':22} {res['host_load']}{_busy(res['host_load'])}")
        verdict = "PASSED" if report["passed"] else "FAILED"
        lines.append(f"{verdict}: {dir}")
        (dir / "checks.txt").write_text("\n".join(lines) + "\n")
        print("\n".join(lines))
        prune(args.keep)
        return 0 if report["passed"] else 1
    finally:
        lock.__exit__(None, None, None)


if __name__ == "__main__":
    sys.exit(main())
