# The format contract

What Nightcap writes to disk and SteamReplay reads. **Format version 1.** Each side tests against this document with its own tests; the two programs are never run against each other. The reasons are in [ADR 0002](adr/0002-write-steams-recording-layout-into-our-own-root.md); the terms (Recording, Track, Mix, Marker) are [the glossary's](../GLOSSARY.md).

"Writer" is Nightcap, "reader" is SteamReplay or anything else that reads the footage. A reader ignores files, JSON fields, XML elements and XML attributes it doesn't know.

## Pointer file

Says where the root is. It is not the settings file.

| OS | Path |
|---|---|
| Linux | `$XDG_CONFIG_HOME/nightcap/root` (`~/.config/nightcap/root` if unset) |
| Windows | `%APPDATA%\Nightcap\root` |

- UTF-8 without a BOM. One line: the root's absolute path in the OS's own notation (no quotes, no escaping, no `file://`), ended by a newline.
- A reader strips the trailing line ending (`\n` or `\r\n`) and takes the rest as the path, spaces included.
- The writer writes it at every start and when the root changes, as a temporary file plus a rename.
- No pointer file means there is no Nightcap footage on this PC. A path that doesn't exist means the root's disk is unplugged or gone.

## Root

Shaped like Steam's `gamerecordings`, never inside Steam's own folder:

```
<root>/
  video/bg_<appid>_<YYYYMMDD_HHMMSS>/                  one folder per Recording
  timelines/timeline_<appid><YYYYMMDD_HHMMSS>.json     its Markers
```

The default root is `$XDG_DATA_HOME/nightcap` (`~/.local/share/nightcap` if unset) on Linux and `%LOCALAPPDATA%\Nightcap` on Windows. The user can change it, so a reader always goes through the pointer file.

## The Recording folder

`video/bg_<appid>_<YYYYMMDD_HHMMSS>/`

- `<appid>` is the Game's 32-bit appid in unsigned decimal. A non-Steam shortcut's is `crc32(exe + name) | 0x80000000`, never the 64-bit or the signed form.
- `<YYYYMMDD_HHMMSS>` is the **UTC** time of the first chunk (the Recording's first frame), with the fraction of a second cut off.
- The name is exactly `^bg_\d+_\d{8}_\d{6}$` and **never carries a suffix**: SteamReplay skips folders with one. If the folder for that second exists, the writer waits a second and uses the new time.
- The name never changes, also when the oldest footage is trimmed.

Its files:

| File | What |
|---|---|
| `init-stream0.m4s` .. `init-stream5.m4s` | each stream's init segment |
| `chunk-stream<K>-<NNNNN>.m4s` | stream K's chunk number N, 5 digits, from `00001` |
| `session.mpd` | the manifest |
| `nightcap.json` | what Nightcap knows about the Recording |

While it is being written the folder also holds temporary files: `*.m4s.tmp` (a chunk in progress), `session.mpd.tmp`, `nightcap.json.tmp` and files whose name starts with `.` (the dash muxer's own: its manifest, and the names it writes chunks under, left behind empty). A reader ignores them all. A finished Recording has none. A folder without any chunk has no footage yet.

## Streams

A Recording always has these six streams, each in its own init segment and chunks:

| Stream | Holds |
|---|---|
| 0 | video |
| 1 | the **Mix** |
| 2 | the **Game** Track |
| 3 | the **Mic** Track |
| 4 | the **Voice** Track |
| 5 | the **Other** Track |

- **Video:** HEVC with the `hev1` sample entry (never `hvc1`), or AV1 (`av01`). H.264 (`avc1`) comes only from e2e builds. The Game window's own size, 60 frames per second (constant), SDR BT.709 8-bit.
- **Every Track** (streams 1 to 5): AAC-LC, 48 kHz, stereo, 128 kbit/s. A Track whose source is absent holds silence; it is never left out.
- The **Mic** Track is cleaned (noise and clicks reduced, the volume evened out) unless the user turned that off. Nothing in the Recording says which, and both sides of a cleaned Mic Track are the same.
- The **Mix** is the other four Tracks mixed together.

## Chunks

- Fragmented MP4 as FFmpeg's `dash` muxer writes it. A stream plays as its init segment followed by its chunks in number order.
- Each chunk is 3 s; only the last chunk of a Recording may be shorter. Every video chunk starts with a keyframe.
- Chunk N of every stream covers the same time, from `(N - 1) * 3` s after the Recording's start. Its media timestamps say so too: trimming never rewrites a chunk or renumbers one.
- A chunk appears under its final name only when complete (written as `.m4s.tmp`, then renamed).
- The numbers on disk are contiguous, and a finished Recording has the same numbers in all six streams. While one is being written, a stream can be a chunk ahead of another.

## `session.mpd`

Nightcap writes it itself, in the shape of Steam's. It is rewritten after every finished chunk and after every trim, always as `session.mpd.tmp` plus a rename, so a reader never sees half a manifest.

- `type="static"`, also while the Recording is running.
- `mediaPresentationDuration`: the length of the footage **on disk** (trimmed footage not counted), as an ISO 8601 duration to the millisecond (`PT1H19M2.253S`).
- `maxSegmentDuration="PT3.0S"`, `minBufferTime="PT6.0S"`.
- One `Period`, `id="0"`. Its `start` is where the first chunk on disk sits in the Recording: `(startNumber - 1) * 3` s.
- Six `AdaptationSet`s in stream order, `id` 0 to 5, each with one `Representation` of the same `id`. So the Mix is the first audio representation.
- Every `Representation` has a `SegmentTemplate` with `timescale="1000000"`, `duration="3000000"`, `initialization="init-stream$RepresentationID$.m4s"`, `media="chunk-stream$RepresentationID$-$Number%05d$.m4s"` and `startNumber` = the number of the first chunk on disk.
- `bandwidth` is the video's target bit rate, and `128000` for a Track.

The writer's XML is compared as XML: whitespace and attribute order don't matter.

### Codecs string

Never empty, and built from the encoder's parameters (the codec configuration in the init segment), not fixed per codec:

| Codec | Form | Example |
|---|---|---|
| HEVC | `hev1.<profile_idc>.<compatibility flags, bit-reversed, hex>.<L or H (tier)><level_idc>` then each constraint byte in hex, trailing zero bytes left out; a non-zero profile space puts `A`, `B` or `C` before `profile_idc` | Main, Main tier, level 4.1, flags `0x60000000`, constraint bytes `B0 00 ..`: `hev1.1.6.L123.B0` |
| AV1 | `av01.<seq_profile>.<seq_level_idx, 2 digits><M or H (tier)>.<bit depth, 2 digits>` | Main profile, level 4.1, Main tier, 8-bit: `av01.0.09M.08` |
| H.264 | `avc1.` then `profile_idc`, the constraint byte and `level_idc`, two hex digits each | High, level 4.2: `avc1.64002a` |
| AAC-LC | `mp4a.40.2` | |

### "Still recording"

While a Recording runs, the manifest is rewritten every 3 s. A `session.mpd` whose modification time is **less than 5 s old** means the Recording may still be growing; a reader then leaves out the newest chunk. Older than that, the Recording is finished (or its writer died, and the next start of Nightcap repairs the manifest from the chunks on disk).

## Trimming

The Buffer deletes footage while readers may be looking.

- Only whole chunk numbers go, from all six streams, from the **oldest end** of the oldest Recording. There is never a gap in the middle.
- A trimmed Recording keeps its folder name, its init segments, its `nightcap.json` and its chunk numbers. `session.mpd` is rewritten with the new `startNumber`, `Period start` and duration.
- With its last chunk the folder is removed, and its timeline file with it.
- Markers in trimmed footage are removed from the timeline file.

A reader takes what footage exists from the chunk files, not from the manifest, which may be one chunk or one trim behind them. The first chunk on disk starts `Period start + (its number - startNumber) * 3` s after the Recording's start. A file may disappear between being listed and being read.

## `nightcap.json`

In the Recording folder, written when the Recording starts (before its first `session.mpd`) and not changed after. UTF-8 JSON:

| Field | Type | What |
|---|---|---|
| `format` | integer | the format version of this document: `1` |
| `nightcap` | string | the version of Nightcap that wrote the Recording |
| `appid` | integer | the 32-bit appid, as in the folder name |
| `game` | string | the Game's name (also a shortcut's) |
| `start` | string | UTC time of the first frame, `YYYY-MM-DDTHH:MM:SS.sssZ`; to the second it is the folder name's time |
| `streams` | object | stream number (as a string) to its content: `{"0": "video", "1": "Mix", "2": "Game", "3": "Mic", "4": "Voice", "5": "Other"}` |
| `videoBitrate` | integer | the video's target bit rate in bits per second, `bandwidth` in `session.mpd`; an average over the Recording (VBR), not a rate every segment has; absent in Recordings of earlier builds |

### Format version

A reader that finds a `format` it doesn't know, or no readable `nightcap.json`, uses **video and the Mix only** (streams 0 and 1) and shows the Recording like one of Steam's. So the folder name, the chunk names, `session.mpd` and streams 0 and 1 stay as they are in every version.

`format` versions the whole contract, the pointer file and timeline included. A change goes up by one when a reader built for the current version would get something wrong: a file, field or rule it uses is renamed, removed or changes meaning, or a stream holds something else. Adding a file or field that such a reader can ignore doesn't bump it. The bump is made in this document, in the same change as the writer. Recordings of older versions stay in the Buffer, so a reader keeps reading them.

## Timeline file (Markers)

`timelines/timeline_<appid><YYYYMMDD_HHMMSS>.json`, one per Recording, with `<appid>` and the timestamp exactly as in the Recording's folder name (no separator between them). Steam's format:

| Field | Type | What |
|---|---|---|
| `daterecorded` | string | the folder name's time in Unix seconds |
| `starttime` | string | `"0"` |
| `entries` | array | the Markers, in no promised order; may be empty |
| `endtime` | string | milliseconds from the Recording's start to the end of its footage when the file was written, never less than any entry's `time` |

Each entry:

| Field | Type | What |
|---|---|---|
| `time` | string | milliseconds since the Recording's start (the start of chunk 1, also after a trim) |
| `type` | string | `usermarker` (the Marker hotkey) or `achievement` |
| `achievement_name` | string | `achievement` only: Steam's API name |
| `title` | string | `achievement` only: the display name |

- The file exists once the Recording has had a Marker. No file means no Markers.
- It is rewritten after every Marker, as a temporary file plus a rename. An achievement Marker can arrive up to 5 minutes after the Recording stopped.
- A Marker's place in the footage on disk is `time / 1000` minus the start of the first chunk on disk (see Trimming). Markers in trimmed footage are removed, and the file goes with its Recording.
- Markers are kept only here, not in `nightcap.json`.

## Example: a two-chunk Recording

A 5.5 s Recording of appid 4000001 at 1920x1080, HEVC, started at 19:30:05.120 UTC on 2026-12-27, with one Marker from the Marker hotkey and one achievement.

```
<root>/
  video/bg_4000001_20261227_193005/
    init-stream0.m4s  chunk-stream0-00001.m4s  chunk-stream0-00002.m4s
    init-stream1.m4s  chunk-stream1-00001.m4s  chunk-stream1-00002.m4s
    init-stream2.m4s  chunk-stream2-00001.m4s  chunk-stream2-00002.m4s
    init-stream3.m4s  chunk-stream3-00001.m4s  chunk-stream3-00002.m4s
    init-stream4.m4s  chunk-stream4-00001.m4s  chunk-stream4-00002.m4s
    init-stream5.m4s  chunk-stream5-00001.m4s  chunk-stream5-00002.m4s
    session.mpd
    nightcap.json
  timelines/
    timeline_400000120261227_193005.json
```

`session.mpd`:

```xml
<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:xlink="http://www.w3.org/1999/xlink" xsi:schemaLocation="urn:mpeg:DASH:schema:MPD:2011 http://standards.iso.org/ittf/PubliclyAvailableStandards/MPEG-DASH_schema_files/DASH-MPD.xsd" profiles="urn:mpeg:dash:profile:isoff-live:2011" type="static" mediaPresentationDuration="PT5.5S" maxSegmentDuration="PT3.0S" minBufferTime="PT6.0S">
    <Period id="0" start="PT0.0S">
        <AdaptationSet id="0" contentType="video" startWithSAP="1" segmentAlignment="true" bitstreamSwitching="true" maxWidth="1920" maxHeight="1080">
            <Representation id="0" mimeType="video/mp4" codecs="hev1.1.6.L123.B0" bandwidth="6220800" width="1920" height="1080">
                <SegmentTemplate timescale="1000000" duration="3000000" initialization="init-stream$RepresentationID$.m4s" media="chunk-stream$RepresentationID$-$Number%05d$.m4s" startNumber="1"/>
            </Representation>
        </AdaptationSet>
        <AdaptationSet id="1" contentType="audio" startWithSAP="1" segmentAlignment="true" bitstreamSwitching="true">
            <Representation id="1" mimeType="audio/mp4" codecs="mp4a.40.2" bandwidth="128000" audioSamplingRate="48000">
                <AudioChannelConfiguration schemeIdUri="urn:mpeg:dash:23003:3:audio_channel_configuration:2011" value="2"/>
                <SegmentTemplate timescale="1000000" duration="3000000" initialization="init-stream$RepresentationID$.m4s" media="chunk-stream$RepresentationID$-$Number%05d$.m4s" startNumber="1"/>
            </Representation>
        </AdaptationSet>
        <!-- AdaptationSets 2 to 5 (Game, Mic, Voice, Other): the same as 1, with their own id and Representation id -->
    </Period>
</MPD>
```

`nightcap.json`:

```json
{
  "format": 1,
  "nightcap": "0.1.0",
  "appid": 4000001,
  "game": "Nightcap Fake Game",
  "start": "2026-12-27T19:30:05.120Z",
  "streams": {"0": "video", "1": "Mix", "2": "Game", "3": "Mic", "4": "Voice", "5": "Other"},
  "videoBitrate": 6220800
}
```

`timeline_400000120261227_193005.json`:

```json
{
  "daterecorded": "1798399805",
  "starttime": "0",
  "entries": [
    {"time": "2150", "type": "usermarker"},
    {"time": "3880", "type": "achievement", "achievement_name": "ACH_FIRST_WIN", "title": "First Win"}
  ],
  "endtime": "5500"
}
```

**After the Buffer trimmed chunk 1:** the six `chunk-stream<K>-00001.m4s` are gone. In `session.mpd`, every `startNumber` is `2`, the `Period start` is `PT3.0S` and `mediaPresentationDuration` is `PT2.5S`. The hotkey Marker (2150 ms) is gone from the timeline; the achievement stays at `"3880"` and now sits 0.88 s into the footage.
