import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { BufferInfo } from "../api";
import { BufferSettings } from "./Buffer";

const held = { appid: 730, game: "CS2", start: 1_798_398_000, bytes: 2e9, running: false };
const info: BufferInfo = {
  recordings: [
    { ...held, name: "a", seconds: 600 },
    { ...held, name: "b", game: "Portal 2", appid: 620, seconds: 1200, running: true },
  ],
  seconds: 1800,
  bytes: 4e9,
  hours: 6,
  gb: 64,
  root: "/disk/nightcap",
  missing: false,
  moving: null,
};
const render = (change: Partial<Parameters<typeof BufferSettings>[0]> = {}) =>
  renderToStaticMarkup(
    <BufferSettings
      info={info}
      draft={null}
      preview={null}
      target={null}
      error={null}
      onDraft={() => {}}
      onApply={() => {}}
      onPick={() => {}}
      onChange={() => {}}
      onCancelChange={() => {}}
      onOpen={() => {}}
      {...change}
    />,
  );

describe("Buffer & storage", () => {
  it("shows what is held against the limits, and the floor", () => {
    const html = render();
    for (const text of ["CS2", "Portal 2", "30 min · 4.0 GB in the Buffer", "limit 6 h / 64 GB", "keeps 10 GB free", "/disk/nightcap"])
      expect(html).toContain(text);
    expect(html).not.toContain("Apply");
    expect(html).not.toContain("missing");
  });
  it("paints what a lower limit would delete and says how much", () => {
    const html = render({ draft: { hours: "0.25", gb: "64" }, preview: { cuts: { a: 600, b: 300 }, bytes: 2.5e9 } });
    expect(html).toContain("Apply and delete 2.5 GB");
    expect(html).toContain('class="cut" style="width:100%"');
    expect(html).toContain('class="cut" style="width:25%"');
    expect(html).toContain("Cancel");
  });
  it("applies a change that deletes nothing without saying so", () => {
    expect(render({ draft: { hours: "8", gb: "64" }, preview: { cuts: {}, bytes: 0 } })).toContain(">Apply</button>");
  });
  it("offers to move or discard the finished footage for a new location", () => {
    const html = render({ target: "/big" });
    for (const text of ["/big", "Move", "Discard 2.0 GB"]) expect(html).toContain(text);
  });
  it("strikes through a location that isn't there", () => {
    expect(render({ info: { ...info, missing: true } })).toContain('class="missing">/disk/nightcap');
  });
});
