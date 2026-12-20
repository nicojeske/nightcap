"""fakeapp's contract: what it draws and plays decodes, also after a lossy encode.

These run fakeapp's offline subcommands (`frame`, `tone`) and ffmpeg; no session or VM.
The live checks are in test_fakeapp_live.py.
"""

import subprocess

import numpy as np
import pytest

from nightcap_e2e import fakeapp


@pytest.fixture(scope="module")
def exe():
    return fakeapp.build(profile="dev")


def frame(exe, tmp_path, n: int, t: int, size: str = "1920x1080"):
    out = tmp_path / f"f{n}.pgm"
    subprocess.run([exe, "frame", "--frame", str(n), "--time-ms", str(t), "--size", size, "--out", out], check=True)
    return out


def read_pgm(path):
    data = path.read_bytes()
    head, w, h, _, body = data.split(maxsplit=4)
    assert head == b"P5"
    return np.frombuffer(body, np.uint8).reshape(int(h), int(w))


def test_contract_subcommand_prints_the_shared_file(exe):
    out = subprocess.run([exe, "contract"], capture_output=True, text=True, check=True).stdout
    assert out == (fakeapp.CRATE / "contract.json").read_text()


@pytest.mark.parametrize("size", ["2560x1440", "1920x1080", "1280x720", "1024x768"])
def test_frames_decode(exe, tmp_path, size):
    for n, t in [(0, 0), (7, 29), (123456, 3_723_456), (2**32 - 1, 2**24 + 5)]:
        code = fakeapp.decode_frame(read_pgm(frame(exe, tmp_path, n, t, size)))
        assert code == fakeapp.FrameCode(n, t % 2**24, flash=(t % 1000) < 250)


def test_non_frames_dont_decode():
    assert fakeapp.decode_frame(np.zeros((720, 1280), np.uint8)) is None
    noise = np.random.default_rng(1).integers(0, 256, (720, 1280), dtype=np.uint8)
    assert fakeapp.decode_frame(noise) is None


def test_frames_survive_scaling_and_a_lossy_encode(exe, tmp_path):
    """A 30 fps clip of frames 0..59, scaled to 1280x720 and encoded at 2 Mbit/s with x264."""
    for n in range(60):
        frame(exe, tmp_path, n, n * 1000 // 30, "2560x1440")
    clip = tmp_path / "clip.mp4"
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", "-framerate", "30", "-i", tmp_path / "f%d.pgm", "-vf", "scale=1280:720",
         "-c:v", "libx264", "-b:v", "2M", "-pix_fmt", "yuv420p", clip],
        check=True,
    )  # fmt: skip
    codes = fakeapp.decode_video(clip)
    assert [c.frame for c in codes if c] == list(range(60))
    run = fakeapp.frame_run([codes[0], codes[1], codes[1], codes[4], None])
    assert (run.repeated, run.skipped, run.undecodable) == (1, 2, 1)


@pytest.mark.parametrize("role", ["game", "voice", "other", "mic"])
def test_tones_decode_after_aac(exe, tmp_path, role):
    wav, m4a = tmp_path / f"{role}.wav", tmp_path / f"{role}.m4a"
    subprocess.run([exe, "tone", "--role", role, "--seconds", "6", "--out", wav], check=True)
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", wav, "-c:a", "aac", "-b:a", "128k", m4a], check=True)
    found = fakeapp.tones(fakeapp.read_audio(m4a), 48000)
    assert set(found) == {role}
    t = found[role]
    assert t.level == pytest.approx(fakeapp.contract()["audio"]["amplitude"], rel=0.1)
    assert t.bad_intervals == 0 and len(t.onsets_ms) >= 4
    # AAC adds encoder delay at the start; the pattern is otherwise where the contract puts it.
    assert t.phase_ms is not None and min(t.phase_ms, 1000 - t.phase_ms) < 30


def test_a_mix_holds_every_tone_and_a_gap_shows(exe, tmp_path):
    xs = []
    for role in ("game", "voice", "other", "mic"):
        wav = tmp_path / f"{role}.wav"
        subprocess.run([exe, "tone", "--role", role, "--seconds", "5", "--out", wav], check=True)
        xs.append(fakeapp.read_wav(wav)[0])
    mix = np.sum(xs, axis=0)
    found = fakeapp.tones(mix, 48000)
    assert set(found) == {"game", "voice", "other", "mic"}
    assert all(t.bad_intervals == 0 and min(t.phase_ms, 1000 - t.phase_ms) < 1.5 for t in found.values())
    gappy = np.concatenate([mix[: 48000 * 2], mix[48000 * 2 + 4800 :]])  # 100 ms lost at 2 s
    assert fakeapp.tones(gappy, 48000)["voice"].bad_intervals == 1
