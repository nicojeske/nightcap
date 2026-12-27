"""The stand-in recorder (`e2e/standin/`): getting its pieces, and driving it in a run.

`nightcap-standin` stands in for Nightcap until Nightcap exists, so e2e/run and its checks can be proven
first. It records the way Nightcap is meant to (a capture layer and per-app audio on Linux, WGC and process
loopback on Windows) and writes Nightcap's layout, but crudely: raw first, muxed once the game stops. See
`e2e/standin/README.md`.

Everything it needs is built or fetched into the cache (pinned by hash), never installed on the host:

- Linux: the obs-vkcapture Vulkan layer (64 + 32 bit, from CachyOS's packages) as the capture layer,
  `vkrecv` (NVENC) compiled from `standin/linux/vkrecv.c`, and the `nightcap-standin` script;
- Windows: `nightcap-standin.exe` (Rust, cross-built), `wasrec.exe` (WASAPI capture, cross-built) and a
  pinned FFmpeg build for Windows.

The Recorder classes are what e2e/run drives. Nightcap's own adapters will sit next to them with the same
methods (see e2e/README.md, "Adding a recorder").
"""

from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import time
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path

from .home import E2E_DIR, cargo_target
from .session import GAME_START_S

STANDIN_DIR = E2E_DIR / "standin"
REPO = E2E_DIR.parent

# obs-vkcapture 1.5.6, the build the Linux spike used. CachyOS mirrors drop old builds: if a URL is gone,
# pin the current build (`pacman -Sp obs-vkcapture lib32-obs-vkcapture` names it) and its sha256.
LAYER_VERSION = "1.5.6-3"
LAYER_PACKAGES = {
    "64": (
        f"https://mirror.cachyos.org/repo/x86_64/cachyos/obs-vkcapture-{LAYER_VERSION}-x86_64.pkg.tar.zst",
        "116bb3b16cc0d8e3be1ab347cb78c653c0663941f179d575f533875afabb2cfa",
        "usr/lib/libVkLayer_obs_vkcapture.so",
    ),
    "32": (
        f"https://mirror.cachyos.org/repo/x86_64/cachyos/lib32-obs-vkcapture-{LAYER_VERSION}-x86_64.pkg.tar.zst",
        "f37d02bfef611bc3c6b96ea070ca575da1f4237ef1d6cdd3e24411fcfc8168e7",
        "usr/lib32/libVkLayer_obs_vkcapture.so",
    ),
}

# FFmpeg for the Windows stand-in (gyan.dev's essentials build: libx264, the dash muxer, Media Foundation)
FFMPEG_WIN = (
    "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.zip",
    "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd",
)


def _fetch(url: str, sha256: str, dest: Path) -> Path:
    """Download `url` to `dest` once, checked against its sha256."""
    if dest.exists() and hashlib.sha256(dest.read_bytes()).hexdigest() == sha256:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    try:
        # Some mirrors refuse Python's default User-Agent
        req = urllib.request.Request(url, headers={"User-Agent": "curl/8"})
        with urllib.request.urlopen(req, timeout=120) as r, open(tmp, "wb") as f:
            shutil.copyfileobj(r, f)
    except OSError as e:
        raise RuntimeError(f"fetching {url} failed ({e}); if it's gone, pin a new build in standin.py") from e
    got = hashlib.sha256(tmp.read_bytes()).hexdigest()
    if got != sha256:
        tmp.unlink()
        raise RuntimeError(f"{url}: sha256 {got}, expected {sha256}")
    tmp.rename(dest)
    return dest


def _tag(*paths: Path, extra: str = "") -> str:
    h = hashlib.sha256(extra.encode())
    for p in paths:
        h.update(p.read_bytes())
    return h.hexdigest()[:12]


# --- Linux ------------------------------------------------------------------------------------


# What a recorder adapter's `tracks` can name; the checks for a Track a recorder doesn't write skip
ALL_TRACKS = frozenset({"mix", "game", "mic", "voice", "other"})


def linux_layer(cache: Path) -> Path:
    """obs-vkcapture as a layer dir for `Session(layer=...)`: manifests plus 64/ and 32/ libraries.

    The manifests drop obs-vkcapture's `enable_environment` (Nightcap's layer is always loaded and goes
    passive by itself) and take Nightcap's escape, `NIGHTCAP_DISABLE=1`, as `disable_environment`."""
    out = cache / "standin" / f"layer-{LAYER_VERSION}"
    if (out / "nightcap_standin_64.json").exists():
        return out
    tmp = out.with_name(out.name + ".tmp")
    shutil.rmtree(tmp, ignore_errors=True)
    for bits, (url, sha, member) in LAYER_PACKAGES.items():
        pkg = _fetch(url, sha, cache / "dl" / url.rsplit("/", 1)[1])
        (tmp / bits).mkdir(parents=True)
        so = subprocess.run(["tar", "--zstd", "-xOf", str(pkg), member], capture_output=True, check=True).stdout
        (tmp / bits / "libVkLayer_obs_vkcapture.so").write_bytes(so)
        manifest = {
            "file_format_version": "1.1.2",
            "layer": {
                "name": f"VK_LAYER_NIGHTCAP_standin_{bits}",
                "type": "GLOBAL",
                "library_path": f"{bits}/libVkLayer_obs_vkcapture.so",
                "api_version": "1.4.363",
                "implementation_version": "1",
                "description": "Nightcap e2e: obs-vkcapture as a stand-in layer",
                "functions": {"vkNegotiateLoaderLayerInterfaceVersion": "OBS_Negotiate"},
                "disable_environment": {"NIGHTCAP_DISABLE": "1"},
            },
        }
        (tmp / f"nightcap_standin_{bits}.json").write_text(json.dumps(manifest, indent=2) + "\n")
    shutil.rmtree(out, ignore_errors=True)
    tmp.rename(out)
    return out


def linux_vkrecv(cache: Path) -> Path:
    """`vkrecv`, compiled once per source version (needs CUDA headers in /opt/cuda, FFmpeg, EGL, GL)."""
    src = STANDIN_DIR / "linux" / "vkrecv.c"
    out = cache / "standin" / "bin" / f"vkrecv-{_tag(src)}"
    if not out.exists():
        out.parent.mkdir(parents=True, exist_ok=True)
        flags = subprocess.run(
            ["pkg-config", "--cflags", "--libs", "libavcodec", "libavutil"], capture_output=True, text=True, check=True
        ).stdout.split()
        tmp = out.with_suffix(".tmp")
        cmd = ["gcc", "-O2", "-Wall", "-o", str(tmp), str(src), "-I/opt/cuda/include", *flags, "-lEGL", "-lOpenGL"]
        subprocess.run([*cmd, "-lcuda"], check=True)
        tmp.rename(out)
    return out


def linux_bundle(cache: Path) -> Path:
    """What gets delivered into the session: `nightcap-standin` and `vkrecv` side by side."""
    vk = linux_vkrecv(cache)
    script = STANDIN_DIR / "linux" / "nightcap-standin"
    out = cache / "standin" / f"bundle-{_tag(script, vk)}"
    if not out.exists():
        tmp = out.with_name(out.name + ".tmp")
        shutil.rmtree(tmp, ignore_errors=True)
        tmp.mkdir(parents=True)
        shutil.copy2(script, tmp / "nightcap-standin")
        shutil.copy2(vk, tmp / "vkrecv")
        tmp.rename(out)
    return out


@dataclass
class LinuxStandin:
    """The stand-in in the isolated session: installed under ~/.local/opt, run in its own scope."""

    cache: Path
    fps: int = 60
    breaks: str = ""
    expect_seconds: float = 60
    name: str = "standin"
    unit: str = ""
    tracks: frozenset[str] = ALL_TRACKS

    def provision(self) -> None:
        self.bundle = linux_bundle(self.cache)
        self.layer_dir = linux_layer(self.cache)

    def layer(self) -> Path:
        return self.layer_dir

    def deliver(self, s) -> None:
        dest = s.home / ".local/opt/nightcap-standin"
        shutil.copytree(self.bundle, dest, dirs_exist_ok=True)
        self.exe = f"{s.inside_home}/.local/opt/nightcap-standin/nightcap-standin"

    def start(self, s, log: Path) -> None:
        self.s = s
        self.status_path = s.home / ".local/state/nightcap-standin/status.json"
        self.status_path.unlink(missing_ok=True)
        self.unit = f"nc-rec-{s.name}.scope"
        env = {"NIGHTCAP_STANDIN_EXPECT": str(self.expect_seconds)}
        if self.breaks:
            env["NIGHTCAP_STANDIN_BREAK"] = self.breaks
        self.log = open(log, "wb")  # noqa: SIM115 - closed in stop()
        self.proc = s.popen(self.exe, "--fps", str(self.fps), env=env, unit=self.unit, stdout=self.log,
                            stderr=subprocess.STDOUT)  # fmt: skip

    def status(self) -> dict:
        try:
            return json.loads(self.status_path.read_text())
        except (OSError, ValueError):
            return {}

    def wait_state(self, want: str, timeout: float, count: int | None = None) -> dict:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            st = self.status()
            if st.get("state") == want and (count is None or len(st.get("finished", [])) >= count):
                return st
            if self.proc.poll() is not None:
                raise RuntimeError(f"the stand-in exited ({self.proc.returncode}); see its log")
            time.sleep(0.2)
        raise TimeoutError(f"the stand-in didn't reach {want!r} in {timeout:.0f} s (status {self.status()})")

    def wait_ready(self, timeout: float = 30) -> None:
        self.wait_state("idle", timeout)

    def wait_recording(self, timeout: float = GAME_START_S) -> None:
        self.wait_state("recording", timeout)

    def wait_finished(self, count: int, timeout: float = 120) -> None:
        self.wait_state("idle", timeout, count)

    def stop(self) -> None:
        pid = self.status().get("pid")
        if pid and self.proc.poll() is None:
            self.s.run("kill", "-TERM", str(pid), check=False)
            try:
                self.proc.wait(60)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.log.close()

    def root(self) -> Path | None:
        """The root the pointer file names, as a host path (None without a pointer file)."""
        ptr = self.s.home / ".config/nightcap/root"
        if not ptr.exists():
            return None
        inside = ptr.read_text().strip()
        return self.s.home / Path(inside).relative_to(self.s.inside_home)

    def pointer(self) -> str | None:
        ptr = self.s.home / ".config/nightcap/root"
        return ptr.read_text().strip() if ptr.exists() else None

    def evidence(self, dest: Path) -> None:
        """The stand-in's own logs (not its raw captures: the Recording is the footage)."""
        scratch = self.s.home / ".cache/nightcap-standin"
        for d in sorted(scratch.glob("*")) if scratch.exists() else []:
            out = dest / d.name
            out.mkdir(parents=True, exist_ok=True)
            for f in d.iterdir():
                if f.suffix in (".log", ".json"):
                    shutil.copy2(f, out / f.name)
        if self.status_path.exists():
            shutil.copy2(self.status_path, dest / "status.json")


# --- Windows ----------------------------------------------------------------------------------

WINDOWS_TARGET = "x86_64-pc-windows-gnu"


def windows_ffmpeg(cache: Path) -> Path:
    url, sha = FFMPEG_WIN
    out = cache / "standin" / f"ffmpeg-win-{sha[:12]}" / "ffmpeg.exe"
    if not out.exists():
        z = _fetch(url, sha, cache / "dl" / url.rsplit("/", 1)[1])
        with zipfile.ZipFile(z) as zf:
            member = next(n for n in zf.namelist() if n.endswith("/bin/ffmpeg.exe"))
            out.parent.mkdir(parents=True, exist_ok=True)
            tmp = out.with_suffix(".tmp")
            tmp.write_bytes(zf.read(member))
            tmp.rename(out)
    return out


def windows_wasrec(cache: Path) -> Path:
    src = STANDIN_DIR / "windows" / "wasrec.cpp"
    out = cache / "standin" / "bin" / _tag(src) / "wasrec.exe"
    if not out.exists():
        out.parent.mkdir(parents=True, exist_ok=True)
        tmp = out.with_suffix(".tmp")
        subprocess.run(
            ["x86_64-w64-mingw32-g++", "-O2", "-std=c++17", "-Wall", "-static", "-o", str(tmp), str(src),
             "-lole32", "-lmmdevapi", "-luuid"],
            check=True,
        )  # fmt: skip
        tmp.rename(out)
    return out


def windows_exe() -> Path:
    subprocess.run(
        ["cargo", "build", "-q", "--release", "-p", "nightcap-standin", "--target", WINDOWS_TARGET],
        cwd=REPO,
        check=True,
    )
    return cargo_target() / WINDOWS_TARGET / "release" / "nightcap-standin.exe"


def windows_bundle(cache: Path) -> list[Path]:
    return [windows_exe(), windows_wasrec(cache), windows_ffmpeg(cache)]


GUEST_LOCAL = r"C:\Users\tester\AppData\Local"
GUEST_ROAMING = r"C:\Users\tester\AppData\Roaming"


@dataclass
class WindowsStandin:
    """The stand-in in the VM: copied under %LOCALAPPDATA%\\Programs, run on the desktop (session 1)."""

    cache: Path
    fps: int = 30
    breaks: str = ""
    expect_seconds: float = 60
    name: str = "standin"
    tracks: frozenset[str] = ALL_TRACKS

    def provision(self) -> None:
        self.files = windows_bundle(self.cache)

    def deliver(self, vm, fast: bool = False) -> None:
        """The stand-in has no installer, so both ways copy the bare binary (Nightcap's adapter installs
        silently unless `fast`)."""
        from .vm import GUEST_DIR

        self.dir = f"{GUEST_LOCAL}\\Programs\\nightcap-standin"
        inbox = f"{GUEST_DIR}\\in\\standin"
        vm.ps(f"New-Item -ItemType Directory -Force '{inbox}', '{self.dir}' | Out-Null")
        vm.put(*self.files, inbox)
        vm.ps(f"Copy-Item '{inbox}\\*' '{self.dir}' -Force")
        self.vm = vm
        self.state = f"{GUEST_LOCAL}\\nightcap-standin"

    def start(self, vm) -> None:
        env = [f"set NIGHTCAP_STANDIN_EXPECT={self.expect_seconds}"]
        if self.breaks:
            env.append(f"set NIGHTCAP_STANDIN_BREAK={self.breaks}")
        line = "\r\n".join([*env, f'"{self.dir}\\nightcap-standin.exe" --fps {self.fps}'])
        self.task = vm.console(line, wait=False)

    def status(self) -> dict:
        r = self.vm.ps(f"$f = '{self.state}\\status.json'; if (Test-Path $f) {{ Get-Content -Raw $f }}", check=False)
        try:
            return json.loads(r.stdout) if r.stdout.strip() else {}
        except ValueError:
            return {}

    def wait_state(self, want: str, timeout: float, count: int | None = None) -> dict:
        deadline = time.monotonic() + timeout
        st: dict = {}
        while time.monotonic() < deadline:
            st = self.status()
            if st.get("state") == want and (count is None or len(st.get("finished", [])) >= count):
                return st
            if st.get("state") == "stopped":
                raise RuntimeError("the stand-in stopped; see its log")
            time.sleep(1)
        raise TimeoutError(f"the stand-in didn't reach {want!r} in {timeout:.0f} s (status {st})")

    def wait_ready(self, timeout: float = 60) -> None:
        self.wait_state("idle", timeout)

    def wait_recording(self, timeout: float = 60) -> None:
        self.wait_state("recording", timeout)

    def wait_finished(self, count: int, timeout: float = 300) -> None:
        self.wait_state("idle", timeout, count)

    def stop(self) -> None:
        self.vm.ps(f"New-Item -ItemType File -Force '{self.state}\\stop' | Out-Null")
        try:
            self.wait_state("stopped", 60)
        except (TimeoutError, RuntimeError):
            pass

    def pointer(self) -> str | None:
        r = self.vm.ps(f"$f = '{GUEST_ROAMING}\\Nightcap\\root'; if (Test-Path $f) {{ Get-Content -Raw $f }}",
                       check=False)  # fmt: skip
        return r.stdout.strip() or None

    def pull_root(self, dest: Path) -> None:
        root = self.pointer()
        if root:
            self.vm.get(root, dest)

    def evidence(self, dest: Path) -> None:
        """The stand-in's logs and timing files (not its raw captures: the Recording is the footage)."""
        from .vm import GUEST_DIR

        out = f"{GUEST_DIR}\\out\\standin"
        self.vm.ps(
            f"Remove-Item -Recurse -Force '{out}' -ErrorAction SilentlyContinue\n"
            f"New-Item -ItemType Directory -Force '{out}' | Out-Null\n"
            f"Get-ChildItem -Recurse '{self.state}' -Include *.log,*.json | ForEach-Object {{\n"
            f"  $rel = $_.FullName.Substring({len(self.state) + 1})\n"
            f"  $to = Join-Path '{out}' $rel\n"
            "  New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null\n"
            "  Copy-Item $_.FullName $to }\n"
        )
        dest.parent.mkdir(parents=True, exist_ok=True)
        self.vm.get(out, dest)
