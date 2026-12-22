// Mirrors the serde types in src-tauri/src (settings.rs, lib.rs, shell.rs).
export type Source = { kind: "display"; index: number } | { kind: "window"; id: number } | { kind: "audio" } | { kind: "extend" } | { kind: "file"; path: string };
export type Display = { index: number; width: number; height: number; primary: boolean; virtual_display: boolean };
export type AppWindow = { id: number; title: string; exe: string; minimized: boolean };
export type Sources = { displays: Display[]; windows: AppWindow[]; current: Source; extend_ready: boolean };
export type Receiver = { id: string; name: string; model: string; paired: boolean };
export type Info = { source: string; width: number; height: number; fps: number; bitrate_kbps: number; paused: boolean };
export type Settings = {
  schema: number;
  quality: "low" | "balanced" | "high";
  fps: number;
  bitrate_kbps: number | null;
  share_audio: boolean;
  show_cursor: boolean;
  volume: number;
  muted: boolean;
  theme: "system" | "dark" | "light";
  accent: "cyan" | "green" | "violet" | "coral" | "amber";
  density: "comfortable" | "compact";
  remember: boolean;
  last_source: Source | null;
  last_device: string | null;
  auto_hide: boolean;
  autostart: boolean;
  animations: boolean;
  language: "system" | "en" | "de";
  receive: boolean;
};

// `device`: who is mirroring to this PC. `error`: a backend code.
export type ReceiveStatus = { name: string; device: string | null; error: string | null };
