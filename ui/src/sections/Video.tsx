import { useCallback, useEffect, useState } from "react";
import { api, type Codec, type Quality, type VideoInfo, type VideoPrefs } from "../api";

const QUALITIES: { id: Quality; name: string }[] = [
  { id: "low", name: "Low" },
  { id: "standard", name: "Standard" },
  { id: "high", name: "High" },
];

export function Video() {
  const [info, setInfo] = useState<VideoInfo | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => void api.video().then(setInfo, (e) => setError(String(e))), []);
  useEffect(() => {
    load();
    // a Recording starting or ending changes the size the estimate is for
    const stop = api.onChanged(load);
    return () => void stop.then((unlisten) => unlisten());
  }, [load]);

  const save = (prefs: VideoPrefs) => {
    setError(null);
    api.setVideo(prefs).then(load, (e) => setError(String(e)));
  };

  return (
    <>
      <h2>Video</h2>
      {error && <p className="error">{error}</p>}
      {info && <VideoSettings info={info} onChange={save} />}
    </>
  );
}

export function VideoSettings({ info, onChange }: { info: VideoInfo; onChange: (prefs: VideoPrefs) => void }) {
  const { quality, codec, av1 } = info;
  const size = info.game_window
    ? `the Game window (${info.width}×${info.height})`
    : "1080p (with a Game running: its window's size)";
  const chosen: Codec = av1 ? codec : "hevc";
  return (
    <>
      <div className="field">
        <label>Quality</label>
        <div className="seg" role="group" aria-label="Quality">
          {QUALITIES.map((q) => (
            <button key={q.id} aria-pressed={q.id === quality} onClick={() => onChange({ quality: q.id, codec })}>
              {q.name}
              <small>{info.gb_per_hour[q.id].toFixed(1)} GB per hour</small>
            </button>
          ))}
        </div>
      </div>
      <p className="muted">Estimated for {size}.</p>
      <div className="field">
        <label>Codec</label>
        <label className="choice">
          <input type="radio" name="codec" value="hevc" checked={chosen === "hevc"} onChange={() => onChange({ quality, codec: "hevc" })} />
          HEVC
        </label>
        <label className="choice">
          <input type="radio" name="codec" value="av1" checked={chosen === "av1"} disabled={!av1} onChange={() => onChange({ quality, codec: "av1" })} />
          AV1{!av1 && <span className="muted"> (needs RTX 40 or newer)</span>}
        </label>
      </div>
      <p className="muted">Changes apply from the next Recording.</p>
    </>
  );
}
