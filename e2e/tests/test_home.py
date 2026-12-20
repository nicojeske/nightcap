"""The HOME template, without starting a session."""

import json
from pathlib import Path

from nightcap_e2e.home import FAKE_GAME, LAYER_MANIFESTS, lay_out


def test_layout_with_layer(tmp_path):
    layer = tmp_path / "layer"
    (layer / "64").mkdir(parents=True)
    (layer / "64/libVkLayer_x.so").write_bytes(b"")
    manifest = {
        "file_format_version": "1.1.2",
        "layer": {"name": "VK_LAYER_X_64", "library_path": "64/libVkLayer_x.so"},
    }
    (layer / "x_64.json").write_text(json.dumps(manifest))
    (layer / "notes.json").write_text("{}")  # not a manifest: ignored
    home = tmp_path / "home"
    home.mkdir()
    (home / "stale").write_text("from an earlier run")

    binds = lay_out(
        home, "/home/u", cache=tmp_path / "cache", slr_source=tmp_path / "none", games=[FAKE_GAME], layer=layer
    )

    assert not (home / "stale").exists()
    assert binds == []  # no runtime on this fake host
    written = json.loads((home / LAYER_MANIFESTS / "x_64.json").read_text())
    assert written["layer"]["library_path"] == "/home/u/.local/lib/nightcap-layer/64/libVkLayer_x.so"
    assert sorted(p.name for p in (home / LAYER_MANIFESTS).iterdir()) == ["x_64.json"]
    steam = home / ".local/share/Steam"
    assert (steam / f"steamapps/common/{FAKE_GAME.installdir}").is_dir()
    assert '"path"\t\t"/home/u/.local/share/Steam"' in (steam / "steamapps/libraryfolders.vdf").read_text()
    assert Path(home / ".steam/steam").readlink() == Path("/home/u/.local/share/Steam")
    assert (steam / "ubuntu12_32/reaper").stat().st_mode & 0o111


def test_runtime_copy_refreshes_on_version_change(tmp_path):
    from nightcap_e2e.home import steam_runtime

    src = tmp_path / "SteamLinuxRuntime_sniper"
    (src / "var").mkdir(parents=True)
    (src / "var/tmp-container").write_text("x")
    (src / "VERSIONS.txt").write_text("v1")
    (src / "run").write_text("old")
    cache = tmp_path / "cache"
    dest = steam_runtime(src, cache)
    assert (dest / "run").read_text() == "old" and not (dest / "var").exists()
    (src / "run").write_text("new")
    assert (steam_runtime(src, cache) / "run").read_text() == "old"  # same VERSIONS.txt: kept
    (src / "VERSIONS.txt").write_text("v2")
    assert (steam_runtime(src, cache) / "run").read_text() == "new"
