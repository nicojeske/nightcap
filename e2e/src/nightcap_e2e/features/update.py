"""Updates against a feed server inside the session: a newer version is offered and notified once, and an install
asked for while a Game runs waits until it has closed.

The served release is not signed with Nightcap's key, so the download that follows the Game is refused and
nothing is installed: what a signed one does is `crates/app/tests/updater.rs`'s and the owner's to check.
"""

from __future__ import annotations

import contextlib
import json
import time
from collections.abc import Iterator

from ..checks import Evidence, Result, check, fail, ok, skip
from ..home import SECOND_GAME
from ..nightcap import REPO
from . import again

VERSION = "99.0.0"
PORT = 8765
FILE = "update.AppImage"
# the line Nightcap logs when it notifies
NOTIFIED = f"notifying about Nightcap {VERSION}"
GAME_S = 30


@contextlib.contextmanager
def _feed_server(s, log) -> Iterator[None]:
    feed = s.home / "e2e/feed"
    feed.mkdir(parents=True, exist_ok=True)
    signature = (REPO / "crates/app/tests/fixtures/update.AppImage.sig").read_text().strip()
    release = {"url": f"http://127.0.0.1:{PORT}/{FILE}", "signature": signature}
    (feed / "latest.json").write_text(json.dumps({"version": VERSION, "platforms": {"linux-x86_64": release}}))
    (feed / FILE).write_bytes(b"\x7fELF not signed with Nightcap's key, and long enough to look like a program")
    unit = f"nc-feed-{s.name}.scope"
    serve = ("python3", "-m", "http.server", str(PORT), "--bind", "127.0.0.1", "--directory")
    server = s.popen(*serve, f"{s.inside_home}/e2e/feed", unit=unit, stdout=log, stderr=log)
    try:
        yield
    finally:
        s.stop_exec(unit)
        server.wait(10)


def _until(done, timeout: float = 30) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if done():
            return True
        time.sleep(0.2)
    return False


def _update(rec) -> dict:
    return rec.status().get("update") or {}


def _scenario(r) -> dict:
    rec, s = r.recorder, r.session
    env = {"NIGHTCAP_UPDATE_FEEDS": f"http://127.0.0.1:{PORT}"}
    requests = r.dir / "logs/update-feed.log"
    logs = [r.dir / f"logs/recorder-update{n}.log" for n in (1, 2)]
    downloads = lambda: requests.read_text(errors="replace").count(f"GET /{FILE}")
    seen: dict = {}
    with open(requests, "w") as log, _feed_server(s, log):
        for start in logs:
            rec.stop()
            rec.start(s, start, env=env)
            rec.wait_ready()
            _until(lambda: _update(rec).get("available"))
        seen["available"] = _update(rec).get("available")
        seen["notifications"] = sum(p.read_text(errors="replace").count(NOTIFIED) for p in logs)
        before = len(again.recordings(r))
        game = (r.app, "--size", "2560x1440", "--fps", "120", "--no-audio", "--duration", str(GAME_S))
        with (
            open(r.dir / "logs/update-game.log", "w") as out,
            again.running_game(s, SECOND_GAME.appid, *game, runtime=True, stderr=out) as running,
        ):
            rec.wait_recording()
            s.run(rec.exe, "install-update", check=False, capture_output=True)
            time.sleep(8)
            seen["during"] = _update(rec).get("install")
            seen["downloads_during"] = downloads()
            seen["rc"] = running.wait(GAME_S + 120)
        rec.wait_finished(before + 1, timeout=180)
        _until(lambda: _update(rec).get("error"))
        seen["downloads_after"] = downloads()
        seen["error"] = _update(rec).get("error")
        seen["recordings"] = len(again.recordings(r)) - before
    return {"seen": seen}


def _after(r) -> None:
    if r.recorder.name != "nightcap" or r.recorder.appimage:
        return  # a release build refuses a feed over plain http
    try:
        again.scenario(r, "update", _scenario)
    finally:
        r.recorder.stop()
        r.recorder.start(r.session, r.dir / "logs/recorder-after-update.log")
        r.recorder.wait_ready()


def _seen(ev: Evidence) -> tuple[dict | None, Result | None]:
    notes = ev.notes.get("update")
    if notes is None:
        return None, skip("only a Nightcap built here is tried against a feed server")
    if "error" in notes:
        return None, fail(notes["error"])
    return notes["seen"], None


@check("update.offer", platforms=("linux",), after=_after)
def offered(ev: Evidence) -> Result:
    seen, not_judged = _seen(ev)
    if not_judged:
        return not_judged
    good = seen["available"] == VERSION and seen["notifications"] == 1
    summary = f"offered {seen['available']}, {seen['notifications']} notification(s) over two starts"
    return (ok if good else fail)(summary, **seen)


@check("update.deferred", platforms=("linux",), after=_after)
def deferred(ev: Evidence) -> Result:
    seen, not_judged = _seen(ev)
    if not_judged:
        return not_judged
    good = (
        seen["during"] == {"state": "waiting", "game": SECOND_GAME.name}
        and seen["downloads_during"] == 0
        and seen["downloads_after"] == 1
        and seen["rc"] == 0
        and seen["recordings"] == 1
        and (seen["error"] or "").startswith("Couldn't download the update")
    )
    summary = (
        f"during the Game {seen['during']}, {seen['downloads_during']} download(s); after it "
        f"{seen['downloads_after']}, {seen['error']}"
    )
    return (ok if good else fail)(summary, **seen)
