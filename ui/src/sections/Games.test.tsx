import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Game, Games } from "../api";
import { GameList } from "./Games";

const game = (over: Partial<Game>): Game => ({
  appid: 1,
  name: "Portal 2",
  shortcut: false,
  anti_cheat: null,
  skipped: false,
  opted_out: false,
  ...over,
});

const render = (list: Games, searching = false) =>
  renderToStaticMarkup(<GameList list={list} searching={searching} onRecord={() => {}} onCopy={() => Promise.resolve()} />);

describe("the Games list", () => {
  it("ticks what is recorded and tags shortcuts and anti-cheat", () => {
    const html = render({
      anti_cheat_opt_out: false,
      games: [game({ shortcut: true, anti_cheat: "VAC" }), game({ appid: 2, name: "Hades", skipped: true })],
    });
    expect(html.match(/checked=""/g)).toHaveLength(1);
    for (const text of ["Portal 2", "shortcut", "VAC", "Hades", "Skipped"]) expect(html).toContain(text);
    expect(html).not.toContain("NIGHTCAP_DISABLE");
  });
  it("offers to keep Nightcap out where the layer is, and says whether that is set", () => {
    const opted = render({ anti_cheat_opt_out: true, games: [game({ opted_out: true })] });
    for (const text of ["Keep Nightcap out of this game (anti-cheat)", "NIGHTCAP_DISABLE=1 %command%", "Copy", "✓ Set"]) {
      expect(opted).toContain(text);
    }
    expect(render({ anti_cheat_opt_out: true, games: [game({})] })).toContain("Not set in this game");
  });
  it("says why it is empty", () => {
    expect(render({ anti_cheat_opt_out: true, games: [] })).toContain("No game played yet");
    expect(render({ anti_cheat_opt_out: true, games: [] }, true)).toContain("No game by that name");
  });
});
