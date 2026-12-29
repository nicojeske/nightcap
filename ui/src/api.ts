// The main process, as the window sees it (crates/app/src/shell/commands.rs).
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type SectionId = "status" | "video" | "audio" | "marker" | "games" | "buffer" | "about";

export interface Warning {
  id: string;
  section: SectionId;
  title: string;
  body: string;
  /** Where the card's button leads: a section of the window, or else a link. */
  action: { label: string; section: SectionId | null; url: string | null } | null;
  /** Something left to do: a dot on its section only. */
  quiet?: boolean;
}

export interface UpdateStatus {
  /** This build updates itself. */
  supported: boolean;
  beta: boolean;
  checking: boolean;
  checked: boolean;
  /** The newer version that was found. */
  available: string | null;
  install: { state: "waiting"; game: string } | { state: "downloading" | "installing" } | null;
  error: string | null;
}

export interface Probe {
  gpu: string | null;
  hevc: boolean;
  av1: boolean;
}

export interface AboutInfo {
  autostart: boolean;
  /** Nightcap removes itself here (Linux). */
  removable: boolean;
  /** Bytes of all the footage that can be reached. */
  footage: number;
  /** A folder with footage that can't be reached. */
  unreachable: string | null;
}

export interface State {
  status: {
    update: UpdateStatus;
    recording: { appid: number; game: string; seconds: number } | null;
    warnings: Warning[];
    /** What this PC records with; null until the probe at start has answered. */
    probe: Probe | null;
  };
  version: string;
  /** The first-run checklist isn't done with. */
  checklist: boolean;
  /** The chosen codec and quality. */
  video: VideoPrefs | null;
  marker: Omit<Marker, "last_command"> | null;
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

export interface Game {
  appid: number;
  name: string;
  shortcut: boolean;
  anti_cheat: string | null;
  skipped: boolean;
  opted_out: boolean;
}

export interface Games {
  games: Game[];
  anti_cheat_opt_out: boolean;
}

export interface Marker {
  kind: "windows" | "portal" | "command";
  hotkey: string | null;
  active: string | null;
  /** `hotkey` was copied from Steam. */
  from_steam: boolean;
  sound: boolean;
  command: string;
  /** `nightcap marker` has come in (a desktop that binds it itself). */
  command_seen: boolean;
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

export type Quality = "low" | "standard" | "high";
export type Codec = "hevc" | "av1";

export interface VideoPrefs {
  quality: Quality;
  codec: Codec;
}

export interface VideoInfo extends VideoPrefs {
  /** `av1_nvenc` opens on this PC. */
  av1: boolean;
  width: number;
  height: number;
  /** The size is the recorded Game window's, not the assumed one. */
  game_window: boolean;
  gb_per_hour: Record<Quality, number>;
}

export interface Limits {
  hours: number;
  gb: number;
}

export interface Held {
  name: string;
  appid: number;
  game: string;
  /** When the Recording began, Unix seconds. */
  start: number;
  seconds: number;
  bytes: number;
  running: boolean;
}

export interface BufferInfo extends Limits {
  /** Oldest first. */
  recordings: Held[];
  seconds: number;
  bytes: number;
  root: string;
  missing: boolean;
  moving: { done: number; total: number } | null;
}

/** What lower limits would delete: per Recording, the seconds that go from its start. */
export interface Preview {
  cuts: Record<string, number>;
  bytes: number;
}

export const api = {
  checkUpdate: () => invoke<void>("check_update"),
  installUpdate: () => invoke<void>("install_update"),
  setBetaUpdates: (beta: boolean) => invoke<void>("set_beta_updates", { beta }),
  buffer: () => invoke<BufferInfo>("buffer"),
  bufferPreview: (prefs: Limits) => invoke<Preview>("buffer_preview", { prefs }),
  setBufferLimits: (prefs: Limits) => invoke<void>("set_buffer_limits", { prefs }),
  pickFolder: () => invoke<string | null>("pick_folder"),
  changeRoot: (root: string, discard: boolean) => invoke<void>("change_root", { root, discard }),
  marker: () => invoke<Marker>("marker"),
  setMarkerHotkey: (combination: Combination) => invoke<void>("set_marker_hotkey", { ...combination }),
  confirmMarkerHotkey: () => invoke<void>("confirm_marker_hotkey"),
  setMarkerSound: (sound: boolean) => invoke<void>("set_marker_sound", { sound }),
  video: () => invoke<VideoInfo>("video"),
  setVideo: (video: VideoPrefs) => invoke<void>("set_video", { video }),
  about: () => invoke<AboutInfo>("about"),
  setAutostart: (on: boolean) => invoke<void>("set_autostart", { on }),
  removeNightcap: (deleteFootage: boolean) => invoke<void>("remove_nightcap", { deleteFootage }),
  games: (search: string) => invoke<Games>("games", { search }),
  setSkipped: (appid: number, skipped: boolean) => invoke<void>("set_skipped", { appid, skipped }),
  state: () => invoke<State>("state"),
  takeView: () => invoke<View | null>("take_view"),
  audio: () => invoke<Audio>("audio"),
  setAudio: (audio: Audio) => invoke<void>("set_audio", { audio }),
  cleanMic: () => invoke<boolean>("clean_mic"),
  setCleanMic: (clean: boolean) => invoke<void>("set_clean_mic", { clean }),
  audioDevices: () => invoke<Devices>("audio_devices"),
  voiceFound: () => invoke<string[]>("voice_found"),
  finishChecklist: () => invoke<void>("finish_checklist"),
  openLog: () => invoke<void>("open_log"),
  openRoot: () => invoke<void>("open_root"),
  followWarning: (id: string) => invoke<void>("follow_warning", { id }),
  onChanged: (run: () => void) => listen("changed", run),
  onNavigate: (run: (view: View) => void) => listen<View>("navigate", (e) => run(e.payload)),
};
