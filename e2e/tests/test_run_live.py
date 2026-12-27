"""e2e/run itself, on Linux: Nightcap and the stand-in pass, and a stand-in broken on purpose fails the right checks.
The same on Windows: `e2e/run windows [--break ...]` by hand (each run resumes the VM, ~4 min)."""

import json

import pytest

from nightcap_e2e import run as R

pytestmark = pytest.mark.session


def last_report() -> dict:
    newest = max(d for d in R.RUNS.iterdir() if R.RUN_NAME.fullmatch(d.name))
    return json.loads((newest / "report.json").read_text())


def failing(report: dict) -> set[str]:
    return {c["name"] for c in report["platforms"]["linux"]["checks"] if c["status"] == "fail"}


@pytest.mark.parametrize("recorder", ["nightcap", "standin"])
def test_the_recorder_passes(recorder):
    assert R.main(["linux", "--duration", "20", "--wait", "--recorder", recorder]) == 0, failing(last_report())


@pytest.mark.parametrize(
    ("brk", "want"),
    [("drop-track:voice", {"audio.tracks", "audio.mix"}), ("drop-frames", {"video.gaps"})],
)
def test_a_broken_stand_in_fails_the_right_checks(brk, want):
    assert R.main(["linux", "--duration", "20", "--wait", "--break", brk]) == 1
    assert failing(last_report()) == want
