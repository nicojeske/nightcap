"""Start with the system, the probe at start and removal: the installed Nightcap registers itself, knows what
it can record with, and uninstalls (silently on Windows, `nightcap uninstall` on Linux) without the footage
going unless asked."""

from __future__ import annotations

from ..checks import Evidence, Result, check, fail, ok, skip


def _judged(left: dict, good: dict[str, bool], passed: str) -> Result:
    bad = [name for name, right in good.items() if not right]
    return fail(f"not {', '.join(bad)}", **left) if bad else ok(passed, **left)


@check("install.uninstall", platforms=("windows",))
def uninstall(ev: Evidence) -> Result:
    left = ev.notes.get("uninstall")
    if left is None:
        return skip("nothing was installed")
    return _judged(left, left, "Run entry, program and entry gone; footage kept, and taken with the option")


@check("removal.uninstall", platforms=("linux",))
def removal(ev: Evidence) -> Result:
    left = ev.notes.get("uninstall")
    if left is None:
        return skip("only Nightcap uninstalls")
    good = {
        "exit 0": left["exit"] == 0,
        "layer and desktop files gone": not left["files_left"],
        "pointer kept": left["pointer_kept"],
        "footage kept": left["footage_kept"],
        "layer loaded before": left["layer_loaded_before"],
        "game ran after": left["game_ran"],
        "no layer after": not left["layer_loaded_after"],
    }
    return _judged(left, good, "layer and desktop files gone, footage and pointer kept, Games load no layer")


@check("autostart.entry", platforms=("linux",))
def autostart(ev: Evidence) -> Result:
    left = ev.notes.get("uninstall")
    if left is None:
        return skip("only Nightcap registers itself")
    entry = left["autostart_entry"]
    if entry is None:
        return fail("no autostart entry")
    if f'\nExec="{left["exe"]}"\n' not in entry:
        return fail("the entry doesn't start the installed program", entry=entry, exe=left["exe"])
    return ok("registered at start", entry=entry)


def ask_probe(run) -> None:
    if run.recorder.name == "nightcap":
        run.notes["probe"] = run.recorder.status().get("probe")


@check("probe.status", during=ask_probe)
def probe(ev: Evidence) -> Result:
    if ev.notes.get("recorder") != "nightcap":
        return skip("only Nightcap probes")
    seen = ev.notes.get("probe")
    if not seen:
        return fail("`nightcap status` reports no probe result")
    # the VM has no NVIDIA GPU: its build stands libx264 in for HEVC, and has no AV1
    good = seen["hevc"] and bool(seen["gpu"])
    return (ok if good else fail)(f"{seen['gpu']}: HEVC {seen['hevc']}, AV1 {seen['av1']}", **seen)
