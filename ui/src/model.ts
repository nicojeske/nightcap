// What the window works out for itself.
import type { Combination, Probe, SectionId, State, VideoPrefs, Warning } from "./api";

/** The warnings the window knows by name (crates/app/src/warnings.rs and steam_recording.rs). */
export const WARNING = { steamRecording: "steam-recording", noNvenc: "no-nvenc" };

export const SECTIONS: { id: SectionId; name: string }[] = [
  { id: "status", name: "Status" },
  { id: "video", name: "Video" },
  { id: "audio", name: "Audio tracks" },
  { id: "marker", name: "Marker hotkey" },
  { id: "games", name: "Games" },
  { id: "buffer", name: "Buffer & storage" },
];

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

export function addApp(apps: string[], name: string): string[] {
  const app = name.trim();
  return app && !apps.some((a) => same(a, app)) ? [...apps, app] : apps;
}

export function removeApp(apps: string[], name: string): string[] {
  return apps.filter((a) => a !== name);
}

/** The apps playing sound now that aren't on the list yet. */
export function offered(playing: string[], chosen: string[]): string[] {
  return playing.filter((p) => !chosen.some((c) => same(c, p)));
}

/** "12 min", "1 h 12 min", as the tray's menu says it. */
export function duration(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  const hours = Math.floor(minutes / 60);
  return hours ? `${hours} h ${minutes % 60} min` : `${minutes} min`;
}

const MODIFIER_CODES = /^(Control|Alt|Shift|Meta|OS)(Left|Right)?$/;

/** What a key press asks for: null while only modifiers are held, or Escape alone, which gives up. */
export function combination(event: {
  code: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
}): Combination | "cancel" | null {
  const { code, ctrlKey: ctrl, altKey: alt, shiftKey: shift, metaKey: meta } = event;
  if (MODIFIER_CODES.test(code)) return null;
  if (code === "Escape" && !ctrl && !alt && !shift && !meta) return "cancel";
  return { code, ctrl, alt, shift, meta };
}

const PAD: Record<string, string> = { MINUS: "-", PLUS: "+", MULTIPLY: "*", DIVIDE: "/", DECIMAL: ".", ENTER: "Enter" };

/** Nightcap's name of a hotkey (`Ctrl+PAD_MINUS`) as a person reads it (`Ctrl+Num -`). */
export function keyLabel(hotkey: string): string {
  // and a desktop's own words for a keypad key it has bound, "Num+-"
  return hotkey.replace(/PAD_(\w+)$/, (_, key: string) => `Num ${PAD[key] ?? key}`).replace(/Num\+(?=.)/, "Num ");
}

/** The sections that need a look. */
export function dotted(warnings: Warning[]): Set<SectionId> {
  return new Set(warnings.flatMap((w) => (w.quiet ? [w.section] : [w.section, "status" as const])));
}

/** "12.3 GB", as the Buffer counts (10^9 bytes); below 1 GB "512 MB". */
export function gigabytes(bytes: number): string {
  return bytes < 999_500_000 ? `${(bytes / 1e6).toFixed(0)} MB` : `${(bytes / 1e9).toFixed(1)} GB`;
}

const COLOURS = ["#3d6fe0", "#2a9d6f", "#8e59c9", "#c97a2b", "#c0507a", "#2c8fa8", "#7a8a2e", "#a8553c"];

/** Each Game's own colour in the Buffer strip, the same every time. */
export function gameColour(appid: number): string {
  return COLOURS[((appid % COLOURS.length) + COLOURS.length) % COLOURS.length];
}

/** What this PC records with, as the probe found it. */
export function encoder(probe: Probe | null): string {
  if (!probe) return "checking…";
  const codecs = [probe.hevc && "HEVC", probe.av1 && "AV1"].filter(Boolean).join(" and ") || "no NVENC";
  return probe.gpu ? `${probe.gpu}, ${codecs}` : codecs;
}

/** What this PC records with and how: the GPU, the codec that is used and the chosen quality. */
export function recordsWith(probe: Probe | null, video: VideoPrefs | null): string {
  if (!probe || !video || !(probe.hevc || probe.av1)) return encoder(probe);
  // AV1 falls back to HEVC where it doesn't open
  const codec = video.codec === "av1" && probe.av1 ? "AV1" : "HEVC";
  const quality = video.quality[0].toUpperCase() + video.quality.slice(1);
  return [probe.gpu, `${codec}, ${quality} quality`].filter(Boolean).join(", ");
}

/** The Marker hotkey in words. */
export function markerKey(marker: State["marker"]): string {
  if (!marker) return "checking…";
  if (marker.active) return keyLabel(marker.active);
  return marker.kind === "command" && marker.command_seen ? "your desktop's shortcut" : "not set";
}
