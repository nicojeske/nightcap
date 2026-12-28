"""What the autostart, probe and removal checks make of what a run noted."""

from pathlib import Path
from types import SimpleNamespace

import pytest

from nightcap_e2e import nightcap
from nightcap_e2e.features import install

LEFT = {
    "autostart_entry": '[Desktop Entry]\nExec="/h/nightcap"\nTerminal=false\n',
    "exe": "/h/nightcap",
    "layer_loaded_before": True,
    "exit": 0,
    "files_left": [],
    "pointer_kept": True,
    "footage_kept": True,
    "game_ran": True,
    "layer_loaded_after": False,
}


def judge(check, **notes):
    return check(SimpleNamespace(notes=notes)).status


def test_a_clean_uninstall_passes_and_leftovers_fail():
    assert judge(install.removal, uninstall=LEFT) == "pass"
    for bad in (
        {"files_left": ["x.json"]},
        {"footage_kept": False},
        {"layer_loaded_after": True},
        # without the control, "no layer afterwards" would prove nothing
        {"layer_loaded_before": False},
    ):
        assert judge(install.removal, uninstall=LEFT | bad) == "fail", bad
    assert judge(install.removal) == "skip"


def test_the_autostart_entry_must_start_the_installed_program():
    assert judge(install.autostart, uninstall=LEFT) == "pass"
    assert judge(install.autostart, uninstall=LEFT | {"exe": "/elsewhere"}) == "fail"
    assert judge(install.autostart, uninstall=LEFT | {"autostart_entry": None}) == "fail"


@pytest.mark.parametrize("from_appimage", [False, True])
def test_what_the_entry_should_start_from_loose_binaries_and_an_appimage(tmp_path: Path, from_appimage):
    bundle, old_layer, image = tmp_path / "bundle", tmp_path / "old.so", tmp_path / "Built.AppImage"
    bundle.mkdir()
    old_layer.write_bytes(b"")
    image.write_bytes(b"an AppImage")
    rec = nightcap.LinuxNightcap(tmp_path, appimage=image if from_appimage else None)
    rec.bundle, rec.old_layer = bundle, old_layer
    session = SimpleNamespace(home=tmp_path / "home", inside_home="/h")
    rec.deliver(session)
    if not from_appimage:
        assert (rec.program, rec.appimage_env) == ("/h/.local/opt/nightcap/nightcap", {})
        return
    assert rec.program == "/h/.local/opt/Nightcap.AppImage"
    assert (session.home / nightcap.APPIMAGE).read_bytes() == b"an AppImage"
    # Nightcap takes APPIMAGE only if its own binary is inside APPDIR
    assert rec.appimage_env["APPIMAGE"] == rec.program
    assert Path("/h/.local/opt/nightcap/usr/bin/nightcap").is_relative_to(rec.appimage_env["APPDIR"])
    entry = '[Desktop Entry]\nExec="{}"\n'
    good = LEFT | {"exe": rec.program, "autostart_entry": entry.format(rec.program)}
    assert judge(install.autostart, uninstall=good) == "pass"
    unpacked = entry.format("/h/.local/opt/nightcap/usr/bin/nightcap")
    assert judge(install.autostart, uninstall=good | {"autostart_entry": unpacked}) == "fail"


def test_status_must_report_a_probe_that_found_the_encoder():
    found = {"gpu": "RTX 4080", "hevc": True, "av1": True}
    assert judge(install.probe, recorder="nightcap", probe=found) == "pass"
    assert judge(install.probe, recorder="nightcap", probe=found | {"hevc": False}) == "fail"
    assert judge(install.probe, recorder="nightcap", probe=None) == "fail"
    assert judge(install.probe, recorder="standin") == "skip"
