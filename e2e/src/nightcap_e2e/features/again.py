"""What feature checks share that launch more Games after the run's own Recording, with Nightcap still running:
running such a scenario, and holding its Recording to the same checks as the first one's. They are Nightcap's:
with the stand-in as recorder they are skipped."""

from __future__ import annotations

import contextlib
import json
import shutil
import time
import traceback
from collections.abc import Iterator
from dataclasses import replace
from datetime import UTC, datetime

from .. import checks
from ..checks import CHECKS, Check, Evidence, Result, check, fail, skip


def scenario(r, key: str, run) -> None:
    """Runs `run(r)` into r.notes[key]; a scenario that breaks down fails its checks, not the whole run."""
    if r.recorder.name != "nightcap":
        return
    try:
        r.notes[key] = run(r)
    except Exception as e:  # noqa: BLE001
        (r.dir / f"{key}.txt").write_text(traceback.format_exc())
        r.notes[key] = {"error": f"{type(e).__name__}: {e}"}


def recordings(r) -> list[str]:
    root = r.recorder.root()
    return sorted(p.name for p in root.glob("video/bg_*")) if root else []


def settings_file(r, text: str | None = None) -> str:
    """Nightcap's settings file: written if `text` is given, and what it held before."""
    if r.platform == "windows":
        from ..nightcap import GUEST_ROAMING
        from ..vm import write_files_script

        path = f"{GUEST_ROAMING}\\Nightcap\\settings.json"
        before = r.vm.ps(f"if (Test-Path '{path}') {{ Get-Content -Raw '{path}' }}").stdout
        if text is not None:
            r.vm.ps(write_files_script({path: text.encode()}))
        return before
    file = r.session.home / ".config/nightcap/settings.json"
    before = file.read_text() if file.exists() else ""
    if text is not None:
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
    return before


def change_settings(r, **changes) -> None:
    """Puts `changes` into Nightcap's settings file, beside what is in it; None takes a key out."""
    settings = json.loads(settings_file(r) or "{}") | changes
    settings_file(r, json.dumps({k: v for k, v in settings.items() if v is not None}, indent=2) + "\n")


@contextlib.contextmanager
def running_game(s, appid: int, *cmd: str, **kw) -> Iterator:
    """A fake Steam launch whose Game is gone when the block ends: one left running after a scenario broke
    down would still be a Game during the next."""
    unit = f"nc-game-{s.name}-{time.monotonic_ns()}.scope"
    game = s.steam_launch(appid, *cmd, unit=unit, **kw)
    try:
        yield game
    finally:
        s.stop_exec(unit)


def launch(r, name: str, appid: int, app: str, seconds: int, *args: str, during=None, records: bool = True) -> dict:
    """A fake Steam launch of `app` as `appid`, waited out, and its Recording finished (none is waited for
    with `records=False`). `during(r)` runs once Nightcap records. Logs and the frame log go under `name`."""
    s = r.session
    out = r.dir / name
    out.mkdir(exist_ok=True)
    before = len(recordings(r))
    frames = f"{name}-frames.csv"
    launched = datetime.now(UTC)
    cmd = (app, *args, "--duration", str(seconds), "--frame-log", f"{s.inside_home}/e2e/{frames}")
    with (
        open(r.dir / f"logs/{name}.log", "a") as log,
        running_game(s, appid, *cmd, runtime=True, stderr=log) as game,
    ):
        if records:
            r.recorder.wait_recording()
            if during:
                during(r)
        rc = game.wait(seconds + 120)
    exited = datetime.now(UTC)
    if records:
        r.recorder.wait_finished(before + 1, timeout=180)
    shutil.copy2(s.home / "e2e" / frames, out / "frames.csv")
    return {"rc": rc, "launched": launched, "exited": exited, "appid": appid}


def evidence_of(ev: Evidence, key: str) -> Evidence:
    """The evidence of the Recording that the launch in ev.notes[key] made."""
    seen = ev.notes[key]
    if "evidence" not in seen:
        seen["evidence"] = replace(
            ev, dir=ev.dir / key, appid=seen["appid"], launched=seen["launched"], exited=seen["exited"],
            frame_log=ev.dir / key / "frames.csv",
        )  # fmt: skip
    return seen["evidence"]


def recording_checks() -> list[Check]:
    """The checks on a Recording and its video that e2e/run holds every Recording to."""
    return [c for c in CHECKS if c.judge.__module__ == checks.__name__ and c.name.startswith(("recording.", "video."))]


def judge_again(prefix: str, key: str, original: Check, after) -> None:
    """Registers `<prefix>.<original>`: the Recording of the launch in notes[key] passes the same check."""

    @check(f"{prefix}.{original.name}", platforms=("linux",), after=after)
    def judge(ev: Evidence) -> Result:
        seen = ev.notes.get(key)
        if seen is None:
            return skip("only Nightcap is tried with a second launch")
        if "error" in seen:
            return fail(seen["error"])
        if seen["rc"] != 0:
            return fail(f"the Game exited with {seen['rc']}")
        return original.judge(evidence_of(ev, key))
