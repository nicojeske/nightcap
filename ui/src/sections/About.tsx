import type { UpdateStatus } from "../api";

interface Props {
  version: string;
  update: UpdateStatus;
  onCheck: () => void;
  onInstall: () => void;
  onBeta: (beta: boolean) => void;
}

export function About({ version, update, onCheck, onInstall, onBeta }: Props) {
  return (
    <>
      <h2>About &amp; updates</h2>
      <p>Nightcap {version}</p>
      {update.supported ? (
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
          <label className="choice">
            <input type="checkbox" checked={update.beta} onChange={(e) => onBeta(e.target.checked)} />
            Beta updates
          </label>
          <p className="muted">Turning them off keeps the version you have until a newer release arrives.</p>
        </>
      ) : (
        <p className="muted">This build doesn't update itself.</p>
      )}
    </>
  );
}

function describe({ available, install, checking, checked }: UpdateStatus) {
  if (install?.state === "waiting") return `Installs when ${install.game} closes.`;
  if (install?.state === "downloading") return `Downloading Nightcap ${available}…`;
  if (install?.state === "installing") return `Installing Nightcap ${available}…`;
  if (checking) return "Checking for updates…";
  if (available) return `Nightcap ${available} is available. Installing restarts Nightcap.`;
  return checked ? "Nightcap is up to date." : "";
}
