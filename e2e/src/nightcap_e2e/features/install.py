"""The installed Nightcap uninstalls silently: the program and its entry go, the footage stays."""

from __future__ import annotations

from ..checks import Evidence, Result, check, fail, ok, skip


@check("install.uninstall", platforms=("windows",))
def uninstall(ev: Evidence) -> Result:
    left = ev.notes.get("uninstall")
    if left is None:
        return skip("nothing was installed")
    bad = [name for name, good in left.items() if not good]
    return fail(f"not {', '.join(bad)}", **left) if bad else ok("program and entry gone, footage kept", **left)
