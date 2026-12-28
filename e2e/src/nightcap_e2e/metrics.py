"""Regression numbers from a Linux run, and the baseline they're compared with.

Decided in "How much overhead may Nightcap add, and how is it measured?" (nicojeske/nightcap#13): every
`e2e/run linux` records the recorder's CPU seconds per minute, peak RSS, VRAM and NVENC load while it records,
its idle CPU and RSS with no game running (CPU while recording leaves out the first 10 s, the start-up), and fakeapp's frame times with the capture layer on (recording)
and off (`NIGHTCAP_DISABLE=1`). They're compared with a baseline committed in the repo
(`e2e/baseline/linux-<recorder>.json`, updated only on purpose with `e2e/run linux --update-baseline`): more
than 20 % worse warns, more than 50 % fails the run. The numbers come from the isolated session on a shared
desktop, so they're for catching regressions, not for quoting.
"""

from __future__ import annotations

import json
import subprocess
import threading
import time
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path

import numpy as np

from .home import E2E_DIR

BASELINE_DIR = E2E_DIR / "baseline"
WARN, FAIL = 1.2, 1.5
# metric -> (unit, the smallest worsening that counts at all: below it, noise)
METRICS = {
    "recorder_cpu_s_per_min": ("s/min", 0.5),
    "recorder_peak_rss_mb": ("MB", 10),
    "recorder_peak_vram_mb": ("MB", 32),
    "idle_cpu_s_per_min": ("s/min", 0.2),
    "idle_rss_mb": ("MB", 5),
    "layer_cost_us_p50": ("us", 150),  # two separate runs: it swung from -68 to +96 us between quiet and busy ones
}
# Reported, never judged: too noisy on a shared desktop (the p99 layer cost swings by milliseconds either way)
INFORMATIVE = ("nvenc_util_pct", "layer_cost_us_p99", "game_frame_ms_p50", "game_frame_ms_p99", "game_off_frame_ms_p99")


def _systemctl_show(unit: str, prop: str) -> str:
    return subprocess.run(
        ["systemctl", "--user", "show", "-p", prop, "--value", unit], capture_output=True, text=True, check=False
    ).stdout.strip()


def _gpu() -> tuple[float | None, dict[int, float], float | None]:
    """NVENC load (%), VRAM per process (MB, by host pid) and the GPU's load (%), from nvidia-smi."""
    try:
        xml = subprocess.run(["nvidia-smi", "-q", "-x"], capture_output=True, text=True, timeout=10, check=False).stdout
        root = ET.fromstring(xml)
    except (OSError, subprocess.TimeoutExpired, ET.ParseError):
        return None, {}, None
    gpu = root.find("gpu")
    if gpu is None:
        return None, {}, None
    util, load = (_pct(gpu.findtext(f"utilization/{k}", "")) for k in ("encoder_util", "gpu_util"))
    vram = {}
    for p in gpu.iterfind("processes/process_info"):
        mem = (p.findtext("used_memory") or "").split()
        if mem and mem[0].isdigit():
            pid = int(p.findtext("pid") or 0)
            vram[pid] = vram.get(pid, 0) + float(mem[0])
    return util, vram, load


def _pct(text: str) -> float | None:
    v = text.split()[0] if text.split() else ""
    return float(v) if v.replace(".", "").isdigit() else None


@dataclass
class Sample:
    t: float  # monotonic
    cpu_us: int | None  # None without a unit, or if its cgroup couldn't be read; then rss and vram are 0
    rss_mb: float
    vram_mb: float
    nvenc: float | None
    gpu: float | None = None
    missing: str = ""  # why the unit's cgroup couldn't be read
    swap_mb: float = 0  # what of the processes is swapped out, which rss_mb doesn't hold


@dataclass
class Sampler:
    """Samples a scope's CPU time, RSS and swap (every process in its cgroup), its VRAM and the NVENC and GPU load.
    Without a unit, only the GPU's load (the real-desktop overhead run's conditions without a recorder). The
    GPU is sampled whether or not the scope can be read; `problems` says what couldn't be. With `log`, every
    sample and mark is also appended there as a line of JSON when it happens."""

    unit: str | None  # with its suffix: without `.scope`, systemd looks for a service of that name
    interval: float = 1.0
    log: Path | None = None
    samples: list[Sample] = field(default_factory=list)
    marks: dict[str, float] = field(default_factory=dict)

    def __post_init__(self):
        self._stop = threading.Event()
        self._cgroup = ""
        self._errors: list[tuple[float, str]] = []
        self._thread = threading.Thread(target=self._loop, daemon=True)

    def start(self) -> Sampler:
        self._thread.start()
        return self

    def stop(self) -> None:
        self._stop.set()
        self._thread.join(15)

    def mark(self, name: str) -> None:
        self.marks[name] = time.monotonic()
        self._write({"mark": name, "t": self.marks[name]})

    def _write(self, line: dict) -> None:
        if self.log is None:
            return
        try:
            with open(self.log, "a") as f:
                f.write(json.dumps(line) + "\n")
        except OSError as e:
            self._errors.append((time.monotonic(), f"writing {self.log.name}: {e}"))

    def _loop(self) -> None:
        while not self._stop.is_set():
            try:
                self.samples.append(self._sample())
                self._write(self.samples[-1].__dict__)
            except Exception as e:  # noqa: BLE001 - a dead thread would leave nothing, and say nothing
                self._errors.append((time.monotonic(), f"{type(e).__name__}: {e}"))
            self._stop.wait(self.interval)

    def _sample(self) -> Sample:
        cpu, pids, missing = None, [], ""
        if self.unit is not None:
            try:
                self._cgroup = self._cgroup or _systemctl_show(self.unit, "ControlGroup")
                if not self._cgroup:
                    raise OSError(f"systemd has no control group for {self.unit}")
                d = Path(f"/sys/fs/cgroup{self._cgroup}")
                cpu = int(next(l.split()[1] for l in (d / "cpu.stat").read_text().splitlines()
                               if l.startswith("usage_usec")))  # fmt: skip
                pids = [int(p) for p in (d / "cgroup.procs").read_text().split()]
            except (OSError, StopIteration, ValueError) as e:
                cpu, missing = None, str(e)
        kb = [_memory_kb(p) for p in pids]
        rss, swap = sum(r for r, _ in kb) / 1024, sum(s for _, s in kb) / 1024
        util, vram, load = _gpu()
        return Sample(time.monotonic(), cpu, rss, sum(vram.get(p, 0) for p in pids), util, load, missing, swap)

    def problems(self, start: str, end: str) -> list[str]:
        """What kept the window from being sampled, for the run's report: more than the odd missed sample."""
        w = self.window(start, end)
        a, b = self.marks.get(start, 0), self.marks.get(end, 0)
        errors = [e for t, e in self._errors if a <= t <= b]
        if len(w) < 2:
            return [f"{len(w)} samples in the window" + (f": {errors[-1]}" if errors else "")]
        out = []
        if len(errors) > len(w) / 10:
            out.append(f"{len(errors)} samples failed: {errors[-1]}")
        if all(s.gpu is None for s in w):
            out.append("no GPU load from nvidia-smi")
        missed = [s for s in w if s.cpu_us is None]
        if self.unit is not None and len(missed) > len(w) / 10:
            out.append(f"{self.unit} not sampled in {len(missed)} of {len(w)} samples: {missed[-1].missing}")
        return out

    def window(self, start: str, end: str) -> list[Sample]:
        a, b = self.marks.get(start), self.marks.get(end)
        if a is None or b is None:
            return []
        return [s for s in self.samples if a <= s.t <= b]

    def summary(self, start: str, end: str, steady_after: float = 0) -> dict:
        """CPU per minute over the window minus its first `steady_after` seconds (start-up isn't the steady
        cost, and would weigh more in a short run); peaks and means over all of it."""
        w = self.window(start, end)
        if len(w) < 2:
            return {}
        rec = [s for s in w if s.cpu_us is not None]
        steady = [s for s in rec if s.t >= w[0].t + steady_after]
        steady = steady if len(steady) >= 2 else rec
        cpu_s = (steady[-1].cpu_us - steady[0].cpu_us) / 1e6 if steady else 0
        mins = (steady[-1].t - steady[0].t) / 60 if steady else 0
        util = [s.nvenc for s in w if s.nvenc is not None]
        load = [s.gpu for s in w if s.gpu is not None]
        return {
            "cpu_s_per_min": round(cpu_s / mins, 3) if mins > 0 else None,
            "peak_rss_mb": round(max(s.rss_mb for s in rec), 1) if rec else None,
            "mean_rss_mb": round(float(np.mean([s.rss_mb for s in rec])), 1) if rec else None,
            "peak_vram_mb": round(max(s.vram_mb for s in rec), 1) if rec else None,
            "nvenc_util_pct": round(float(np.mean(util)), 1) if util else None,
            "gpu_util_pct": round(float(np.mean(load)), 1) if load else None,
        }

    def memory_series(self, start: str, end: str) -> list[tuple[float, float, float]]:
        """(seconds into the window, RSS, swap), in MB."""
        w = [s for s in self.window(start, end) if s.cpu_us is not None]
        return [(round(s.t - w[0].t, 1), round(s.rss_mb, 1), round(s.swap_mb, 1)) for s in w] if w else []


def _memory_kb(pid: int) -> tuple[int, int]:
    """A process's VmRSS and VmSwap (0 for one that is gone)."""
    try:
        lines = Path(f"/proc/{pid}/status").read_text().splitlines()
    except OSError:
        return 0, 0
    kb = {k: int(v.split()[0]) for k, _, v in (line.partition(":") for line in lines) if k in ("VmRSS", "VmSwap")}
    return kb.get("VmRSS", 0), kb.get("VmSwap", 0)


def frame_times(csv: Path) -> np.ndarray | None:
    """fakeapp's frame log as (t_us, work_us) rows, or None."""
    if not csv.exists():
        return None
    a = np.loadtxt(csv, delimiter=",", skiprows=1, dtype=np.int64, ndmin=2)
    if len(a) < 10:
        return None
    a = a[a[:, 1] >= a[0, 1] + 2_000_000]  # the first 2 s: pipeline and shader warm-up, not the layer
    return a[:, 1:3] if len(a) > 10 else None


def collect(sampler: Sampler, on_csv: Path, off_csv: Path) -> dict:
    """The run's regression numbers (None where a number couldn't be had)."""
    rec = sampler.summary("game_start", "game_end", steady_after=10)
    idle = sampler.summary("idle_start", "idle_end")
    m: dict = {
        "recorder_cpu_s_per_min": rec.get("cpu_s_per_min"),
        "recorder_peak_rss_mb": rec.get("peak_rss_mb"),
        "recorder_peak_vram_mb": rec.get("peak_vram_mb"),
        "nvenc_util_pct": rec.get("nvenc_util_pct"),
        "idle_cpu_s_per_min": idle.get("cpu_s_per_min"),
        "idle_rss_mb": idle.get("mean_rss_mb"),
    }
    on, off = frame_times(on_csv), frame_times(off_csv)
    if on is not None:
        iv = np.diff(on[:, 0]) / 1000
        m["game_frame_ms_p50"] = round(float(np.percentile(iv, 50)), 3)
        m["game_frame_ms_p99"] = round(float(np.percentile(iv, 99)), 3)
    if off is not None:
        m["game_off_frame_ms_p99"] = round(float(np.percentile(np.diff(off[:, 0]) / 1000, 99)), 3)
    if on is not None and off is not None:
        # work_us is render start to present return, where a capture layer adds its cost
        for p in (50, 99):
            m[f"layer_cost_us_p{p}"] = round(float(np.percentile(on[:, 1], p) - np.percentile(off[:, 1], p)), 1)
    return m


def baseline_path(platform: str, recorder: str) -> Path:
    return BASELINE_DIR / f"{platform}-{recorder}.json"


def write_baseline(path: Path, metrics: dict, run: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    data = {
        "about": "Regression baseline for e2e/run (see e2e/src/nightcap_e2e/metrics.py). Update only on purpose: "
        "e2e/run linux --update-baseline.",
        "updated": datetime.now(UTC).isoformat(timespec="seconds"),
        "run": run,
        "metrics": {k: metrics.get(k) for k in (*METRICS, *INFORMATIVE)},
    }
    path.write_text(json.dumps(data, indent=2) + "\n")


def compare(metrics: dict, baseline: dict) -> tuple[str, list[str], dict]:
    """(worst status, one line per notable metric, per-metric details) against a baseline's metrics."""
    status, lines, details = "pass", [], {}
    for k, (unit, floor) in METRICS.items():
        v, b = metrics.get(k), baseline.get(k)
        if v is None or b is None:
            details[k] = {"value": v, "baseline": b, "status": "skip"}
            continue
        worse = v - b
        ratio = v / max(b, floor)  # a baseline near zero (or below) is judged against the noise floor
        s = "pass"
        if worse > floor and ratio > FAIL:
            s = "fail"
        elif worse > floor and ratio > WARN:
            s = "warn"
        details[k] = {"value": v, "baseline": b, "status": s}
        if s != "pass":
            lines.append(f"{k} {v} {unit} vs {b} ({(ratio - 1) * 100:+.0f} %)")
        status = max(status, s, key=["pass", "warn", "fail"].index)
    return status, lines, details
