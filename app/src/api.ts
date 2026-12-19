// Thin wrappers over the Tauri commands in src-tauri/src/lib.rs.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { ActivityEvent, JobRequest, ProgressEvent, RangesCheck, VideoInfo } from "./logic";

export interface ToolVersions {
  ytDlp: string | null;
  ffmpeg: string | null;
}

export const api = {
  videoInfo: (url: string) => invoke<VideoInfo>("video_info", { url }),
  checkRanges: (text: string, durationSecs: number) =>
    invoke<RangesCheck>("check_ranges", { text, durationSecs }),
  startJob: (request: JobRequest) => invoke<number>("start_job", { request }),
  cancelJob: (jobId: number) => invoke<void>("cancel_job", { jobId }),
  defaultOutputDir: () => invoke<string>("default_output_dir"),
  pickOutputDir: () => invoke<string | null>("pick_output_dir"),
  revealOutput: (path: string) => invoke<void>("reveal_output", { path }),
  toolVersions: () => invoke<ToolVersions>("tool_versions"),
  updateYtdlp: () => invoke<string>("update_ytdlp"),
  onProgress: (cb: (ev: ProgressEvent) => void): Promise<UnlistenFn> =>
    listen<ProgressEvent>("job-progress", (e) => cb(e.payload)),
  onActivity: (cb: (ev: ActivityEvent) => void): Promise<UnlistenFn> =>
    listen<ActivityEvent>("activity", (e) => cb(e.payload)),
  /** Last 200 KB of the log file. */
  readLog: () => invoke<string>("read_log"),
  openLogFolder: () => invoke<void>("open_log_folder"),
  /** Plain-text report for a bug report. */
  diagnostics: () => invoke<string>("diagnostics"),
};

export type Api = typeof api;

/** Tauri rejects with the command's error string; make anything else readable. */
export function errorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  try {
    return JSON.stringify(e);
  } catch {
    return "Unknown error";
  }
}
