import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { Status } from "./Status";

type Shown = Parameters<typeof Status>[0]["status"];
type Props = Parameters<typeof Status>[0];
const render = (status: Omit<Shown, "probe"> & Partial<Pick<Shown, "probe">>, over: Partial<Props> = {}) =>
  renderToStaticMarkup(
    <Status
      status={{ probe: null, ...status }}
      video={{ codec: "hevc", quality: "standard" }}
      marker={null}
      highlight={null}
      onGo={() => {}}
      onFollow={() => {}}
      onOpenLog={() => {}}
      {...over}
    />,
  );

describe("Status", () => {
  it("waits for a game", () => {
    expect(render({ recording: null, warnings: [] })).toContain("Waiting for a game");
  });
  it("shows what is being recorded", () => {
    const html = render({ recording: { appid: 1, game: "Portal 2", seconds: 4320 }, warnings: [] });
    expect(html).toContain("Recording <b>Portal 2</b> for 1 h 12 min");
  });
  it("says what the PC records with, once the probe has answered", () => {
    expect(render({ recording: null, warnings: [] })).toContain("Encoder: checking…");
    const probe = { gpu: "RTX 4080", hevc: true, av1: true };
    expect(render({ recording: null, warnings: [], probe })).toContain("RTX 4080, HEVC, Standard quality");
    const chosen = { video: { codec: "av1", quality: "high" } } as const;
    expect(render({ recording: null, warnings: [], probe }, chosen)).toContain("RTX 4080, AV1, High quality");
    const none = { gpu: null, hevc: false, av1: false };
    expect(render({ recording: null, warnings: [], probe: none })).toContain("no NVENC");
  });
  it("shows the Marker hotkey", () => {
    const marker = { kind: "windows", hotkey: "PAD_MINUS", active: "PAD_MINUS", from_steam: true, sound: true, command: "nightcap marker", command_seen: false } as const;
    expect(render({ recording: null, warnings: [] }, { marker })).toContain("Marker hotkey: Num -");
    const none = { ...marker, active: null };
    expect(render({ recording: null, warnings: [] }, { marker: none })).toContain("Marker hotkey: not set");
  });
  it("has a card per warning with its reason, its action and the log", () => {
    const html = render({
      recording: null,
      warnings: [{ id: "disk", section: "buffer", title: "Disk almost full", body: "Why.", action: { label: "Change limits", section: "buffer", url: null } }],
    });
    for (const text of ["Disk almost full", "Why.", "Change limits", "Open log"]) expect(html).toContain(text);
  });
  it("shows a quiet warning quietly", () => {
    const card = { id: "marker-hotkey", section: "marker", title: "Marker hotkey not set", body: "b", action: null } as const;
    expect(render({ recording: null, warnings: [{ ...card, quiet: true }] })).toContain('class="card quiet"');
    expect(render({ recording: null, warnings: [{ ...card, quiet: false }] })).not.toContain("quiet");
  });
});
