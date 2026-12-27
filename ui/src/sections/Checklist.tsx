import { useCallback, useEffect, useState, type ReactNode } from "react";
import { api, type BufferInfo, type Marker, type SectionId, type State } from "../api";
import { encoder, keyLabel, WARNING } from "../model";

type Status = Pick<State["status"], "recording" | "warnings" | "probe">;

interface Props {
  status: Status;
  buffer: BufferInfo | null;
  onGo: (section: SectionId) => void;
}

/** The first-run checklist: what to check once, each item as it is now. */
export function Checklist({ status, buffer, onGo }: Props) {
  const [marker, setMarker] = useState<Marker | null>(null);
  const [voice, setVoice] = useState<string[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => {
    void api.marker().then(setMarker, () => setMarker(null));
    void api.voiceFound().then(setVoice, () => setVoice(null));
  }, []);

  useEffect(() => {
    load();
    const stop = api.onChanged(load);
    // apps come and go without telling
    const timer = setInterval(load, 5000);
    return () => {
      clearInterval(timer);
      void stop.then((unlisten) => unlisten());
    };
  }, [load]);

  const run = (change: Promise<void>) => {
    setError(null);
    change.then(load, (e) => setError(String(e)));
  };

  return (
    <>
      {error && <p className="error">{error}</p>}
      <ChecklistView
        status={status}
        buffer={buffer}
        marker={marker}
        voice={voice}
        onGo={onGo}
        onConfirm={() => run(api.confirmMarkerHotkey())}
        // the main process says it changed, and the list is gone
        onDone={() => run(api.finishChecklist())}
      />
    </>
  );
}

interface ViewProps extends Props {
  /** null: not known yet, as for the voice apps and the Buffer. */
  marker: Marker | null;
  voice: string[] | null;
  onConfirm: () => void;
  onDone: () => void;
}

export function ChecklistView({ status, buffer, marker, voice, onGo, onConfirm, onDone }: ViewProps) {
  const link = (section: SectionId, label: string) => (
    <button className="link" onClick={() => onGo(section)}>
      {label}
    </button>
  );
  const steam = status.warnings.some((w) => w.id === WARNING.steamRecording);
  return (
    <section className="checklist">
      <h3>{heading(status)}. Check these once</h3>
      <ul>
        <Item name="Steam recording" done={!steam}>
          {steam ? "On. Turn it off in Steam under Settings → Game Recording." : "Off"}
        </Item>
        <MarkerItem marker={marker} choose={link("marker", "Choose one")} onConfirm={onConfirm} />
        <Item name="Voice chat" done={!!voice?.length}>
          {!voice
            ? "checking…"
            : voice.length
              ? `Found ${voice.join(", ")}.`
              : "No voice-chat app is playing sound right now."}{" "}
          {link("audio", "Edit")}
        </Item>
        <Item name="Buffer" done={!!buffer && !buffer.missing}>
          {buffer ? (
            <>
              Up to {buffer.hours} hours and {buffer.gb} GB in <code>{buffer.root}</code>
              {buffer.missing && ", which isn't there"}. {link("buffer", "Change")}
            </>
          ) : (
            "checking…"
          )}
        </Item>
        <EncoderItem status={status} />
      </ul>
      <div className="card-actions">
        <button className="primary" onClick={onDone}>
          Done
        </button>
      </div>
    </section>
  );
}

function heading({ recording, warnings }: Status) {
  if (warnings.some((w) => w.id === WARNING.noNvenc)) return "Nightcap can't record yet";
  return recording ? "Nightcap is recording" : "Nightcap is ready";
}

function Item({ name, done, children }: { name: string; done: boolean; children: ReactNode }) {
  return (
    <li className={done ? "done" : "todo"}>
      <span className="tick" aria-label={done ? "fine" : "to check"}>
        {done ? "✓" : "○"}
      </span>
      <div>
        <b>{name}</b> {children}
      </div>
    </li>
  );
}

function MarkerItem({ marker, choose, onConfirm }: { marker: Marker | null; choose: ReactNode; onConfirm: () => void }) {
  if (!marker) {
    return (
      <Item name="Marker hotkey" done={false}>
        checking…
      </Item>
    );
  }
  const { kind, active, hotkey, from_steam } = marker;
  // a portal's key is only a suggestion until the desktop has confirmed it; other desktops bind it themselves
  const done = kind === "command" ? marker.command_seen : active !== null;
  const key = active ?? (kind === "portal" ? hotkey : null);
  return (
    <Item name="Marker hotkey" done={done}>
      {key ? (
        <>
          {from_steam && "taken over from Steam: "}
          {keyLabel(key)}
        </>
      ) : (
        <>no Marker hotkey yet: {choose}</>
      )}{" "}
      {kind === "portal" && !active && <button onClick={onConfirm}>Confirm with KDE</button>}
    </Item>
  );
}

function EncoderItem({ status }: { status: Status }) {
  const { probe, warnings } = status;
  const works = !!probe && (probe.hevc || probe.av1);
  const reason = warnings.find((w) => w.id === WARNING.noNvenc)?.body;
  return (
    <Item name="Encoder" done={works}>
      {!probe || works ? encoder(probe) : (reason ?? "no NVENC: NVIDIA's video encoder didn't open.")}
    </Item>
  );
}
