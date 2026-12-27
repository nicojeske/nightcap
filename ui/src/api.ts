// The main process, as the window sees it (crates/app/src/shell/commands.rs).
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type SectionId = "status" | "video" | "audio" | "marker" | "games" | "buffer";

export interface Warning {
  id: string;
  section: SectionId;
  title: string;
  body: string;
  action: { label: string; section: SectionId } | null;
  /** Something left to do: a dot on its section only. */
  quiet?: boolean;
}

export interface State {
  status: {
    recording: { appid: number; game: string; seconds: number } | null;
    warnings: Warning[];
  };
  version: string;
  root: string;
}

export interface View {
  section: SectionId;
  warning: string | null;
}

export interface Audio {
  voice_apps: string[];
  mic: string | null;
}

export interface Devices {
  mics: { name: string; label: string }[];
  apps: string[];
}

export interface Marker {
  kind: "windows" | "portal" | "command";
  hotkey: string | null;
  active: string | null;
  sound: boolean;
  command: string;
  /** When `nightcap marker` last came in, Unix milliseconds. */
  last_command: number | null;
}

export interface Combination {
  code: string | null;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
}

export const api = {
  marker: () => invoke<Marker>("marker"),
  setMarkerHotkey: (combination: Combination) => invoke<void>("set_marker_hotkey", { ...combination }),
  confirmMarkerHotkey: () => invoke<void>("confirm_marker_hotkey"),
  setMarkerSound: (sound: boolean) => invoke<void>("set_marker_sound", { sound }),
  state: () => invoke<State>("state"),
  takeView: () => invoke<View | null>("take_view"),
  audio: () => invoke<Audio>("audio"),
  setAudio: (audio: Audio) => invoke<void>("set_audio", { audio }),
  audioDevices: () => invoke<Devices>("audio_devices"),
  openLog: () => invoke<void>("open_log"),
  openRoot: () => invoke<void>("open_root"),
  onChanged: (run: () => void) => listen("changed", run),
  onNavigate: (run: (view: View) => void) => listen<View>("navigate", (e) => run(e.payload)),
};
