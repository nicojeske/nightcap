import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { BufferInfo, Marker } from "../api";
import { ChecklistView } from "./Checklist";

type Props = Parameters<typeof ChecklistView>[0];

const status: Props["status"] = { recording: null, warnings: [], probe: { gpu: "RTX 4080", hevc: true, av1: true } };
const marker: Marker = {
  kind: "windows",
  hotkey: "Ctrl+F12",
  active: "Ctrl+F12",
  from_steam: true,
  sound: true,
  command: "nightcap marker",
  last_command: null,
  command_seen: false,
};
const buffer = { hours: 6, gb: 64, root: "/games/nightcap", missing: false } as BufferInfo;

const render = (over: Partial<Props> = {}) =>
  renderToStaticMarkup(
    <ChecklistView
      status={status}
      marker={marker}
      voice={["Discord"]}
      buffer={buffer}
      onGo={() => {}}
      onConfirm={() => {}}
      onDone={() => {}}
      {...over}
    />,
  );

const warning = (id: string, body: string) => ({ id, section: "status" as const, title: id, body, action: null });

/** The item's text and whether it is ticked. */
function item(html: string, name: string) {
  const found = [...html.matchAll(/<li class="(done|todo)">(.*?)<\/li>/g)].find((m) => m[2].includes(`<b>${name}</b>`));
  if (!found) throw new Error(`no item ${name}`);
  return { done: found[1] === "done", text: found[2] };
}

describe("first-run checklist", () => {
  it("asks to be checked once, with Done", () => {
    const html = render();
    expect(html).toContain("Check these once");
    expect(html).toContain(">Done</button>");
  });

  it("says in its heading whether Nightcap is recording", () => {
    const recording = { appid: 1, game: "G", seconds: 3 };
    expect(render({ status: { ...status, recording } })).toContain("Nightcap is recording. Check these once");
    expect(render()).toContain("Nightcap is ready. Check these once");
    const none = { ...status, warnings: [warning("no-nvenc", "No card.")] };
    expect(render({ status: none })).toContain("Nightcap can&#x27;t record yet. Check these once");
  });
  it("ticks Steam recording once it is off", () => {
    const off = item(render(), "Steam recording");
    expect(off.done).toBe(true);
    expect(off.text).toContain("Off");
    const on = item(render({ status: { ...status, warnings: [warning("steam-recording", "w")] } }), "Steam recording");
    expect(on.done).toBe(false);
    expect(on.text).toContain("Settings → Game Recording");
  });

  it("says the Marker hotkey was taken over from Steam", () => {
    const taken = item(render(), "Marker hotkey");
    expect(taken.done).toBe(true);
    expect(taken.text).toContain("taken over from Steam: Ctrl+F12");
    const own = item(render({ marker: { ...marker, from_steam: false } }), "Marker hotkey");
    expect(own.text).toContain("Ctrl+F12");
    expect(own.text).not.toContain("Steam");
  });

  it("has a way to choose a Marker hotkey when there is none", () => {
    const none = item(render({ marker: { ...marker, hotkey: null, active: null, from_steam: false } }), "Marker hotkey");
    expect(none.done).toBe(false);
    expect(none.text).toContain("no Marker hotkey yet");
    expect(none.text).toContain("Choose one");
    expect(none.text).not.toContain("Confirm with KDE");
  });

  it("offers KDE's dialog while a portal hasn't confirmed the key", () => {
    const portal: Marker = { ...marker, kind: "portal", active: null };
    const waiting = item(render({ marker: portal }), "Marker hotkey");
    expect(waiting.done).toBe(false);
    expect(waiting.text).toContain("taken over from Steam: Ctrl+F12");
    expect(waiting.text).toContain("Confirm with KDE");
    const bound = item(render({ marker: { ...portal, active: "Meta+F9" } }), "Marker hotkey");
    expect(bound.done).toBe(true);
    expect(bound.text).toContain("Meta+F9");
    expect(bound.text).not.toContain("Confirm with KDE");
  });

  it("names the voice-chat apps found, with the way to edit them", () => {
    const found = item(render({ voice: ["Discord", "Mumble"] }), "Voice chat");
    expect(found.done).toBe(true);
    expect(found.text).toContain("Discord, Mumble");
    expect(found.text).toContain("Edit");
    const none = item(render({ voice: [] }), "Voice chat");
    expect(none.done).toBe(false);
    expect(none.text).toContain("No voice-chat app");
  });

  it("says how much the Buffer keeps and where", () => {
    const kept = item(render(), "Buffer");
    expect(kept.done).toBe(true);
    expect(kept.text).toContain("6 hours and 64 GB");
    expect(kept.text).toContain("/games/nightcap");
    expect(kept.text).toContain("Change");
    const gone = item(render({ buffer: { ...buffer, missing: true } }), "Buffer");
    expect(gone.done).toBe(false);
  });

  it("shows what the probe found, or why there is no NVENC", () => {
    const found = item(render(), "Encoder");
    expect(found.done).toBe(true);
    expect(found.text).toContain("RTX 4080, HEVC and AV1");
    const probe = { gpu: null, hevc: false, av1: false };
    const none = item(render({ status: { recording: null, probe, warnings: [warning("no-nvenc", "No card.")] } }), "Encoder");
    expect(none.done).toBe(false);
    expect(none.text).toContain("No card.");
  });

  it("waits for what isn't known yet", () => {
    const html = render({ status: { ...status, probe: null }, marker: null, voice: null, buffer: null });
    for (const name of ["Marker hotkey", "Voice chat", "Buffer", "Encoder"]) {
      expect(item(html, name)).toMatchObject({ done: false });
      expect(item(html, name).text).toContain("checking…");
    }
  });
});
