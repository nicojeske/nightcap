# Nightcap

Records your Steam games in the background, for our group: each Game run becomes a Recording with the game, your mic, voice chat and everything else on their own Tracks. You find the good Moments and cut clips in SteamReplay.

Code and issues live at **<https://git.nicojeske.de/nicojeske/nightcap>**. The GitHub repository is a mirror that builds and hosts the releases.

## Install

From [Releases](https://github.com/nicojeske/nightcap/releases/latest):

- **Windows:** run `Nightcap_*_x64-setup.exe`. It installs for you alone, without an admin prompt. It isn't signed, so SmartScreen asks first (More info, Run anyway).
- **Linux:** make `Nightcap_*_amd64.AppImage` executable and run it. Needs glibc 2.43 or newer and an NVIDIA card with driver 570 or newer.

How releases are made: [docs/releasing.md](docs/releasing.md). Licence: GPL-3.0-only; the packages include a GPL build of FFmpeg.
