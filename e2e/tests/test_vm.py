"""The Windows VM, resumed for real from the golden image.

Each test checks something a later e2e check relies on. The ticket's "done"
is `test_program_runs_on_the_desktop`: a program copied in runs on the
desktop and its output comes back to the host.
"""

from __future__ import annotations

import json
import time
from datetime import UTC, datetime
from pathlib import Path

import numpy as np
import pytest

from nightcap_e2e import vm as V
from nightcap_e2e.home import FAKE_GAME

pytestmark = [
    pytest.mark.vm,
    pytest.mark.skipif(
        not (V.VM_ROOT / "disk.qcow2").exists() or not Path("/dev/kvm").exists() or V.building(),
        reason="needs KVM and the golden image (e2e/vm build), and no build running",
    ),
]


@pytest.fixture(scope="module")
def vm():
    with V.VM() as v:
        yield v


def test_clock_is_the_hosts(vm):
    guest = datetime.fromisoformat(vm.ps("(Get-Date).ToUniversalTime().ToString('o')").stdout.strip())
    assert abs((guest.replace(tzinfo=UTC) - datetime.now(UTC)).total_seconds()) < 5


def test_nothing_starts_windows_time_later(vm):
    # a trigger would start it minutes after the resume, and it would set the clock back
    assert vm.ps("(Get-Service w32time).StartType").stdout.strip() == "Disabled"


def test_console_runs_in_session_1_elevated(vm):
    r = vm.console('powershell -NoProfile -c "(Get-Process -Id $PID).SessionId; whoami /groups" & exit /b 7')
    assert r.rc == 7
    assert r.output.splitlines()[0].strip() == "1"
    assert "High Mandatory Level" in r.output


def test_console_limited_is_not_elevated(vm):
    r = vm.console("whoami /groups", elevated=False)
    assert r.rc == 0 and "Medium Mandatory Level" in r.output


def test_program_runs_on_the_desktop(vm, tmp_path):
    vm.put(V.tool("deskprobe.exe"), V.GUEST_BIN)
    task = vm.console(rf"{V.GUEST_BIN}\deskprobe.exe {V.GUEST_DIR}\probe.json 8", wait=False)
    deadline = time.monotonic() + 30
    while vm.ps(rf"Test-Path {V.GUEST_DIR}\probe.json").stdout.strip() != "True":
        assert time.monotonic() < deadline, "deskprobe wrote nothing"
        time.sleep(0.5)
    screen = vm.screenshot(tmp_path / "screen.ppm")
    assert task.wait(30).rc == 0
    vm.get(rf"{V.GUEST_DIR}\probe.json", tmp_path / "probe.json")
    probe = json.loads((tmp_path / "probe.json").read_text())
    print(probe)
    assert probe["session"] == 1 and probe["desktop"] == "Default" and probe["user"] == V.USER
    assert probe["visible"] and probe["elevated"]
    assert probe["screen"] == [1920, 1080]
    # The window (100,100) 800x600 is magenta on the real screen: nothing covers it
    window = screen[110:690, 110:890].reshape(-1, 3)
    magenta = (window == np.array([255, 0, 255], dtype=np.uint8)).all(axis=1).mean()
    assert magenta > 0.99, f"only {magenta:.1%} of the window area is the window"


def test_files_round_trip(vm, tmp_path):
    src = tmp_path / "in"
    (src / "sub").mkdir(parents=True)
    (src / "sub" / "a.bin").write_bytes(bytes(range(256)) * 1000)
    vm.put(src, V.GUEST_DIR)
    vm.get(rf"{V.GUEST_DIR}\in", tmp_path / "out")
    assert (tmp_path / "out/sub/a.bin").read_bytes() == (src / "sub/a.bin").read_bytes()


def test_fake_steam(vm):
    out = vm.ps(
        "$s = Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam'\n"
        f"$a = Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam\\Apps\\{FAKE_GAME.appid}'\n"
        "$p = Get-Process -Id (Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam\\ActiveProcess').pid\n"
        "[pscustomobject]@{SteamPath=$s.SteamPath; RunningAppID=$s.RunningAppID; Installed=$a.Installed; "
        "Name=$a.Name; Proc=$p.Path; Session=$p.SessionId; "
        'Manifest=(Test-Path "$($s.SteamPath)/steamapps/appmanifest_' + str(FAKE_GAME.appid) + '.acf")}'
        " | ConvertTo-Json"
    ).stdout
    s = json.loads(out)
    assert s["SteamPath"] == "c:/program files (x86)/steam"
    assert s["RunningAppID"] == 0 and s["Installed"] == 1 and s["Name"] == FAKE_GAME.name
    assert s["Proc"].lower().endswith(r"\steam\steam.exe") and s["Session"] == 1
    assert s["Manifest"]


def test_steam_launch_marks_running_while_the_game_runs(vm):
    key = r"HKCU\Software\Valve\Steam"
    r = vm.steam_launch(FAKE_GAME.appid, f'echo appid=%SteamAppId% & reg query "{key}" /v RunningAppID', wait=True)
    assert r.rc == 0
    assert f"appid={FAKE_GAME.appid}" in r.output
    assert hex(FAKE_GAME.appid) in r.output  # reg query prints DWORDs in hex
    after = vm.ps("(Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam').RunningAppID").stdout.strip()
    assert after == "0"


def test_next_up_discards_the_run(vm):
    vm.ps(rf"Set-Content {V.GUEST_DIR}\leftover.txt x")
    vm.down()
    vm.up()
    assert vm.ps(rf"Test-Path {V.GUEST_DIR}\leftover.txt").stdout.strip() == "False"


def test_down_stops_qemu(vm):
    vm.down()
    assert not vm.running()
