"""fakeapp running for real: a fake Steam launch in the isolated session, captured with the
stand-in recorder (obs-vkcapture layer + vkrecv to NVENC) and per-app PipeWire capture, then
decoded. The Windows side runs by hand (see e2e/fakeapp/README.md) until e2e/run has a WGC
stand-in.
"""

import shutil
import subprocess
import time

import pytest

from nightcap_e2e import fakeapp
from nightcap_e2e.session import ROOT, Session

pytestmark = pytest.mark.session

STANDIN = ROOT / "cache" / "standin"
APPID = 4000001
GAME_DIR = ".local/share/Steam/steamapps/common/NightcapFakeGame"

# Inside the session: capture each fake app's stream into a node of our own (found by the
# client's application.process.binary), the mic, and the speakers' monitor as the Mix.
CAPTURE = r"""
set -euo pipefail
out=$1 secs=$2; shift 2
node_of() {
  pw-dump | python3 -c '
import json, sys
objs = json.load(sys.stdin)
binary = {o["id"]: o["info"]["props"].get("application.process.binary") for o in objs if o["type"].endswith("Client")}
for o in objs:
    p = o.get("info", {}).get("props", {})
    if p.get("media.class") == "Stream/Output/Audio" and binary.get(p.get("client.id")) == sys.argv[1]:
        print(p["node.name"]); break' "$1"
}
pids=()
for app in "$@"; do
  id=""; for _ in $(seq 200); do id=$(node_of "$app"); [ -n "$id" ] && break; sleep 0.1; done
  [ -n "$id" ] || { echo "no stream for $app" >&2; exit 1; }
  pw-record -P "{ node.name=cap-$app node.autoconnect=false stream.dont-remix=true }" \
    --channels 2 --rate 48000 --format s16 "$out/$app.wav" & pids+=($!)
  # Linking before the capture node has its ports succeeds but links nothing: retry until linked.
  linked=""
  for _ in $(seq 100); do
    pw-link "$id" "cap-$app" 2>/dev/null || true
    links=$(pw-link -l); grep -q "cap-$app:input_FR" <<<"$links" && { linked=1; break; }
    sleep 0.05
  done
  [ -n "$linked" ] || { echo "could not link $id to cap-$app" >&2; exit 1; }
done
pw-play --channels 2 -P '{ node.name=mic-feeder node.autoconnect=false }' "$out/mic-tone.wav" & feeder=$!
for _ in $(seq 40); do
  pw-link mic-feeder:output_FL nc-mic:input_MONO 2>/dev/null && break
  sleep 0.05
done
pw-record --target nc-mic --channels 1 "$out/mic.wav" & pids+=($!)
pw-record --target nc-speakers -P '{ stream.capture.sink=true }' "$out/mix.wav" & pids+=($!)
sleep "$secs"
kill -INT "${pids[@]}"; wait "${pids[@]}" || true
kill $feeder || true
"""


@pytest.fixture(scope="module")
def exe():
    return fakeapp.build()


def test_fake_steam_launch_is_captured_and_decodes(exe, tmp_path):
    if not (STANDIN / "vkrecv").exists():
        pytest.skip(f"stand-in recorder missing from {STANDIN}")
    with Session("fakeapp", layer=STANDIN / "layer") as s:
        game_dir = s.home / GAME_DIR
        game_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(exe, game_dir / "fakeapp")
        app = f"{s.inside_home}/{GAME_DIR}/fakeapp"
        ev, ev_in = s.home / "evidence", f"{s.inside_home}/evidence"
        ev.mkdir()
        subprocess.run([exe, "tone", "--role", "mic", "--seconds", "20", "--out", ev / "mic-tone.wav"], check=True)

        with open(ev / "vkrecv.log", "w") as log:
            rec = s.popen(str(STANDIN / "vkrecv"), f"{ev_in}/game.h264", "6", "60", "h264_nvenc", stderr=log)
        time.sleep(0.3)
        common = ["--duration", "15"]
        with open(ev / "game.log", "w") as log:
            game = s.steam_launch(
                APPID, app, *common, "--size", "1920x1080", "--fps", "60", "--frame-log", f"{ev_in}/frames.csv",
                runtime=True, stderr=log,
            )  # fmt: skip
        others = []
        for role in ("voice", "other"):
            with open(ev / f"{role}.log", "w") as log:
                others.append(s.popen(app, "--role", role, *common, stderr=log))
        s.run("bash", "-c", CAPTURE, "capture", ev_in, "6", "fakegame", "Discord", "fakemusic", timeout=60)
        assert rec.wait(timeout=60) == 0, (ev / "vkrecv.log").read_text()
        assert game.wait(timeout=60) == 0, (ev / "game.log").read_text()
        for p in others:
            assert p.wait(timeout=30) == 0
        shutil.copytree(ev, tmp_path / "evidence")
    ev = tmp_path / "evidence"
    print(f"evidence: {ev}")

    # Video: every captured frame decodes and the game frames only move forward.
    codes = fakeapp.decode_video(ev / "game.h264")
    run = fakeapp.frame_run(codes)
    print(run)
    assert len(codes) >= 300 and run.undecodable == 0 and run.backwards == 0
    # Game at 60 fps, capture at 60 fps: nearly every game frame shows once.
    assert run.last - run.first + 1 == pytest.approx(len(codes), rel=0.05)
    # The frame log has every frame the game presented.
    rows = (ev / "frames.csv").read_text().splitlines()
    assert rows[0] == "frame,t_us,work_us" and len(rows) - 1 > run.last

    # Audio: each app's capture holds its own tone and nothing else; the Mix holds all three.
    want = {"fakegame": "game", "Discord": "voice", "fakemusic": "other", "mic": "mic"}
    for name, role in want.items():
        found = fakeapp.tones(*fakeapp.read_wav(ev / f"{name}.wav"))
        assert set(found) == {role}, name
        assert found[role].bad_intervals == 0 and len(found[role].onsets_ms) >= 4, name
        assert found[role].level == pytest.approx(0.25, rel=0.1), name
    mix = fakeapp.tones(*fakeapp.read_wav(ev / "mix.wav"))
    assert set(mix) == {"game", "voice", "other"}
