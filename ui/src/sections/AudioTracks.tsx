import { useEffect, useState } from "react";
import { api, type Audio, type Devices } from "../api";
import { addApp, offered, removeApp } from "../model";

export function MicCleaning({ on, onChange }: { on: boolean; onChange: (on: boolean) => void }) {
  return (
    <>
      <div className="field">
        <label className="choice">
          <input type="checkbox" checked={on} onChange={(e) => onChange(e.target.checked)} />
          Clean up the microphone
        </label>
      </div>
      <div className="muted">
        Removes background noise, softens keyboard and mouse clicks and evens out your volume. Turn it off if other
        software already does this, such as NVIDIA Broadcast or EasyEffects.
      </div>
    </>
  );
}

export function AudioTracks() {
  const [audio, setAudio] = useState<Audio | null>(null);
  // saved on its own: the other audio settings leave it as the file has it
  const [clean, setClean] = useState<boolean | null>(null);
  const [devices, setDevices] = useState<Devices>({ mics: [], apps: [] });
  const [adding, setAdding] = useState(false);
  const [typed, setTyped] = useState("");
  const [error, setError] = useState<string | null>(null);

  const look = () => api.audioDevices().then(setDevices, (e) => setError(String(e)));
  useEffect(() => {
    api.audio().then(setAudio, (e) => setError(String(e)));
    api.cleanMic().then(setClean, (e) => setError(String(e)));
    api.audioDevices().then(setDevices, (e) => setError(String(e)));
  }, []);

  const save = (next: Audio) => {
    setError(null);
    api.setAudio(next).then(
      () => setAudio(next),
      (e) => setError(String(e)),
    );
  };
  const saveClean = (next: boolean) => {
    setError(null);
    api.setCleanMic(next).then(
      () => setClean(next),
      (e) => setError(String(e)),
    );
  };
  const add = (name: string) => {
    if (audio) save({ ...audio, voice_apps: addApp(audio.voice_apps, name) });
    setTyped("");
    setAdding(false);
  };

  return (
    <>
      <h2>Audio tracks</h2>
      <p className="muted">
        Each sound source is recorded on its own Track, plus a Mix of all of them. Changes apply from the next Recording.
      </p>
      {error && <p className="error">{error}</p>}
      {audio && (
        <table className="tracks">
          <tbody>
            <tr>
              <td>Game</td>
              <td>The sound of the game being recorded</td>
            </tr>
            <tr>
              <td>Mic</td>
              <td>
                <select
                  aria-label="Microphone"
                  value={audio.mic ?? ""}
                  onFocus={look}
                  onChange={(e) => save({ ...audio, mic: e.target.value || null })}
                >
                  <option value="">The system's default microphone</option>
                  {devices.mics.map((m) => (
                    <option key={m.name} value={m.name}>
                      {m.label}
                    </option>
                  ))}
                  {audio.mic && !devices.mics.some((m) => m.name === audio.mic) && (
                    <option value={audio.mic}>{audio.mic} (not connected)</option>
                  )}
                </select>
                {clean !== null && <MicCleaning on={clean} onChange={saveClean} />}
              </td>
            </tr>
            <tr>
              <td>Voice</td>
              <td>
                <div className="chips">
                  {audio.voice_apps.map((app) => (
                    <span key={app} className="chip">
                      {app}
                      <button aria-label={`Remove ${app}`} onClick={() => save({ ...audio, voice_apps: removeApp(audio.voice_apps, app) })}>
                        ×
                      </button>
                    </span>
                  ))}
                  <button
                    className="chip add"
                    onClick={() => {
                      setAdding(!adding);
                      look();
                    }}
                  >
                    + Add app
                  </button>
                </div>
                {adding && (
                  <form
                    className="picker"
                    onSubmit={(e) => {
                      e.preventDefault();
                      add(typed);
                    }}
                  >
                    <div className="muted">Apps playing sound now:</div>
                    {offered(devices.apps, audio.voice_apps).map((app) => (
                      <button type="button" key={app} onClick={() => add(app)}>
                        {app}
                      </button>
                    ))}
                    {!offered(devices.apps, audio.voice_apps).length && <span className="muted">none</span>}
                    <input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="or type a program name" />
                    <button type="submit" disabled={!typed.trim()}>
                      Add
                    </button>
                  </form>
                )}
              </td>
            </tr>
            <tr>
              <td>Other</td>
              <td>Everything else: music, browser, notifications</td>
            </tr>
          </tbody>
        </table>
      )}
    </>
  );
}
