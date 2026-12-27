"""What the speakers play is unchanged while Nightcap records: each app's tone once, at the level it played."""

from __future__ import annotations

from .. import fakeapp
from ..checks import Evidence, Result, check, fail, ok, skip

SECONDS = 6
HEARD = {"game", "voice", "other"}  # the mic feeds a source, not the speakers


def _record_speakers(r) -> None:
    inside = f"{r.session.inside_home}/e2e/speakers.wav"
    r.session.run("timeout", "-s", "INT", str(SECONDS), "pw-record", "--target", "nc-speakers",
                  "-P", "{ stream.capture.sink=true }", "--channels", "2", "--rate", "48000", inside,
                  check=False)  # fmt: skip
    (r.session.home / "e2e/speakers.wav").replace(r.dir / "speakers.wav")


# after late_voice's hook (modules load by name), so the voice app plays too
@check("audio.speakers", platforms=("linux",), during=_record_speakers)
def speakers(ev: Evidence) -> Result:
    wav = ev.dir / "speakers.wav"
    if not wav.exists():
        return skip("the speakers weren't recorded")
    found = fakeapp.tones(fakeapp.read_audio(wav), 48000)
    d = {r: round(t.level, 3) for r, t in found.items()}
    amp = fakeapp.contract()["audio"]["amplitude"]
    off = {r: v for r, v in d.items() if abs(v - amp) > ev.expect.level_tol * amp}
    if set(found) != HEARD or off:
        return fail(f"the speakers play {d}, want {sorted(HEARD)} at {amp}", levels=d)
    return ok("the speakers play each app's tone at its own level", levels=d)
