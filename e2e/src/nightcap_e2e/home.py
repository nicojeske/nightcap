"""The private HOME a session starts from: the fake Steam, the Vulkan layer and
Steam's runtime.

The HOME is rebuilt from scratch on every `up`, so nothing from an earlier run
leaks into the next. Feature checks that need more of Steam's files (userdata,
achievement stats, the timeline) add them here.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

E2E_DIR = Path(__file__).resolve().parents[2]
SLR_NAME = "SteamLinuxRuntime_sniper"
STEAM = ".local/share/Steam"
LAYER_LIB = ".local/lib/nightcap-layer"
LAYER_MANIFESTS = ".local/share/vulkan/implicit_layer.d"


@dataclass(frozen=True)
class FakeGame:
    appid: int
    name: str
    installdir: str


FAKE_GAME = FakeGame(4000001, "Nightcap Fake Game", "NightcapFakeGame")
FAKE_GAME32 = FakeGame(4000002, "Nightcap Fake Game 32", "NightcapFakeGame32")
# The Games of the checks that run their own after the run's Recording (features/game_window.py)
SCENARIO_GAME = FakeGame(4000003, "Nightcap Window Game", "NightcapWindowGame")
SECOND_GAME = FakeGame(4000004, "Nightcap Second Game", "NightcapSecondGame")
# The Game the supervision checks break Nightcap under, so their Recordings are apart from the others'
CRASH_GAME = FakeGame(4000005, "Nightcap Crash Game", "NightcapCrashGame")
# The Game of the short Recording that has the mic cleaning on (features/mic_cleaning.py)
MIC_GAME = FakeGame(4000006, "Nightcap Mic Game", "NightcapMicGame")
SKIPPED_GAME = FakeGame(4000031, "Nightcap Skipped Game", "NightcapSkippedGame")
SKIPPABLE_GAME = FakeGame(4000032, "Nightcap Skippable Game", "NightcapSkippableGame")
FAKE_GAMES = [FAKE_GAME, FAKE_GAME32, SCENARIO_GAME, SECOND_GAME, CRASH_GAME, MIC_GAME]


# A disk of its own that is nearly full: just over Nightcap's floor of 10 GB free (features/buffer.py).
# Only what is written to it takes memory.
SMALL_DISK = ("smalldisk", 10_000_000_000 + 30_000_000)


def cargo_target() -> Path:
    """Where this checkout's cargo builds write: CARGO_TARGET_DIR if set (relative to the repo, where the
    builds run), else <repo>/target."""
    return E2E_DIR.parent / (os.environ.get("CARGO_TARGET_DIR") or "target")


def reaper(cache: Path) -> Path:
    """The stub reaper, compiled once per source version into the cache."""
    src = E2E_DIR / "fakesteam/reaper.c"
    tag = hashlib.sha256(src.read_bytes()).hexdigest()[:12]
    out = cache / "bin" / f"reaper-{tag}"
    if not out.exists():
        out.parent.mkdir(parents=True, exist_ok=True)
        tmp = out.with_suffix(".tmp")
        subprocess.run(["cc", "-O2", "-Wall", "-o", str(tmp), str(src)], check=True)
        tmp.rename(out)
    return out


def steam_runtime(source: Path, cache: Path) -> Path | None:
    """A writable copy of SteamLinuxRuntime_sniper in the cache.

    pressure-vessel writes into the runtime (`.ref` lock files), so the
    owner's copy can't be bound read-only. The copy is refreshed whenever the
    source's VERSIONS.txt differs. Returns None when neither exists.
    """
    dest = cache / SLR_NAME
    src_versions = source / "VERSIONS.txt"
    if not src_versions.exists():
        if (dest / "VERSIONS.txt").exists():
            return dest
        print(f"warning: no {SLR_NAME} at {source}: games can't run through it", file=sys.stderr)
        return None
    if (dest / "VERSIONS.txt").exists() and (dest / "VERSIONS.txt").read_bytes() == src_versions.read_bytes():
        return dest
    print(f"refreshing {dest} from {source}", file=sys.stderr)
    new, old = dest.with_name(SLR_NAME + ".new"), dest.with_name(SLR_NAME + ".old")
    for d in (new, old):
        shutil.rmtree(d, ignore_errors=True)
    # var/ holds pressure-vessel's temporary containers: not part of the runtime
    shutil.copytree(source, new, symlinks=True, ignore=lambda d, _: ["var"] if Path(d) == source else [])
    if dest.exists():
        dest.rename(old)
    new.rename(dest)
    shutil.rmtree(old, ignore_errors=True)
    return dest


def acf(game: FakeGame) -> str:
    return (
        '"AppState"\n{\n'
        f'\t"appid"\t\t"{game.appid}"\n'
        f'\t"name"\t\t"{game.name}"\n'
        '\t"StateFlags"\t\t"4"\n'
        f'\t"installdir"\t\t"{game.installdir}"\n'
        "}\n"
    )


# The one account of the fake Steam. Every check that writes its localconfig.vdf goes through `localconfig`,
# so one's write keeps what another needs: Nightcap reads the newest.
ACCOUNT = "1000"
MARKER_KEY = "KEY_PAD_MINUS"


def localconfig(record_mode: str) -> str:
    """The account's localconfig.vdf, as far as Nightcap reads it. `record_mode` is Steam's
    BackgroundRecordMode: "0" off, "1" record in the background, "2" record manually."""
    return (
        '"UserLocalConfigStore"\n{\n'
        '\t"GameRecording"\n\t{\n'
        f'\t\t"BackgroundRecordMode"\t\t"{record_mode}"\n'
        f'\t\t"MarkerKey"\t\t"{MARKER_KEY}"\n'
        "\t}\n}\n"
    )


def libraryfolders(steam: str, games: list[FakeGame]) -> str:
    """`steam` is the library path as Steam writes it (on Windows with doubled backslashes)."""
    apps = "".join(f'\t\t\t"{g.appid}"\t\t"0"\n' for g in games)
    return f'"libraryfolders"\n{{\n\t"0"\n\t{{\n\t\t"path"\t\t"{steam}"\n\t\t"apps"\n\t\t{{\n{apps}\t\t}}\n\t}}\n}}\n'


def install_layer(home: Path, inside: str, layer: Path) -> list[str]:
    """Install a Vulkan layer into the HOME as an implicit layer.

    `layer` is a directory holding the layer's manifests (`*.json`) next to its
    libraries, with each manifest's `library_path` relative to the manifest.
    The directory is copied to ~/.local/lib/nightcap-layer and the manifests go
    to ~/.local/share/vulkan/implicit_layer.d with absolute paths, because
    pressure-vessel copies manifests away from their libraries. Returns the
    layer names.
    """
    lib = home / LAYER_LIB
    shutil.copytree(layer, lib, symlinks=True)
    manifests = home / LAYER_MANIFESTS
    manifests.mkdir(parents=True, exist_ok=True)
    names = []
    for m in sorted(lib.rglob("*.json")):
        doc = json.loads(m.read_text())
        if "layer" not in doc:
            continue
        rel = Path(doc["layer"]["library_path"])
        if not rel.is_absolute():
            target = (m.parent / rel).resolve()
            doc["layer"]["library_path"] = f"{inside}/{target.relative_to(home)}"
        (manifests / m.name).write_text(json.dumps(doc, indent=2) + "\n")
        names.append(doc["layer"]["name"])
    if not names:
        raise ValueError(f"no layer manifest (*.json with a 'layer' key) in {layer}")
    return names


def lay_out(
    home: Path,
    inside: str,
    *,
    cache: Path,
    slr_source: Path,
    games: list[FakeGame],
    layer: Path | None,
) -> list[tuple[str, str]]:
    """Fill a fresh HOME. `inside` is the HOME's path inside the sandbox.

    Returns the writable binds the session needs on top (the runtime copy).
    """
    if home.exists():
        shutil.rmtree(home)
    steam = home / STEAM
    (steam / "ubuntu12_32").mkdir(parents=True)
    shutil.copy2(reaper(cache), steam / "ubuntu12_32/reaper")
    apps = steam / "steamapps"
    (apps / "common").mkdir(parents=True)
    for g in games:
        (apps / f"appmanifest_{g.appid}.acf").write_text(acf(g))
        (apps / "common" / g.installdir).mkdir()
    (apps / "libraryfolders.vdf").write_text(libraryfolders(f"{inside}/{STEAM}", games))
    # Steam's own symlinks, which Steam discovery code looks for
    (home / ".steam").mkdir()
    for link in ("root", "steam"):
        (home / ".steam" / link).symlink_to(f"{inside}/{STEAM}")

    if layer is not None:
        install_layer(home, inside, layer)

    binds = []
    slr = steam_runtime(slr_source, cache)
    if slr is not None:
        (apps / "common" / SLR_NAME).mkdir()
        binds.append((str(slr), f"{inside}/{STEAM}/steamapps/common/{SLR_NAME}"))
    return binds
