import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { AboutInfo } from "../api";
import { AboutSettings, RemoveQuestion } from "./About";

const info: AboutInfo = { autostart: true, removable: true, footage: 12_300_000_000 };
const render = (change: Partial<AboutInfo> = {}) =>
  renderToStaticMarkup(<AboutSettings info={{ ...info, ...change }} version="0.1.0" onAutostart={() => {}} onRemove={() => {}} />);

describe("About & updates", () => {
  it("shows the version and whether Nightcap starts with the system", () => {
    expect(render()).toContain("Nightcap 0.1.0");
    expect(render()).toMatch(/<input type="checkbox" checked=""\/>\s*Start with the system/);
    expect(render({ autostart: false })).not.toContain('checked=""');
  });
  it("offers removal only where Nightcap removes itself", () => {
    expect(render()).toContain("Remove Nightcap from this PC…");
    expect(render({ removable: false })).not.toContain("Remove Nightcap");
  });
  it("asks about the footage with its size, keeping it unless ticked", () => {
    const html = renderToStaticMarkup(<RemoveQuestion footage={info.footage} onRemove={() => {}} onCancel={() => {}} />);
    expect(html).toMatch(/Also\s+delete recordings \((<!-- -->)?12\.3 GB(<!-- -->)?\) and settings/);
    expect(html).not.toContain('checked=""');
  });
});
