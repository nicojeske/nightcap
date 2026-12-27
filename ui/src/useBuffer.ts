import { useCallback, useEffect, useState } from "react";
import { api, type BufferInfo } from "./api";

/** What the Buffer holds, kept current. */
export function useBuffer(): BufferInfo | null {
  const [info, setInfo] = useState<BufferInfo | null>(null);
  const load = useCallback(() => void api.buffer().then(setInfo, () => setInfo(null)), []);
  useEffect(() => {
    load();
    const stop = api.onChanged(load);
    // the running Recording grows by itself
    const timer = setInterval(load, 10_000);
    return () => {
      clearInterval(timer);
      void stop.then((unlisten) => unlisten());
    };
  }, [load]);
  return info;
}
