# Write Steam's recording layout into our own root, with Nightcap writing the manifest

Nightcap writes each Recording exactly the way Steam recording does: a `video/bg_<appid>_<UTC timestamp>/` folder with 3 s DASH chunks (`init-streamK.m4s`, `chunk-streamK-NNNNN.m4s`) and a `session.mpd`. Stream 0 is video and stream 1 the Mix, so SteamReplay reads it with no changes. Streams 2 to 5 carry the Game, Mic, Voice and Other Tracks, always all four. We chose Steam's layout over our own container because SteamReplay's whole reader (inventory, timeline mapping, join, preview, export) works on it today. Using the extra Tracks is a small change to that reader rather than a new one. The folder sits in Nightcap's own root (shaped like `gamerecordings`) instead of Steam's, so Steam's rotation can't touch it and the user can put it on any disk. A pointer file tells SteamReplay where the root is.

FFmpeg's dash muxer writes the chunks, but Nightcap writes `session.mpd` itself, after every chunk and every trim, as a tmp file plus a rename. Steam does the same, and it is the only way to rewrite `startNumber` and `Period start` when the Buffer trims (Steam's convention, which generic DASH players understand) and to give HEVC an `hev1` codecs string without racing a muxer that rewrites its own manifest every 3 s.

## Considered Options

- **Our own segmented container** (fMP4 or MKV holding all Tracks per file): cleaner, and per-Track export is simpler, but SteamReplay needs a whole new reader before it can show anything.
- **Writing into Steam's `gamerecordings`**: works in SteamReplay unchanged, but ties us to Steam's account folder and drive, and nobody knows whether Steam's rotation touches folders it didn't write.
- **Letting the muxer own `session.mpd`** (`window_size`, `hvc1` tag): no manifest code of our own, but the start never moves on a trim, and it only works if MSE accepts `hvc1`.

## Consequences

- The format is a contract with SteamReplay, written down in [`docs/format.md`](../format.md) and versioned in each Recording's `nightcap.json`. There is no shared crate and no shared fixture.
- Folder names must stay suffix-free, or SteamReplay skips them. When two Recordings would get the same second, Nightcap waits instead.
