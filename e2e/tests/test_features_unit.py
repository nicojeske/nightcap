"""The feature checks' launches on a busy host, with a fake session and recorder: a Game there can take half a
minute to start rendering, and what one scenario leaves behind must not reach the next."""

import json
from types import SimpleNamespace

import pytest

from nightcap_e2e import nightcap
from nightcap_e2e.features import again, first_run, layer


class Game:
    """A launched Game that exits by itself only if `rc` is set."""

    def __init__(self, rc: int | None = None):
        self.rc, self.stopped = rc, False

    def poll(self):
        return self.rc

    def wait(self, timeout=None):
        return self.rc or 0


class Session:
    inside_home = "/home/tester"

    def __init__(self, home, game: Game):
        self.name, self.home, self.game, self.units = "t", home, game, {}

    def steam_launch(self, appid, *cmd, unit=None, **kw):
        self.units[unit] = self.game
        return self.game

    def stop_exec(self, unit):
        self.units[unit].stopped = True


class Recorder:
    """Never records and never warns."""

    name = "nightcap"
    bundled_layer = "layer"

    def __init__(self):
        self.restarts = 0

    def root(self):
        return None

    def status(self):
        return {"recording": None, "warnings": []}

    def wait_recording(self, timeout=None):
        raise TimeoutError("Nightcap didn't start recording")

    def stop(self):
        self.restarts += 1

    def start(self, *a, **kw):
        pass

    def wait_ready(self):
        pass


def scenario_run(tmp_path, game: Game):
    (tmp_path / "logs").mkdir()
    home = tmp_path / "home"
    for path, content in ((f"{nightcap.LAYER}/64/{nightcap.LIBRARY}", b"new"), (nightcap.OLD_LAYER, b"old"),
                          (f"{nightcap.INSTALL}/layer/64/{nightcap.LIBRARY}", b"new")):  # fmt: skip
        (home / path).parent.mkdir(parents=True, exist_ok=True)
        (home / path).write_bytes(content)
    return SimpleNamespace(dir=tmp_path, session=Session(home, game), recorder=Recorder(), notes={})


def test_a_game_that_isnt_recorded_doesnt_run_into_the_next_scenario(tmp_path):
    game = Game()
    r = scenario_run(tmp_path, game)
    with pytest.raises(TimeoutError):
        again.launch(r, "game32", 1, "/game", 20)
    assert game.stopped


def test_the_old_layer_is_not_replaced_before_the_game_has_answered(tmp_path):
    """Restarting Nightcap before the Game has loaded the old layer would hand it the new one, which it
    then rightly records."""
    r = scenario_run(tmp_path, Game(rc=0))
    again.scenario(r, "old_layer", layer._old_layer)
    assert r.recorder.restarts == 0
    assert "no warning" in r.notes["old_layer"]["error"]
    assert all(g.stopped for g in r.session.units.values())


def test_a_portal_dialog_nobody_asked_for_is_seen():
    registered = "signal ... member=NameAcquired\nmethod call ... member=Register\n"
    assert first_run.asked(registered) == []
    bound = registered + "method call ... interface=org.freedesktop.portal.GlobalShortcuts; member=BindShortcuts\n"
    assert first_run.asked(bound) == ["BindShortcuts"]


def test_the_checklists_to_do_state_keeps_the_other_settings():
    changed = json.loads(first_run.todo_settings('{"root": "/r", "marker_hotkey": "F9"}'))
    assert changed == {"root": "/r", "marker_hotkey": None, "marker_from_steam": False, "voice_apps": []}
    assert json.loads(first_run.todo_settings(""))["voice_apps"] == []
