import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { AboutInfo, UpdateStatus } from "../api";
import { AboutSettings, RemoveQuestion, UpdateSettings } from "./About";

const info: AboutInfo = { autostart: true, removable: true, footage: 12_300_000_000, unreachable: null };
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
  it("says that footage which can't be reached stays", () => {
    const question = <RemoveQuestion footage={0} unreachable="/mnt/big" onRemove={() => {}} onCancel={() => {}} />;
    expect(renderToStaticMarkup(question)).toContain("/mnt/big");
  });
});

const update: UpdateStatus = {
  supported: true,
  beta: false,
  checking: false,
  checked: true,
  available: null,
  install: null,
  error: null,
};
const renderUpdate = (change: Partial<UpdateStatus> = {}) =>
  renderToStaticMarkup(
    <UpdateSettings update={{ ...update, ...change }} onCheck={() => {}} onInstall={() => {}} onBeta={() => {}} />,
  );
const button = (html: string, text: string) => html.match(/<button[^>]*>[^<]*<\/button>/g)?.find((b) => b.includes(text));

describe("Updates", () => {
  it("offers Check now and the Beta updates switch", () => {
    const html = renderUpdate({ beta: true });
    expect(button(html, "Check now")).not.toContain("disabled");
    expect(html).toContain("Beta updates");
    expect(html).toContain('checked=""');
    expect(html).toContain("up to date");
    expect(button(html, "Install")).toBeUndefined();
  });
  it("offers to install what was found", () => {
    const html = renderUpdate({ available: "0.3.0" });
    expect(html).toContain("Nightcap 0.3.0 is available");
    expect(button(html, "Install update")).not.toContain("disabled");
  });
  it("says that the install waits for the Game", () => {
    const html = renderUpdate({ available: "0.3.0", install: { state: "waiting", game: "Portal 2" } });
    expect(html).toContain("Installs when Portal 2 closes");
    expect(button(html, "Install update")).toContain("disabled");
  });
  it("says what it is doing", () => {
    expect(renderUpdate({ available: "0.3.0", install: { state: "downloading" } })).toContain("Downloading");
    expect(renderUpdate({ checking: true })).toContain("Checking");
    expect(renderUpdate({ error: "Couldn't check for updates" })).toContain("Couldn");
  });
  it("doesn't claim to be up to date after a check that failed", () => {
    const html = renderUpdate({ error: "Couldn't check for updates. The log says why." });
    expect(html).not.toContain("up to date");
  });
  it("says so where the build can't update itself", () => {
    const html = renderUpdate({ supported: false, checked: false });
    expect(html).toContain("doesn&#x27;t update itself");
    expect(button(html, "Check now")).toBeUndefined();
  });
});
