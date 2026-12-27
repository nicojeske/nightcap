"""A voice app that starts after the Recording began lands on the Voice Track: the run starts `Discord` a few
seconds into the Game instead of before it."""

from __future__ import annotations

import time
from datetime import UTC, datetime

from ..checks import Evidence, Result, check, fail, needs_recording, ok, skip
from ..recording import probe

AFTER_S = 4  # into the Game's run
FOUND_WITHIN_S = 3  # from the app's start (it has to start up and open its stream) to its first pulse


def _prepare(r) -> None:
    r.notes["late_roles"] = ["voice"]


def _start_voice(r) -> None:
    time.sleep(AFTER_S)
    log = open(r.dir / "logs" / "voice.log", "w")  # noqa: SIM115 - the app holds it until the run ends
    r.notes["late_voice_started"] = datetime.now(UTC)
    r.session.popen(r.app, "--role", "voice", "--duration", str(r.args.duration + 60), stderr=log)
    log.close()


@check("audio.late_voice", platforms=("linux",), prepare=_prepare, during=_start_voice)
@needs_recording
def late_voice(ev: Evidence) -> Result:
    if "voice" not in ev.notes.get("tracks", ["voice"]):
        return skip("the recorder writes no Voice Track")
    started = (ev.notes["late_voice_started"] - datetime.fromisoformat(ev.recording.info["start"])).total_seconds()
    voice = ev.tones[4].get("voice")
    if voice is None or not len(voice.onsets_ms):
        return fail(f"the Voice Track lacks the app started {started:.1f} s into the Recording")
    first, last = voice.onsets_ms[0] / 1000, voice.onsets_ms[-1] / 1000
    length = probe(ev.stream(0))["format_duration"]
    d = {"app_started_s": round(started, 1), "first_pulse_s": round(first, 1), "last_pulse_s": round(last, 1)}
    if not started - 0.5 <= first <= started + FOUND_WITHIN_S:
        return fail(f"the app started at {started:.1f} s, its first pulse on the Voice Track is at {first:.1f} s", **d)
    if last < length - 3:
        return fail(f"the app's pulses end at {last:.1f} s of {length:.1f} s", **d)
    return ok(f"started {started:.1f} s into the Recording, on the Voice Track from {first:.1f} s", **d)
