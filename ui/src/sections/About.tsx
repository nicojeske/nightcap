import { useCallback, useEffect, useState, type ReactNode } from "react";
import { api, type AboutInfo, type UpdateStatus } from "../api";
import { gigabytes } from "../model";

export function About({ version, update }: { version: string; update: UpdateStatus }) {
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
      {info && (
        <AboutSettings info={info} version={version} onAutostart={setAutostart} onRemove={ask}>
          <UpdateSettings
            update={update}
            onCheck={() => void api.checkUpdate().catch(fail)}
            onInstall={() => void api.installUpdate().catch(fail)}
            onBeta={(beta) => void api.setBetaUpdates(beta).catch(fail)}
          />
        </AboutSettings>
      )}
      {info && asking && (
        <RemoveQuestion
          footage={info.footage}
          unreachable={info.unreachable}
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
  children?: ReactNode;
}

export function AboutSettings({ info, version, onAutostart, onRemove, children }: Props) {
  return (
    <>
      <p>Nightcap {version}</p>
      {children}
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

interface Updating {
  update: UpdateStatus;
  onCheck: () => void;
  onInstall: () => void;
  onBeta: (beta: boolean) => void;
}

export function UpdateSettings({ update, onCheck, onInstall, onBeta }: Updating) {
  if (!update.supported) return <p className="muted">This build doesn't update itself.</p>;
  return (
    <>
      {update.error && <p className="error">{update.error}</p>}
      <p>{describe(update)}</p>
      <div className="field">
        <button onClick={onCheck} disabled={update.checking}>
          Check now
        </button>
        {update.available && (
          <button className="primary" onClick={onInstall} disabled={update.install !== null}>
            Install update
          </button>
        )}
      </div>
      <div className="field">
        <label className="choice">
          <input type="checkbox" checked={update.beta} onChange={(e) => onBeta(e.target.checked)} />
          Beta updates
        </label>
      </div>
      <p className="muted">Turning them off keeps the version you have until a newer release arrives.</p>
    </>
  );
}

function describe({ available, install, checking, checked, error }: UpdateStatus) {
  if (install?.state === "waiting") return `Installs when ${install.game} closes.`;
  if (install?.state === "downloading") return `Downloading Nightcap ${available}…`;
  if (install?.state === "installing") return `Installing Nightcap ${available}…`;
  if (checking) return "Checking for updates…";
  if (available) return `Nightcap ${available} is available. Installing restarts Nightcap.`;
  // a check that failed found nothing out
  return checked && !error ? "Nightcap is up to date." : "";
}

interface Question {
  /** Bytes of all the footage. */
  footage: number;
  /** A folder with footage that can't be reached. */
  unreachable?: string | null;
  onRemove: (deleteFootage: boolean) => void;
  onCancel: () => void;
}

export function RemoveQuestion({ footage, unreachable, onRemove, onCancel }: Question) {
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
      {unreachable && (
        <p className="error">
          The recordings in {unreachable} can't be reached (is its disk plugged in?). They stay, with the settings that
          say where they are.
        </p>
      )}
      <div className="card-actions">
        <button onClick={onCancel}>Cancel</button>
        <button className="danger" onClick={() => onRemove(deleteFootage)}>
          Remove
        </button>
      </div>
    </div>
  );
}
