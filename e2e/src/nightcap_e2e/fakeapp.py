"""fakeapp, the synthetic test game: building it, and decoding what it draws and plays.

The contract (tones, pulse pattern, frame code) lives in `e2e/fakeapp/contract.json`, which
fakeapp compiles in; this module reads the same file. See `e2e/fakeapp/README.md`.
"""

from __future__ import annotations

import json
import subprocess
import wave
from dataclasses import dataclass
from functools import cache
from pathlib import Path

import numpy as np

from .home import cargo_target

CRATE = Path(__file__).resolve().parents[2] / "fakeapp"
REPO = CRATE.parents[1]
WINDOWS = "x86_64-pc-windows-gnu"
LINUX32 = "i686-unknown-linux-gnu"


@cache
def contract() -> dict:
    return json.loads((CRATE / "contract.json").read_text())


def build(target: str | None = None, profile: str = "release", audio: bool = True) -> Path:
    """Build fakeapp (for this host, or e.g. WINDOWS or LINUX32) and return the binary. Without `audio`
    it needs no PulseAudio library and only runs with `--no-audio`."""
    cmd = ["cargo", "build", "-q", "-p", "fakeapp", "--profile", profile]
    if not audio:
        cmd += ["--no-default-features"]
    if target:
        cmd += ["--target", target]
    subprocess.run(cmd, cwd=REPO, check=True)
    out = cargo_target() / (target or "") / ("debug" if profile == "dev" else profile)
    return out / ("fakeapp.exe" if target == WINDOWS else "fakeapp")


# --- video ---------------------------------------------------------------------------------


def crc8(data: bytes) -> int:
    crc = 0
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc


@dataclass(frozen=True)
class FrameCode:
    frame: int  # frames presented since start
    time_ms: int  # render time since start, mod 2**24
    flash: bool  # the game tone was on at time_ms


def cell_means(gray: np.ndarray) -> np.ndarray:
    """Mean luma (0..255) of the middle half of every grid cell: shape (rows, cols)."""
    cols, rows = contract()["video"]["grid"]
    h, w = gray.shape
    out = np.empty((rows, cols))
    for r in range(rows):
        y0, y1 = int((r + 0.25) * h / rows), int((r + 0.75) * h / rows)
        for c in range(cols):
            x0, x1 = int((c + 0.25) * w / cols), int((c + 0.75) * w / cols)
            out[r, c] = gray[y0:y1, x0:x1].mean()
    return out


def decode_frame(gray: np.ndarray) -> FrameCode | None:
    """Read the frame code from a grey (luma) image of the game window; None if it isn't one
    (no contrast in the calibration row, or a CRC mismatch)."""
    v = contract()["video"]
    m = cell_means(gray.astype(np.float64))
    cal = m[v["calibration"]["row"]]
    white, black = cal[0::2].mean(), cal[1::2].mean()
    if white - black < 64:
        return None
    thr = (white + black) / 2
    bits = np.concatenate([m[r] for r in v["payload"]["rows"]]) > thr
    value = int("".join("1" if b else "0" for b in bits), 2)
    raw = value.to_bytes(8, "big")
    if crc8(raw[:7]) != raw[7]:
        return None
    c0, r0, c1, r1 = v["flash"]["cells"]
    flash = m[r0:r1, c0:c1].mean() > thr
    return FrameCode(frame=value >> 32, time_ms=(value >> 8) & 0xFFFFFF, flash=bool(flash))


def video_frames(path: Path | str, size: tuple[int, int] | None = None):
    """Yield each frame of a video as a grey numpy array (ffmpeg decodes), scaled to `size`
    (w, h) if given: the frame code survives scaling, and small frames decode much faster."""
    if size:
        w, h = size
        scale = ["-vf", f"scale={w}:{h}:flags=area"]
    else:
        probe = subprocess.run(
            ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height",
             "-of", "json", str(path)],
            capture_output=True, text=True, check=True,
        )  # fmt: skip
        s = json.loads(probe.stdout)["streams"][0]
        w, h = s["width"], s["height"]
        scale = []
    proc = subprocess.Popen(
        ["ffmpeg", "-v", "error", "-i", str(path), "-map", "0:v:0", *scale, "-f", "rawvideo", "-pix_fmt", "gray",
         "-fps_mode", "passthrough", "-"],
        stdout=subprocess.PIPE,
    )  # fmt: skip
    assert proc.stdout
    try:
        while buf := proc.stdout.read(w * h):
            if len(buf) < w * h:
                break
            yield np.frombuffer(buf, np.uint8).reshape(h, w)
    finally:
        proc.stdout.close()
        proc.wait()


def decode_video(path: Path | str, size: tuple[int, int] | None = None) -> list[FrameCode | None]:
    return [decode_frame(g) for g in video_frames(path, size)]


@dataclass
class FrameRun:
    """What a sequence of decoded frames says about the footage."""

    decoded: int
    undecodable: int
    repeated: int  # footage frames showing the same game frame as the one before
    skipped: int  # game frames missing between consecutive footage frames
    backwards: int  # a game frame lower than the one before
    first: int | None
    last: int | None


def frame_run(codes: list[FrameCode | None]) -> FrameRun:
    seen = [c.frame for c in codes if c]
    steps = np.diff(seen) if len(seen) > 1 else np.array([], int)
    return FrameRun(
        decoded=len(seen),
        undecodable=len(codes) - len(seen),
        repeated=int((steps == 0).sum()),
        skipped=int(steps[steps > 1].sum() - (steps > 1).sum()),
        backwards=int((steps < 0).sum()),
        first=seen[0] if seen else None,
        last=seen[-1] if seen else None,
    )


# --- audio ---------------------------------------------------------------------------------


def read_wav(path: Path | str) -> tuple[np.ndarray, int]:
    """Mono float samples (-1..1) and the rate. Handles 16/32-bit PCM and 32-bit float."""
    with wave.open(str(path)) as w:
        rate, ch, width = w.getframerate(), w.getnchannels(), w.getsampwidth()
        raw = w.readframes(w.getnframes())
    if width == 2:
        x = np.frombuffer(raw, np.int16) / 32768.0
    elif width == 4:
        x = np.frombuffer(raw, np.int32) / 2.0**31
    else:
        raise ValueError(f"{path}: {width * 8}-bit samples")
    return x.reshape(-1, ch).mean(axis=1), rate


def read_audio(path: Path | str, rate: int = 48000) -> np.ndarray:
    """The first audio stream of any file ffmpeg reads (a Track of a recording, a WAV), as mono
    float at `rate`: the channels' mean (ffmpeg's own downmix would add 3 dB)."""
    probe = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=channels", "-of", "csv=p=0",
         str(path)],
        capture_output=True, text=True, check=True,
    )  # fmt: skip
    ch = int(probe.stdout.split()[0])
    out = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(path), "-map", "0:a:0", "-ar", str(rate), "-f", "f32le", "-"],
        capture_output=True, check=True,
    )  # fmt: skip
    x = np.frombuffer(out.stdout, np.float32).astype(np.float64)
    return x[: len(x) // ch * ch].reshape(-1, ch).mean(axis=1)


def envelope(x: np.ndarray, rate: int, hz: float) -> np.ndarray:
    """The amplitude of the `hz` sine in x, per millisecond (0..1 full scale).

    Demodulates and averages over 10 ms, which nulls every other role's tone (they differ by
    multiples of 100 Hz) and centres a step on its own edge.
    """
    t = np.arange(len(x)) / rate
    z = x * np.exp(-2j * np.pi * hz * t)
    n = rate // 100
    smooth = np.convolve(z, np.ones(n) / n, mode="same")
    env = 2 * np.abs(smooth)
    per_ms = rate // 1000
    return env[: len(env) // per_ms * per_ms].reshape(-1, per_ms).mean(axis=1)


@dataclass
class Tone:
    role: str
    level: float  # median amplitude while on (0..1 full scale)
    onsets_ms: np.ndarray  # where each pulse starts, ms from the track's start
    phase_ms: float | None  # median (onset - role offset) mod period: where t = 0 falls in the track
    bad_intervals: int  # intervals between whole pulses' onsets more than 2 ms off the period
    partial: int  # pulses cut short (a capture starting or ending mid-pulse, or a gap)


def tones(x: np.ndarray, rate: int, floor: float = 0.01, relative: float = 0.1) -> dict[str, Tone]:
    """Every role's tone found in a track, with its pulses: those louder than `floor` and than
    `relative` times the loudest tone. (A loud tone's pulse edges leak a little into the other
    tones' bands; a real leak between Tracks is as loud as the tone itself.)"""
    c = contract()
    period, on_ms, ramp = (c["audio"]["pulse"][k] for k in ("period_ms", "on_ms", "ramp_ms"))
    envs = {role: envelope(x, rate, spec["tone_hz"]) for role, spec in c["roles"].items()}
    tops = {role: float(np.percentile(env, 99)) if len(env) else 0.0 for role, env in envs.items()}
    loudest = max(tops.values(), default=0.0)
    found = {}
    for role, spec in c["roles"].items():
        env, top = envs[role], tops[role]
        if top < floor or top < relative * loudest:
            continue
        on = env > top / 2
        edges = np.flatnonzero(np.diff(on.astype(np.int8)))
        rises = edges[~on[edges]] + 1
        falls = edges[on[edges]] + 1
        # Pair each rise with the next fall; a pulse whose length isn't on_ms was cut (by the
        # track's start or end, or a gap) and doesn't count.
        whole, partial = [], 0
        for r in rises:
            f = falls[falls > r]
            if len(f) and abs((f[0] - r) - on_ms) <= 10:
                whole.append(r)
            else:
                partial += 1
        onsets = np.array(whole, float) - ramp / 2  # the half-way point sits mid-ramp
        level = float(np.median(env[on])) if on.any() else 0.0
        phase = None
        if len(onsets):
            raw = (onsets - spec["offset_ms"]) % period
            dev = (raw - raw[0] + period / 2) % period - period / 2  # around the first, wrap-safe
            phase = float((raw[0] + np.median(dev)) % period)
        bad = int((np.abs(np.diff(onsets) - period) > 2).sum()) if len(onsets) > 1 else 0
        found[role] = Tone(role, level, onsets, phase, bad, partial)
    return found
