# e2e: Nightcap's validation harness

Runs on the Linux host only (Python via `uv`). It checks Nightcap end to end without disturbing the owner's desktop. The design is in "How is the validation environment set up?" (nicojeske/nightcap#9). The entry point is **`e2e/run`**; below it sit **the isolated Linux session**, **the Windows VM**, **fakeapp** (the synthetic game) and **the stand-in recorder** (`standin/`, see its README), a crude second recorder that proved the checks and can be broken on purpose.

Apart from them, **`e2e/overhead`** is the one script that does disturb the desktop: the real-desktop overhead run, on the owner's own Steam and games, only after asking.

## e2e/run

```
e2e/run linux|windows|all [--duration S] [--fast] [--installer SETUP] [--appimage APPIMAGE] [--recorder R] [--break B] [--soak] [--update-baseline] [--keep N] [--wait]
```

Linux takes about 2 minutes, Windows about 4 (most of it resuming the VM). The agent may run it at any time without asking: everything runs at idle priority, and a lock (`$NC_E2E_ROOT/run.lock`) allows one run at a time (`--wait` waits for it instead of giving up).

**A run, per platform:**

1. Build fakeapp and the recorder for the platform (Nightcap is a release build of this repo, with the pinned FFmpeg of `scripts/fetch-ffmpeg`; on Windows it is cross-built with the `e2e-cpu-encoder` feature, which records with libx264 because the VM has no GPU. The stand-in's pieces are fetched and built into the cache). The recorder is Nightcap; `--recorder standin` picks the stand-in, and so does `--break`.
2. Start the isolated session (2560×1440 output) or resume the VM, and put fakeapp under the fake Steam library.
3. Deliver the recorder. On Windows Nightcap is installed by its NSIS installer's silent mode (`scripts/bundle windows` with the e2e encoder; needs `makensis` or Docker) and uninstalled after the run (installed again for the uninstall that takes the footage too), which `install.uninstall` judges. `--fast` copies the bare binary with FFmpeg's DLLs instead. `--installer SETUP` installs another build's `setup.exe` (a release draft's) and then copies the e2e binary over its `nightcap.exe`. On Linux the binaries are copied as the AppImage lays them out; `--appimage FILE` (executable) unpacks and runs that AppImage instead.
4. Start it and wait until it's idle. On Linux it then idles 10 s (its idle numbers), and fakeapp runs 12 s with `NIGHTCAP_DISABLE=1` (frame times without the layer).
5. Start the world around the game: the voice-chat app (`Discord`) and the music player (`fakemusic`) already playing, and someone at the mic (Linux: a `fakeapp tone` WAV linked into `nc-mic`; Windows: `--role mic` into VB-CABLE). The mic cleaning is off (`clean_mic: false`) for this Recording and every other one but the short one of `audio.mic_cleaning`: the checks on tones then prove that off records the mic as delivered.
6. Fake a Steam launch of fakeapp's game for `--duration` seconds (default 60). Linux: through pressure-vessel, 2560×1440 at 240 fps. Windows: 1280×720 at 30 fps, because the VM's compositor tops out at about 43. There the game and Nightcap run as the desktop user, not elevated, and the other apps run from a folder outside the Steam library.
7. Wait until the recorder records, run the feature checks' `during` hooks, wait for the game to exit and for the Recording to be finished, run their `after` hooks (on Windows, a second launch: a non-Steam shortcut), then stop the recorder.
8. Pull Nightcap's root back (found through the pointer file), with the logs and fakeapp's frame log, and judge it.

**The run's folder:** `$NC_E2E_ROOT/runs/<UTC timestamp>/` (default `/mnt/ssd2tb/nightcap-e2e/runs/`) holds `checks.txt` (one `PASS`/`FAIL`/`WARN`/`SKIP` line per check), `report.json` (every check's details, the regression numbers, the host's load) and per platform `root/` (the footage as the recorder left it), `logs/` (recorder, fakeapp roles, session), `frames.csv`, `analysis/` (each stream as one MP4, decoded frames and tones), `metrics.json` and, on Linux, `samples.jsonl` (the samples and marks, a line each, written as the run goes, so a run that breaks down keeps them). Only the newest 20 runs are kept (`--keep`). Everything runs at idle priority, so on a saturated host (the owner building, swapping) the session and the VM starve: fakeapp's sound underruns, frames come late, and the timing checks (`video.gaps`, `video.frame_rate`, `audio.continuity`, `av.sync`) can fail for that alone. `checks.txt` ends each platform with the host's load average and says when it was saturated; rerun then. The exit code is 0 if nothing failed (warnings don't fail a run), 1 if a check failed (or the run broke down: then `error.txt` holds the traceback and the check `run.completes` fails), and 2 if it couldn't start.

### The checks

The layout they hold a Recording to is the contract, `docs/format.md`. They judge only what a user could observe: the files under Nightcap's root and what fakeapp drew and played (`nightcap_e2e/checks.py`; thresholds per platform in `EXPECT`). `audio.mic_cleaning` also looks at the settings file and at whether the harness switched the cleaning during the run.

| Check | Passes when |
|---|---|
| `recording.pointer` | the pointer file names a root with a `video/` folder |
| `recording.found` | exactly one Recording for the appid, named `bg_<appid>_<YYYYMMDD_HHMMSS>` (no suffix), its UTC time just after the launch |
| `recording.layout` | `init-stream0..5.m4s`, contiguous `chunk-streamK-NNNNN.m4s` and as many per stream, no `.tmp` left, a static `session.mpd` with representations 0..5, 3 s segments, Steam's names and `startNumber` = the first chunk, `Period start` to match, and `nightcap.json` with format 1, version, appid, game, start (the folder's time) and the stream-to-Track map |
| `recording.codecs` | the video is HEVC (`hev1`), AV1 or H.264 at the platform's rate (60 / 30 fps), every Track AAC-LC 48 kHz stereo, and `session.mpd` names each codec |
| `recording.duration` | every stream is as long as the video and as the manifest says, and the footage starts within 5 s (Windows: 15 s) of the game's first frame and ends within 1 s of its last |
| `video.decodes` | every frame shows a whole game frame (fakeapp's frame code, CRC-checked), in order, after at most 2 s of blank lead-in (a window captured before its first present) |
| `video.frame_rate` | the footage runs at the platform's rate, and at least 97 % (Windows: 35 %, a 30 fps game at 60; the stand-in's 30 fps footage 70 %) of its frames show a new game frame |
| `video.gaps` | the game frames the footage didn't show never cover more than 100 ms (Windows: 200 ms) of game time in a row. Judged by the frame code and fakeapp's frame log, so a stall of the game itself isn't a gap |
| `video.colour_tags` | (Nightcap) the video bitstream's colour tags say BT.709 in the limited range, as the container does |
| `audio.tracks` | Game, Mic, Voice and Other each hold their own source's tone, at the level it was played (±25 %), and no other |
| `audio.mix` | the Mix holds all four tones at their levels |
| `audio.continuity` | every Track's pulses keep their period, and only the first and last are cut. In the VM, up to 2 glitches per Track only warn: a stalled host makes every playback stream in the VM underrun at once. On Linux, a Track whose fakeapp role logged underruns of its own only warns: the gap was in what it played |
| `audio.mic_cleaning` | (Nightcap) a second Recording of 30 s, of another appid, with the default setting (the settings file doesn't mention `clean_mic`) and synthetic speech with noise at the mic (`crates/app/tests/speech`; Linux: `pw-play` into `nc-mic`, Windows: `fakeapp play` into VB-CABLE): on the Mic track and on the Mix, the voice (90th percentile of the 10 ms levels) is at least 33 dB above the noise (10th; about 24 as delivered, 41 cleaned) and every phrase is there. Level and timing aren't judged. While the run's own Recording runs, the cleaning is switched on for 10 s, which mustn't change it |
| `av.sync` | the picture and the Game track agree on the game's clock within 45 ms (Windows: 80 ms): what game time each frame shows, against where the Game track's pulses put the game's t = 0 |
| `game32.recording.*`, `game32.video.*` | (Linux, Nightcap) a second, 32-bit Game (fakeapp built for i686, without sound) is recorded and passes each `recording.*` and `video.*` check |
| `video.hdr_colours`, `video.sdr_colours` | (Linux, Nightcap) fakeapp's colour patches keep their colours; in HDR footage, SDR white and the highlights stay below the clip and apart, and a bright red stays red |
| `video.quality` | (Linux, Nightcap) footage of noise at Low and High has 0.5x and 1.5x Standard's bit rate (±20 %), and a change during a Recording leaves it as it was |
| `video.av1_codecs`, `av1.recording.*`, `av1.video.*`, `hdr.recording.*`, `hdr.video.*` | (Linux, Nightcap) with AV1 chosen, and of an HDR Game, a Recording passes each `recording.*` and `video.*` check; AV1 has an `av01` codecs string (needs an RTX 40 or newer) |
| `video.high_fps_repeats` | (Linux, Nightcap) of a Game presenting as fast as it goes (at least 200 fps), under 0.5 % of the video frames repeat though it had drawn another (a stall of the game itself isn't counted) |
| `video.no_nvenc` | (Linux, Nightcap) with an NVENC library that can't be loaded, no Recording and one warning; the next Game start tries again, and records once the library loads |
| `layer.installed` | (Linux, Nightcap) the Game was recorded, and the session delivers no layer: Nightcap installed it |
| `layer.older_protocol` | (Linux, Nightcap) a Game that loads a layer of an older protocol gives the warning `restart <Game> to record it`, not the can't-capture one, and no Recording |
| `layer.no_frames_warned` | (Linux, Nightcap) a layer that says it shows a window and hands no frame over gives the can't-capture warning, though workers come and go |
| `layer.replaced_while_running` | (Linux, Nightcap) Nightcap restarting replaces that layer under the running Game, which runs on, exits normally and still warns |
| `regression.overhead` | (Linux) the regression numbers are within 50 % of the baseline (20 % warns) |
| `buffer.length`, `buffer.size` | (Nightcap) with tiny limits (env vars), footage goes from the oldest end across Games, a Recording's folder and timeline go with its last segment, Markers go with their footage, a lowered limit applies at once, and every Recording left passes the `recording.layout` and `.codecs` checks |
| `buffer.floor` | (Linux, Nightcap) with the root on a small file system just above the 10 GB floor, the oldest footage goes and the status warns; with the disk full there is no Recording, until there is room |
| `buffer.root_missing` | (Nightcap) with the root renamed away, a Game isn't recorded, the status says so and no footage lands elsewhere; renamed back, the next Game records |
| `install.uninstall` | (Windows) the `Run` entry pointed at the installed binary; the silent uninstall removes it, the program and the entry and keeps the footage and pointer file; with `/DELETEAPPDATA` footage, pointer file and settings go too |
| `autostart.entry`, `removal.uninstall` | (Linux, Nightcap) at start the XDG autostart entry names the installed program (with `--appimage` the AppImage file: for that start `APPIMAGE` and `APPDIR` are set as its runtime would); `nightcap uninstall` removes it, the layer and its manifests, keeps footage and pointer file, and a Game launched afterwards loads no layer |
| `probe.status` | (Nightcap) `nightcap status` reports the probe's result: a GPU and HEVC |
| `first_run.checklist` | (Nightcap) nobody pressed Done, so the checklist is still to do; it is screenshot into the run's `screenshots/` with its items fine and left to do (Steam recording on, no Marker hotkey, no voice app, on Linux no NVENC) |
| `first_run.no_dialog` | (Linux, Nightcap) Nightcap asks the portal for no shortcut session or dialog by itself |
| `soak.memory` | (`--soak` only) the recorder's memory, RSS plus what is swapped out (`VmSwap`), grows less than 20 MB after its first 10 minutes |
| `audio.late_voice` | a voice app started during the Recording is on the Voice Track from its start until the end. On a trimmed Recording (`--soak`) an app that started before the footage that is left has to be there from the footage's start; when it joined isn't judged |

**SteamReplay compatibility isn't checked** (decided in "How is the validation environment set up?"): no `steamreplay-cli` step. Only the folder-name rule SteamReplay depends on is checked, by `recording.found`.

### Regression numbers (Linux)

Decided in "How much overhead may Nightcap add, and how is it measured?" (nicojeske/nightcap#13). Every Linux run samples the recorder's scope (the cgroup holds all its processes) once a second: CPU seconds per minute while it records (leaving out the first 10 s, its start-up, which would weigh more in a short run), peak RSS, idle CPU and RSS before the game (all plain RSS; swap is sampled beside it, for `soak.memory`), its VRAM and the NVENC load (nvidia-smi). From fakeapp's frame logs it takes the frame times with the layer on (recording) and off (the 12 s `NIGHTCAP_DISABLE=1` run), dropping each log's first 2 s. `regression.overhead` compares the judged numbers (`metrics.METRICS`) with `baseline/linux-<recorder>.json`, committed and updated only on purpose (`e2e/run linux --update-baseline`). A number has to be worse than the baseline by more than its noise floor, and then by 20 % to warn or 50 % to fail. The numbers come from a session at idle priority on a shared desktop: they catch regressions, they aren't figures to quote. The real-desktop overhead run is separate.

`--soak` runs the game for 2 hours (unless `--duration` says otherwise) and adds `soak.memory`. The stand-in has no Buffer, so with it a soak keeps all the footage. Nightcap's soak keeps 2 minutes (`NIGHTCAP_BUFFER_HOURS`), so trimming runs all the time; the checks that need the trimmed-off start of the footage skip.

### Adding a recorder

`run.py` drives a recorder through an adapter: `nightcap.LinuxNightcap`, `nightcap.WindowsNightcap`, `standin.LinuxStandin`, `standin.WindowsStandin`. A new one has the same methods, and declares in `tracks` which of the Mix and the four Tracks it writes: the checks for Tracks it doesn't write skip, and `audio.continuity` and `av.sync` are then judged on the Mix.

- `provision()`: build it on the host (Windows: cross-build, plus the installer).
- `deliver(...)`: Linux: put it into the session HOME, as an installer would. Nightcap installs its Vulkan layer itself; a recorder that doesn't (the stand-in) returns it from `layer()` for `Session(layer=...)`. Windows: run the silent installer, or with `--fast` copy the bare binary.
- `start(...)`, `wait_ready()`, `wait_recording()`, `wait_finished(n)`, `stop()`: start it with test-sized settings (the Buffer path and limits from a setting or an env var, never test-only behaviour), and watch it through what a user could see: `nightcap status` instead of the stand-in's status file, `nightcap quit` instead of its stop signal.
- `pointer()`, `root()` / `pull_root()`, `evidence()`: where the footage is, and the recorder's own logs.

Then pick the recorder in `run.py` (`recorder_name`), give it a baseline, and recalibrate `EXPECT` only if Nightcap's own design calls for it (60 fps on Linux, say).

### Adding a feature check

Each build issue of the PRD adds the check for its feature, in a module of its own under `src/nightcap_e2e/features/` (`run.py` imports every module there):

```python
from nightcap_e2e.checks import Evidence, check, fail, ok


def press_marker(run):  # during(run): the game runs and the recorder records
    run.notes["marker_at"] = ...  # e.g. call `nightcap marker` in the session or the VM, note when


@check("markers.hotkey", during=press_marker)
def marker_lands(ev: Evidence):
    timeline = ...  # read <root>/timelines/ from ev.root
    return ok("...") if ... else fail("...")
```

- `prepare(run)` runs before the recorder starts: lay out files a feature reads (the fake Steam's `localconfig.vdf`, `UserGameStats_*.bin`; for those, extend `home.py` or write into `run.session.home` / through `run.vm.ps`).
- `during(run)` runs while the game runs and the recorder records. `run.session` / `run.vm` drive the platform, `run.app` is the fake game's path, `run.notes` carries what the judge needs.
- `after(run)` runs once that Recording is finished, with the recorder still up: for another Game launch (`features/layer.py`, `features/windows.py`). Hooks run only on the check's `platforms`, and one shared by several checks runs once.
- The judge gets the `Evidence`: `ev.root`, `ev.recording` (`nightcap_e2e.recording.Recording`), `ev.video` (frame times and decoded frame codes), `ev.tones` (per stream), `ev.frames` (fakeapp's frame log), `ev.notes`, `ev.launched` / `ev.exited`.
- `platforms=("linux",)` limits a check, its hooks included, to one platform. A check that crashes counts as failed.
- A feature that needs a different scenario (two games at once, an `Install=1` launch, attaching to a running game) adds its own step to `run_linux` / `run_windows`, behind a hook or a flag. Keep the default run one game.
- A background app that a `during` hook starts itself (a late voice app) is named in `prepare` as `run.notes["late_roles"] = ["voice"]`, so the run doesn't start it up front.

**Supervision** (`features/supervision.py`) breaks Nightcap under a Game of its own (appid 4000003): a worker killed or stopped, the main process killed four times, sleep, logout and shutdown. The session has no logind and no notification server, so `sandbox/fake-desktop` plays both on the session's bus; Nightcap finds it through `DBUS_SYSTEM_BUS_ADDRESS`. In the VM, sleep and shutdown are the window messages Windows sends (`WM_POWERBROADCAST`, `WM_QUERYENDSESSION`, `WM_ENDSESSION`), posted to Nightcap's hidden window. It adds a few minutes to each platform's run.

## e2e/overhead: the real-desktop overhead run

```
e2e/overhead [--yes] [--benchmarks cs2,q2rtx] [--conditions off,steam,nightcap] [--rounds 3]
             [--nightcap CMD --nightcap-root DIR] [--no-prime] [--warmup S] [--measure S]
e2e/overhead --probe cs2|q2rtx|wukong  # one pass with Steam recording on, a screenshot every 5 s
e2e/overhead --restore              # put back what a run that died hard left changed
```

Decided in "How much overhead may Nightcap add, and how is it measured?" (nicojeske/nightcap#13). **It takes the owner's desktop over** for about 35 minutes (off vs. Steam recording; 34 on 2026-12-26) or 50 (with Nightcap); `--rounds 1` takes about 15: the agent asks the owner first, every time, and passes `--yes` only after a yes. It refuses while a game runs, and shares `e2e/run`'s lock. `docs/manual-checks.md` says what the owner prepares. Three things the run can't fix itself: the ultrawide has to be the primary output (Wine and CS2 open fullscreen on the primary one; `kscreen-doctor output.DP-3.priority.1`), the screen must not lock (run it under `kde-inhibit --screenSaver`: under the lock screen the clicks go to the password field), and after a graphics driver update Steam first processes each game's Vulkan shaders ("Processing Vulkan shaders", about 10 min for CS2 on 32 threads): launch each game once beforehand and let it finish, or it runs during the passes. After a kernel update, reboot first: the running kernel can't load the `uinput` module from the new one's module tree.

**The protocol.** Two benchmarks by default (`cs2,q2rtx`), launched through the owner's Steam (`steam -applaunch`, the command-line form of `steam://rungameid/<appid>//<args>`): the CS2 FPS Benchmark workshop map (CS2 730, workshop 3240880604; `-novid -condebug +fps_max 0 +map_workshop <id> de_dust2`: the map is the first of the item's `addoninfo.txt` maps, whose custom config sets the benchmark up and loads `benchmark_mainmap`; the sequence starts when CS2's console log shows the map in game, about 25-45 s after the launch), and Quake II RTX (1089130, free; see below). The Black Myth: Wukong Benchmark Tool (3132990) is left out by default, because Steam doesn't record it, and stays selectable with `--benchmarks`: a screenshot every 3 s, each screen recognized by a reference crop in `src/nightcap_e2e/refs/` and given its input through a virtual mouse and keyboard (`uinput.py`, /dev/uinput, nothing installed): a key on the title's "Press Any Button" (once: a second press would start the benchmark through the menu), a click on Benchmark, a click on Confirm, which starts the sequence (about 40 s after the launch; about 100 s more on the first start, which compiles shaders). The positions are desktop pixels on the owner's 5120x1440 primary output: a different screen needs new crops and positions (`--probe wukong` shows the screens). Per benchmark, 3 rounds of the conditions **off** (Steam recording off, no Nightcap), **steam** (Steam recording on) and **nightcap** (Steam recording off, Nightcap running in a scope of its own, started per pass by `--nightcap`). Each pass: launch, wait for the sequence, 30 s warm-up (a screenshot 10 s before its end, as evidence), 60 s of frame times, quit the game (SIGTERM, then SIGKILL, to the reaper's descendants; the reaper is the process whose own command line starts with `.../reaper SteamLaunch AppId=`, not `steam-runtime-launch-client`, which carries the same words, and not the reaper Steam runs for a second or two before a Proton game, around its install script `iscriptevaluator.exe`) and wait until it's gone and 10 s more. The reaper is looked up afresh when quitting; if the game is still listed after 20 s, the run lists the tree again and kills the reaper too, and a third failure breaks the run down rather than launching into a running game (a launch then only brings the old one forward, which sits on its results screen). Before the first measured pass of each benchmark one unmeasured **priming** pass builds its shader caches.

**Quake II RTX**, the GPU-bound benchmark: native Linux Vulkan and path-traced, so the GPU is the limit at 5120x1440 on an RTX 4080. The run plays `pak0.pak`'s demo `q2demo1` (map `demo2`) with `+set timescale 0.5`: the demo is 63 s of game time (630 server frames at 10 Hz), so it lasts 126 s, longer than warm-up and window, and every frame is still rendered anew (a loop would put a map load into the window, `timedemo`'s length depends on the frame rate). A pass whose demo ends inside the window breaks the run down. The sequence counts as started when the console log says `loading demo2`; the demo plays a few seconds later, well inside the warm-up. Each launch gets its own empty homedir (`+set homedir ~/.cache/nightcap-overhead/q2rtx`), so the settings are the engine's defaults plus the ones on the launch line (fullscreen on the desktop's mode, vsync off, no frame cap, resolution scale 100 %, no FSR, a fixed sun; the report's `settings` line has them all), the owner's `q2config.cfg` stays as it is, and the console log is that launch's (kept as the pass's `console.log`). Unfocused, the engine renders at 60 FPS at most. MangoHud's control socket is used, as for CS2.

**The window in front.** A game launched from the command line has no activation token, so KWin leaves it behind the active window, and CS2's fullscreen window then minimizes itself. While a benchmark loads, and again before the window measured, the run activates its window through a one-off KWin script over D-Bus (`kwin.py`), found by caption or class, an exact match first (`Counter-Strike 2`, `Quake II RTX`, `b1-Win64-Shipping`): not by pid, because pressure-vessel gives the game a pid namespace of its own.

**Steam.** Steam recording is `GameRecording/BackgroundRecordMode` in `userdata/<account>/config/localconfig.vdf`. Steam rewrites that file when it exits, so the run closes Steam (`steam -shutdown`), edits it, and starts Steam again in a scope of its own with the desktop's environment (`systemctl --user show-environment`, not the harness's) plus MangoHud's, then waits until `logs/connection_log.txt` says it logged on, and 20 s more. The order inside each round starts with the conditions that need the setting as the last round left it, so a round switches it once at most (`plan()`: 6 switches for 2 benchmarks x 3 rounds). Before closing Steam the first time, whether it was running goes into `$NC_E2E_ROOT/overhead/restore.json`, and once it has closed the owner's setting too (read any earlier, the file may be behind what Steam writes on exit); at the end, also after a failure, a ^C or SIGTERM, the run, or `--probe`, puts both back. The next run, or `--restore`, finishes the job if the harness itself was killed.

**Frame times** come from MangoHud, which Steam's environment hands to every game (Proton's too): `no_display` (nothing drawn, nothing in a recording), `log_interval=0` (a row per frame) and `control=mangohud-%p`, an abstract socket per process. The run starts and stops the log over that socket (`:logging=1;` / `:logging=0;`, answered by `:LoggingFinished` once the CSV is written), so the window is exact however long a map load or a shader compile takes. Wukong is the exception: a DX12 game under Proton creates a Vulkan instance for DXVK's DXGI first, which takes the socket, and presents its frames from vkd3d-proton's later one, so the socket never answers. For it (`hotkey_log`) the run presses MangoHud's logging hotkey, Shift_L+F2, through the virtual keyboard at the window's start and end, with the game's window in front. Average FPS is frames over time; the 1 % low is the FPS of the 99th-percentile frame time. Logs go to `~/.cache/nightcap-overhead/mangohud` first (pressure-vessel shows games the home directory).

**Resources**, sampled once a second in every pass alike: the GPU's and NVENC's load (nvidia-smi); in the nightcap passes also Nightcap's CPU s/min, peak RSS and VRAM (every process in its scope's cgroup, `metrics.Sampler`; from an AppImage that includes the process serving its FUSE mount). The footage rate is the bytes written in the window under Steam's `gamerecordings/video` and under `--nightcap-root`, against what each should come to, plus 128 kbit/s per audio track (one for Steam, five for Nightcap: the Mix and four Tracks). For Steam's default that is about 3 Mbit/s of video per megapixel at 60 fps at the primary output's size (`kscreen-doctor -j`, kept in `report.json`): 10.0 GB/h on the 5120x1440 ultrawide (it wrote 10.4 on 2026-12-26). For Nightcap it is the target the pass's Recording names (`videoBitrate`, which follows the codec and quality): with AV1 at Standard 15.5 Mbit/s, 7.3 GB/h on the ultrawide; with HEVC 22.1 Mbit/s, 10.2 GB/h. Both encoders are VBR, so a measured minute strays from the target: it is an average over the Recording, with up to 1.5x of it after static scenes (menus, loading screens) that took almost nothing.

**The report**, `$NC_E2E_ROOT/overhead/<UTC timestamp>/`: `checks.txt`, `report.md` (per benchmark a table: every pass's average FPS and 1 % low, the medians, GPU and NVENC load, the footage rate, Nightcap's resources), `report.json`, `steam.log`, and per pass `mangohud.csv`, `warmup.png` and `pass.json`. The lines:

| Line | Says |
|---|---|
| `run.completes` | every pass logged its window (FAIL if not, or if the run broke down: `error.txt`) |
| `steam.restored` | Steam recording and Steam's running state are back as they were |
| `conditions.hold` | Steam recording wrote footage in every steam pass and in no other; Nightcap in its own |
| `<bench> settings` | NOTE: the quality settings the run fixed (Quake II RTX) |
| `resources.sampled` | the resources of every measured pass were sampled; FAIL names the pass and why (the scope, nvidia-smi) |
| `<bench> launch` | every pass saw the benchmark's sequence start, and how long it took |
| `<bench> cost.steam` | NOTE: what Steam recording costs against off, the reference |
| `<bench> noise.steam` | NOTE, instead of `cost.steam` for a benchmark Steam doesn't record (`steam_records=False`): off against off, the run's noise. Steam's recording takes its video from the Steam overlay, and in the Wukong tool the overlay delivers none: Steam's log says "Starting new game recording session for 3132990" and an audio encoder, never "Switching video stream ... GameOverlay_MovieStream", with or without MangoHud, and no `bg_3132990_*` folder appears. `conditions.hold` then expects no Steam footage in its passes |
| `<bench> cost.nightcap` | NOTE: what Nightcap costs against off, for every benchmark (Wukong too): reported, not judged |
| `<bench> parity.steam` | PASS / MISS, the one budget line: Nightcap no worse than Steam recording, within the noise (the spread of the off runs, at least 1 %). SKIP for a benchmark Steam doesn't record: there is nothing to compare with, and it isn't judged against off |
| `host load`, `footage.*` | NOTE: the load before the passes (ananicy-cpp renices by name every 15 s), the footage rates |

The budget is parity with Steam recording alone ("Does the overhead budget hold, now that Steam recording costs CS2 8.6 %?", nicojeske/nightcap#23), and informative: a `MISS` doesn't fail the run. The exit code is 0 when no line says FAIL, 1 otherwise, 2 if it couldn't start (a game running, something missing, no yes).

**A probe** (`--probe <bench>`) is one pass with Steam recording switched on (and put back afterwards): a screenshot every 5 s, after warm-up + measure seconds of the sequence 10 s of frame times (so MangoHud answering is seen), and at the end which `bg_<appid>_*` folders Steam wrote and how much. Its folder is `$NC_E2E_ROOT/overhead/probe-<bench>-<UTC timestamp>/`.

**Adding Nightcap** needs no new code: pass `--nightcap "<command>" --nightcap-root <root>`, and the nightcap condition joins the rounds.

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

**What a session is.** A `bwrap` sandbox with its own pid, net, IPC and UTS namespaces, a private HOME and a private `/run/user/$UID`. Inside run a private D-Bus, a headless `kwin_wayland --virtual --xwayland` (compositing on the NVIDIA GPU; its XWayland is the session's own `$DISPLAY`), `xdg-desktop-portal-kde`, and a private PipeWire + WirePlumber + pipewire-pulse. Only the NVIDIA device nodes are passed in (`/dev/nvidia*`, plus the vendor `0x10de` render node and its card). The owner's D-Bus, Wayland, PipeWire, X11 and portal sockets don't exist inside. The session's processes and its abstract sockets aren't visible outside. It is up in about 0.6–0.8 s.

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

**Building** (`e2e/vm build`, `golden.py`) needs `$NC_VM/Win11.iso`, which the owner downloads once (x64, English, multi-edition). The rest is fetched and checked by hash: the Win32-OpenSSH MSI and VB-CABLE. It installs Windows from the ISO plus a config ISO (`windows/Autounattend.xml`: LabConfig bypass, Pro generic key, autologon; `windows/firstlogon.ps1`: OpenSSH with the host's key and `PerSourcePenalties no`, Windows Update, search indexing, sleep, lock screen and UAC prompts off, a Defender exclusion for `C:\nightcap`), installs VB-CABLE silently (the virtual mic: "CABLE Output" is the only and so the default recording device), cold-boots with the final device set, idles a minute and saves the live snapshot `golden`. It builds in `$NC_VM/build/` and replaces the image only after checking that the new one resumes and runs a program on the desktop. `golden.json` records the Windows build, the versioned QEMU machine type, timings, the audio endpoints and a hash of what the image was built from; `up` warns when the harness has changed since. Rebuild when it warns, never on a timer.

**A run.** `up` resumes `golden` with plain `-loadvm` (not `-snapshot`, whose overlays hide the internal snapshot), which reverts disk, vars and RAM: nothing of a run survives the next `up`, a crashed run included. It then disables Windows Time and sets the guest clock (it resumes at snapshot time; Recordings are named by UTC time; Windows Time would otherwise be trigger-started about 3 minutes later and set the clock back to the snapshot time), copies the helpers to `C:\nightcap\bin`, and lays out the fake Steam. On a quiet host about 5–8 s to SSH (the spike); with the host swapping, 13–19 s to SSH and up to ~80 s until ready, because QEMU loads the 8 GB RAM snapshot and the VM runs at idle priority. A run has no network beyond the SSH forward (`restrict=on`). `up` stops a VM left running, but refuses while a build runs. The machine's device set must not change without a rebuild: `-loadvm` needs the same one. The same goes for the machine type: `q35` is an alias that moves with QEMU upgrades, so `up` starts the versioned type in `golden.json` (`pc-q35-11.1` if it records none), and an upgraded QEMU still resumes the image for as long as it offers that type.

**The desktop.** SSH lands in session 0, where nothing can open a window. `console()` / `e2e/vm run` registers a scheduled task (PowerShell's ScheduledTasks cmdlets: `schtasks /tr` quoting doesn't survive Windows PowerShell 5.1) with an interactive logon for `tester` (like `schtasks /it`), elevated unless `--limited`, which lands in session 1, the console. The task runs `ncrun.exe` (`windows/ncrun.c`), which runs the command line from a `.cmd` file without a console window, so nothing covers the game window, and writes its output and exit code back. Windows started this way are visible but not in the foreground: Windows won't hand a task focus. A call takes 2–3 s on a quiet host. On a busy host it takes up to ~15 s, because the VM runs at idle CPU priority.

**The fake Steam.** `C:\Program Files (x86)\Steam` holds a stub `steam.exe` (`windows/steam.c`, does nothing, runs in session 1), `steamapps/appmanifest_4000001.acf` and `libraryfolders.vdf`. The registry has what the research for "How to detect a Steam game starting and stopping, with its appid and processes?" names: `HKCU\Software\Valve\Steam` `SteamPath`, `SteamExe`, `RunningAppID` (0), `ActiveProcess\pid` (the stub's), `Apps\<id>` (`Installed`, `Running`, `Name`), and `HKLM\SOFTWARE\WOW6432Node\Valve\Steam` `InstallPath`. `steam_launch()` / `e2e/vm launch` runs the game with `SteamAppId`, `SteamGameId` and `SteamOverlayGameId` set, and sets `RunningAppID` and `Apps\<id>\Running` while it runs. On real Windows the game is a child of `steam.exe`; here it is a child of the task's `cmd`. Whether real Steam behaves like this on Windows is unverified; feature checks refine it.

**SSH** from the host always uses `IdentitiesOnly=yes`: otherwise the agent's keys hit `MaxAuthTries`, and since every host connection reaches the guest from 10.0.2.2, OpenSSH's penalties would lock the whole host out.

**Priority.** QEMU runs in the scope `nc-vm.scope` (slice `nc-e2e-vm.slice`, inside `nc-e2e.slice`, so `e2e/session down --all` stops it too) at `CPUWeight=idle`, `IOWeight=10`, `nice 19`, `ionice -c3`, with `RuntimeMaxSec=2h`.

## fakeapp

The synthetic test game and fake apps (Rust, `e2e/fakeapp/`, in the repo's Cargo workspace): `--role game|voice|other|mic`, each under its own process name (`fakegame`, `Discord`, `fakemusic`, `fakemic`) playing its own pulsed tone, the game also drawing a frame code. Its analysis contract is `e2e/fakeapp/contract.json`; `nightcap_e2e.fakeapp` builds it and decodes frames and tones from footage. See `e2e/fakeapp/README.md`.

## Tests

```
uv run pytest            # test_session.py starts real sessions, test_vm.py the real VM, test_run_live.py runs e2e/run linux
uv run pytest -m 'not session and not vm'   # neither
uv run ruff check . && uv run ruff format --check .
```

`test_run_unit.py` covers e2e/run's pure parts: reading a Recording, the checks on a small Recording made by ffmpeg and on stubbed footage (A/V sign, gaps against game stalls, the Tracks, VM glitches, the lead-in), the baseline comparison, pruning and the lock. `test_run_live.py` (marker `session`) runs `e2e/run linux` four times: Nightcap and the stand-in pass, and a stand-in with the Voice track dropped, or with frames dropped, fails exactly the checks that should catch it. `test_nightcap_live.py` (marker `session`) kills Nightcap's main process mid-Recording and finds no worker left. On Windows, run `e2e/run windows [--break ...]` by hand.

Feature checks in `features/windows.py`: `detection.games` (a store game and a non-Steam shortcut, two fake launches, each recorded under its name) and `recording.default_root`.

`test_overhead_unit.py` covers the overhead run's pure parts: the Quake II RTX launch line and console markers, the probe's recording list, switching the recording setting in `localconfig.vdf`, the restore journal, the pass order, MangoHud's log, the budget, the condition checks and the virtual mouse's mapping. The run itself has no automated test: it needs the owner's desktop.

`test_vm.py` resumes the real VM (marker `vm`; skipped without the golden image or during a build). It checks the clock, that console tasks run in session 1 (elevated or not), that a program copied in runs on the desktop (`deskprobe`, `windows/deskprobe.c`: its window is on the host-side screenshot and its report comes back), files in and out, the fake Steam and a fake launch, and that the next `up` discards a run. `test_vm_unit.py` covers the pure parts and cross-builds the helpers.

`test_fakeapp.py` checks fakeapp's contract offline (frames and tones decode, also after a lossy encode); `test_fakeapp_live.py` (marker `session`) captures a fake Steam launch of it in the isolated session and decodes the footage.

`test_session.py` checks isolation in both directions, the environment, exit codes, the fake Steam layout and launch, Vulkan on the NVIDIA GPU, the writable runtime, abstract sockets (inside only), the audio devices, a leftover session being replaced, `run` tearing down on SIGTERM, and that the owner's `/run/user`, PipeWire graph and default devices are unchanged afterwards.
