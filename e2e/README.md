# e2e: Nightcap's validation harness

Runs on the Linux host only (Python via `uv`). It checks Nightcap end to end without disturbing the owner's desktop. The design is in "How is the validation environment set up?" (nicojeske/nightcap#9). This README covers what's built so far: **the isolated Linux session**.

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

## Tests

```
uv run pytest            # tests/test_session.py starts real sessions (bwrap, KWin, PipeWire, an NVIDIA GPU)
uv run ruff check . && uv run ruff format --check .
```

`test_session.py` checks isolation in both directions, the environment, exit codes, the fake Steam layout and launch, Vulkan on the NVIDIA GPU, the writable runtime, abstract sockets (inside only), the audio devices, a leftover session being replaced, `run` tearing down on SIGTERM, and that the owner's `/run/user`, PipeWire graph and default devices are unchanged afterwards.
