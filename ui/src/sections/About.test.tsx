import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { UpdateStatus } from "../api";
import { About } from "./About";

const update: UpdateStatus = {
  supported: true,
  beta: false,
  checking: false,
  checked: true,
  available: null,
  install: null,
  error: null,
};
const render = (change: Partial<UpdateStatus> = {}) =>
  renderToStaticMarkup(
    <About version="0.2.0" update={{ ...update, ...change }} onCheck={() => {}} onInstall={() => {}} onBeta={() => {}} />,
  );
const button = (html: string, text: string) => html.match(/<button[^>]*>[^<]*<\/button>/g)?.find((b) => b.includes(text));

describe("About & updates", () => {
  it("shows the version, Check now and the Beta updates switch", () => {
    const html = render({ beta: true });
    expect(html).toContain("Nightcap 0.2.0");
    expect(button(html, "Check now")).not.toContain("disabled");
    expect(html).toContain("Beta updates");
    expect(html).toContain('checked=""');
    expect(html).toContain("up to date");
    expect(button(html, "Install")).toBeUndefined();
  });
  it("offers to install what was found", () => {
    const html = render({ available: "0.3.0" });
    expect(html).toContain("Nightcap 0.3.0 is available");
    expect(button(html, "Install update")).not.toContain("disabled");
  });
  it("says that the install waits for the Game", () => {
    const html = render({ available: "0.3.0", install: { state: "waiting", game: "Portal 2" } });
    expect(html).toContain("Installs when Portal 2 closes");
    expect(button(html, "Install update")).toContain("disabled");
  });
  it("says what it is doing", () => {
    expect(render({ available: "0.3.0", install: { state: "downloading" } })).toContain("Downloading");
    expect(render({ checking: true })).toContain("Checking");
    expect(render({ error: "Couldn't check for updates" })).toContain("Couldn");
  });
  it("says so where the build can't update itself", () => {
    const html = render({ supported: false, checked: false });
    expect(html).toContain("doesn&#x27;t update itself");
    expect(button(html, "Check now")).toBeUndefined();
  });
});
