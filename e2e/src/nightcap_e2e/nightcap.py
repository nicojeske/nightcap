"""Nightcap as `e2e/run`'s recorder: built from this repo, installed into the session HOME (Linux) or the VM
(Windows) as an installer would, set up only through settings a user has, and watched through
`nightcap status`."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path

from .home import cargo_target
from .session import GAME_START_S

REPO = Path(__file__).resolve().parents[3]
INSTALL = ".local/opt/nightcap"
# Where Nightcap installs its layer (the session sets no XDG_DATA_HOME)
LAYER = ".local/share/nightcap/layer"
MANIFESTS = ".local/share/vulkan/implicit_layer.d"
# The layer that says it speaks an older protocol, next to Nightcap for the scenario that installs it
OLD_LAYER = ".local/opt/nightcap-old-layer.so"
# The --appimage file itself, which the autostart entry should name
APPIMAGE = ".local/opt/Nightcap.AppImage"
LIBRARY = "libnightcap_layer.so"
AUTOSTART = ".config/autostart/de.nicojeske.nightcap.desktop"
PORTAL_ENTRY = ".local/share/applications/de.nicojeske.nightcap.desktop"
PORTAL_ICON = ".local/share/icons/de.nicojeske.nightcap.png"
I686 = "i686-unknown-linux-gnu"


def _build_window() -> None:
    """The settings window, which the binary embeds."""
    for step in (["install", "--frozen-lockfile"], ["build"]):
        subprocess.run(["pnpm", "-C", REPO / "ui", *step], check=True)


@dataclass
class LinuxNightcap:
    cache: Path
    # A built AppImage to test instead of the loose binaries. The session has no FUSE, so it runs unpacked.
    appimage: Path | None = None
    name: str = "nightcap"
    unit: str = ""
    # added to Nightcap's environment at every start
    env: dict[str, str] = field(default_factory=dict)
    tracks: frozenset[str] = frozenset({"mix", "game", "mic", "voice", "other"})

    def provision(self) -> None:
        """A release build, bundled the way it is installed: the binary with FFmpeg's libraries in lib/
        next to it (its rpath), and both layers in layer/64 and layer/32, which it installs itself.
        Also a test build of the 64-bit layer that speaks an older protocol."""
        subprocess.run([REPO / "scripts/fetch-ffmpeg"], check=True)
        _build_window()
        build = ["cargo", "build", "-q", "--release", "-p"]
        # features/update.py serves update feeds over plain http, which a release build refuses without this
        config = {"plugins": {"updater": {"dangerousInsecureTransportProtocol": True}}}
        env = os.environ | {"TAURI_CONFIG": json.dumps(config)}
        subprocess.run([*build, "nightcap", "-p", "nightcap-layer"], cwd=REPO, check=True, env=env)
        subprocess.run([*build, "nightcap-layer", "--target", I686], cwd=REPO, check=True)
        old = ["nightcap-layer", "--features", "test-old-protocol", "--target-dir", cargo_target() / "test-old-layer"]
        subprocess.run([*build, *old], cwd=REPO, check=True)
        release = cargo_target() / "release"
        out = self.cache / "nightcap"
        shutil.rmtree(out, ignore_errors=True)
        self.bundle, self.old_layer = out / "app", out / "old-layer.so"
        lib = self.bundle / "lib"
        lib.mkdir(parents=True)
        shutil.copy2(release / "nightcap", self.bundle / "nightcap")
        for so in sorted((REPO / ".ffmpeg/linux64/lib").glob("*.so*")):
            shutil.copy2(so, lib / so.name, follow_symlinks=False)
        for bits, built in (("64", release), ("32", cargo_target() / I686 / "release")):
            (self.bundle / "layer" / bits).mkdir(parents=True)
            shutil.copy2(built / LIBRARY, self.bundle / "layer" / bits / LIBRARY)
        shutil.copy2(cargo_target() / "test-old-layer/release" / LIBRARY, self.old_layer)
        if self.appimage:
            shutil.rmtree(self.bundle)
            unpacked = out / "squashfs-root"
            extract = [self.appimage.resolve(), "--appimage-extract"]
            subprocess.run(extract, cwd=out, check=True, stdout=subprocess.DEVNULL)
            unpacked.rename(self.bundle)

    def layer(self) -> None:
        """None: Nightcap installs its own."""

    def deliver(self, s) -> None:
        shutil.copytree(self.bundle, s.home / INSTALL, symlinks=True)
        shutil.copy2(self.old_layer, s.home / OLD_LAYER)
        self.exe = f"{s.inside_home}/{INSTALL}/{'AppRun' if self.appimage else 'nightcap'}"
        # What starting with the system should start, and what tells Nightcap it runs from an AppImage
        self.program, self.appimage_env = self.exe, {}
        if self.appimage:
            shutil.copy2(self.appimage, s.home / APPIMAGE)
            self.program = f"{s.inside_home}/{APPIMAGE}"
            self.appimage_env = {"APPIMAGE": self.program, "APPDIR": f"{s.inside_home}/{INSTALL}"}
        # the layers Nightcap installs from, beside its binary
        self.bundled_layer = "usr/bin/layer" if self.appimage else "layer"
        # What every Nightcap process's command line starts with, for pgrep -f. AppRun execs the binary by its
        # name alone, and that supervisor starts the main process and the workers by the binary's path.
        binary = f"{s.inside_home}/{INSTALL}/usr/bin/nightcap"
        self.process_pattern = f"^(nightcap|{binary})" if self.appimage else f"^{self.exe}"

    def start(self, s, log: Path, env: dict[str, str] | None = None) -> None:
        """`env` is added to Nightcap's environment, which its workers inherit."""
        self.s = s
        self.unit = f"nc-rec-{s.name}.scope"
        env = (
            {
                "NIGHTCAP_ROOT": f"{s.inside_home}/Videos/nightcap",
                "NIGHTCAP_STEAM_ROOT": f"{s.inside_home}/.local/share/Steam",
            }
            | self.env
            | (env or {})
        )
        self.log = open(log, "wb")  # noqa: SIM115 - closed in stop()
        self.proc = s.popen(self.exe, env=env, unit=self.unit, stdout=self.log, stderr=subprocess.STDOUT)

    def status(self) -> dict:
        """What `nightcap status --json` says; {} while it doesn't answer."""
        r = self.s.run(self.exe, "status", "--json", check=False, capture_output=True, text=True)
        try:
            return json.loads(r.stdout) if r.returncode == 0 else {}
        except ValueError:
            return {}

    def skip(self) -> str:
        """`nightcap skip`: the tray's "Don't record <Game>"."""
        return self.s.run(self.exe, "skip", check=False, capture_output=True, text=True).stdout.strip()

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
        # with the probe answered: that is when the first start after an install is over
        self._wait("answer and probe", lambda st: st["recording"] is None and st["probe"], timeout)

    def uninstall(self, s, log: Path, launch) -> dict:
        """`nightcap uninstall`, keeping the footage, of a running Nightcap, and what it left. `launch` runs a
        Game with the Vulkan loader's log, and returns that log: before (the control) and after."""
        # An AppImage's runtime sets these, and the harness runs it unpacked. Only for this last start: the
        # updater and its restart go by them too.
        self.start(s, log, env=self.appimage_env)
        self.wait_ready()
        entry = s.home / AUTOSTART
        left = {
            "autostart_entry": entry.read_text() if entry.exists() else None,
            "exe": self.program,
            "layer_loaded_before": "NIGHTCAP" in launch(),
        }
        root = self.root()
        r = s.run(self.exe, "uninstall", check=False, capture_output=True, text=True, timeout=60)
        left["exit"], left["said"] = r.returncode, r.stdout + r.stderr
        try:
            self.proc.wait(30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.stop()
        files = [AUTOSTART, PORTAL_ENTRY, PORTAL_ICON, *(f"{MANIFESTS}/nightcap_{bits}.json" for bits in ("64", "32"))]
        left["files_left"] = [f for f in [*files, LAYER] if (s.home / f).exists()]
        left["pointer_kept"] = self.pointer() is not None
        left["footage_kept"] = bool(root) and any(root.glob("video/bg_*/*.m4s"))
        log_after = launch()
        left["game_ran"] = "Vulkan" in log_after or "Layer" in log_after
        left["layer_loaded_after"] = "NIGHTCAP" in log_after
        return left

    def wait_recording(self, timeout: float = GAME_START_S) -> None:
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


# --- Windows ----------------------------------------------------------------------------------

WINDOWS_TARGET = "x86_64-pc-windows-gnu"
GUEST_LOCAL = r"C:\Users\tester\AppData\Local"
GUEST_ROAMING = r"C:\Users\tester\AppData\Roaming"
UNINSTALL_KEY = r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Nightcap"
RUN_KEY = r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"


@dataclass
class WindowsNightcap:
    """Nightcap in the VM, installed by the NSIS installer's silent mode and run on the desktop as the user
    (not elevated). It is built with libx264 (the VM has no GPU) and set up with nothing: its default root and
    the registry's Steam. `fast` copies the bare binary with FFmpeg's DLLs beside it instead of installing.

    `installer` is another build's setup.exe (a release draft's): it is installed as it is, then this repo's
    libx264 binary replaces its own, which has no encoder that opens in the VM."""

    cache: Path
    fast: bool = False
    installer: Path | None = None
    name: str = "nightcap"
    tracks: frozenset[str] = frozenset({"mix", "game", "mic", "voice", "other"})
    fps: int = 60
    files: list[Path] = field(default_factory=list)
    # every start's console task, for their logs
    tasks: list = field(default_factory=list)

    def provision(self) -> None:
        subprocess.run([REPO / "scripts/fetch-ffmpeg", REPO / ".ffmpeg", "win64"], check=True)
        ffmpeg = REPO / ".ffmpeg/win64"
        release = cargo_target() / WINDOWS_TARGET / "release"
        features = ["--features", "nightcap/e2e-cpu-encoder"]
        if self.fast or self.installer:
            _build_window()
            build = ["cargo", "build", "-q", "--release", "-p", "nightcap", "--target", WINDOWS_TARGET, *features]
            subprocess.run(build, cwd=REPO, check=True, env=os.environ | {"FFMPEG_DIR": str(ffmpeg)})
        else:
            shutil.rmtree(release / "bundle/nsis", ignore_errors=True)
            subprocess.run([REPO / "scripts/bundle", "windows", *features], check=True)
            (self.installer,) = (release / "bundle/nsis").glob("*-setup.exe")
            return
        out = self.cache / "nightcap-windows"
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir(parents=True)
        self.files = [out / "nightcap.exe"]
        shutil.copy2(release / "nightcap.exe", self.files[0])
        # the window's loader, which a gnu build can't link in
        for dll in [release / "WebView2Loader.dll", *sorted((ffmpeg / "bin").glob("*.dll"))]:
            self.files.append(out / dll.name)
            shutil.copy2(dll, self.files[-1])

    def deliver(self, vm) -> None:
        from .vm import GUEST_DIR

        self.vm = vm
        self.dir = f"{GUEST_LOCAL}\\Programs\\Nightcap"
        inbox = f"{GUEST_DIR}\\in\\nightcap"
        vm.ps(f"New-Item -ItemType Directory -Force '{inbox}' | Out-Null")
        if self.installer:
            setup = f"{GUEST_DIR}\\in\\{self.installer.name}"
            vm.put(self.installer, setup)
            vm.ps(
                f"$p = Start-Process -FilePath '{setup}' -ArgumentList '/S' -Wait -PassThru\n"
                'if ($p.ExitCode -ne 0) { throw "the silent install failed: $($p.ExitCode)" }'
            )
            entry = vm.ps(f"(Get-ItemProperty '{UNINSTALL_KEY}').InstallLocation").stdout
            self.dir = entry.strip().strip('"')
        self.exe = f"{self.dir}\\nightcap.exe"
        self.setup = setup if self.installer else None
        if self.fast or self.files:
            vm.ps(f"New-Item -ItemType Directory -Force '{self.dir}' | Out-Null")
            vm.put(*self.files, inbox)
            vm.ps(f"Copy-Item '{inbox}\\*' '{self.dir}' -Force")

    def uninstall(self) -> dict:
        """The silent uninstall of what was installed, and what it left behind: first keeping the footage, then
        (installed again) with the option that takes it."""
        root = self.pointer()
        run_entry = self._run_entry()
        self._silent_uninstall()
        left = {
            "run_entry_was_the_program": run_entry.strip('"').lower() == self.exe.lower(),
            "entry_gone": not self._exists(UNINSTALL_KEY),
            "run_entry_gone": not self._run_entry(),
            "program_gone": not any(self._exists(f"{self.dir}\\{f}") for f in ("nightcap.exe", "uninstall.exe")),
            "footage_kept": bool(root) and self._exists(f"{root}\\video"),
            "pointer_kept": self.pointer() == root,
        }
        self.vm.ps(f"Start-Process -FilePath '{self.setup}' -ArgumentList '/S' -Wait")
        self._silent_uninstall("/DELETEAPPDATA")
        left["option_removes_footage"] = bool(root) and not self._exists(f"{root}\\video")
        left["option_removes_pointer"] = self.pointer() is None
        left["option_removes_settings"] = not self._exists(f"{GUEST_ROAMING}\\Nightcap\\settings.json")
        return left

    def _silent_uninstall(self, *options: str) -> None:
        arguments = ",".join(f"'{a}'" for a in ("/S", *options))
        self.vm.ps(f"Start-Process -FilePath '{self.dir}\\uninstall.exe' -ArgumentList {arguments} -Wait")
        # the uninstaller runs on from a copy of itself in %TEMP%: wait for it to remove its registry entry
        deadline = time.monotonic() + 60
        while self._exists(UNINSTALL_KEY) and time.monotonic() < deadline:
            time.sleep(1)

    def _run_entry(self) -> str:
        return self.vm.ps(f"(Get-ItemProperty '{RUN_KEY}' -ErrorAction SilentlyContinue).Nightcap").stdout.strip()

    def _exists(self, path: str) -> bool:
        return self.vm.ps(f"Test-Path '{path}'").stdout.strip() == "True"

    def start(self, vm, env: dict[str, str] | None = None) -> None:
        """`env` is added to Nightcap's environment, which its workers inherit."""
        sets = "".join(f'set "{k}={v}"&& ' for k, v in (env or {}).items())
        self.task = vm.console(f'{sets}"{self.exe}"', wait=False, elevated=False)
        self.tasks.append(self.task)

    def status(self) -> dict:
        """What `nightcap status --json` says; {} while it doesn't answer."""
        # piped, so PowerShell waits for the windows-subsystem exe and gets what it prints
        r = self.vm.ps(f"& '{self.exe}' status --json | Out-String; exit $LASTEXITCODE", check=False)
        try:
            return json.loads(r.stdout) if r.returncode == 0 else {}
        except ValueError:
            return {}

    def skip(self) -> str:
        """`nightcap skip`: the tray's "Don't record <Game>"."""
        # piped, as in status()
        return self.vm.ps(f"& '{self.exe}' skip | Out-String", check=False).stdout.strip()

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
        self._wait("answer and probe", lambda st: st["recording"] is None and st["probe"], timeout)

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
        self.vm.ps(f"& '{self.exe}' quit | Out-String", check=False)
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
        """Nightcap's log: its own and its workers' output, which the console task collects, for every
        start."""
        from .vm import GUEST_RUN

        dest.mkdir(parents=True, exist_ok=True)
        for n, task in enumerate(self.tasks):
            name = "nightcap.log" if n == 0 else f"nightcap-{n + 1}.log"
            self.vm.get(f"{GUEST_RUN}\\{task.id}.out", dest / name)
