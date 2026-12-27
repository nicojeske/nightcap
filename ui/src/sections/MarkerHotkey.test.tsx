import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Marker } from "../api";
import { MarkerForm } from "./MarkerHotkey";

const render = (marker: Partial<Marker>) =>
  renderToStaticMarkup(
    <MarkerForm
      marker={{ kind: "windows", hotkey: null, active: null, from_steam: false, sound: true, command: "nightcap marker", last_command: null, command_seen: false, ...marker }}
      onKey={() => {}}
      onClear={() => {}}
      onConfirm={() => {}}
      onSound={() => {}}
      onCopy={() => {}}
    />,
  );

describe("Marker hotkey", () => {
  it("has a press-a-combination field with clear on Windows", () => {
    const html = render({ hotkey: "Ctrl+PAD_MINUS", active: "Ctrl+PAD_MINUS" });
    expect(html).toContain("Ctrl+Num -");
    expect(html).toContain("Clear");
    expect(html).toContain("no Track");
  });
  it("suggests Steam's key for the desktop to confirm", () => {
    const html = render({ kind: "portal", hotkey: "F9" });
    for (const text of ["Not set", "Confirm with KDE", "F9"]) expect(html).toContain(text);
    expect(render({ kind: "portal", hotkey: "F9", active: "F9" })).not.toContain("Confirm with KDE");
  });
  it("explains the desktop's own shortcuts without a portal", () => {
    const html = render({ kind: "command" });
    for (const text of ["nightcap marker", "Copy", "Last Marker received", "none since"]) expect(html).toContain(text);
  });
});
