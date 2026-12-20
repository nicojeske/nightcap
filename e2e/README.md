# e2e: Nightcap's validation harness

Runs on the Linux host only (Python via `uv`). It checks Nightcap end to end without disturbing the owner's desktop. The design is in "How is the validation environment set up?" (nicojeske/nightcap#9). This README covers what's built so far: **the isolated Linux session** and **the Windows VM**.

## The isolated Linux session

```
e2e/session up <name> [--layer DIR] [--size WxH] [--bind HOST:INSIDE] [--ro-bind HOST:INSIDE]
e2e/session exec <name> [-e K=V] [-C DIR] -- <cmd...>
e2e/session launch <name> [--appid N] [--install] [--runtime] -- <cmd...>   # fake Steam launch
e2e/session run <name> [up options] -- <cmd...>     # up, exec, down (down on SIGTERM/SIGHUP/^C too)
e2e/session down <name> | --all
e2e/session status
```

From Python: `with Session("x", layer=...) as s: s.run(...)` / `s.popen(...)` / `s.steam_launch(appid, ...)` (`nightcap_e2e.session`). Names are `[a-z0-9]`, because a `-` in a systemd slice name means nesting.

**What a session is.** A `bwrap` sandbox with its own pid, net, IPC and UTS namespaces, a private HOME and a private `/run/user/$UID`. Inside run a private D-Bus, a headless `kwin_wayland --virtual` (compositing on the NVIDIA GPU), `xdg-desktop-portal-kde`, and a private PipeWire + WirePlumber + pipewire-pulse. Only the NVIDIA device nodes are passed in (`/dev/nvidia*`, plus the vendor `0x10de` render node and its card). The owner's D-Bus, Wayland, PipeWire, X11 and portal sockets don't exist inside. The session's processes and its abstract sockets aren't visible outside. It is up in about 0.6–0.8 s.

**Audio.** `nc-speakers` is the default sink, a null sink; capture its monitor for the Mix. `nc-mic` is the default source, a virtual source. Policy never links a playback stream into a source, so feed `nc-mic` yourself: play with `node.autoconnect=false`, then `pw-link <feeder>:output_MONO nc-mic:input_MONO`. To capture one app, link its stream node into a capture node of your own (`node.autoconnect=false`). Find the stream by joining node → client: `application.process.binary` sits on the client.

**The HOME** is `$NC_E2E_ROOT/sessions/<name>/home` (default root `/mnt/ssd2tb/nightcap-e2e`). It is rebuilt on every `up`, and stays after `down` as evidence. Inside it sits at the owner's real HOME path. It holds:

- `~/.local/share/Steam`: the stub `ubuntu12_32/reaper` (built from `fakesteam/reaper.c` into the cache), `steamapps/appmanifest_4000001.acf` ("Nightcap Fake Game"), `libraryfolders.vdf`, and Steam's `~/.steam/{root,steam}` symlinks.
- `steamapps/common/SteamLinuxRuntime_sniper`: a writable copy in `cache/`, bound in, because pressure-vessel writes `.ref` files into it. It is refreshed when the owner's copy's `VERSIONS.txt` changes (`NC_SLR_SOURCE` overrides where that is). The owner's Steam is only read.
- With `--layer DIR`: a Vulkan implicit layer. `DIR` holds the manifests (`*.json`) and the libraries, each manifest's `library_path` relative to it. The launcher copies it to `~/.local/lib/nightcap-layer` and writes the manifests to `~/.local/share/vulkan/implicit_layer.d` with absolute paths, because pressure-vessel copies manifests away from their libraries.

Feature checks that need more of Steam's files (userdata, `localconfig.vdf`, achievement stats) extend `home.py`.

**Fake Steam launch.** `launch` / `steam_launch()` runs `reaper SteamLaunch AppId=<id> [Install=1] -- <cmd>` with `SteamAppId`, `SteamGameId` and `SteamOverlayGameId` set. `--runtime` runs the command through `SteamLinuxRuntime_sniper/run`. Like Steam's reaper, the stub exits only when the game's last descendant has.

**Teardown.** Every process of a session is in the slice `nc-e2e-<name>.slice`: the sandbox in the scope `nc-session-<name>.scope`, and each `exec` in a scope of its own. `down` stops the slice, which kills everything in about 0.3 s. A session outlives the process that started it, so if the harness crashes:

- the next `up` of the same name stops the leftover first;
- `down --all` stops every session (the slice `nc-e2e.slice`);
- `RuntimeMaxSec=2h` on the scope stops a forgotten session.

**Priority.** Every scope runs at `CPUWeight=idle` and `IOWeight=10`, under `nice 19` and `ionice -c3`. On CachyOS, **ananicy-cpp** re-applies its name-based rules every 15 s, inside the session too: `kwin_wayland` gets `SCHED_RR`, PipeWire/WirePlumber get nice −12, and `bash`/`ffmpeg` get their own classes. The cgroup weights still hold for everything that isn't realtime.

## The Windows VM

```
e2e/vm build                           # golden image from the ISO, unattended (~20 min)
e2e/vm up [--no-steam]                 # resume golden: clock set, helpers copied, fake Steam
e2e/vm run [--bg] [--timeout S] [--limited] -- <cmd.exe line>   # on the desktop; output + exit code
e2e/vm launch [--appid N] [--bg] -- <cmd.exe line>              # the same, as a fake Steam launch
e2e/vm put <host path>... <guest dir>  |  e2e/vm get <guest path> <host path>
e2e/vm ssh [powershell command]        # session 0; no command: interactive
e2e/vm screenshot <file.ppm>  |  e2e/vm down  |  e2e/vm status
```

From Python: `with VM() as vm: vm.put(...)`, `vm.console(line)` / `vm.console(line, wait=False).wait()`, `vm.steam_launch(appid, line)`, `vm.ps(script)`, `vm.get(...)`, `vm.screenshot(path)` (`nightcap_e2e.vm`).

**What the VM is.** Plain `qemu-system-x86_64` with KVM, no libvirt, no TPM, no GPU: 8 threads, 8 GB, emulated SATA and an e1000e (inbox drivers, no virtio-win), a basic display at 1920×1080, `-audiodev none` with an output-only HDA codec. Windows 11 Pro from the retail ISO, unactivated, local admin `tester` (throwaway password `nightcap`) logged on automatically. Everything lives in `$NC_VM` (default `/mnt/ssd2tb/nightcap-vm`): the ISO, `disk.qcow2`, `vars.qcow2` (OVMF vars, which also hold the RAM snapshot), `golden.json`, downloads, the SSH key, the helpers' build cache.

**Building** (`e2e/vm build`, `golden.py`) needs `$NC_VM/Win11.iso`, which the owner downloads once (x64, English, multi-edition). The rest is fetched and checked by hash: the Win32-OpenSSH MSI and VB-CABLE. It installs Windows from the ISO plus a config ISO (`windows/Autounattend.xml`: LabConfig bypass, Pro generic key, autologon; `windows/firstlogon.ps1`: OpenSSH with the host's key and `PerSourcePenalties no`, Windows Update, search indexing, sleep, lock screen and UAC prompts off, a Defender exclusion for `C:\nightcap`), installs VB-CABLE silently (the virtual mic: "CABLE Output" is the only and so the default recording device), cold-boots with the final device set, idles a minute and saves the live snapshot `golden`. It builds in `$NC_VM/build/` and replaces the image only after checking that the new one resumes and runs a program on the desktop. `golden.json` records the Windows build, timings, the audio endpoints and a hash of what the image was built from; `up` warns when the harness has changed since. Rebuild when it warns, never on a timer.

**A run.** `up` resumes `golden` with plain `-loadvm` (not `-snapshot`, whose overlays hide the internal snapshot), which reverts disk, vars and RAM: nothing of a run survives the next `up`, a crashed run included. It then sets the guest clock (it resumes at snapshot time; Recordings are named by UTC time), copies the helpers to `C:\nightcap\bin`, and lays out the fake Steam. On a quiet host about 5–8 s to SSH (the spike); with the host swapping, 13–19 s to SSH and up to ~80 s until ready, because QEMU loads the 8 GB RAM snapshot and the VM runs at idle priority. A run has no network beyond the SSH forward (`restrict=on`). `up` stops a VM left running, but refuses while a build runs. The machine's device set must not change without a rebuild: `-loadvm` needs the same one.

**The desktop.** SSH lands in session 0, where nothing can open a window. `console()` / `e2e/vm run` registers a scheduled task (PowerShell's ScheduledTasks cmdlets: `schtasks /tr` quoting doesn't survive Windows PowerShell 5.1) with an interactive logon for `tester` (like `schtasks /it`), elevated unless `--limited`, which lands in session 1, the console. The task runs `ncrun.exe` (`windows/ncrun.c`), which runs the command line from a `.cmd` file without a console window, so nothing covers the game window, and writes its output and exit code back. Windows started this way are visible but not in the foreground: Windows won't hand a task focus. A call takes 2–3 s on a quiet host. On a busy host it takes up to ~15 s, because the VM runs at idle CPU priority.

**The fake Steam.** `C:\Program Files (x86)\Steam` holds a stub `steam.exe` (`windows/steam.c`, does nothing, runs in session 1), `steamapps/appmanifest_4000001.acf` and `libraryfolders.vdf`. The registry has what the research for "How to detect a Steam game starting and stopping, with its appid and processes?" names: `HKCU\Software\Valve\Steam` `SteamPath`, `SteamExe`, `RunningAppID` (0), `ActiveProcess\pid` (the stub's), `Apps\<id>` (`Installed`, `Running`, `Name`), and `HKLM\SOFTWARE\WOW6432Node\Valve\Steam` `InstallPath`. `steam_launch()` / `e2e/vm launch` runs the game with `SteamAppId`, `SteamGameId` and `SteamOverlayGameId` set, and sets `RunningAppID` and `Apps\<id>\Running` while it runs. On real Windows the game is a child of `steam.exe`; here it is a child of the task's `cmd`. Whether real Steam behaves like this on Windows is unverified; feature checks refine it.

**SSH** from the host always uses `IdentitiesOnly=yes`: otherwise the agent's keys hit `MaxAuthTries`, and since every host connection reaches the guest from 10.0.2.2, OpenSSH's penalties would lock the whole host out.

**Priority.** QEMU runs in the scope `nc-vm.scope` (slice `nc-e2e-vm.slice`, inside `nc-e2e.slice`, so `e2e/session down --all` stops it too) at `CPUWeight=idle`, `IOWeight=10`, `nice 19`, `ionice -c3`, with `RuntimeMaxSec=2h`.

## fakeapp

The synthetic test game and fake apps (Rust, `e2e/fakeapp/`, in the repo's Cargo workspace): `--role game|voice|other|mic`, each under its own process name (`fakegame`, `Discord`, `fakemusic`, `fakemic`) playing its own pulsed tone, the game also drawing a frame code. Its analysis contract is `e2e/fakeapp/contract.json`; `nightcap_e2e.fakeapp` builds it and decodes frames and tones from footage. See `e2e/fakeapp/README.md`.

## Tests

```
uv run pytest            # test_session.py starts real sessions, test_vm.py the real VM
uv run pytest -m 'not session and not vm'   # neither
uv run ruff check . && uv run ruff format --check .
```

`test_vm.py` resumes the real VM (marker `vm`; skipped without the golden image or during a build). It checks the clock, that console tasks run in session 1 (elevated or not), that a program copied in runs on the desktop (`deskprobe`, `windows/deskprobe.c`: its window is on the host-side screenshot and its report comes back), files in and out, the fake Steam and a fake launch, and that the next `up` discards a run. `test_vm_unit.py` covers the pure parts and cross-builds the helpers.

`test_fakeapp.py` checks fakeapp's contract offline (frames and tones decode, also after a lossy encode); `test_fakeapp_live.py` (marker `session`) captures a fake Steam launch of it in the isolated session and decodes the footage.

`test_session.py` checks isolation in both directions, the environment, exit codes, the fake Steam layout and launch, Vulkan on the NVIDIA GPU, the writable runtime, abstract sockets (inside only), the audio devices, a leftover session being replaced, `run` tearing down on SIGTERM, and that the owner's `/run/user`, PipeWire graph and default devices are unchanged afterwards.
