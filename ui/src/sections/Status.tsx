import type { BufferInfo, SectionId, State } from "../api";
import { duration } from "../model";
import { BufferStrip } from "./BufferStrip";

interface Props {
  status: Pick<State["status"], "recording" | "warnings">;
  buffer?: BufferInfo | null;
  /** The warning the tray's line led to. */
  highlight: string | null;
  onGo: (section: SectionId) => void;
  onOpenLog: () => void;
}

export function Status({ status, buffer, highlight, onGo, onOpenLog }: Props) {
  const { recording, warnings } = status;
  return (
    <>
      <h2>Status</h2>
      <div className="now">
        {recording ? (
          <>
            <span className="rec-dot" /> Recording <b>{recording.game}</b> for {duration(recording.seconds)}
          </>
        ) : (
          "Waiting for a game"
        )}
      </div>
      {warnings.map((w) => (
        <section key={w.id} className={`card${w.id === highlight ? " highlight" : ""}`} ref={w.id === highlight ? scrollTo : undefined}>
          <h3>{w.title}</h3>
          <p>{w.body}</p>
          <div className="card-actions">
            <button className="link" onClick={onOpenLog}>
              Open log
            </button>
            {w.action && (
              <button className="primary" onClick={() => onGo(w.action!.section)}>
                {w.action.label}
              </button>
            )}
          </div>
        </section>
      ))}
      {buffer && (
        <>
          <h3>Buffer</h3>
          <BufferStrip info={buffer} />
        </>
      )}
    </>
  );
}

const scrollTo = (element: HTMLElement | null) => element?.scrollIntoView({ block: "nearest" });
