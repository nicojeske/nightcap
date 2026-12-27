"""Nightcap as `e2e/run`'s recorder on Linux: built from this repo, installed into the session HOME as an
installer would, set up only through settings a user has (env vars), and watched through `nightcap status`."""

from __future__ import annotations

import json
import shutil
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
INSTALL = ".local/opt/nightcap"
# Where Nightcap installs its layer (the session sets no XDG_DATA_HOME)
LAYER = ".local/share/nightcap/layer"
MANIFESTS = ".local/share/vulkan/implicit_layer.d"
# The layer that says it speaks an older protocol, next to Nightcap for the scenario that installs it
OLD_LAYER = ".local/opt/nightcap-old-layer.so"
LIBRARY = "libnightcap_layer.so"
I686 = "i686-unknown-linux-gnu"


@dataclass
class LinuxNightcap:
    cache: Path
    name: str = "nightcap"
    unit: str = ""
    tracks: frozenset[str] = frozenset({"mix", "game", "mic", "voice", "other"})

    def provision(self) -> None:
        """A release build, bundled the way it is installed: the binary with FFmpeg's libraries in lib/
        next to it (its rpath), and both layers in layer/64 and layer/32, which it installs itself.
        Also a test build of the 64-bit layer that speaks an older protocol."""
        subprocess.run([REPO / "scripts/fetch-ffmpeg"], check=True)
        for step in (["install", "--frozen-lockfile"], ["build"]):  # the window, embedded into the binary
            subprocess.run(["pnpm", "-C", REPO / "ui", *step], check=True)
        build = ["cargo", "build", "-q", "--release", "-p"]
        subprocess.run([*build, "nightcap", "-p", "nightcap-layer"], cwd=REPO, check=True)
        subprocess.run([*build, "nightcap-layer", "--target", I686], cwd=REPO, check=True)
        old = ["nightcap-layer", "--features", "test-old-protocol", "--target-dir", "target/test-old-layer"]
        subprocess.run([*build, *old], cwd=REPO, check=True)
        release = REPO / "target/release"
        out = self.cache / "nightcap"
        shutil.rmtree(out, ignore_errors=True)
        self.bundle, self.old_layer = out / "app", out / "old-layer.so"
        lib = self.bundle / "lib"
        lib.mkdir(parents=True)
        shutil.copy2(release / "nightcap", self.bundle / "nightcap")
        for so in sorted((REPO / ".ffmpeg/linux64/lib").glob("*.so*")):
            shutil.copy2(so, lib / so.name, follow_symlinks=False)
        for bits, built in (("64", release), ("32", REPO / "target" / I686 / "release")):
            (self.bundle / "layer" / bits).mkdir(parents=True)
            shutil.copy2(built / LIBRARY, self.bundle / "layer" / bits / LIBRARY)
        shutil.copy2(REPO / "target/test-old-layer/release" / LIBRARY, self.old_layer)

    def layer(self) -> None:
        """None: Nightcap installs its own."""

    def deliver(self, s) -> None:
        shutil.copytree(self.bundle, s.home / INSTALL, symlinks=True)
        shutil.copy2(self.old_layer, s.home / OLD_LAYER)
        self.exe = f"{s.inside_home}/{INSTALL}/nightcap"

    def start(self, s, log: Path) -> None:
        self.s = s
        self.unit = f"nc-rec-{s.name}.scope"
        env = {
            "NIGHTCAP_ROOT": f"{s.inside_home}/Videos/nightcap",
            "NIGHTCAP_STEAM_ROOT": f"{s.inside_home}/.local/share/Steam",
        }
        self.log = open(log, "wb")  # noqa: SIM115 - closed in stop()
        self.proc = s.popen(self.exe, env=env, unit=self.unit, stdout=self.log, stderr=subprocess.STDOUT)

    def status(self) -> dict:
        """What `nightcap status --json` says; {} while it doesn't answer."""
        r = self.s.run(self.exe, "status", "--json", check=False, capture_output=True, text=True)
        try:
            return json.loads(r.stdout) if r.returncode == 0 else {}
        except ValueError:
            return {}

    def _wait(self, what: str, done, timeout: float) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            st = self.status()
            if st and done(st):
                return
            if self.proc.poll() is not None:
                raise RuntimeError(f"Nightcap exited ({self.proc.returncode}); see its log")
            time.sleep(0.2)
        raise TimeoutError(f"Nightcap didn't {what} in {timeout:.0f} s (status {self.status()})")

    def wait_ready(self, timeout: float = 30) -> None:
        self._wait("answer", lambda st: st["recording"] is None, timeout)

    def wait_recording(self, timeout: float = 30) -> None:
        self._wait("start recording", lambda st: st["recording"] is not None, timeout)

    def wait_finished(self, count: int, timeout: float = 120) -> None:
        def done(st: dict) -> bool:
            root = self.root()
            recordings = list(root.glob("video/bg_*")) if root else []
            return st["recording"] is None and len(recordings) >= count

        self._wait(f"finish {count} Recording(s)", done, timeout)

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.s.run(self.exe, "quit", check=False, capture_output=True)
            try:
                self.proc.wait(60)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        # The window's WebKit processes outlive Nightcap by a few seconds and keep its scope: the next
        # start() takes the same unit name, so wait for it to go.
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            active = ["systemctl", "--user", "is-active", "--quiet", self.unit]
            if subprocess.run(active, check=False).returncode != 0:
                break
            time.sleep(0.2)
        self.log.close()

    def pointer(self) -> str | None:
        ptr = self.s.home / ".config/nightcap/root"
        return ptr.read_text().strip() if ptr.exists() else None

    def root(self) -> Path | None:
        """The root the pointer file names, as a host path (None without a pointer file)."""
        inside = self.pointer()
        return None if inside is None else self.s.home / Path(inside).relative_to(self.s.inside_home)

    def evidence(self, dest: Path) -> None:
        """Nightcap's log is the run's logs/recorder.log already."""
