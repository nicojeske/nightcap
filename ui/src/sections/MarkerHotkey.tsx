import { useCallback, useEffect, useState } from "react";
import { api, type Combination, type Marker } from "../api";
import { combination, keyLabel } from "../model";

const NONE: Combination = { code: null, ctrl: false, alt: false, shift: false, meta: false };

export function MarkerHotkey() {
  const [marker, setMarker] = useState<Marker | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => void api.marker().then(setMarker, (e) => setError(String(e))), []);

  useEffect(() => {
    load();
    const stop = api.onChanged(load);
    // "Last Marker received" moves on by itself
    const timer = setInterval(load, 2000);
    return () => {
      clearInterval(timer);
      void stop.then((unlisten) => unlisten());
    };
  }, [load]);

  const run = (change: Promise<void>) => {
    setError(null);
    change.then(load, (e) => {
      setError(String(e));
      load();
    });
  };

  return (
    <>
      <h2>Marker hotkey</h2>
      <p className="muted">
        Press it while a game is recorded to put a Marker there, which SteamReplay shows like Steam's. Unlocked
        achievements get one by themselves.
      </p>
      {error && <p className="error">{error}</p>}
      {marker && (
        <MarkerForm
          marker={marker}
          onKey={(c) => run(api.setMarkerHotkey(c))}
          onClear={() => run(api.setMarkerHotkey(NONE))}
          onConfirm={() => run(api.confirmMarkerHotkey())}
          onSound={(sound) => run(api.setMarkerSound(sound))}
          onCopy={() => run(navigator.clipboard.writeText(marker.command))}
        />
      )}
    </>
  );
}

interface FormProps {
  marker: Marker;
  onKey: (c: Combination) => void;
  onClear: () => void;
  onConfirm: () => void;
  onSound: (sound: boolean) => void;
  onCopy: () => void;
}

export function MarkerForm({ marker, onKey, onClear, onConfirm, onSound, onCopy }: FormProps) {
  return (
    <>
      {marker.kind === "windows" && <KeyCapture hotkey={marker.active} onKey={onKey} onClear={onClear} />}
      {marker.kind === "portal" && (
        <>
          <div className="field">
            <label>Hotkey</label>
            <b>{marker.active ?? "Not set"}</b>
          </div>
          {!marker.active && (
            <p className="muted">
              Your desktop keeps the binding and has to confirm it
              {marker.hotkey && (
                <>
                  ; Nightcap suggests <b>{keyLabel(marker.hotkey)}</b>
                </>
              )}
              .
            </p>
          )}
          <button className="primary" onClick={onConfirm}>
            {marker.active ? "Change in KDE…" : "Confirm with KDE"}
          </button>
        </>
      )}
      {marker.kind === "command" && (
        <>
          <p>
            This desktop can't give Nightcap a hotkey. Add a shortcut in your desktop's settings that runs this
            command:
          </p>
          <div className="field">
            <code className="command">{marker.command}</code>
            <button onClick={onCopy}>Copy</button>
          </div>
          <p className="muted">
            Last Marker received:{" "}
            {marker.last_command ? new Date(marker.last_command).toLocaleTimeString() : "none since Nightcap started"}
          </p>
        </>
      )}
      <div className="field">
        <input id="marker-sound" type="checkbox" checked={marker.sound} onChange={(e) => onSound(e.target.checked)} />
        <label htmlFor="marker-sound" style={{ width: "auto" }}>
          Play a sound for a Marker
        </label>
      </div>
      <p className="muted">
        A different sound means the press was ignored, as nothing is being recorded. Nightcap's sounds are on no Track of
        the Recording.
      </p>
    </>
  );
}

function KeyCapture({
  hotkey,
  onKey,
  onClear,
}: {
  hotkey: string | null;
  onKey: (c: Combination) => void;
  onClear: () => void;
}) {
  const [listening, setListening] = useState(false);
  return (
    <div className="field">
      <label>Hotkey</label>
      <button
        className={listening ? "capture listening" : "capture"}
        onClick={() => setListening(true)}
        onBlur={() => setListening(false)}
        onKeyDown={(e) => {
          if (!listening) return;
          e.preventDefault();
          const pressed = combination(e.nativeEvent);
          if (!pressed) return;
          setListening(false);
          if (pressed !== "cancel") onKey(pressed);
        }}
      >
        {listening ? "Press a key combination…" : hotkey ? keyLabel(hotkey) : "Not set"}
      </button>
      <button onClick={onClear} disabled={!hotkey}>
        Clear
      </button>
    </div>
  );
}
