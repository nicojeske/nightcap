# Manual checks

Some things the validation environment can't check: a real voice call, a real Windows PC with an NVIDIA GPU, a real evening of play. The owner does these by hand before the MVP ships, and again when a change touches what they cover. The agent-driven real-desktop overhead run is listed here too, because it needs the owner's OK and an idle desktop.

Report each result as a comment on the build issue or PRD it belongs to: what you did, what you saw, and the folder of the Recording if something was wrong. Feature checks that need the real desktop (the Marker hotkey with the Steam overlay open, in a raw-input game; an elevated or anti-cheat game on Windows) come with their build issues and are added here as those issues land.

## Linux: the overhead run (agent-driven)

Decided in "How much overhead may Nightcap add, and how is it measured?" (nicojeske/nightcap#13). The agent runs it after asking you. Close your games first, let Steam's downloads finish, and leave the desktop alone while it runs: about 35 minutes for off vs. Steam recording, about 50 with Nightcap. It brings the games to the front: a key you press, or a window you raise, while it runs can throw a pass off.

```
e2e/overhead --nightcap "<command that starts Nightcap>" --nightcap-root <its root>
```

It runs the CS2 FPS Benchmark workshop map and Quake II RTX (free, app 1089130), 3 rounds each of recording off / Steam recording / Nightcap. It switches Steam recording by restarting Steam, and at the end puts Steam recording back as you had it. If the run is killed hard, `e2e/overhead --restore` puts Steam back. The report lands in `$NC_E2E_ROOT/overhead/<timestamp>/report.md`. The budget is informative: a `MISS` is a finding, not a blocker.

Needs, once: CS2 and Quake II RTX installed in a Steam library, and a subscription to the CS2 FPS Benchmark workshop map. With `--benchmarks cs2,wukong` it runs the Black Myth: Wukong Benchmark Tool instead, clicking through its title, menu and Confirm with a virtual mouse and keyboard. The Wukong tool's settings are in `b1/Saved/Config/Windows/GameUserSettings.ini` (`UISettingData`): VSync off and the frame rate uncapped are its defaults; frame generation (`InsertFrame`) was turned off there on 2026-12-21, so the frame times are rendered frames.

Before each run: the ultrawide is the primary display (after the 2026-12-26 reboot the small one was, and Wukong opened there), the screen doesn't lock while the run goes (the agent wraps it in `kde-inhibit --screenSaver`), and after a graphics driver update each game has been launched once so Steam's "Processing Vulkan shaders" is done. Steam records CS2 but not the Wukong tool (its overlay delivers no video there), so Wukong's off vs. Steam recording is the run's noise; it still counts for Nightcap.

## Linux and Windows: a real Discord call

The e2e run fakes voice chat with a stand-in named `Discord`. This check uses the real one.

1. Start Nightcap with its default Track setup. Join a Discord voice channel with at least one friend who talks.
2. Play any Game for about 5 minutes. Talk yourself, let the friend talk, and play some music in a browser or player.
3. Open the Recording in SteamReplay (a volume per Track) or with `ffprobe` and a player that picks audio streams (`mpv --aid=N`).

Pass when:

- the **Voice track** holds the friend and nothing else: no game sound, no music, not your own voice coming back;
- the **Mic track** holds your voice, at a normal level, without the friend's voice leaking in through your headset;
- the **Game track** holds the game only, and the **Other track** the music;
- the **Mix** holds all of them, and nobody is heard twice (no echo between the Voice track and the Mix).

Note the Discord build (stable, Canary, browser, Vesktop) and, on Linux, whether it ran as a Flatpak: those change the process Nightcap has to find.

## Windows: the clean Mic track by ear

Nightcap cleans the microphone by default. The tests judge that with synthetic speech; how a real voice and a real keyboard sound is judged by ear, on a Windows PC, before the first normal release (nicojeske/nightcap#76). Use a beta.

1. With **Clean up the microphone** on (Audio tracks), record a Game for about 5 minutes: talk, type, click, laugh, shout.
2. Turn it off, start the Game again and record about a minute of the same.
3. Listen to the **Mic track** of both Recordings.

Listen for clicks while you talk, shouts and laughs that are cut off, and a volume that pumps or is too loud. A few known things aren't bugs: faint clicks stay, pauses are quiet rather than silent, and the volume takes about 30 s of speech to settle.

Report the microphone, the headset's software (whether it cleans the mic itself) and what you heard.

## Windows: an evening of play

The Windows VM has no GPU, so it gives no overhead numbers and never touches NVENC. This check covers both.

1. Install Nightcap from its installer on the Windows PC (NVIDIA GPU), as a friend would, and let it start with the system.
2. Play an evening as usual: several Games, at least one fast-paced one, with Nightcap recording in the background and Steam recording off.
3. Afterwards check that:
   - **no stutter**: the Games felt as smooth as without Nightcap. If something stuttered, note the Game, when, and whether it went away with Nightcap closed;
   - **NVENC works**: Nightcap's log names the NVENC encoder, and Task Manager's GPU page shows "Video Encode" load while a Game runs. The footage is HEVC or AV1 from `hevc_nvenc` / `av1_nvenc` (`ffprobe` shows the codec);
   - **every Game got a Recording**: one `bg_<appid>_<time>` folder per Game run, and SteamReplay lists them.

Report the GPU, the driver version, the Games played, and anything that stuttered.

## Windows: nobody is heard twice

Nightcap captures sound per process. On the builds it was written against, a capture hears its process and that one's direct children; Windows' documentation says the whole process tree. Where a build hears the whole tree, a launcher or a browser with helpers several levels deep could be recorded twice. During the Discord call above, listen to the Game, Voice and Other tracks for a doubled (louder, slightly echoing) source, and report the Windows build number if there is one.

## Known limits

Accepted for the MVP; nothing to report unless one behaves differently.

- **Windows, Other track:** sounds of the processes the Game or a voice app was started by (`steam.exe`, Explorer, game launchers) and Windows' system sounds are not on it.
- **HDR:** SDR games' frames pass through the same GPU pass as HDR ones. On a Windows HDR desktop an SDR game's white comes out slightly dimmed.
- **Linux, a game with two Vulkan windows:** a launcher window that stays open but stops drawing isn't replaced by a Game window of the same size or smaller. A game that draws with two Vulkan devices at once can have its recording restart between them.

## Windows: HDR games and the NVENC encoders

The Windows VM can't present HDR and has no NVENC, so nothing checks either there. On a Windows PC with an NVIDIA GPU and an HDR display (Windows' "Use HDR" on):

1. Play an HDR game for a few minutes, and an SDR game. Nightcap's log says "the window is on an HDR display" for both (Windows can't tell Nightcap whether a window itself is HDR).
2. Watch both Recordings: nothing is washed out, too dark or clipped to white, colours look as in the game, and bright highlights keep detail. The SDR game's white may look slightly dimmer than on screen (highlights roll off above 75 % of white).
3. In the window's Video section, AV1 is offered on an RTX 40 or newer and shown disabled with "needs RTX 40 or newer" otherwise. Record a minute with it, and one with each Quality: `ffprobe` shows `av1` or `hevc`, `bt709` for colour space, transfer and primaries, and High's files are about three times Low's in a busy game.

## Linux: an HDR game on the real desktop

With HDR on in Plasma, play a game that presents HDR (`DXVK_HDR=1` or a native HDR game; scRGB too if one offers it) and watch its Recording: the same pass criteria as above.
