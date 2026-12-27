import { describe, expect, it } from "vitest";
import { addApp, combination, dotted, duration, gigabytes, keyLabel, offered, removeApp } from "./model";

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

describe("Marker hotkey", () => {
  const press = (code: string, ctrlKey = false) => ({ code, ctrlKey, altKey: false, shiftKey: false, metaKey: false });
  it("takes a key with the modifiers held, not a modifier alone", () => {
    expect(combination(press("ControlLeft", true))).toBeNull();
    expect(combination(press("F9", true))).toEqual({ code: "F9", ctrl: true, alt: false, shift: false, meta: false });
    expect(combination(press("Escape"))).toBe("cancel");
  });
  it("labels the keypad's keys", () => {
    expect(keyLabel("Ctrl+PAD_MINUS")).toBe("Ctrl+Num -");
    expect(keyLabel("PAD_5")).toBe("Num 5");
    expect(keyLabel("F11")).toBe("F11");
    // as KDE names a keypad key it has bound
    expect(keyLabel("Ctrl+Num+-")).toBe("Ctrl+Num -");
  });
  it("dots only its own section for a quiet warning", () => {
    const quiet = { id: "marker-hotkey", section: "marker" as const, title: "", body: "", action: null, quiet: true };
    expect([...dotted([quiet])]).toEqual(["marker"]);
  });
});

describe("sizes", () => {
  it("are in MB below a gigabyte", () => {
    expect(gigabytes(12_300_000_000)).toBe("12.3 GB");
    expect(gigabytes(40_000_000)).toBe("40 MB");
    expect(gigabytes(999_800_000)).toBe("1.0 GB");
    expect(gigabytes(0)).toBe("0 MB");
  });
});
