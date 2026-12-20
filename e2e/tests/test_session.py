"""The isolated Linux session, started for real.

Each test checks something a later e2e check relies on, and the last one that
the owner's session is left as it was.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import time
import wave
from pathlib import Path

import numpy as np
import pytest

from nightcap_e2e.home import FAKE_GAME
from nightcap_e2e.session import Session

pytestmark = [
    pytest.mark.session,
    pytest.mark.skipif(
        not all(shutil.which(t) for t in ("bwrap", "kwin_wayland", "pipewire", "systemd-run"))
        or not Path("/dev/nvidiactl").exists(),
        reason="needs bwrap, KWin, PipeWire, systemd --user and an NVIDIA GPU",
    ),
]
E2E = Path(__file__).resolve().parents[1]
UID = os.getuid()


def host_state() -> dict:
    """What the owner's session looks like from outside, for before/after."""
    nodes = json.loads(subprocess.run(["pw-dump"], capture_output=True, text=True, check=True).stdout)
    names = {o["info"]["props"].get("node.name", "") for o in nodes if o["type"].endswith("Node")}
    return {
        "run_user": sorted(os.listdir(f"/run/user/{UID}")),
        "nc_nodes": sorted(n for n in names if n.startswith(("nc-", "cap-", "fake"))),
        "default_sink": subprocess.run(
            ["pactl", "get-default-sink"], capture_output=True, text=True, check=False
        ).stdout,
        "default_source": subprocess.run(
            ["pactl", "get-default-source"], capture_output=True, text=True, check=False
        ).stdout,
    }


@pytest.fixture(scope="module")
def before() -> dict:
    return host_state()


@pytest.fixture(scope="module")
def session(before, tmp_path_factory):
    s = Session("pytest")
    with s:
        yield s
    assert not s.running()


def out(s: Session, *cmd: str, **kw) -> str:
    return s.run(*cmd, capture_output=True, text=True, **kw).stdout.strip()


def test_host_sockets_are_out_of_reach(session):
    inside = out(session, "ls", f"/run/user/{UID}").split()
    assert "wayland-nc" in inside and "pipewire-0" in inside
    assert "bus" not in inside and "wayland-0" not in inside
    session.run("test", "!", "-e", "/run/dbus/system_bus_socket")
    session.run("test", "!", "-e", "/tmp/.X11-unix/X0")


def test_environment_is_the_sessions_own(session):
    env = out(session, "env")
    assert "WAYLAND_DISPLAY=wayland-nc" in env.splitlines()
    assert not any(line.startswith(("DISPLAY=", "PULSE_SERVER=")) for line in env.splitlines())
    assert out(session, "printenv", "FOO", env={"FOO": "bar baz"}) == "bar baz"
    # Arguments arrive as given: systemd-run doesn't expand ${...} in them
    assert out(session, "bash", "-c", 'a=(x y); echo "${a[@]} ${HOME}"') == f"x y {session.inside_home}"
    assert out(session, "pwd") == session.inside_home
    assert out(session, "pwd", cwd="/tmp") == "/tmp"


def test_processes_are_isolated_and_low_priority(session):
    # Only the session's own processes are visible inside
    assert int(out(session, "sh", "-c", "ps -e --no-headers | wc -l")) < 40
    assert out(session, "ionice") == "idle"
    cgroup = out(session, "cat", "/proc/self/cgroup")
    assert f"/nc-e2e-{session.name}.slice/" in cgroup


def test_exit_status_passes_through(session):
    assert session.run("sh", "-c", "exit 7", check=False).returncode == 7


def test_fake_steam_layout(session):
    steam = f"{session.inside_home}/.local/share/Steam"
    acf = out(session, "cat", f"{steam}/steamapps/appmanifest_{FAKE_GAME.appid}.acf")
    assert f'"name"\t\t"{FAKE_GAME.name}"' in acf
    assert steam in out(session, "cat", f"{steam}/steamapps/libraryfolders.vdf")
    assert out(session, "readlink", f"{session.inside_home}/.steam/root") == steam
    session.run("test", "-x", f"{steam}/ubuntu12_32/reaper")


def test_steam_launch_passes_steam_env_under_the_reaper(session):
    script = 'echo "$SteamAppId $SteamGameId $SteamOverlayGameId"; tr "\\0" " " < /proc/$PPID/cmdline'
    p = session.steam_launch(FAKE_GAME.appid, "sh", "-c", script, stdout=subprocess.PIPE, text=True)
    stdout, _ = p.communicate(timeout=20)
    ids, parent = stdout.splitlines()
    assert ids == f"{FAKE_GAME.appid} {FAKE_GAME.appid} {FAKE_GAME.appid}"
    assert parent.split()[1:4] == ["SteamLaunch", f"AppId={FAKE_GAME.appid}", "--"]
    assert parent.split()[0].endswith("/ubuntu12_32/reaper")


@pytest.mark.skipif(not shutil.which("vkcube"), reason="needs vkcube")
def test_vulkan_renders_on_the_nvidia_gpu_in_kwin(session):
    r = session.run("vkcube", "--wsi", "wayland", "--c", "30", capture_output=True, text=True, timeout=30)
    assert "Selected GPU" in r.stdout + r.stderr and "NVIDIA" in r.stdout + r.stderr


def test_steam_runtime_is_writable(session):
    slr = f"{session.inside_home}/.local/share/Steam/steamapps/common/SteamLinuxRuntime_sniper"
    if session.run("test", "-e", f"{slr}/VERSIONS.txt", check=False).returncode:
        pytest.skip("no SteamLinuxRuntime_sniper on this host")
    session.run("sh", "-c", f'touch "{slr}/.nc-write-test" && rm "{slr}/.nc-write-test"')


def test_abstract_sockets_work_inside_and_stay_inside(session):
    """The game's layer hands frames to Nightcap over an abstract socket."""
    server = session.popen(
        "python3", "-c",
        "import socket; s = socket.socket(socket.AF_UNIX); s.bind('\\0nc-e2e-test'); s.listen();"
        "print('ready', flush=True); c, _ = s.accept(); c.sendall(b'hello')",
        stdout=subprocess.PIPE, text=True,
    )  # fmt: skip
    assert server.stdout.readline().strip() == "ready"
    host = socket.socket(socket.AF_UNIX)
    with pytest.raises(ConnectionRefusedError):
        host.connect("\0nc-e2e-test")
    got = out(
        session, "python3", "-c",
        "import socket; s = socket.socket(socket.AF_UNIX); s.connect('\\0nc-e2e-test'); print(s.recv(5).decode())",
    )  # fmt: skip
    assert got == "hello"
    server.wait(timeout=10)


def tones(path: Path) -> list[int]:
    with wave.open(str(path)) as w:
        rate, ch = w.getframerate(), w.getnchannels()
        x = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(float)
    x = x.reshape(-1, ch).mean(axis=1)[rate // 2 :]
    spec = np.abs(np.fft.rfft(x * np.hanning(len(x))))
    freqs = np.fft.rfftfreq(len(x), 1 / rate)
    level = {f: spec[np.abs(freqs - f) < 3].max() for f in (440, 1000)}
    top = max(level.values())
    return [f for f, v in level.items() if v > top * 0.05]


def test_audio_devices_play_and_capture(session):
    """An app plays into nc-speakers, a feeder into nc-mic; both can be captured."""
    a = f"{session.inside_home}/audio"
    session.run("mkdir", "-p", a)
    for f, ch in ((440, 2), (1000, 1)):
        session.run(
            "ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", f"sine=frequency={f}:sample_rate=48000:duration=10",
            "-ac", str(ch), f"{a}/tone{f}.wav",
        )  # fmt: skip
    script = f"""
    pw-play {a}/tone440.wav & g=$!
    pw-play --channels 1 -P '{{ node.name=mic-feeder node.autoconnect=false }}' {a}/tone1000.wav & m=$!
    for _ in $(seq 40); do pw-link mic-feeder:output_MONO nc-mic:input_MONO 2>/dev/null && break; sleep 0.05; done
    pw-record --target nc-speakers -P '{{ stream.capture.sink=true }}' {a}/mix.wav & r1=$!
    pw-record --target nc-mic --channels 1 {a}/mic.wav & r2=$!
    sleep 2.5; kill -INT $r1 $r2; wait $r1 $r2; kill $g $m
    """
    session.run("bash", "-c", script, timeout=30)
    assert tones(session.home / "audio/mix.wav") == [440]
    assert tones(session.home / "audio/mic.wav") == [1000]


def test_a_second_up_replaces_a_leftover_session():
    """A crashed harness leaves its session running; the next `up` stops it."""
    first = Session("pytestleft").up()
    old = first._init_pid()
    second = Session("pytestleft").up()
    try:
        assert second._init_pid() != old
        assert not Path(f"/proc/{old}").exists()
    finally:
        second.down()
    assert not second.running()


def test_run_tears_down_on_sigterm():
    p = subprocess.Popen([str(E2E / "session"), "run", "pytestterm", "--", "sleep", "60"])
    s = Session("pytestterm")
    for _ in range(200):
        if (s.log / "ready").exists():
            break
        time.sleep(0.05)
    assert s.running()
    time.sleep(0.5)
    p.send_signal(signal.SIGTERM)
    assert p.wait(timeout=15) == 128 + signal.SIGTERM
    assert not s.running()
    assert subprocess.run(["systemctl", "--user", "is-active", "--quiet", s.slice], check=False).returncode != 0


def test_owners_session_is_unchanged(session, before):
    """Runs last in this module: after the module's session stops, the host looks as before."""
    session.down()
    assert not session.running()
    cg = Path(f"/sys/fs/cgroup/user.slice/user-{UID}.slice/user@{UID}.service/nc.slice/nc-e2e.slice/{session.slice}")
    assert not cg.exists()
    assert host_state() == before
