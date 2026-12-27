import { useCallback, useEffect, useState } from "react";
import { api, type Game, type Games as List } from "../api";

const LAUNCH_OPTION = "NIGHTCAP_DISABLE=1 %command%";

export function Games() {
  const [search, setSearch] = useState("");
  const [list, setList] = useState<List | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(
    () =>
      void api.games(search).then(
        (l) => {
          setList(l);
          setError(null);
        },
        (e) => setError(String(e)),
      ),
    [search],
  );
  useEffect(() => {
    load();
    // skipped from the tray; launch options set in Steam, then back to this window
    const stop = api.onChanged(load);
    window.addEventListener("focus", load);
    return () => {
      window.removeEventListener("focus", load);
      void stop.then((unlisten) => unlisten());
    };
  }, [load]);

  const record = (game: Game, record: boolean) => api.setSkipped(game.appid, !record).then(load, (e) => setError(String(e)));

  return (
    <>
      <h2>Games</h2>
      <p className="muted">
        Nightcap records every game you start through Steam, non-Steam shortcuts included. Untick a game to make it a
        Skipped game.
      </p>
      <input
        className="search"
        type="search"
        value={search}
        placeholder="Search your Steam library"
        aria-label="Search your Steam library"
        onChange={(e) => setSearch(e.target.value)}
      />
      {error && <p className="error">{error}</p>}
      {list && <GameList list={list} searching={!!search.trim()} onRecord={record} onCopy={(t) => navigator.clipboard.writeText(t)} />}
    </>
  );
}

interface Props {
  list: List;
  searching: boolean;
  onRecord: (game: Game, record: boolean) => void;
  onCopy: (text: string) => Promise<void>;
}

export function GameList({ list, searching, onRecord, onCopy }: Props) {
  if (!list.games.length) {
    return <p className="muted">{searching ? "No game by that name." : "No game played yet. Search your library to skip one beforehand."}</p>;
  }
  return (
    <ul className="games">
      {list.games.map((game) => (
        <li key={game.appid} className={game.skipped ? "skipped" : ""}>
          <label>
            <input type="checkbox" checked={!game.skipped} onChange={(e) => onRecord(game, e.target.checked)} />
            <span className="game-name">{game.name}</span>
            {game.shortcut && <span className="tag">shortcut</span>}
            {game.anti_cheat && <span className="tag">{game.anti_cheat}</span>}
            {game.skipped && <span className="muted state">Skipped</span>}
          </label>
          {list.anti_cheat_opt_out && <OptOut set={game.opted_out} onCopy={onCopy} />}
        </li>
      ))}
    </ul>
  );
}

function OptOut({ set, onCopy }: { set: boolean; onCopy: Props["onCopy"] }) {
  const [copied, setCopied] = useState<boolean | null>(null);
  return (
    <details>
      <summary>Keep Nightcap out of this game (anti-cheat)</summary>
      <p>
        Unticking the game stops the recording, but Nightcap&apos;s capture layer is still loaded into it. This launch
        option keeps the layer out altogether. No ban from a capture layer is known, but nobody promises it is safe;
        the known risk is Counter-Strike 2 (two reports of being kicked by VAC). In Steam, open the game&apos;s
        Properties and paste it into Launch options. If there are options already, put{" "}
        <code>NIGHTCAP_DISABLE=1</code> before <code>%command%</code>. Nightcap never changes them itself.
      </p>
      <div className="opt-out">
        <code>{LAUNCH_OPTION}</code>
        <button
          onClick={() =>
            onCopy(LAUNCH_OPTION).then(
              () => setCopied(true),
              () => setCopied(false),
            )
          }
        >
          {copied ? "Copied" : "Copy"}
        </button>
        {copied === false && <span className="error">Couldn&apos;t copy: select the text instead.</span>}
      </div>
      <p className={set ? "" : "muted"}>{set ? "✓ Set in this game's launch options." : "Not set in this game's launch options."}</p>
    </details>
  );
}
