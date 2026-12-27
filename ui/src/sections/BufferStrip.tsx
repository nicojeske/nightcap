import type { BufferInfo } from "../api";
import { duration, gameColour, gigabytes } from "../model";

interface Props {
  info: BufferInfo;
  /** Per Recording, the seconds lower limits would delete from its start: painted red. */
  cuts?: Record<string, number>;
}

/** The Buffer as a strip of Recordings, oldest left, one colour per Game. */
export function BufferStrip({ info, cuts = {} }: Props) {
  return (
    <>
      <div className="strip" role="img" aria-label="The Buffer, oldest footage on the left">
        {info.recordings.map((r) => {
          const cut = Math.min(1, (cuts[r.name] ?? 0) / r.seconds);
          const when = new Date(r.start * 1000).toLocaleString();
          return (
            <div
              key={r.name}
              className={r.running ? "running" : undefined}
              style={{ flex: r.seconds, background: gameColour(r.appid) }}
              title={`${r.game} · ${when} · ${duration(r.seconds)}`}
            >
              {cut > 0 && <div className="cut" style={{ width: `${cut * 100}%` }} />}
              <span>{r.game}</span>
            </div>
          );
        })}
      </div>
      <div className="strip-legend">
        <span>
          {info.recordings.length ? `${duration(info.seconds)} · ${gigabytes(info.bytes)} in the Buffer` : "Nothing recorded yet"}
        </span>
        <span className="muted">
          limit {info.hours} h / {info.gb} GB · oldest on the left goes first
        </span>
      </div>
    </>
  );
}
