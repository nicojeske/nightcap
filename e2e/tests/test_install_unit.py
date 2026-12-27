"""What the autostart, probe and removal checks make of what a run noted."""

from types import SimpleNamespace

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


def test_status_must_report_a_probe_that_found_the_encoder():
    found = {"gpu": "RTX 4080", "hevc": True, "av1": True}
    assert judge(install.probe, recorder="nightcap", probe=found) == "pass"
    assert judge(install.probe, recorder="nightcap", probe=found | {"hevc": False}) == "fail"
    assert judge(install.probe, recorder="nightcap", probe=None) == "fail"
    assert judge(install.probe, recorder="standin") == "skip"
