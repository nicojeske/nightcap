"""Builds the VM's golden image from the Windows 11 ISO, unattended.

1. A config ISO (answer file, first-logon script, the OpenSSH MSI, the host's
   key) next to the Windows ISO; UEFI's "press any key to boot from CD" gets
   Enter over QMP. Windows installs, logs `tester` on, and `firstlogon.ps1`
   sets up SSH, turns off Windows Update, sleep and the lock screen (~10 min).
2. VB-CABLE, silently from the console session: the virtual mic.
3. A clean shutdown, a cold boot with the final device set, a minute idle, and
   `savevm golden`: the live snapshot every run resumes.
4. A check that the new image resumes and runs a program on the desktop.

It builds in `$NC_VM/build/` and replaces the current image only once the new
one passed, so a failed build leaves the working image alone. The ISO is the
owner's download; the other inputs are fetched and checked by hash.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.request
import zipfile
from datetime import UTC, datetime
from pathlib import Path

from .qmp import QMP, QMPError
from .vm import (
    GUEST_DIR,
    OVMF_VARS,
    VM,
    VM_ROOT,
    WINDOWS_DIR,
    VMError,
    builder_pidfile,
    building,
    harness_hash,
    versioned_machine,
)

ISO = "Win11.iso"
DOWNLOADS = {
    "openssh.msi": (
        "https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-Win64-v10.4.0.0.msi",
        "788d8643464a01eb63640a2fd746f9ed23d106b5a901a35f88dc8cd40e446ac9",
    ),
    "vbcable.zip": (
        "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip",
        "b950e39f01af1d04ea623c8f6d8eb9b6ea5c477c637295fabf20631c85116bfb",
    ),
}
INSTALL_TIMEOUT = 45 * 60
IDLE_BEFORE_SAVE = 60


def log(msg: str) -> None:
    print(f"[{datetime.now():%H:%M:%S}] {msg}", file=sys.stderr, flush=True)


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def fetch(root: Path) -> None:
    dl = root / "dl"
    dl.mkdir(parents=True, exist_ok=True)
    for name, (url, sha) in DOWNLOADS.items():
        path = dl / name
        if path.exists() and _sha256(path) == sha:
            continue
        log(f"downloading {url}")
        tmp = path.with_suffix(".part")
        urllib.request.urlretrieve(url, tmp)
        if (got := _sha256(tmp)) != sha:
            tmp.unlink()
            raise VMError(f"{url}: sha256 {got}, expected {sha}")
        tmp.rename(path)


def ssh_key(root: Path) -> Path:
    key = root / "ssh" / "id_ed25519"
    if not key.exists():
        key.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "nightcap-vm", "-f", str(key)], check=True)
    return key


def preflight(root: Path) -> None:
    missing = [
        t for t in ("qemu-system-x86_64", "qemu-img", "xorriso", "x86_64-w64-mingw32-gcc") if not shutil.which(t)
    ]
    if missing:
        raise VMError(f"missing tools: {', '.join(missing)}")
    if not Path("/dev/kvm").exists():
        raise VMError("no /dev/kvm")
    if not (root / ISO).exists():
        raise VMError(
            f"no {root / ISO}: download the Windows 11 multi-edition ISO (x64, English) from "
            "https://www.microsoft.com/software-download/windows11 and save it there"
        )


def config_iso(build: Path, root: Path) -> Path:
    stage = build / "config"
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    for f in ("Autounattend.xml", "firstlogon.ps1"):
        shutil.copy(WINDOWS_DIR / f, stage)
    shutil.copy(root / "dl" / "openssh.msi", stage)
    shutil.copy(root / "ssh" / "id_ed25519.pub", stage / "authorized_keys")
    iso = build / "config.iso"
    subprocess.run(
        ["xorriso", "-as", "mkisofs", "-quiet", "-J", "-R", "-V", "NCCONFIG", "-o", str(iso), str(stage)], check=True
    )
    return iso


def install(vm: VM, root: Path, iso: Path) -> float:
    """Unattended install up to `firstlogon.done`. Returns the seconds it took."""
    for f in (vm.disk, vm.vars):
        f.unlink(missing_ok=True)
    subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", str(vm.disk), "64G"], check=True)
    subprocess.run(["qemu-img", "convert", "-O", "qcow2", str(OVMF_VARS), str(vm.vars)], check=True)
    screens = vm.dir / "screens"
    screens.mkdir(exist_ok=True)
    t0 = time.monotonic()
    vm.start(
        "-drive", f"id=win,if=none,media=cdrom,readonly=on,file={root / ISO}",
        "-device", "ide-cd,drive=win,bus=ide.1,bootindex=1",
        "-drive", f"id=cfg,if=none,media=cdrom,readonly=on,file={iso}",
        "-device", "ide-cd,drive=cfg,bus=ide.2",
        restrict=False, max_runtime="3h",
    )  # fmt: skip
    # "Press any key to boot from CD or DVD" shows a few seconds after start. Not longer:
    # Setup can be up within 25 s, and a stray Enter there hits its Cancel button.
    # The disk boots first once Windows is on it, so the prompt never comes back.
    time.sleep(1)
    with QMP(vm.qmp_sock) as q:
        end = time.monotonic() + 10
        while time.monotonic() < end:
            q.key("ret")
            time.sleep(0.5)
    log("installer booted; waiting for first logon to finish (~10 min)")
    deadline, last_screen = t0 + INSTALL_TIMEOUT, 0.0
    while True:
        if not vm.running():
            raise VMError(f"QEMU exited during the install; screens in {screens}")
        if time.monotonic() > deadline:
            raise VMError(f"install not done after {INSTALL_TIMEOUT // 60} min; screens in {screens}")
        if time.monotonic() - last_screen > 30:
            last_screen = time.monotonic()
            name = screens / f"{int(last_screen - t0):05d}.png"
            try:
                with QMP(vm.qmp_sock, timeout=10) as q:
                    q.call("screendump", {"filename": str(name), "format": "png"})
            except (OSError, QMPError) as e:  # screens are only for debugging
                log(f"screendump failed: {e}")
        r = vm.ssh(rf"Test-Path {GUEST_DIR}\firstlogon.done", check=False, timeout=20, connect_timeout=3)
        if r.returncode == 0 and r.stdout.strip() == "True":
            return time.monotonic() - t0
        time.sleep(5)


def install_vbcable(vm: VM, root: Path) -> list[str]:
    """VB-CABLE, silently. Returns the audio endpoints Windows then has."""
    stage = vm.dir / "vbcable"
    shutil.rmtree(stage, ignore_errors=True)
    with zipfile.ZipFile(root / "dl" / "vbcable.zip") as z:
        z.extractall(stage)
    vm.put(stage, GUEST_DIR)
    r = vm.console(rf"{GUEST_DIR}\vbcable\VBCABLE_Setup_x64.exe -i -h", timeout=300)
    if r.rc != 0:
        raise VMError(f"VB-CABLE setup failed ({r.rc}): {r.output}")
    vm.ps(rf"Remove-Item -Recurse -Force {GUEST_DIR}\vbcable")
    return audio_endpoints(vm)


def audio_endpoints(vm: VM) -> list[str]:
    out = vm.ps("Get-PnpDevice -Class AudioEndpoint -PresentOnly | ForEach-Object FriendlyName").stdout
    return sorted(line.strip() for line in out.splitlines() if line.strip())


def build(root: Path = VM_ROOT, idle: float = IDLE_BEFORE_SAVE) -> dict:
    """Build the golden image and put it in place. Returns what golden.json records."""
    preflight(root)
    live = VM(root)
    if live.running():
        raise VMError("the VM is running: stop it first (e2e/vm down)")
    if building(root):
        raise VMError("another build is running")
    fetch(root)
    ssh_key(root)
    build_dir = root / "build"
    shutil.rmtree(build_dir, ignore_errors=True)
    build_dir.mkdir(parents=True)
    builder_pidfile(root).write_text(str(os.getpid()))
    qemu_help = subprocess.run(["qemu-system-x86_64", "-machine", "help"], capture_output=True, text=True, check=True)
    machine = versioned_machine(qemu_help.stdout)
    vm = VM(build_dir, steam=False, machine=machine)
    t_start = time.monotonic()
    try:
        meta: dict = {
            "harness": harness_hash(),
            "machine": machine,
            "started": datetime.now(UTC).isoformat(timespec="seconds"),
        }
        meta["install_s"] = round(install(vm, root, config_iso(build_dir, root)))
        log(f"installed in {meta['install_s']} s")
        vm.push_tools()
        meta["windows"] = vm.ps(
            "$o = Get-CimInstance Win32_OperatingSystem; '{0} {1} build {2}' -f $o.Caption, "
            "(Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion').DisplayVersion, $o.BuildNumber"
        ).stdout.strip()
        log("installing VB-CABLE")
        install_vbcable(vm, root)

        log("cold boot with the final device set")
        vm.shutdown()
        vm.start(restrict=False, max_runtime="1h")
        if not vm.wait_ssh(300):
            raise VMError("no SSH 300 s after the cold boot")
        meta["audio_endpoints"] = audio_endpoints(vm)
        if not any(e.startswith("CABLE Output") for e in meta["audio_endpoints"]):
            raise VMError(f"no CABLE Output endpoint after the cold boot: {meta['audio_endpoints']}")
        vm.ps(rf"Remove-Item -Recurse -Force -ErrorAction SilentlyContinue {GUEST_DIR}\run\*")
        log(f"idle {idle:.0f} s, then savevm")
        time.sleep(idle)
        with QMP(vm.qmp_sock, timeout=300) as q:
            t0 = time.monotonic()
            if out := q.hmp(f"savevm {vm.snapshot}").strip():
                raise VMError(f"savevm: {out}")
            meta["savevm_s"] = round(time.monotonic() - t0, 1)
        vm.down()

        log("checking the new image")
        meta["check"] = check(VM(build_dir, machine=machine))
        meta["build_s"] = round(time.monotonic() - t_start)
        meta["finished"] = datetime.now(UTC).isoformat(timespec="seconds")

        for f in ("disk.qcow2", "vars.qcow2"):
            (build_dir / f).rename(root / f)
        (root / "golden.json").write_text(json.dumps(meta, indent=2) + "\n")
        shutil.rmtree(build_dir, ignore_errors=True)
        log(f"golden image built in {meta['build_s']} s")
        return meta
    finally:
        vm.down()
        builder_pidfile(root).unlink(missing_ok=True)


def check(vm: VM) -> dict:
    """The image resumes, runs a program on the desktop and has the fake Steam."""
    t0 = time.monotonic()
    with vm:
        up_s = round(time.monotonic() - t0, 1)
        r = vm.console('powershell -NoProfile -Command "(Get-Process -Id $PID).SessionId"', timeout=60)
        session = r.output.strip()
        if r.rc != 0 or session != "1":
            raise VMError(f"console task didn't run in session 1: rc {r.rc}, output {r.output!r}")
        steam = vm.ps("(Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam').SteamPath").stdout.strip()
        if not steam:
            raise VMError("no fake Steam after up")
    return {"up_s": up_s, "console_session": int(session)}
