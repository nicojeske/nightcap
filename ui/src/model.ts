// What the window works out for itself.
import type { SectionId, Warning } from "./api";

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

/** The sections that need a look. */
export function dotted(warnings: Warning[]): Set<SectionId> {
  return new Set(warnings.flatMap((w) => [w.section, "status" as const]));
}
