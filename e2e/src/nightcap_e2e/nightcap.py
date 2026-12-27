"""Nightcap as `e2e/run`'s recorder: built from this repo, installed into the session HOME (Linux) or the VM
(Windows) as an installer would, set up only through settings a user has, and watched through
`nightcap status`."""

from __future__ import annotations

import json
import os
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


# --- Windows ----------------------------------------------------------------------------------

WINDOWS_TARGET = "x86_64-pc-windows-gnu"
GUEST_LOCAL = r"C:\Users\tester\AppData\Local"
GUEST_ROAMING = r"C:\Users\tester\AppData\Roaming"


@dataclass
class WindowsNightcap:
    """Nightcap in the VM: the cross-built binary with FFmpeg's DLLs beside it, under
    %LOCALAPPDATA%\\Programs, run on the desktop as the user (not elevated). It is built with libx264
    (the VM has no GPU) and set up with nothing: its default root and the registry's Steam."""

    cache: Path
    name: str = "nightcap"
    # For now it writes only the Mix (the default output's loopback); the four Tracks are silence
    tracks: frozenset[str] = frozenset({"mix"})
    fps: int = 60

    def provision(self) -> None:
        subprocess.run([REPO / "scripts/fetch-ffmpeg", REPO / ".ffmpeg", "win64"], check=True)
        ffmpeg = REPO / ".ffmpeg/win64"
        build = ["cargo", "build", "-q", "--release", "-p", "nightcap", "--target", WINDOWS_TARGET,
                 "--features", "nightcap/e2e-cpu-encoder"]  # fmt: skip
        subprocess.run(build, cwd=REPO, check=True, env=os.environ | {"FFMPEG_DIR": str(ffmpeg)})
        out = self.cache / "nightcap-windows"
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir(parents=True)
        self.files = [out / "nightcap.exe"]
        shutil.copy2(REPO / "target" / WINDOWS_TARGET / "release/nightcap.exe", self.files[0])
        for dll in sorted((ffmpeg / "bin").glob("*.dll")):
            self.files.append(out / dll.name)
            shutil.copy2(dll, self.files[-1])

    def deliver(self, vm, fast: bool = False) -> None:
        """Copies the bare binary both ways, until there is an installer to run."""
        from .vm import GUEST_DIR

        self.dir = f"{GUEST_LOCAL}\\Programs\\Nightcap"
        self.exe = f"{self.dir}\\nightcap.exe"
        inbox = f"{GUEST_DIR}\\in\\nightcap"
        vm.ps(f"New-Item -ItemType Directory -Force '{inbox}', '{self.dir}' | Out-Null")
        vm.put(*self.files, inbox)
        vm.ps(f"Copy-Item '{inbox}\\*' '{self.dir}' -Force")
        self.vm = vm

    def start(self, vm) -> None:
        self.task = vm.console(f'"{self.exe}"', wait=False, elevated=False)

    def status(self) -> dict:
        """What `nightcap status --json` says; {} while it doesn't answer."""
        r = self.vm.ps(f"& '{self.exe}' status --json", check=False)
        try:
            return json.loads(r.stdout) if r.returncode == 0 else {}
        except ValueError:
            return {}

    def _wait(self, what: str, done, timeout: float) -> None:
        deadline = time.monotonic() + timeout
        st: dict = {}
        while time.monotonic() < deadline:
            st = self.status()
            if st and done(st):
                return
            if not st and self.task.done():
                raise RuntimeError("Nightcap exited; see its log")
            time.sleep(0.5)
        raise TimeoutError(f"Nightcap didn't {what} in {timeout:.0f} s (status {st})")

    def wait_ready(self, timeout: float = 60) -> None:
        self._wait("answer", lambda st: st["recording"] is None, timeout)

    def wait_recording(self, timeout: float = 60) -> None:
        self._wait("start recording", lambda st: st["recording"] is not None, timeout)

    def wait_finished(self, count: int, timeout: float = 300) -> None:
        def done(st: dict) -> bool:
            if st["recording"] is not None:
                return False
            listing = f"(Get-ChildItem '{self.pointer()}\\video' -Directory -Filter 'bg_*' | Measure-Object).Count"
            return int(self.vm.ps(listing).stdout.strip() or 0) >= count

        self._wait(f"finish {count} Recording(s)", done, timeout)

    def stop(self) -> None:
        self.vm.ps(f"& '{self.exe}' quit", check=False)
        try:
            self.task.wait(60)
        except Exception as e:  # noqa: BLE001 - the run's end stops the VM anyway
            print(f"Nightcap didn't quit: {e}")

    def pointer(self) -> str | None:
        r = self.vm.ps(f"$f = '{GUEST_ROAMING}\\Nightcap\\root'; if (Test-Path $f) {{ Get-Content -Raw $f }}",
                       check=False)  # fmt: skip
        return r.stdout.strip() or None

    def pull_root(self, dest: Path) -> None:
        root = self.pointer()
        if root:
            self.vm.get(root, dest)

    def evidence(self, dest: Path) -> None:
        """Nightcap's log: its own and its workers' output, which the console task collects."""
        from .vm import GUEST_RUN

        dest.mkdir(parents=True, exist_ok=True)
        self.vm.get(f"{GUEST_RUN}\\{self.task.id}.out", dest / "nightcap.log")
