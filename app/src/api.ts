// Thin wrappers over the Tauri commands in src-tauri/src/lib.rs.
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ActivityEvent,
  JobRequest,
  PreviewInfo,
  PreviewProgress,
  ProgressEvent,
  RangesCheck,
  ToolVersions,
  UpdateCheck,
  VideoInfo,
} from "./logic";

export type { ToolVersions, UpdateCheck } from "./logic";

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
  /** Is a newer yt-dlp out? Rust asks GitHub at most every 6 hours. */
  checkYtdlpUpdate: () => invoke<UpdateCheck>("check_ytdlp_update"),
  updateYtdlp: () => invoke<string>("update_ytdlp"),
  /** Go back from an updated yt-dlp to the one in the app; returns its version. */
  useBundledYtdlp: () => invoke<string>("use_bundled_ytdlp"),
  onProgress: (cb: (ev: ProgressEvent) => void): Promise<UnlistenFn> =>
    listen<ProgressEvent>("job-progress", (e) => cb(e.payload)),
  onActivity: (cb: (ev: ActivityEvent) => void): Promise<UnlistenFn> =>
    listen<ActivityEvent>("activity", (e) => cb(e.payload)),
  /** Download (or reuse) the small preview for "Pick on video". */
  previewVideo: (url: string) => invoke<PreviewInfo>("preview_video", { url }),
  /** Stop a preview download and delete the preview. */
  discardPreview: () => invoke<void>("discard_preview"),
  /** The asset URL the <video> plays; Rust allows exactly the preview file. */
  previewSrc: (path: string) => convertFileSrc(path),
  onPreviewProgress: (cb: (ev: PreviewProgress) => void): Promise<UnlistenFn> =>
    listen<PreviewProgress>("preview-progress", (e) => cb(e.payload)),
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
