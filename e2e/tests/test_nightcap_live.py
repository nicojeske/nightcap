"""Nightcap's process behaviour in a real session, beyond the footage `e2e/run` judges."""

import shutil
import subprocess
import time

import pytest

from nightcap_e2e import fakeapp, nightcap
from nightcap_e2e import run as R
from nightcap_e2e.session import Session

pytestmark = pytest.mark.session


def processes(s: Session) -> str:
    return s.run("ps", "-eo", "args", capture_output=True, text=True).stdout


def test_killing_the_main_process_leaves_no_worker(tmp_path):
    rec = nightcap.LinuxNightcap(R.CACHE)
    rec.provision()
    exe = fakeapp.build()
    with Session("nckill", layer=rec.layer()) as s:
        game_dir = s.home / R.LINUX_GAME_DIR
        game_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(exe, game_dir / "fakeapp")
        rec.deliver(s)
        rec.start(s, tmp_path / "nightcap.log")
        rec.wait_ready()
        app = f"{s.inside_home}/{R.LINUX_GAME_DIR}/fakeapp"
        game = s.steam_launch(R.APPID, app, "--duration", "30", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        rec.wait_recording(30)
        assert f"{rec.exe} worker " in processes(s)

        # the main process only: its command line is the bare binary
        s.run("pkill", "-KILL", "-f", "-x", rec.exe)

        deadline = time.monotonic() + 5
        while rec.exe in processes(s) and time.monotonic() < deadline:
            time.sleep(0.1)
        assert rec.exe not in processes(s)
        assert game.poll() is None, "the game must go on"
        game.terminate()
        rec.log.close()
