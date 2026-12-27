"""The VM runner's pure parts, without a VM."""

import base64
import io
import re
import shutil

import numpy as np
import pytest

from nightcap_e2e import vm as V
from nightcap_e2e.qmp import read_ppm


def test_machine_has_the_spikes_device_set():
    args = V.machine_args(V.VM_ROOT / "d.qcow2", V.VM_ROOT / "v.qcow2")
    line = " ".join(args)
    assert "hda-output,audiodev=snd" in line and "hda-duplex" not in line  # CABLE Output is the only mic
    assert "-snapshot" not in args  # it hides the internal snapshot from -loadvm
    assert "if=pflash,format=qcow2" in line  # savevm needs snapshot-capable vars
    assert "VGA,edid=on,xres=1920,yres=1080" in line
    assert args[args.index("-smp") + 1].startswith("8,") and args[args.index("-m") + 1] == "8G"


def test_harness_hash_follows_the_device_set(monkeypatch):
    before = V.harness_hash()
    assert before == V.harness_hash()
    real = V.machine_args
    monkeypatch.setattr(V, "machine_args", lambda d, v: [*real(d, v), "-device", "x"])
    assert V.harness_hash() != before


def qemu_command(monkeypatch, vm):
    """The command line `vm.start()` runs, with systemd and QEMU left out."""
    ran = []
    monkeypatch.setattr(V.VM, "running", lambda self: False)
    monkeypatch.setattr(
        V.subprocess, "run", lambda cmd, **kw: ran.append(cmd) or V.subprocess.CompletedProcess(cmd, 0, "", "")
    )
    vm.start(loadvm="golden")
    return ran[0]


def machine_of(cmd):
    return cmd[cmd.index("-machine") + 1]


def test_start_uses_the_machine_type_golden_json_records(monkeypatch, tmp_path):
    (tmp_path / "golden.json").write_text('{"machine": "pc-q35-10.2"}')
    assert machine_of(qemu_command(monkeypatch, V.VM(tmp_path))) == "pc-q35-10.2,accel=kvm"


@pytest.mark.parametrize("golden_json", ['{"harness": "0c966028c79d75ed"}', None])
def test_start_gives_an_image_without_a_recorded_machine_type_the_one_it_was_built_with(
    monkeypatch, tmp_path, golden_json
):
    if golden_json:
        (tmp_path / "golden.json").write_text(golden_json)
    assert machine_of(qemu_command(monkeypatch, V.VM(tmp_path))) == "pc-q35-11.1,accel=kvm"


class FakeGuest:
    """The ssh process of `sync_clock`: it asks for the time and takes it."""

    def __init__(self, cmd, **kw):
        FakeGuest.script = base64.b64decode(re.search(r"FromBase64String\('([^']+)'\)", cmd[-1])[1]).decode()
        self.stdout = io.StringIO("NC_READY\n")
        self.stdin, self.stderr = io.StringIO(), io.StringIO()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        pass

    def wait(self, timeout):
        return 0

    def kill(self):
        pass


def test_nothing_in_the_guest_may_set_the_clock_back_to_snapshot_time(monkeypatch, tmp_path):
    monkeypatch.setattr(V.subprocess, "Popen", FakeGuest)
    V.VM(tmp_path).sync_clock()
    script = FakeGuest.script
    # Windows Time is stopped at snapshot time, but a trigger starts it minutes after the resume: only a
    # disabled service stays off. Before the host sends its time, which the call must not delay.
    disable = script.index("Set-Service w32time -StartupType Disabled")
    stop = script.index("Stop-Service w32time -Force")
    assert disable < stop < script.index("NC_READY") < script.index("Set-Date")


# `qemu-system-x86_64 -machine help` of QEMU 11.2, shortened
MACHINE_HELP = """\
Supported machines are:
pc                   Standard PC (i440FX + PIIX, 1996) (alias of pc-i440fx-11.2)
pc-i440fx-11.2       Standard PC (i440FX + PIIX, 1996) (default)
q35                  Standard PC (Q35 + ICH9, 2009) (alias of pc-q35-11.2)
pc-q35-11.2          Standard PC (Q35 + ICH9, 2009) (secure)
pc-q35-11.1          Standard PC (Q35 + ICH9, 2009) (secure)
"""


def test_a_new_image_gets_the_versioned_type_q35_stands_for():
    assert V.versioned_machine(MACHINE_HELP) == "pc-q35-11.2"


def test_ps_command_carries_the_script_unquoted():
    script = "Write-Output 'it''s \"quoted\"'; $x = 1"
    cmd = V.ps_command(script)
    assert re.fullmatch(
        r"iex \(\[Text\.Encoding\]::UTF8\.GetString\(\[Convert\]::FromBase64String\('[A-Za-z0-9+/=]+'\)\)\)", cmd
    )
    decoded = base64.b64decode(cmd.split("'")[1]).decode()
    assert decoded.endswith(script) and "$ErrorActionPreference = 'Stop'" in decoded


def test_cmd_script_is_crlf_and_keeps_the_exit_code():
    assert (
        V.cmd_script("fakeapp.exe --role game") == b"@echo off\r\nfakeapp.exe --role game\r\nexit /b %ERRORLEVEL%\r\n"
    )


def test_steam_launch_marks_the_game_running_only_while_it_runs():
    lines = V.steam_launch_cmdline(4000001, "game.exe").split("\r\n")
    game = lines.index("game.exe")
    before, after = "\n".join(lines[:game]), "\n".join(lines[game + 1 :])
    assert "set SteamAppId=4000001" in before and "set SteamGameId=4000001" in before
    assert "/v RunningAppID /t REG_DWORD /d 4000001" in before
    assert 'Apps\\4000001" /v Running /t REG_DWORD /d 1' in before
    assert "/v RunningAppID /t REG_DWORD /d 0" in after and "/v Running /t REG_DWORD /d 0" in after
    assert lines[-1] == "exit /b %NC_RC%"


def test_write_files_script_quotes_paths():
    s = V.write_files_script({r"C:\Program Files (x86)\it's\a.txt": b"hi"})
    assert r"'C:\Program Files (x86)\it''s\a.txt'" in s
    assert base64.b64encode(b"hi").decode() in s


def test_read_ppm(tmp_path):
    img = np.zeros((2, 3, 3), dtype=np.uint8)
    img[1, 2] = (255, 0, 255)
    p = tmp_path / "s.ppm"
    p.write_bytes(b"P6\n# comment\n3 2\n255\n" + img.tobytes())
    assert (read_ppm(p) == img).all()


@pytest.mark.skipif(not shutil.which("x86_64-w64-mingw32-gcc"), reason="needs mingw-w64")
@pytest.mark.parametrize("name", sorted(V.TOOLS))
def test_tools_cross_build(name, tmp_path):
    exe = V.tool(name, cache=tmp_path)
    assert exe.read_bytes()[:2] == b"MZ"
    assert V.tool(name, cache=tmp_path) == exe  # cached
