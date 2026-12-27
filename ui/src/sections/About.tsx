import { useCallback, useEffect, useState } from "react";
import { api, type AboutInfo } from "../api";
import { gigabytes } from "../model";

export function About({ version }: { version: string }) {
  const [info, setInfo] = useState<AboutInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [asking, setAsking] = useState(false);

  const load = useCallback(() => void api.about().then(setInfo, (e) => setError(String(e))), []);
  useEffect(load, [load]);

  const fail = (e: unknown) => setError(String(e));
  const setAutostart = (on: boolean) => {
    setError(null);
    api.setAutostart(on).then(load, fail);
  };
  // the question names the size, which a Recording may have changed meanwhile
  const ask = () => {
    load();
    setAsking(true);
  };

  return (
    <>
      <h2>About &amp; updates</h2>
      {error && <p className="error">{error}</p>}
      {info && <AboutSettings info={info} version={version} onAutostart={setAutostart} onRemove={ask} />}
      {info && asking && (
        <RemoveQuestion
          footage={info.footage}
          onRemove={(deleteFootage) => void api.removeNightcap(deleteFootage).catch(fail)}
          onCancel={() => setAsking(false)}
        />
      )}
    </>
  );
}

interface Props {
  info: AboutInfo;
  version: string;
  onAutostart: (on: boolean) => void;
  onRemove: () => void;
}

export function AboutSettings({ info, version, onAutostart, onRemove }: Props) {
  return (
    <>
      <p>Nightcap {version}</p>
      <div className="field">
        <label className="choice">
          <input type="checkbox" checked={info.autostart} onChange={(e) => onAutostart(e.target.checked)} />
          Start with the system
        </label>
      </div>
      {info.removable && (
        <p>
          <button onClick={onRemove}>Remove Nightcap from this PC…</button>
        </p>
      )}
    </>
  );
}

interface Question {
  /** Bytes of all the footage. */
  footage: number;
  onRemove: (deleteFootage: boolean) => void;
  onCancel: () => void;
}

export function RemoveQuestion({ footage, onRemove, onCancel }: Question) {
  const [deleteFootage, setDeleteFootage] = useState(false);
  return (
    <div className="confirm">
      <p>
        Nightcap finishes a running Recording, stops starting with the system, takes its layer out of your games and
        quits. Delete the AppImage afterwards.
      </p>
      <p>
        <label>
          <input type="checkbox" checked={deleteFootage} onChange={(e) => setDeleteFootage(e.target.checked)} /> Also
          delete recordings ({gigabytes(footage)}) and settings
        </label>
      </p>
      <div className="card-actions">
        <button onClick={onCancel}>Cancel</button>
        <button className="danger" onClick={() => onRemove(deleteFootage)}>
          Remove
        </button>
      </div>
    </div>
  );
}
