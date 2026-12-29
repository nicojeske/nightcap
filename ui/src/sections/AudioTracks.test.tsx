import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MicCleaning } from "./AudioTracks";

const render = (on: boolean) => renderToStaticMarkup(<MicCleaning on={on} onChange={() => {}} />);

describe("Audio tracks: cleaning the microphone", () => {
  it("is a switch that says what it does and when to turn it off", () => {
    expect(render(true)).toMatch(/<input type="checkbox" checked=""\/>\s*Clean up the microphone/);
    expect(render(true)).toContain(
      "Removes background noise, softens keyboard and mouse clicks and evens out your volume. Turn it off if other software already does this, such as NVIDIA Broadcast or EasyEffects.",
    );
  });
  it("shows that it is off", () => {
    expect(render(false)).not.toContain('checked=""');
  });
});
