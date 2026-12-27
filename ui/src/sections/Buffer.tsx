import { useEffect, useState } from "react";
import { api, type BufferInfo, type Limits, type Preview } from "../api";
import { gigabytes } from "../model";
import { BufferStrip } from "./BufferStrip";

export function Buffer({ info }: { info: BufferInfo | null }) {
  /** What the fields say, while it differs from what is set. */
  const [draft, setDraft] = useState<{ hours: string; gb: string } | null>(null);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [target, setTarget] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const limits = draft && { hours: Number(draft.hours), gb: Number(draft.gb) };
  const hours = limits?.hours;
  const gb = limits?.gb;
  useEffect(() => {
    let current = true;
    const ask = hours && gb && hours > 0 && gb > 0 ? api.bufferPreview({ hours, gb }) : Promise.resolve(null);
    void ask.then((p) => current && setPreview(p));
    return () => {
      current = false;
    };
  }, [hours, gb]);

  if (!info) return <h2>Buffer &amp; storage</h2>;
  const fail = (e: unknown) => setError(String(e));
  const apply = (prefs: Limits) => {
    setError(null);
    api.setBufferLimits(prefs).then(() => setDraft(null), fail);
  };
  const change = (discard: boolean) => {
    setError(null);
    setTarget(null);
    api.changeRoot(target!, discard).catch(fail);
  };
  return (
    <BufferSettings
      info={info}
      draft={draft}
      preview={draft ? preview : null}
      target={target}
      error={error}
      onDraft={setDraft}
      onApply={apply}
      onPick={() => {
        setError(null);
        api.pickFolder().then((folder) => folder && folder !== info.root && setTarget(folder), fail);
      }}
      onChange={change}
      onCancelChange={() => setTarget(null)}
      onOpen={() => void api.openRoot().catch(fail)}
    />
  );
}

interface Props {
  info: BufferInfo;
  draft: { hours: string; gb: string } | null;
  preview: Preview | null;
  /** The folder picked as the new location. */
  target: string | null;
  error: string | null;
  onDraft: (draft: { hours: string; gb: string } | null) => void;
  onApply: (limits: Limits) => void;
  onPick: () => void;
  onChange: (discard: boolean) => void;
  onCancelChange: () => void;
  onOpen: () => void;
}

export function BufferSettings({ info, draft, preview, target, error, ...on }: Props) {
  const fields = draft ?? { hours: String(info.hours), gb: String(info.gb) };
  const limits = { hours: Number(fields.hours), gb: Number(fields.gb) };
  const valid = limits.hours > 0 && limits.gb > 0;
  const dirty = limits.hours !== info.hours || limits.gb !== info.gb;
  const deletes = preview !== null && preview.bytes > 0;
  const finished = info.recordings.filter((r) => !r.running).reduce((sum, r) => sum + r.bytes, 0);
  return (
    <>
      <h2>Buffer &amp; storage</h2>
      <p className="muted">Nightcap keeps the newest footage of all games, deleting the oldest first when a limit is reached.</p>
      {error && <p className="error">{error}</p>}
      <BufferStrip info={info} cuts={preview?.cuts} />
      <div className="field">
        <label htmlFor="hours">Length</label>
        <input id="hours" type="number" min="0" step="0.5" value={fields.hours} onChange={(e) => on.onDraft({ ...fields, hours: e.target.value })} /> h of footage
      </div>
      <div className="field">
        <label htmlFor="gb">Size</label>
        <input id="gb" type="number" min="0" step="1" value={fields.gb} onChange={(e) => on.onDraft({ ...fields, gb: e.target.value })} /> GB
      </div>
      {draft && dirty && (
        <div className="field">
          <button className={deletes ? "danger" : "primary"} disabled={!valid} onClick={() => on.onApply(limits)}>
            {deletes ? `Apply and delete ${gigabytes(preview.bytes)}` : "Apply"}
          </button>
          <button onClick={() => on.onDraft(null)}>Cancel</button>
        </div>
      )}
      <p className="muted">Nightcap also keeps 10 GB free on the disk.</p>
      <div className="field">
        <label>Location</label>
        <code className={info.missing ? "missing" : undefined}>{info.root}</code>
        <button onClick={on.onPick} disabled={info.moving !== null}>
          Change…
        </button>
        <button className="link" onClick={on.onOpen} disabled={info.missing}>
          Open
        </button>
      </div>
      {target && (
        <div className="confirm">
          <p>
            Keep the footage in <code>{target}</code> from now on? Move copies the finished Recordings there, then deletes them
            here. A running Recording finishes where it is and is moved when it ends.
          </p>
          <div className="card-actions">
            <button onClick={on.onCancelChange}>Cancel</button>
            <button className="danger" onClick={() => on.onChange(true)}>
              Discard {gigabytes(finished)}
            </button>
            <button className="primary" onClick={() => on.onChange(false)}>
              Move
            </button>
          </div>
        </div>
      )}
      {info.moving && (
        <>
          <div className="progress">
            <div style={{ width: `${(info.moving.done / Math.max(1, info.moving.total)) * 100}%` }} />
          </div>
          <p className="muted">
            Moving the footage: {gigabytes(info.moving.done)} of {gigabytes(info.moving.total)}. Recording keeps going.
          </p>
        </>
      )}
    </>
  );
}
