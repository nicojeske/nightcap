import { api } from "../api";

export function Buffer({ root }: { root: string }) {
  return (
    <>
      <h2>Buffer &amp; storage</h2>
      <div className="field">
        <label>Location</label>
        <code>{root}</code>
        <button className="link" onClick={api.openRoot}>
          Open
        </button>
      </div>
      <p className="muted">The limits of the Buffer aren't built yet.</p>
    </>
  );
}
