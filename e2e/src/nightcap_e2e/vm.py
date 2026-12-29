"""The Windows 11 VM for Nightcap's e2e checks.

Plain QEMU/KVM, no GPU, no host audio: 8 threads, 8 GB, emulated SATA, an
e1000e NIC on user-mode networking with SSH forwarded to localhost, a basic
display at 1920x1080, an HDA output-only codec (so the VB-CABLE "CABLE Output"
is the only and default mic). `golden.py` builds the image; this module runs it.

Each `up` resumes the live snapshot `golden` with plain `-loadvm` (not
`-snapshot`, whose temporary overlays hide the internal snapshot). That reverts
disk, firmware vars and RAM, so nothing of a run survives the next `up`. The
guest clock resumes at snapshot time, so `up` sets it from the host. Runs have
no network beyond the SSH forward (`restrict=on`).

Programs that must run on the desktop go through `console()`: a task created
with `schtasks /it` runs in the test user's console session (SSH lands in
session 0), elevated, started by `ncrun.exe` so no console window covers the
game window.

QEMU runs in the systemd scope `nc-vm.scope` (slice `nc-e2e-vm.slice`, inside
`nc-e2e.slice` with the isolated sessions) at idle CPU weight, `nice 19` and
idle IO priority. Everything big lives under `$NC_VM`, never in git.
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Self

from .home import E2E_DIR, FAKE_GAME, FakeGame, acf, libraryfolders
from .qmp import QMP, QMPError, read_ppm

VM_ROOT = Path(os.environ.get("NC_VM", "/mnt/ssd2tb/nightcap-vm"))
WINDOWS_DIR = E2E_DIR / "windows"
OVMF_CODE = Path("/usr/share/edk2/x64/OVMF_CODE.4m.fd")
OVMF_VARS = Path("/usr/share/edk2/x64/OVMF_VARS.4m.fd")
SNAPSHOT = "golden"
USER = "tester"
SSH_PORT = int(os.environ.get("NC_VM_SSH_PORT", "2222"))
# The machine type of images whose golden.json records none
UNRECORDED_MACHINE = "pc-q35-11.1"
UNIT = "nc-vm.scope"
SLICE = "nc-e2e-vm.slice"
LOW_PRIORITY = ["-p", "CPUWeight=idle", "-p", "IOWeight=10"]
NICE = ["nice", "-n", "40", "ionice", "-c", "3"]

GUEST_DIR = r"C:\nightcap"
GUEST_BIN = r"C:\nightcap\bin"
GUEST_RUN = r"C:\nightcap\run"
STEAM_DIR = r"C:\Program Files (x86)\Steam"
STEAM_KEY = r"HKCU:\Software\Valve\Steam"

# The guest helpers, cross-built with mingw-w64: (source, extra gcc flags)
TOOLS = {
    "ncrun.exe": ("ncrun.c", ["-municode", "-mwindows"]),
    "steam.exe": ("steam.c", ["-mwindows"]),
    "deskprobe.exe": ("deskprobe.c", ["-lgdi32"]),
}
# Copied to C:\nightcap\bin on every up, so the golden image needn't change with them
RUN_TOOLS = ("ncrun.exe", "steam.exe")


class VMError(RuntimeError):
    pass


def golden_machine(root: Path) -> str:
    """The machine type the image in `root` was built with."""
    meta = root / "golden.json"
    recorded = json.loads(meta.read_text()).get("machine") if meta.exists() else None
    return recorded or UNRECORDED_MACHINE


def versioned_machine(machine_help: str) -> str:
    """The versioned type `q35` stands for, from `qemu-system-x86_64 -machine help`."""
    if m := re.search(r"^q35 .*\(alias of (pc-q35-[\d.]+)\)", machine_help, re.MULTILINE):
        return m[1]
    raise VMError("QEMU lists no versioned type behind q35")


def machine_args(disk: Path, vars_: Path, machine: str = "q35") -> list[str]:
    """The machine. `-loadvm` needs exactly this device set again, so it must not
    change once `golden` is saved: a change means rebuilding the image. So does the
    `machine` type: an unversioned `q35` moves with QEMU upgrades, so golden.json
    records the versioned one."""
    return [
        "-machine", f"{machine},accel=kvm",
        "-cpu", "host,topoext,hv_relaxed,hv_spinlocks=0x1fff,hv_vapic,hv_time",
        "-smp", "8,sockets=1,cores=4,threads=2", "-m", "8G",
        "-rtc", "base=utc",
        "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF_CODE}",
        # qcow2, not the raw .fd: savevm needs every writable drive to take snapshots
        "-drive", f"if=pflash,format=qcow2,file={vars_}",
        "-drive", f"id=disk,if=none,format=qcow2,file={disk},discard=unmap",
        "-device", "ide-hd,drive=disk,bus=ide.0,bootindex=0",  # q35's AHCI: inbox driver
        "-device", "e1000e,netdev=net",
        "-audiodev", "none,id=snd", "-device", "ich9-intel-hda", "-device", "hda-output,audiodev=snd",
        "-device", "qemu-xhci", "-device", "usb-tablet",
        "-vga", "none", "-device", "VGA,edid=on,xres=1920,yres=1080",
    ]  # fmt: skip


def harness_hash() -> str:
    """What the golden image was built from: if this changes, rebuild it."""
    h = hashlib.sha256()
    for f in ("Autounattend.xml", "firstlogon.ps1"):
        h.update((WINDOWS_DIR / f).read_bytes())
    h.update((Path(__file__).parent / "golden.py").read_bytes())
    h.update(json.dumps(machine_args(Path("DISK"), Path("VARS"))).encode())
    return h.hexdigest()[:16]


def tool(name: str, cache: Path | None = None) -> Path:
    """A guest helper (`ncrun.exe`, ...), cross-built once per source version."""
    src, flags = TOOLS[name]
    path = WINDOWS_DIR / src
    tag = hashlib.sha256(path.read_bytes() + " ".join(flags).encode()).hexdigest()[:12]
    out = (cache or VM_ROOT / "cache") / "bin" / tag / name
    if not out.exists():
        out.parent.mkdir(parents=True, exist_ok=True)
        tmp = out.with_suffix(".tmp")
        cmd = ["x86_64-w64-mingw32-gcc", "-O2", "-Wall", "-static", "-o", str(tmp), str(path), *flags]
        subprocess.run(cmd, check=True)
        tmp.rename(out)
    return out


def ps_command(script: str) -> str:
    """A PowerShell command line that runs `script` unquoted: OpenSSH's default
    shell in the guest is PowerShell, which gets this as `-c`."""
    prelude = "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'\n"
    b64 = base64.b64encode((prelude + script).encode()).decode()
    return f"iex ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{b64}')))"


def ps_quote(s: str) -> str:
    return "'" + s.replace("'", "''") + "'"


def write_files_script(files: dict[str, bytes]) -> str:
    """PowerShell that writes small files (parents created) from inline bytes."""
    lines = []
    for path, data in files.items():
        b64 = base64.b64encode(data).decode()
        lines.append(f"New-Item -ItemType Directory -Force (Split-Path {ps_quote(path)}) | Out-Null")
        lines.append(f"[IO.File]::WriteAllBytes({ps_quote(path)}, [Convert]::FromBase64String('{b64}'))")
    return "\n".join(lines)


def install_fakeapp_script(installdir: str) -> str:
    """PowerShell that puts fakeapp into the fake Steam library as the game in `installdir`."""
    folder = rf"{STEAM_DIR}\steamapps\common\{installdir}"
    return (
        f"New-Item -ItemType Directory -Force {ps_quote(folder)} | Out-Null\n"
        f"Copy-Item '{GUEST_DIR}\\apps\\fakeapp.exe' {ps_quote(folder + chr(92) + 'fakeapp.exe')}"
    )


def cmd_script(cmdline: str) -> bytes:
    """A .cmd file (CRLF) that runs `cmdline`; its exit code is the script's."""
    return f"@echo off\r\n{cmdline}\r\nexit /b %ERRORLEVEL%\r\n".encode()


def steam_launch_cmdline(appid: int, cmdline: str) -> str:
    """What a fake Steam launch runs: the game with Steam's environment, and the
    registry saying it runs (RunningAppID, Apps\\<id>\\Running) while it does."""
    key = r"HKCU\Software\Valve\Steam"
    return "\r\n".join(
        [
            f"set SteamAppId={appid}",
            f"set SteamGameId={appid}",
            f"set SteamOverlayGameId={appid}",
            f'reg add "{key}" /v RunningAppID /t REG_DWORD /d {appid} /f >nul',
            f'reg add "{key}\\Apps\\{appid}" /v Running /t REG_DWORD /d 1 /f >nul',
            cmdline,
            "set NC_RC=%ERRORLEVEL%",
            f'reg add "{key}" /v RunningAppID /t REG_DWORD /d 0 /f >nul',
            f'reg add "{key}\\Apps\\{appid}" /v Running /t REG_DWORD /d 0 /f >nul',
            "exit /b %NC_RC%",
        ]
    )


def builder_pidfile(root: Path = VM_ROOT) -> Path:
    return root / "build" / "builder.pid"


def building(root: Path = VM_ROOT) -> bool:
    """Whether another process runs `e2e/vm build`: its VM must not be stopped by an `up`."""
    try:
        pid = int(builder_pidfile(root).read_text())
        os.kill(pid, 0)
    except (OSError, ValueError):
        return False
    return pid != os.getpid()


def _systemctl(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["systemctl", "--user", *args], capture_output=True, text=True, check=False)


@dataclass
class ConsoleResult:
    rc: int
    output: str


@dataclass
class ConsoleTask:
    """A program started in the console session by `console(..., wait=False)`."""

    vm: VM
    id: str

    def wait(self, timeout: float = 600) -> ConsoleResult:
        return self.vm._console_wait(self.id, timeout)

    def done(self) -> bool:
        return self.vm.ps(f"Test-Path {ps_quote(f'{GUEST_RUN}\\{self.id}.rc')}").stdout.strip() == "True"


@dataclass
class VM:
    dir: Path = VM_ROOT
    snapshot: str = SNAPSHOT
    ssh_port: int = SSH_PORT
    # Lay out the fake Steam (folder, registry, a running steam.exe) on up
    steam: bool = True
    games: list[FakeGame] = field(default_factory=lambda: [FAKE_GAME])
    max_runtime: str = "2h"
    ssh_timeout: float = 120.0
    # QEMU's machine type; None: the one golden.json records
    machine: str | None = None

    def __post_init__(self) -> None:
        self.disk = self.dir / "disk.qcow2"
        self.vars = self.dir / "vars.qcow2"
        self.qmp_sock = self.dir / "qmp.sock"
        self.pidfile = self.dir / "qemu.pid"
        self.key = VM_ROOT / "ssh" / "id_ed25519"
        self.cache = VM_ROOT / "cache"

    # --- lifecycle -------------------------------------------------------

    def running(self) -> bool:
        return _systemctl("is-active", "--quiet", UNIT).returncode == 0

    def start(self, *extra: str, loadvm: str | None = None, restrict: bool = True, max_runtime: str | None = None):
        """Start QEMU in the background (no wait for the guest)."""
        if self.running():
            raise VMError("the VM is already running (e2e/vm down stops it)")
        self.qmp_sock.unlink(missing_ok=True)
        self.pidfile.unlink(missing_ok=True)
        net = f"user,id=net,hostfwd=tcp:127.0.0.1:{self.ssh_port}-:22" + (",restrict=on" if restrict else "")
        qemu = [
            "qemu-system-x86_64", "-name", "nightcap-vm",
            *machine_args(self.disk, self.vars, self.machine or golden_machine(self.dir)),
            "-netdev", net,
            *extra,
            *(["-loadvm", loadvm] if loadvm else []),
            "-display", "none",
            "-qmp", f"unix:{self.qmp_sock},server=on,wait=off",
            "-pidfile", str(self.pidfile), "-daemonize",
        ]  # fmt: skip
        cmd = [
            "systemd-run", "--user", "--scope", "--quiet", "--expand-environment=no", f"--unit={UNIT}", f"--slice={SLICE}",
            "--description=Nightcap e2e Windows VM",
            *LOW_PRIORITY, "-p", f"RuntimeMaxSec={max_runtime or self.max_runtime}", "--",
            *NICE, *qemu,
        ]  # fmt: skip
        r = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if r.returncode != 0:
            _systemctl("stop", UNIT)
            raise VMError(f"QEMU failed to start: {r.stderr.strip() or r.stdout.strip()}")

    def up(self) -> Self:
        """Resume `golden`, set the clock, copy the helpers in, lay out the fake Steam.

        A VM still running (say, from a crashed run) is stopped first.
        """
        if building():
            raise VMError("the golden image is being built (e2e/vm build); wait for it")
        if self.running():
            print("the VM was still running: stopping it", file=sys.stderr)
            self.down()
        self._check_golden()
        t0 = time.monotonic()
        self.start(loadvm=self.snapshot)
        if not self.wait_ssh(self.ssh_timeout):
            self.down()
            raise VMError(f"no SSH {self.ssh_timeout:.0f} s after resuming {self.snapshot}")
        t_ssh = time.monotonic() - t0
        self.sync_clock()
        self.push_tools()
        if self.steam:
            self.fake_steam()
        print(f"VM up in {time.monotonic() - t0:.1f} s ({t_ssh:.1f} s to SSH)", file=sys.stderr)
        return self

    def down(self) -> None:
        """Stop the VM hard: a run is throwaway, the next up reverts it anyway."""
        if self.qmp_sock.exists():
            try:
                with QMP(self.qmp_sock, timeout=5) as q:
                    q.call("quit")
            except (OSError, QMPError):
                pass
        self._wait_stopped(10)
        _systemctl("stop", UNIT)

    def shutdown(self, timeout: float = 300) -> None:
        """Shut Windows down cleanly and wait for QEMU to exit (for building the image)."""
        self.ssh("Stop-Computer -Force", check=False)
        if not self._wait_stopped(timeout):
            raise VMError(f"Windows didn't shut down within {timeout:.0f} s")

    def __enter__(self) -> Self:
        return self.up()

    def __exit__(self, *exc) -> None:
        self.down()

    def wait_ssh(self, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not self.running():
                raise VMError("QEMU exited")
            if self.ssh("exit 0", check=False, timeout=15, connect_timeout=3).returncode == 0:
                return True
            time.sleep(1)
        return False

    def sync_clock(self) -> None:
        """The guest clock resumes at snapshot time; Recordings are named by UTC time.

        It must also stay that way: the snapshot has Windows Time stopped, and
        minutes after the resume a trigger starts it, which sets the clock back
        to the snapshot time (there is no network to ask).

        On a busy host an SSH call takes seconds before its script runs, so the
        host sends the time only once the guest script asks for it."""
        script = (
            "Set-Service w32time -StartupType Disabled\n"
            "Stop-Service w32time -Force\n"
            "[Console]::Out.WriteLine('NC_READY'); [Console]::Out.Flush()\n"
            "$t = [DateTime]::Parse([Console]::In.ReadLine()).ToUniversalTime()\n"
            "Set-Date -Date $t | Out-Null\n"
        )
        cmd = ["ssh", *self.ssh_args(), "-p", str(self.ssh_port), f"{USER}@127.0.0.1", ps_command(script)]
        with subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
        ) as p:
            try:
                line = p.stdout.readline()
                if line.strip() != "NC_READY":
                    raise VMError(f"clock sync: guest said {line!r}: {p.stderr.read()}")
                p.stdin.write(datetime.now(UTC).isoformat(timespec="milliseconds").replace("+00:00", "Z") + "\n")
                p.stdin.close()
                if p.wait(60) != 0:
                    raise VMError(f"clock sync failed: {p.stderr.read()}")
            finally:
                p.kill()

    def push_tools(self) -> None:
        self.ps(f"New-Item -ItemType Directory -Force {GUEST_BIN}, {GUEST_RUN} | Out-Null")
        with tempfile.TemporaryDirectory() as d:
            files = []
            for name in RUN_TOOLS:
                files.append(Path(d) / name)
                shutil.copy(tool(name, self.cache), files[-1])
            self.put(*files, GUEST_BIN)

    # --- the fake Steam --------------------------------------------------

    def fake_steam(self) -> None:
        r"""Steam's folder, registry keys and a running `steam.exe`, as far as
        Nightcap reads them: `SteamPath`/`SteamExe`, `RunningAppID` (0),
        `ActiveProcess\pid`, `Apps\<id>` (Installed, Running, Name), the
        machine-wide `InstallPath`, `appmanifest_<id>.acf` and `libraryfolders.vdf`."""
        steam_fwd = STEAM_DIR.replace("\\", "/").lower()
        files = {f"{STEAM_DIR}\\steamapps\\appmanifest_{g.appid}.acf": acf(g).encode() for g in self.games}
        files[f"{STEAM_DIR}\\steamapps\\libraryfolders.vdf"] = libraryfolders(
            STEAM_DIR.replace("\\", "\\\\"), self.games
        ).encode()
        apps = "\n".join(
            f"$k = New-Item -Force '{STEAM_KEY}\\Apps\\{g.appid}'\n"
            f"Set-ItemProperty $k.PSPath Installed 1 -Type DWord\n"
            f"Set-ItemProperty $k.PSPath Running 0 -Type DWord\n"
            f"Set-ItemProperty $k.PSPath Updating 0 -Type DWord\n"
            f"Set-ItemProperty $k.PSPath Name {ps_quote(g.name)}\n"
            f"New-Item -ItemType Directory -Force {ps_quote(f'{STEAM_DIR}\\steamapps\\common\\{g.installdir}')} | Out-Null"
            for g in self.games
        )
        self.ps(
            write_files_script(files)
            + f"\nCopy-Item {GUEST_BIN}\\steam.exe {ps_quote(STEAM_DIR + '\\steam.exe')} -Force\n"
            + f"$k = New-Item -Force '{STEAM_KEY}'\n"
            + f"Set-ItemProperty $k.PSPath SteamPath '{steam_fwd}'\n"
            + f"Set-ItemProperty $k.PSPath SteamExe '{steam_fwd}/steam.exe'\n"
            + "Set-ItemProperty $k.PSPath RunningAppID 0 -Type DWord\n"
            + "Set-ItemProperty $k.PSPath Language english\n"
            + apps
            + "\n$k = New-Item -Force 'HKLM:\\SOFTWARE\\WOW6432Node\\Valve\\Steam'\n"
            + f"Set-ItemProperty $k.PSPath InstallPath {ps_quote(STEAM_DIR)}\n"
        )
        # steam.exe in the console session, where the real client runs
        self.console(f'start "" "{STEAM_DIR}\\steam.exe"')
        self.ps(
            "$p = $null; foreach ($i in 1..50) { $p = Get-Process steam -ErrorAction SilentlyContinue; "
            "if ($p) { break }; Start-Sleep -Milliseconds 100 }\n"
            "if (-not $p) { throw 'steam.exe did not start' }\n"
            f"$k = New-Item -Force '{STEAM_KEY}\\ActiveProcess'\n"
            "Set-ItemProperty $k.PSPath pid $p[0].Id -Type DWord\n"
        )

    def steam_launch(
        self, appid: int, cmdline: str, *, wait: bool = False, timeout: float = 600, elevated: bool = True
    ):
        """Run `cmdline` in the console session as Steam would launch `appid`:
        with SteamAppId/SteamGameId set and the registry marking it running until
        it exits. Returns a ConsoleTask (or, with `wait`, the ConsoleResult)."""
        return self.console(steam_launch_cmdline(appid, cmdline), wait=wait, timeout=timeout, elevated=elevated)

    # --- running things --------------------------------------------------

    def ssh_args(self, connect_timeout: int = 5) -> list[str]:
        # IdentitiesOnly: the host agent's keys would hit MaxAuthTries, and the guest
        # sees every host connection from 10.0.2.2, so OpenSSH's penalties lock the host out
        return [
            "-i", str(self.key), "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR",
            "-o", f"ConnectTimeout={connect_timeout}", "-o", "BatchMode=yes",
        ]  # fmt: skip

    def ssh(
        self, command: str, *, check: bool = True, timeout: float | None = 600, connect_timeout: int = 5, **kw
    ) -> subprocess.CompletedProcess:
        """Run a PowerShell command line over SSH (session 0, as the test user)."""
        cmd = ["ssh", *self.ssh_args(connect_timeout), "-p", str(self.ssh_port), f"{USER}@127.0.0.1", command]
        kw.setdefault("capture_output", True)
        kw.setdefault("text", True)
        kw.setdefault("errors", "replace")
        r = subprocess.run(cmd, check=False, timeout=timeout, **kw)
        if check and r.returncode != 0:
            raise VMError(f"guest command failed ({r.returncode}): {command[:200]}\n{r.stderr or ''}".rstrip())
        return r

    def ps(self, script: str, check: bool = True, timeout: float | None = 600) -> subprocess.CompletedProcess:
        """Run a PowerShell script over SSH, any quoting intact; errors stop it."""
        return self.ssh(ps_command(script), check=check, timeout=timeout)

    def _scp(self, *args: str) -> None:
        cmd = ["scp", *self.ssh_args(), "-P", str(self.ssh_port), "-r", *args]
        r = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if r.returncode != 0:
            raise VMError(f"scp failed: {r.stderr.strip()}")

    def put(self, *paths: Path | str, dest: str | None = None) -> None:
        """Copy host files or directories into the guest; the last argument is the
        guest directory (or path), e.g. put(a, b, r"C:\\nightcap\\in")."""
        if dest is None:
            *paths, dest = paths
        if not paths:
            raise VMError("put: nothing to copy")
        self._scp(*map(str, paths), f"{USER}@127.0.0.1:{_scp_path(str(dest))}")

    def get(self, remote: str, local: Path | str) -> None:
        """Copy a guest file or directory back to the host."""
        self._scp(f"{USER}@127.0.0.1:{_scp_path(remote)}", str(local))

    def console(self, cmdline: str, *, wait: bool = True, timeout: float = 600, elevated: bool = True):
        """Run a cmd.exe command line in the test user's console session (session 1),
        where the desktop is. Without a console window: programs it starts show
        only their own windows. Waits and returns a ConsoleResult (output and exit
        code), or with `wait=False` returns a ConsoleTask at once."""
        task = "nc" + secrets.token_hex(4)
        b64 = base64.b64encode(cmd_script(cmdline)).decode()
        level = "Highest" if elevated else "Limited"
        # An interactive-logon task runs in the user's console session, like `schtasks /it`
        start = (
            f"[IO.File]::WriteAllBytes('{GUEST_RUN}\\{task}.cmd', [Convert]::FromBase64String('{b64}'))\n"
            f"$a = New-ScheduledTaskAction -Execute '{GUEST_BIN}\\ncrun.exe' -Argument '{task}'\n"
            f"$p = New-ScheduledTaskPrincipal -UserId {USER} -LogonType Interactive -RunLevel {level}\n"
            f"Register-ScheduledTask -TaskName {task} -Action $a -Principal $p -Force | Out-Null\n"
            f"Start-ScheduledTask -TaskName {task}\n"
        )
        if not wait:
            self.ps(start)
            return ConsoleTask(self, task)
        return self._console_wait(task, timeout, start)

    def _console_wait(self, task: str, timeout: float, prefix: str = "") -> ConsoleResult:
        base = f"{GUEST_RUN}\\{task}"
        r = self.ps(
            prefix + f"$deadline = (Get-Date).AddSeconds({timeout})\n"
            f"while (-not (Test-Path '{base}.rc')) {{\n"
            "  if ((Get-Date) -gt $deadline) { [Console]::Error.WriteLine('NC_TIMEOUT'); exit 0 }\n"
            "  Start-Sleep -Milliseconds 100\n}\n"
            f"Unregister-ScheduledTask -TaskName {task} -Confirm:$false\n"
            f"if (Test-Path '{base}.out') {{\n"
            # Programs the script started in the background may still hold .out open
            f"  $f = [IO.File]::Open('{base}.out', 'Open', 'Read', 'ReadWrite')\n"
            "  $o = [Console]::OpenStandardOutput(); $f.CopyTo($o); $o.Flush(); $f.Close()\n}\n"
            f"[Console]::Error.WriteLine('NC_RC=' + [IO.File]::ReadAllText('{base}.rc').Trim())\n",
            timeout=timeout + 60,
        )
        if "NC_TIMEOUT" in r.stderr:
            raise VMError(f"console task {task} still running after {timeout:.0f} s")
        rc = next(int(x[6:]) for x in r.stderr.split() if x.startswith("NC_RC="))
        return ConsoleResult(rc, r.stdout)

    # --- looking at it ---------------------------------------------------

    def qmp(self) -> QMP:
        return QMP(self.qmp_sock)

    def screenshot(self, path: Path):
        """The guest's screen as QEMU shows it (PPM), and as an HxWx3 array."""
        path = Path(path).absolute()
        with self.qmp() as q:
            q.call("screendump", {"filename": str(path)})
        return read_ppm(path)

    # --- internals -------------------------------------------------------

    def _wait_stopped(self, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        while self.running() and time.monotonic() < deadline:
            time.sleep(0.2)
        return not self.running()

    def _check_golden(self) -> None:
        if not self.disk.exists():
            raise VMError(f"no image at {self.disk}: build it with `e2e/vm build`")
        r = subprocess.run(
            ["qemu-img", "snapshot", "-l", "-U", str(self.disk)], capture_output=True, text=True, check=False
        )
        if f" {self.snapshot} " not in r.stdout:
            raise VMError(f"{self.disk} has no snapshot {self.snapshot!r}: build it with `e2e/vm build`")
        meta = self.dir / "golden.json"
        built = json.loads(meta.read_text()).get("harness") if meta.exists() else None
        if built != harness_hash():
            print(
                f"warning: the golden image wasn't built from this harness ({built} != {harness_hash()}); "
                "rebuild with `e2e/vm build`",
                file=sys.stderr,
            )


def _scp_path(path: str) -> str:
    """scp wants C:/x/y for a Windows path."""
    return path.replace("\\", "/")
