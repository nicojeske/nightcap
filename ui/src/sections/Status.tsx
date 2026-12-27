import type { ReactNode } from "react";
import type { BufferInfo, SectionId, State } from "../api";
import { duration, encoder } from "../model";
import { BufferStrip } from "./BufferStrip";

interface Props {
  status: Pick<State["status"], "recording" | "warnings" | "probe">;
  buffer?: BufferInfo | null;
  /** The first-run checklist, until it is done with. */
  checklist?: ReactNode;
  /** The warning the tray's line led to. */
  highlight: string | null;
  onGo: (section: SectionId) => void;
  onOpenLog: () => void;
}

export function Status({ status, buffer, checklist, highlight, onGo, onOpenLog }: Props) {
  const { recording, warnings, probe } = status;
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
      <p className="muted">Encoder: {encoder(probe)}</p>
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
      {checklist}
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
