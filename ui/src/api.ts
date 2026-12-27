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

export const api = {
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
