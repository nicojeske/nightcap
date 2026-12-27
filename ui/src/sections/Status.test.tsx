import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { Status } from "./Status";

const render = (status: Parameters<typeof Status>[0]["status"]) =>
  renderToStaticMarkup(<Status status={status} highlight={null} onGo={() => {}} onOpenLog={() => {}} />);

describe("Status", () => {
  it("waits for a game", () => {
    expect(render({ recording: null, warnings: [] })).toContain("Waiting for a game");
  });
  it("shows what is being recorded", () => {
    const html = render({ recording: { appid: 1, game: "Portal 2", seconds: 4320 }, warnings: [] });
    expect(html).toContain("Recording <b>Portal 2</b> for 1 h 12 min");
  });
  it("has a card per warning with its reason, its action and the log", () => {
    const html = render({
      recording: null,
      warnings: [{ id: "disk", section: "buffer", title: "Disk almost full", body: "Why.", action: { label: "Change limits", section: "buffer" } }],
    });
    for (const text of ["Disk almost full", "Why.", "Change limits", "Open log"]) expect(html).toContain(text);
  });
});
