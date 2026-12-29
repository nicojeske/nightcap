"""The Mic track is cleaned by default (ADR 0005). The run's own Recording, and every other one, has the
cleaning off (`clean_mic: false`), so its mic tone proves that off is the mic as delivered. A second, short
Recording has the default setting and noisy synthetic speech at the mic, and is judged by how far the voice
stands above the noise: about 24 dB as delivered, 41 dB cleaned (nicojeske/nightcap#73).

While the run's own Recording runs, the cleaning is switched on and off again, as the window's switch writes
it: that Recording's checks then prove that the switch waits for the next one.

Level and timing aren't judged: 30 s is too short for the gain to settle, and where the mic's sound stands
when a Recording begins isn't known.
"""

from __future__ import annotations

import json
import shutil
import threading
import time
import wave
from datetime import UTC, datetime
from functools import cache
from pathlib import Path

import numpy as np

from .. import fakeapp
from ..checks import Evidence, Result, check, fail, ok, skip
from ..home import MIC_GAME
from ..recording import Recording
from . import again

SPEECH = fakeapp.REPO / "crates/app/tests/speech"
VOICES = ("en", "de", "gb")
RATE = 48000
FRAME = RATE // 100  # 10 ms, what levels are judged in
VOICE_DB = -28.0  # the speech's loud frames, dBFS
NOISE_DB = -50.0  # the white noise the mic adds
PAUSE_S = 1.5
SECONDS = 30  # the short Recording's Game
MIC_S = 180  # how long the mic speaks: longer than the Game takes to start and run, also in a slow VM
SWITCHED_S = 10  # how long the cleaning is switched on while the run's own Recording runs
MIN_SNR_DB = 33.0
# a phrase is there where the Track's envelope follows its own this closely, this far above the noise
MIN_LIKENESS = 0.75
MIN_PHRASE_DB = 20.0
SILENT_DB = -90.0  # digital silence: the mic not there yet, or a stall, which isn't the noise of a pause
STREAMS = {3: "Mic", 1: "Mix"}


# --- the sound ------------------------------------------------------------------------------------


def _levels(x: np.ndarray) -> np.ndarray:
    """The level of each 10 ms of `x`, dBFS."""
    frames = x[: len(x) // FRAME * FRAME].reshape(-1, FRAME)
    return 10 * np.log10(np.maximum((frames**2).mean(axis=1), 1e-12))


def _speech(voice: str) -> np.ndarray:
    """The repo's synthetic voice (espeak-ng, 24 kHz mono), at 48 kHz."""
    with wave.open(str(SPEECH / f"{voice}.wav")) as w:
        assert (w.getframerate(), w.getnchannels(), w.getsampwidth()) == (RATE // 2, 1, 2)
        x = np.frombuffer(w.readframes(w.getnframes()), np.int16) / 32768.0
    return np.interp(np.arange(2 * len(x)) / 2, np.arange(len(x)), x)


@cache
def phrases() -> dict[str, np.ndarray]:
    """Each voice's phrase, as loud as the mic hears it: the loud frames of speech at VOICE_DB."""
    said = {v: _speech(v) for v in VOICES}
    levels = _levels(np.concatenate([np.concatenate([x, np.zeros(int(PAUSE_S * RATE))]) for x in said.values()]))
    loud = np.median(levels[levels > np.percentile(levels, 60)])
    return {v: x * 10 ** ((VOICE_DB - loud) / 20) for v, x in said.items()}


def mic_input(seconds: float, noise_db: float = NOISE_DB, spoken: tuple[int, ...] | None = None) -> np.ndarray:
    """What the mic delivers: the phrases in turn with pauses between them, and white noise. `spoken`: only
    these of the phrases are said (a pause stands where another would be)."""
    pause = np.zeros(int(PAUSE_S * RATE))
    once = np.concatenate(
        [
            np.concatenate([x if spoken is None or n in spoken else np.zeros(len(x)), pause])
            for n, x in enumerate(phrases().values())
        ]
    )
    voice = np.resize(once, int(seconds * RATE))
    noise = np.random.default_rng(1).uniform(-1, 1, len(voice)) * 10 ** (noise_db / 20) * np.sqrt(3)
    return voice + noise


def write_wav(path: Path, mono: np.ndarray) -> None:
    """16-bit stereo, both sides the same: what `fakeapp play` and pw-play take."""
    samples = np.clip(np.round(mono * 32767), -32768, 32767).astype(np.int16)
    with wave.open(str(path), "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(np.repeat(samples, 2).tobytes())


def _likeness(track: np.ndarray, phrase: np.ndarray) -> tuple[float, int]:
    """The best correlation of the phrase's envelope with a stretch of the Track's, and where that begins."""
    if len(track) < len(phrase):
        return 0.0, 0
    windows = np.lib.stride_tricks.sliding_window_view(track, len(phrase))
    windows = windows - windows.mean(axis=1, keepdims=True)
    want = phrase - phrase.mean()
    norm = np.linalg.norm(windows, axis=1) * np.linalg.norm(want)
    r = np.divide(windows @ want, norm, out=np.zeros(len(windows)), where=norm > 1e-9)
    at = int(np.argmax(r))
    return float(r[at]), at


FRAMES_A_SECOND = RATE // FRAME


def judge_speech(x: np.ndarray) -> dict:
    """What a Track of the short Recording holds: the voice (the 90th percentile of the 10 ms levels) over
    the noise (the 10th, which falls in the pauses), and which phrases are there."""
    levels = _levels(x)[FRAMES_A_SECOND:-FRAMES_A_SECOND]  # the ends: an encoder's and a capture's edges
    heard = levels[levels > SILENT_DB]
    voice, noise = (float(np.percentile(heard, p)) if len(heard) else SILENT_DB for p in (90, 10))
    envelope = 10 ** (levels / 20)
    likeness, missing = {}, []
    for name, phrase in phrases().items():
        want = 10 ** (_levels(phrase) / 20)
        likeness[name], at = _likeness(envelope, want)
        found = levels[at : at + len(want)]
        if likeness[name] < MIN_LIKENESS or np.percentile(found, 90) - noise < MIN_PHRASE_DB:
            missing.append(name)
    return {
        "seconds": round(len(x) / RATE, 1),
        "voice_db": round(voice, 1),
        "noise_db": round(noise, 1),
        "snr_db": round(voice - noise, 1),
        "likeness": {n: round(v, 2) for n, v in likeness.items()},
        "missing": missing,
    }


def problems(seen: dict) -> list[str]:
    """Why what `judge_speech` saw isn't the cleaned mic."""
    found = []
    if seen["seconds"] < SECONDS - 5:
        found.append(f"only {seen['seconds']} s")
    if seen["snr_db"] < MIN_SNR_DB:
        found.append(f"the voice is {seen['snr_db']} dB above the noise, want {MIN_SNR_DB:.0f}")
    if seen["missing"]:
        found.append(f"phrases missing: {', '.join(seen['missing'])}")
    return found


# --- the run --------------------------------------------------------------------------------------


def _set(r, **changes) -> None:
    """Puts `changes` into Nightcap's settings file as its window would; None takes a key out."""
    settings = json.loads(again.settings_file(r) or "{}") | changes
    again.settings_file(r, json.dumps({k: v for k, v in settings.items() if v is not None}, indent=2) + "\n")


def _prepare(r) -> None:
    """The run's Recordings have the cleaning off, and the short one's Game is there to be launched."""
    if r.recorder.name != "nightcap":
        return
    _set(r, clean_mic=False)
    if r.platform == "windows":
        from ..vm import GUEST_DIR, ps_quote

        folder = _game_folder()
        r.vm.ps(
            f"New-Item -ItemType Directory -Force {ps_quote(folder)} | Out-Null\n"
            f"Copy-Item '{GUEST_DIR}\\apps\\fakeapp.exe' {ps_quote(folder + chr(92) + 'fakeapp.exe')}"
        )


def _game_folder() -> str:
    from ..vm import STEAM_DIR

    return rf"{STEAM_DIR}\steamapps\common\{MIC_GAME.installdir}"


def _switch_while_recording(r) -> None:
    if r.recorder.name != "nightcap":
        return
    time.sleep(2)  # the worker reads the settings just after it says it records
    _set(r, clean_mic=True)
    # off again from a thread: the checks' hooks that follow need the Game still running
    off = r.notes["mic_off_again"] = threading.Timer(SWITCHED_S, _set, (r,), {"clean_mic": False})
    off.start()


def _record_linux(r, out: Path) -> str:
    """The short Recording, with the speech played into the session's mic. Returns its folder's name."""
    from ..run import _link

    s = r.session
    shutil.copy2(out / "mic.wav", s.home / "e2e/mic-speech.wav")
    before = set(again.recordings(r))
    with open(r.dir / "logs/mic-speech.log", "w") as log:
        player = s.popen("pw-play", "-P", "{ node.name=nc-e2e-speech node.autoconnect=false }",
                         f"{s.inside_home}/e2e/mic-speech.wav", stderr=log)  # fmt: skip
        try:
            _link(s, "nc-e2e-speech:output_FL", "nc-mic:input_MONO")  # one channel, or the mic doubles
            time.sleep(1)
            seen = again.launch(r, "mic_cleaning", MIC_GAME.appid, r.app, SECONDS, "--size", "1280x720", "--fps",
                                "60", "--no-audio")  # fmt: skip
        finally:
            player.terminate()
    if seen["rc"] != 0:
        raise RuntimeError(f"the Game exited with {seen['rc']}")
    (folder,) = set(again.recordings(r)) - before
    shutil.copytree(r.recorder.root() / "video" / folder, out / folder)
    return folder


def _record_windows(r, out: Path) -> str:
    """The same in the VM, with the speech played into VB-CABLE."""
    from ..vm import GUEST_DIR, ps_quote

    vm, rec = r.vm, r.recorder
    # the run's other apps are still playing: the mic's tone would be in this Recording's mic too
    vm.ps(
        "Get-CimInstance Win32_Process | Where-Object CommandLine -match '--role (voice|other|mic)' | "
        "ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }"
    )
    wav = f"{GUEST_DIR}\\in\\mic-speech.wav"
    vm.put(out / "mic.wav", wav)
    video = ps_quote(f"{rec.pointer()}\\video")

    def folders(pattern: str) -> list[str]:
        script = f"Get-ChildItem {video} -Directory -Filter '{pattern}' | ForEach-Object Name"
        return vm.ps(script).stdout.split()

    before = len(folders("bg_*"))
    vm.console(f'"{r.companion}" play --file "{wav}" --device "CABLE Input"', wait=False, elevated=False)
    game = f'"{_game_folder()}\\fakeapp.exe" --size 1280x720 --fps 30 --duration {SECONDS} --no-audio'
    task = vm.steam_launch(MIC_GAME.appid, game, elevated=False)
    rec.wait_recording(60)
    res = task.wait(SECONDS + 180)
    if res.rc != 0:
        raise RuntimeError(f"the Game exited with {res.rc}")
    rec.wait_finished(before + 1, timeout=300)
    (folder,) = folders(f"bg_{MIC_GAME.appid}_*")
    vm.get(f"{rec.pointer()}\\video\\{folder}", out / folder)
    return folder


def _short(r) -> dict:
    out = r.dir / "mic_cleaning"
    out.mkdir(exist_ok=True)
    _set(r, clean_mic=None)  # the default
    write_wav(out / "mic.wav", mic_input(MIC_S))
    started = datetime.now(UTC)
    try:
        folder = (_record_linux if r.platform == "linux" else _record_windows)(r, out)
        # copied now: a later check's scenario may trim the footage
        return {"folder": folder, "settings": again.settings_file(r), "started": started}
    finally:
        _set(r, clean_mic=False)  # for the checks' launches after this one


def _after(r) -> None:
    off = r.notes.pop("mic_off_again", None)
    if off:
        off.join()
        r.notes["mic_switched"] = True
    again.scenario(r, "mic_cleaning", _short)


# --- the check ------------------------------------------------------------------------------------


@check("audio.mic_cleaning", prepare=_prepare, during=_switch_while_recording, after=_after)
def cleaned(ev: Evidence) -> Result:
    """With the default setting the Mic track is cleaned, and the Mix holds it."""
    seen = ev.notes.get("mic_cleaning")
    if seen is None:
        return skip("only Nightcap cleans the mic")
    if "error" in seen:
        return fail(seen["error"])
    found, tracks = [], {}
    if not ev.notes.get("mic_switched"):
        found.append("the cleaning wasn't switched while the run's own Recording ran")
    if "clean_mic" in seen["settings"]:
        found.append("the settings file mentions clean_mic")
    recording = Recording(ev.dir / "mic_cleaning" / seen["folder"])
    for k, name in STREAMS.items():
        tracks[name] = judge_speech(fakeapp.read_audio(recording.stream_file(k, ev.dir / "mic_cleaning/analysis")))
        found += [f"{name}: {p}" for p in problems(tracks[name])]
    if found:
        return fail("; ".join(found), tracks=tracks)
    mic, mix = tracks["Mic"]["snr_db"], tracks["Mix"]["snr_db"]
    return ok(f"the voice is {mic} dB above the noise on the Mic track ({mix} dB on the Mix), every phrase there",
              tracks=tracks)  # fmt: skip
