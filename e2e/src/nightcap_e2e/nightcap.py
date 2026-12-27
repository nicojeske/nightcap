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


@dataclass
class LinuxNightcap:
    cache: Path
    name: str = "nightcap"
    unit: str = ""
    # For now it writes only the Mix (the default output's monitor); the four Tracks are silence
    tracks: frozenset[str] = frozenset({"mix"})

    def provision(self) -> None:
        """A release build, bundled the way it is installed: the binary with FFmpeg's libraries in lib/
        next to it (its rpath), and the layer's manifest beside its library."""
        subprocess.run([REPO / "scripts/fetch-ffmpeg"], check=True)
        for step in (["install", "--frozen-lockfile"], ["build"]):  # the window, embedded into the binary
            subprocess.run(["pnpm", "-C", REPO / "ui", *step], check=True)
        build = ["cargo", "build", "-q", "--release", "-p", "nightcap", "-p", "nightcap-layer"]
        subprocess.run(build, cwd=REPO, check=True)
        release = REPO / "target/release"
        out = self.cache / "nightcap"
        shutil.rmtree(out, ignore_errors=True)
        self.bundle, self.layer_dir = out / "app", out / "layer"
        lib = self.bundle / "lib"
        lib.mkdir(parents=True)
        shutil.copy2(release / "nightcap", self.bundle / "nightcap")
        for so in sorted((REPO / ".ffmpeg/linux64/lib").glob("*.so*")):
            shutil.copy2(so, lib / so.name, follow_symlinks=False)
        (self.layer_dir / "64").mkdir(parents=True)
        shutil.copy2(REPO / "crates/layer/manifest.json", self.layer_dir / "nightcap_64.json")
        shutil.copy2(release / "libnightcap_layer.so", self.layer_dir / "64/libnightcap_layer.so")

    def layer(self) -> Path:
        return self.layer_dir

    def deliver(self, s) -> None:
        shutil.copytree(self.bundle, s.home / INSTALL, symlinks=True)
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
