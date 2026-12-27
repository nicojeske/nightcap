"""scripts/release-tool: what .github/workflows/release.yml and feeds.yml decide with."""

from __future__ import annotations

import importlib.util
from importlib.machinery import SourceFileLoader
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "release-tool"


def load():
    loader = SourceFileLoader("release_tool", str(SCRIPT))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader("release_tool", loader))
    loader.exec_module(module)
    return module


tool = load()


def feed(version: str) -> dict:
    return {"version": version, "platforms": {"linux-x86_64": {"url": f"u/{version}", "signature": "s"}}}


@pytest.mark.parametrize(
    "current, release, expected",
    [
        (None, "0.0.1-beta.1", "0.0.1-beta.1"),
        ("0.0.1-beta.2", "0.0.1-beta.10", "0.0.1-beta.10"),
        ("1.0.0-beta.3", "1.0.0", "1.0.0"),  # a release is newer than its betas
        ("1.1.0-beta.1", "1.0.1", "1.1.0-beta.1"),  # a stable patch doesn't take a newer beta away
        ("1.1.0-beta.1", "1.1.0-beta.1", "1.1.0-beta.1"),
        ("0.9.9", "0.10.0-beta.1", "0.10.0-beta.1"),
    ],
)
def test_the_beta_feed_offers_the_newer_of_what_it_has_and_the_new_release(current, release, expected):
    chosen = tool.beta_feed(current and feed(current), feed(release))
    assert chosen == feed(expected)


def test_a_version_outside_the_tag_forms_is_refused():
    with pytest.raises(ValueError, match="1.0.0-rc.1"):
        tool.beta_feed(None, feed("1.0.0-rc.1"))


CARGO = '[package]\nname = "nightcap"\nversion = "0.3.0-beta.2"\n\n[dependencies]\nclap = { version = "4" }\n'


def test_the_tag_must_name_the_apps_version():
    assert tool.check_tag("v0.3.0-beta.2", CARGO) == "0.3.0-beta.2"
    with pytest.raises(ValueError, match="0.3.0-beta.2"):
        tool.check_tag("v0.3.0", CARGO)


@pytest.mark.parametrize("tag", ["0.3.0", "v0.3", "v0.3.0-rc.1", "feeds"])
def test_only_release_and_beta_tags_are_releases(tag):
    with pytest.raises(ValueError, match="vX.Y.Z"):
        tool.check_tag(tag, CARGO)


def test_setting_the_version_touches_only_the_package_version():
    assert tool.set_version(CARGO, "0.3.0") == CARGO.replace('version = "0.3.0-beta.2"', 'version = "0.3.0"')
    with pytest.raises(ValueError):
        tool.set_version(CARGO, "v0.3.0")
