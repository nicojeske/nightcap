"""Where a run's builds are: cargo writes to CARGO_TARGET_DIR if it is set, and the harness must take what
it tests from there, not from whatever an earlier build left in <repo>/target."""

import hashlib
import shutil
import subprocess
import tarfile
from pathlib import Path

import pytest

from nightcap_e2e import fakeapp, standin

REPO = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize(("env", "want"), [(None, REPO / "target"), ("/elsewhere/t", Path("/elsewhere/t")),
                                           ("out", REPO / "out")])  # fmt: skip
def test_binaries_come_from_where_cargo_writes_them(monkeypatch, env, want):
    monkeypatch.setattr(subprocess, "run", lambda *a, **kw: None)
    if env is None:
        monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    else:
        monkeypatch.setenv("CARGO_TARGET_DIR", env)
    assert fakeapp.build() == want / "release/fakeapp"
    assert standin.windows_exe() == want / fakeapp.WINDOWS / "release/nightcap-standin.exe"


@pytest.mark.parametrize("relocated", ["env", "symlink"])
def test_a_new_ffmpeg_pin_clears_the_old_bindings_wherever_the_build_output_is(tmp_path, relocated):
    repo, output = tmp_path / "repo", tmp_path / "output"
    (repo / "scripts").mkdir(parents=True)
    shutil.copy2(REPO / "scripts/fetch-ffmpeg", repo / "scripts/fetch-ffmpeg")
    stale = output / "release/.fingerprint/ffmpeg-sys-next-0123"
    stale.mkdir(parents=True)
    env = {"PATH": "/usr/bin:/bin", "NC_FFMPEG_PINS": str(tmp_path / "pins")}
    if relocated == "env":
        env["CARGO_TARGET_DIR"] = str(output)
    else:
        (repo / "target").symlink_to(output)
    (tmp_path / "ffmpeg/include").mkdir(parents=True)
    with tarfile.open(tmp_path / "ffmpeg.tar.xz", "w:xz") as tar:
        tar.add(tmp_path / "ffmpeg", arcname="ffmpeg")
    sha = hashlib.sha256((tmp_path / "ffmpeg.tar.xz").read_bytes()).hexdigest()
    (tmp_path / "pins").write_text(f"base file://{tmp_path}\nlinux64 {sha} ffmpeg.tar.xz\n")
    subprocess.run([repo / "scripts/fetch-ffmpeg"], env=env, check=True)
    assert (repo / ".ffmpeg/linux64/include").is_dir()
    assert not stale.exists()
