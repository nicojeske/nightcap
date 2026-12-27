import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { Status } from "./Status";

type Shown = Parameters<typeof Status>[0]["status"];
const render = (status: Omit<Shown, "probe"> & Partial<Pick<Shown, "probe">>) =>
  renderToStaticMarkup(<Status status={{ probe: null, ...status }} highlight={null} onGo={() => {}} onOpenLog={() => {}} />);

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
    expect(render({ recording: null, warnings: [], probe })).toContain("RTX 4080, HEVC and AV1");
    const none = { gpu: null, hevc: false, av1: false };
    expect(render({ recording: null, warnings: [], probe: none })).toContain("no NVENC");
  });
  it("has a card per warning with its reason, its action and the log", () => {
    const html = render({
      recording: null,
      warnings: [{ id: "disk", section: "buffer", title: "Disk almost full", body: "Why.", action: { label: "Change limits", section: "buffer" } }],
    });
    for (const text of ["Disk almost full", "Why.", "Change limits", "Open log"]) expect(html).toContain(text);
  });
});
