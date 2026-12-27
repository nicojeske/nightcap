import { describe, expect, it } from "vitest";
import { addApp, dotted, duration, offered, removeApp } from "./model";

describe("voice apps", () => {
  it("adds a typed name once, whatever its case or spaces", () => {
    expect(addApp(["Discord"], "  vesktop ")).toEqual(["Discord", "vesktop"]);
    expect(addApp(["Discord"], "discord")).toEqual(["Discord"]);
    expect(addApp(["Discord"], "   ")).toEqual(["Discord"]);
  });
  it("removes one", () => {
    expect(removeApp(["Discord", "Mumble"], "Discord")).toEqual(["Mumble"]);
  });
  it("offers only the playing apps not on the list", () => {
    expect(offered(["discord", "Firefox", "Spotify"], ["Discord", "Spotify"])).toEqual(["Firefox"]);
  });
});

it("says how long a Recording has run", () => {
  expect(duration(59)).toBe("0 min");
  expect(duration(72 * 60 + 5)).toBe("1 h 12 min");
});

it("dots the sections with a warning, and Status for any", () => {
  const warning = { id: "x", section: "buffer" as const, title: "", body: "", action: null };
  expect([...dotted([warning])].sort()).toEqual(["buffer", "status"]);
  expect([...dotted([])]).toEqual([]);
});
