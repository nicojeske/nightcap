"""Reading a Recording the way a user (or SteamReplay) finds it on disk.

A Recording is a folder `<root>/video/bg_<appid>_<YYYYMMDD_HHMMSS>/` in Steam's DASH layout:
`init-streamK.m4s` + `chunk-streamK-NNNNN.m4s` (3 s) per stream, `session.mpd`, and Nightcap's
`nightcap.json`. Stream 0 is video, 1 the Mix, 2 Game, 3 Mic, 4 Voice, 5 Other. The contract is
`docs/format.md`.
"""

from __future__ import annotations

import json
import re
import subprocess
import xml.etree.ElementTree as ET
from dataclasses import dataclass
from datetime import UTC, datetime
from functools import cached_property
from pathlib import Path

NAME = re.compile(r"bg_(\d+)_(\d{8}_\d{6})")
CHUNK = re.compile(r"chunk-stream(\d+)-(\d{5})\.m4s")
FORMAT_VERSION = 1  # docs/format.md
INIT_NAME = "init-stream$RepresentationID$.m4s"
MEDIA_NAME = "chunk-stream$RepresentationID$-$Number%05d$.m4s"
STREAMS = {0: "video", 1: "Mix", 2: "Game", 3: "Mic", 4: "Voice", 5: "Other"}
TRACK_ROLES = {2: "game", 3: "mic", 4: "voice", 5: "other"}  # fakeapp's role on each Track
MPD_NS = {"d": "urn:mpeg:dash:schema:mpd:2011"}


def iso_duration(s: str) -> float:
    """PT1H2M3.5S -> seconds."""
    m = re.fullmatch(r"PT(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?", s)
    if not m:
        raise ValueError(f"not a duration: {s!r}")
    h, mi, se = m.groups()
    return int(h or 0) * 3600 + int(mi or 0) * 60 + float(se or 0)


def recordings(root: Path) -> list[Recording]:
    """Every folder under `<root>/video` that looks like a Recording (`bg_...`), oldest name first."""
    video = root / "video"
    if not video.is_dir():
        return []
    return [Recording(d) for d in sorted(video.iterdir()) if d.is_dir() and d.name.startswith("bg_")]


@dataclass
class Representation:
    id: int
    content: str
    mime: str
    codecs: str
    timescale: int
    duration: int  # segment duration in timescale units
    start_number: int
    init: str
    media: str


class Recording:
    def __init__(self, path: Path):
        self.path = path

    def __repr__(self) -> str:
        return f"Recording({self.path.name})"

    # --- the folder -------------------------------------------------------------------------

    @property
    def appid(self) -> int | None:
        m = NAME.fullmatch(self.path.name)
        return int(m.group(1)) if m else None

    @property
    def start(self) -> datetime | None:
        """The folder name's timestamp, which is UTC."""
        m = NAME.fullmatch(self.path.name)
        return datetime.strptime(m.group(2), "%Y%m%d_%H%M%S").replace(tzinfo=UTC) if m else None

    @cached_property
    def info(self) -> dict | None:
        f = self.path / "nightcap.json"
        return json.loads(f.read_text()) if f.exists() else None

    def chunks(self, k: int) -> list[tuple[int, Path]]:
        out = []
        for f in self.path.iterdir():
            m = CHUNK.fullmatch(f.name)
            if m and int(m.group(1)) == k:
                out.append((int(m.group(2)), f))
        return sorted(out)

    # --- the manifest -----------------------------------------------------------------------

    @cached_property
    def mpd(self) -> ET.Element:
        return ET.parse(self.path / "session.mpd").getroot()

    @property
    def mpd_duration(self) -> float:
        return iso_duration(self.mpd.get("mediaPresentationDuration", "PT0S"))

    @property
    def period_start(self) -> float:
        period = self.mpd.find("d:Period", MPD_NS)
        return iso_duration(period.get("start", "PT0S")) if period is not None else 0.0

    @cached_property
    def representations(self) -> list[Representation]:
        out = []
        for aset in self.mpd.iterfind("d:Period/d:AdaptationSet", MPD_NS):
            for rep in aset.iterfind("d:Representation", MPD_NS):
                st = rep.find("d:SegmentTemplate", MPD_NS)
                if st is None:
                    st = aset.find("d:SegmentTemplate", MPD_NS)
                st_attr = st.attrib if st is not None else {}
                out.append(
                    Representation(
                        id=int(rep.get("id", "-1")),
                        content=aset.get("contentType", ""),
                        mime=rep.get("mimeType", aset.get("mimeType", "")),
                        codecs=rep.get("codecs", ""),
                        timescale=int(st_attr.get("timescale", "1")),
                        duration=int(st_attr.get("duration", "0")),
                        start_number=int(st_attr.get("startNumber", "1")),
                        init=st_attr.get("initialization", ""),
                        media=st_attr.get("media", ""),
                    )
                )
        return out

    # --- the streams ------------------------------------------------------------------------

    def stream_file(self, k: int, dest: Path) -> Path:
        """Stream k as one fragmented MP4 (its init segment plus its chunks, in order), in `dest`."""
        out = dest / f"stream{k}.mp4"
        if not out.exists():
            dest.mkdir(parents=True, exist_ok=True)
            tmp = out.with_suffix(".tmp")
            with open(tmp, "wb") as f:
                f.write((self.path / f"init-stream{k}.m4s").read_bytes())
                f.writelines(c.read_bytes() for _, c in self.chunks(k))
            tmp.rename(out)
        return out


def probe(path: Path) -> dict:
    """ffprobe's view of the first stream: codec, profile, rate, channels, start and duration."""
    r = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries",
         "stream=codec_name,codec_tag_string,profile,sample_rate,channels,width,height,r_frame_rate,start_time,duration:format=duration",
         "-of", "json", str(path)],
        capture_output=True, text=True, check=True,
    )  # fmt: skip
    j = json.loads(r.stdout)
    s = j["streams"][0] if j.get("streams") else {}
    s["format_duration"] = float(j.get("format", {}).get("duration", "nan"))
    return s


def bitstream_colours(video: Path) -> dict:
    """The colour tags the video's bitstream itself carries (ffprobe reads the container's before them)."""
    codec = probe(video)["codec_name"]
    bsf, fmt = {"hevc": ("hevc_mp4toannexb", "hevc"), "h264": ("h264_mp4toannexb", "h264"), "av1": ("null", "obu")}[
        codec
    ]
    raw = video.with_suffix(f".{fmt}")
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", "-i", video, "-c", "copy", "-bsf:v", bsf, "-frames:v", "5", "-f", fmt, raw],
        check=True,
    )  # fmt: skip
    r = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "stream=color_range,color_space,color_transfer,color_primaries",
         "-of", "json", str(raw)],
        capture_output=True, text=True, check=True,
    )  # fmt: skip
    return json.loads(r.stdout)["streams"][0]


def packet_times(path: Path) -> list[float]:
    """Presentation times (s) of the video packets, in presentation order."""
    r = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time", "-of", "csv=p=0",
         str(path)],
        capture_output=True, text=True, check=True,
    )  # fmt: skip
    return sorted(float(x) for x in r.stdout.split() if x and x != "N/A")
