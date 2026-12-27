"""A voice app that starts after the Recording began lands on the Voice Track: the run starts `Discord` a few
seconds into the Game instead of before it."""

from __future__ import annotations

import time
from datetime import UTC, datetime

from ..checks import Evidence, Result, check, fail, needs_recording, ok, skip
from ..recording import probe

AFTER_S = 4  # into the Game's run
# From the app's start (it has to start up and open its stream) to its first pulse; the VM is slower, and there
# the app's start is taken just before a shell that starts it has exited
FOUND_WITHIN_S = {"linux": 3, "windows": 6}


def _prepare(r) -> None:
    r.notes["late_roles"] = ["voice"]


def _start_voice(r) -> None:
    time.sleep(AFTER_S)
    args = f"--role voice --duration {r.args.duration + 60}"
    if r.platform == "windows":
        r.notes["late_voice_started"] = _start_in_vm(r.vm, f'"{r.companion}" {args}')
        return
    log = open(r.dir / "logs" / "voice.log", "w")  # noqa: SIM115 - the app holds it until the run ends
    r.notes["late_voice_started"] = datetime.now(UTC)
    r.session.popen(r.companion, *args.split(), stderr=log)
    log.close()


def _start_in_vm(vm, line: str) -> datetime:
    """Starts `line` on the VM's desktop and returns when, by the guest's clock (which dates the Recording):
    starting a task takes the host seconds."""
    from ..vm import GUEST_RUN

    stamp = f"{GUEST_RUN}\\late_voice.txt"
    now = "[DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')"
    vm.console(f'powershell -NoProfile -Command "{now} | Set-Content {stamp}"\r\n{line}', wait=False, elevated=False)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        text = vm.ps(f"if (Test-Path '{stamp}') {{ Get-Content '{stamp}' }}").stdout.strip()
        if text:
            return datetime.fromisoformat(text)
    raise TimeoutError("the late voice app never started in the VM")


@check("audio.late_voice", prepare=_prepare, during=_start_voice)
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
    if not started - 0.5 <= first <= started + FOUND_WITHIN_S[ev.platform]:
        return fail(f"the app started at {started:.1f} s, its first pulse on the Voice Track is at {first:.1f} s", **d)
    if last < length - 3:
        return fail(f"the app's pulses end at {last:.1f} s of {length:.1f} s", **d)
    return ok(f"started {started:.1f} s into the Recording, on the Voice Track from {first:.1f} s", **d)
