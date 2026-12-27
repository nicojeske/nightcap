import { useCallback, useEffect, useState } from "react";
import { api, type BufferInfo, type SectionId, type State, type View } from "./api";
import { useBuffer } from "./useBuffer";
import { dotted, SECTIONS } from "./model";
import { About } from "./sections/About";
import { AudioTracks } from "./sections/AudioTracks";
import { Buffer } from "./sections/Buffer";
import { Games } from "./sections/Games";
import { MarkerHotkey } from "./sections/MarkerHotkey";
import { Status } from "./sections/Status";
import { Video } from "./sections/Video";

export function App() {
  const [state, setState] = useState<State | null>(null);
  const [view, setView] = useState<View>({ section: "status", warning: null });
  const buffer = useBuffer();

  const refresh = useCallback(() => void api.state().then(setState), []);
  useEffect(() => {
    refresh();
    void api.takeView().then((v) => v && setView(v));
    const stop = [api.onChanged(refresh), api.onNavigate(setView)];
    // "how long" moves on by itself
    const timer = setInterval(refresh, 10_000);
    return () => {
      clearInterval(timer);
      stop.forEach((s) => void s.then((unlisten) => unlisten()));
    };
  }, [refresh]);

  if (!state) return null;
  const dots = dotted(state.status.warnings);
  const go = (section: SectionId) => setView({ section, warning: null });
  return (
    <div className="layout">
      <nav>
        {SECTIONS.map(({ id, name }) => (
          <button key={id} className={id === view.section ? "active" : ""} onClick={() => go(id)}>
            {name}
            {dots.has(id) && <span className="dot" aria-label="needs a look" />}
          </button>
        ))}
        <div className="foot">
          <button className="link" onClick={api.openLog}>
            Open log
          </button>
          <button className={`version${view.section === "about" ? " active" : ""}`} onClick={() => go("about")}>
            Nightcap {state.version}
            {state.status.update.available && <span className="dot" aria-label="update available" />}
          </button>
        </div>
      </nav>
      <main>{section(view, state, go, buffer)}</main>
    </div>
  );
}

function section(view: View, state: State, go: (section: SectionId) => void, buffer: BufferInfo | null) {
  switch (view.section) {
    case "status":
      return <Status status={state.status} buffer={buffer} highlight={view.warning} onGo={go} onOpenLog={api.openLog} />;
    case "video":
      return <Video />;
    case "audio":
      return <AudioTracks />;
    case "games":
      return <Games />;
    case "marker":
      return <MarkerHotkey />;
    case "buffer":
      return <Buffer info={buffer} />;
    case "about":
      return (
        <About
          version={state.version}
          update={state.status.update}
          onCheck={() => void api.checkUpdate()}
          onInstall={() => void api.installUpdate()}
          onBeta={(beta) => void api.setBetaUpdates(beta)}
        />
      );
    default:
      return (
        <>
          <h2>{SECTIONS.find((s) => s.id === view.section)?.name}</h2>
          <p className="muted">Not built yet.</p>
        </>
      );
  }
}
