import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { VideoInfo } from "../api";
import { VideoSettings } from "./Video";

const info: VideoInfo = {
  quality: "standard",
  codec: "hevc",
  av1: true,
  width: 1920,
  height: 1080,
  game_window: false,
  gb_per_hour: { low: 1.69, standard: 3.09, high: 4.49 },
};
const render = (change: Partial<VideoInfo> = {}) =>
  renderToStaticMarkup(<VideoSettings info={{ ...info, ...change }} onChange={() => {}} />);

describe("Video", () => {
  it("offers the three qualities with what an hour takes", () => {
    const html = render();
    for (const text of ["Low", "Standard", "High", "1.7 GB", "3.1 GB", "4.5 GB", "1080p"]) expect(html).toContain(text);
    expect(html).toContain('aria-pressed="true">Standard');
  });
  it("says whose size the estimate is for", () => {
    expect(render({ game_window: true, width: 5120, height: 1440 })).toContain("5120×1440");
  });
  it("says that changes wait for the next Recording", () => {
    expect(render()).toContain("Changes apply from the next Recording.");
  });
  it("offers AV1 where it opens", () => {
    const html = render({ codec: "av1" });
    expect(html).not.toContain("disabled");
    expect(html).not.toContain("needs RTX 40");
  });
  it("shows AV1 disabled with the reason elsewhere, and HEVC as what is recorded", () => {
    const html = render({ av1: false, codec: "av1" });
    expect(html).toContain("needs RTX 40 or newer");
    const radio = (codec: string) => html.match(/<input[^>]*>/g)!.find((i) => i.includes(`value="${codec}"`));
    expect(radio("av1")).toContain('disabled=""');
    expect(radio("hevc")).toContain('checked=""');
  });
});
