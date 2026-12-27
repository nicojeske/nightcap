"""Windows' own: a non-Steam shortcut is recorded under its own name like a store game, and Nightcap's files
are where docs/format.md says."""

from __future__ import annotations

import zlib

from ..checks import Evidence, Result, check, fail, ok, skip
from ..home import FAKE_GAME
from ..recording import probe

SHORTCUT_NAME = "Nightcap Shortcut Game"
SHORTCUT_EXE = r"C:\Games\Shortcut Game\fakeapp.exe"
SHORTCUT_SECONDS = 12


def shortcut_appid(exe: str, name: str) -> int:
    """Steam's appid for a shortcut with this (quoted) exe and name."""
    return zlib.crc32((exe + name).encode()) | 0x80000000


SHORTCUT_APPID = shortcut_appid(f'"{SHORTCUT_EXE}"', SHORTCUT_NAME)


def shortcuts_vdf() -> bytes:
    """A `shortcuts.vdf` with the one shortcut, as Steam writes it (binary KeyValues)."""

    def text(key: str, value: str) -> bytes:
        return b"\x01" + key.encode() + b"\0" + value.encode() + b"\0"

    entry = (
        b"\x000\x00"
        + b"\x02appid\x00"
        + SHORTCUT_APPID.to_bytes(4, "little")
        + text("AppName", SHORTCUT_NAME)
        + text("Exe", f'"{SHORTCUT_EXE}"')
        + b"\x08"
    )
    return b"\x00shortcuts\x00" + entry + b"\x08\x08"


def add_shortcut(run) -> None:
    from ..vm import GUEST_DIR, STEAM_DIR, ps_quote, write_files_script

    if run.recorder.name != "nightcap":
        return
    folder = SHORTCUT_EXE.rsplit("\\", 1)[0]
    run.vm.ps(
        write_files_script({rf"{STEAM_DIR}\userdata\123456\config\shortcuts.vdf": shortcuts_vdf()})
        + f"\nNew-Item -ItemType Directory -Force {ps_quote(folder)} | Out-Null"
        + f"\nCopy-Item '{GUEST_DIR}\\apps\\fakeapp.exe' {ps_quote(SHORTCUT_EXE)}"
    )


def launch_shortcut(run) -> None:
    """A second fake Steam launch, of the shortcut, once the store game's Recording is finished."""
    if run.recorder.name != "nightcap":
        return
    line = f'"{SHORTCUT_EXE}" --size 1280x720 --fps 30 --duration {SHORTCUT_SECONDS}'
    task = run.vm.steam_launch(SHORTCUT_APPID, line, elevated=False)
    run.notes["shortcut"] = True
    run.recorder.wait_recording(60)
    task.wait(120)
    run.recorder.wait_finished(2, timeout=120)


@check("detection.games", platforms=("windows",), prepare=add_shortcut, after=launch_shortcut)
def games(ev: Evidence) -> Result:
    """A store game and a non-Steam shortcut are each recorded, under their names."""
    if not ev.notes.get("shortcut"):
        return skip("no shortcut was launched")
    problems, found = [], {}
    for appid, name in ((FAKE_GAME.appid, FAKE_GAME.name), (SHORTCUT_APPID, SHORTCUT_NAME)):
        mine = [r for r in ev.all_recordings if r.appid == appid]
        if len(mine) != 1:
            problems.append(f"{len(mine)} Recordings of {name} (appid {appid}), want 1")
            continue
        game = (mine[0].info or {}).get("game")
        seconds = probe(mine[0].stream_file(0, ev.analysis / str(appid)))["format_duration"]
        found[mine[0].path.name] = {"game": game, "seconds": round(seconds, 1)}
        if game != name:
            problems.append(f"appid {appid} is named {game!r}, want {name!r}")
        if seconds < SHORTCUT_SECONDS / 2:
            problems.append(f"{name}: only {seconds:.1f} s recorded")
    if problems:
        return fail("; ".join(problems), recordings=found)
    return ok(f"{FAKE_GAME.name} and {SHORTCUT_NAME}, each recorded under its name", recordings=found)


@check("recording.default_root", platforms=("windows",))
def default_root(ev: Evidence) -> Result:
    """With no setting, the root is %LOCALAPPDATA%\\Nightcap."""
    want = r"C:\Users\tester\AppData\Local\Nightcap"
    if ev.pointer != want:
        return fail(f"the pointer file names {ev.pointer!r}, want {want}")
    return ok(f"the pointer file names {want}")
