// Pure UI logic: no DOM, no Tauri. Tested in logic.test.ts.

export type Mode = "separate" | "joined";
export type Stage = "info" | "download" | "probe" | "process" | "done" | "error" | "cancelled";

/** Payload of the `job-progress` event (docs/DESIGN.md). */
export interface ProgressEvent {
  jobId: number;
  stage: Stage;
  percent: number;
  clip?: number | null;
  clipCount?: number | null;
  message: string;
  outputs: string[];
  /** Raw technical text for an error (stderr tail etc.); shown collapsed. */
  details?: string | null;
}

export interface JobRequest {
  url: string;
  rangesText: string;
  mode: Mode;
  fadeIn: boolean;
  fadeOut: boolean;
  between: boolean;
  dissolveSecs: number;
  outputDir: string;
}

export interface VideoInfo {
  id: string;
  title: string;
  durationSecs: number | null;
  thumbnail: string | null;
}

export interface RangesCheck {
  ok: boolean;
  ranges: { start: number; end: number }[];
  error: string | null;
}

/** Raw values read from the form. */
export interface FormValues {
  url: string;
  rangesText: string;
  mode: Mode;
  fadeIn: boolean;
  fadeOut: boolean;
  between: boolean;
  dissolveSecs: string;
  outputDir: string;
}

export const MIN_DISSOLVE = 0.1;
export const MAX_DISSOLVE = 5;
export const DEFAULT_DISSOLVE = 0.5;

/** Whether the dissolve length is used at all with these settings. */
export function usesDissolve(f: Pick<FormValues, "mode" | "fadeIn" | "fadeOut" | "between">): boolean {
  return f.fadeIn || f.fadeOut || (f.mode === "joined" && f.between);
}

export function parseDissolve(s: string): number | null {
  const t = s.trim();
  if (!/^\d*(\.\d+)?$/.test(t) || t === "" || t === ".") return null;
  const n = Number(t);
  if (!Number.isFinite(n) || n < MIN_DISSOLVE || n > MAX_DISSOLVE) return null;
  return n;
}

export type BuildResult = { ok: true; request: JobRequest } | { ok: false; error: string };

export function buildRequest(f: FormValues): BuildResult {
  const url = f.url.trim();
  if (!url) return { ok: false, error: "Enter a YouTube link." };
  const outputDir = f.outputDir.trim();
  if (!outputDir) return { ok: false, error: "Choose an output folder." };
  const between = f.mode === "joined" && f.between;
  let dissolveSecs = DEFAULT_DISSOLVE;
  if (usesDissolve(f)) {
    const d = parseDissolve(f.dissolveSecs);
    if (d === null) {
      return { ok: false, error: `Dissolve length must be between ${MIN_DISSOLVE} and ${MAX_DISSOLVE} seconds.` };
    }
    dissolveSecs = d;
  }
  return {
    ok: true,
    request: {
      url,
      rangesText: f.rangesText,
      mode: f.mode,
      fadeIn: f.fadeIn,
      fadeOut: f.fadeOut,
      between,
      dissolveSecs,
      outputDir,
    },
  };
}

/**
 * A video length from yt-dlp, or null when unknown. yt-dlp reports 0 (or
 * nothing) for videos whose length it could not read: that is "unknown", not 0:00.
 */
export function knownLength(secs: number | null | undefined): number | null {
  return typeof secs === "number" && Number.isFinite(secs) && secs > 0 ? secs : null;
}

/** 75.5 -> "1:15.5", 3723 -> "1:02:03". */
export function formatDuration(secs: number | null | undefined): string {
  if (secs === null || secs === undefined || !Number.isFinite(secs) || secs < 0) return "–";
  const tenths = Math.round(secs * 10);
  const whole = Math.floor(tenths / 10);
  const frac = tenths % 10;
  const h = Math.floor(whole / 3600);
  const m = Math.floor((whole % 3600) / 60);
  const s = whole % 60;
  const ss = String(s).padStart(2, "0") + (frac ? `.${frac}` : "");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

export interface RangesSummary {
  text: string;
  error: boolean;
}

export const LENGTH_UNKNOWN = "Length unknown — ranges will be checked after download";

/**
 * `lengthKnown` false: yt-dlp reported no duration (premieres, some former
 * live streams), so `check` was a syntax-only check and `end` has no real value.
 */
export function rangesSummary(rangesText: string, check: RangesCheck | null, lengthKnown = true): RangesSummary {
  if (rangesText.trim() === "") return { text: "No ranges: the whole video will be saved.", error: false };
  if (!check) return { text: "Checking…", error: false };
  if (!check.ok) return { text: check.error || "These ranges are not valid.", error: true };
  const n = check.ranges.length;
  if (!lengthKnown) return { text: `${n} ${n === 1 ? "range" : "ranges"}. ${LENGTH_UNKNOWN}.`, error: false };
  const total = check.ranges.reduce((acc, r) => acc + Math.max(0, r.end - r.start), 0);
  return { text: `${n} ${n === 1 ? "range" : "ranges"}, total ${formatDuration(total)}`, error: false };
}

const STAGE_TEXT: Record<Stage, string> = {
  info: "Getting video info",
  download: "Downloading",
  probe: "Reading the video",
  process: "Processing",
  done: "Done",
  error: "Failed",
  cancelled: "Cancelled",
};

export function isFinal(stage: Stage): boolean {
  return stage === "done" || stage === "error" || stage === "cancelled";
}

export interface ProgressView {
  /** 0..100 for the progress bar. */
  value: number;
  percentText: string;
  stageText: string;
}

export function formatProgress(ev: ProgressEvent): ProgressView {
  const raw = Number.isFinite(ev.percent) ? ev.percent : 0;
  const value = Math.min(100, Math.max(0, raw));
  let stageText = STAGE_TEXT[ev.stage] ?? "Working";
  if (ev.stage === "process" && ev.clip && ev.clipCount && ev.clipCount > 1) {
    stageText = `Processing clip ${ev.clip} of ${ev.clipCount}`;
  }
  if (ev.stage === "error" && ev.message) stageText = `Failed: ${ev.message}`;
  else if (isFinal(ev.stage) && ev.message) stageText = ev.message;
  return { value, percentText: `${Math.floor(value)}%`, stageText };
}

/** Last path component, for display. */
export function fileName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

export interface UiState {
  loading: boolean;
  video: VideoInfo | null;
  rangesText: string;
  ranges: RangesCheck | null;
  mode: Mode;
  outputDir: string;
  running: boolean;
  cancelling: boolean;
  updating: boolean;
}

export interface Controls {
  load: boolean;
  start: boolean;
  cancel: boolean;
  between: boolean;
  dissolve: boolean;
  changeFolder: boolean;
  update: boolean;
  inputs: boolean;
}

export function controlStates(s: UiState, f: Pick<FormValues, "fadeIn" | "fadeOut" | "between">): Controls {
  const busy = s.running || s.updating;
  const rangesOk = s.rangesText.trim() === "" || (s.ranges !== null && s.ranges.ok);
  return {
    load: !s.loading && !s.running,
    start: !busy && !s.loading && s.video !== null && rangesOk && s.outputDir.trim() !== "",
    cancel: s.running && !s.cancelling,
    between: !s.running && s.mode === "joined",
    dissolve: !s.running && usesDissolve({ mode: s.mode, ...f }),
    changeFolder: !s.running,
    update: !busy,
    inputs: !s.running,
  };
}

/**
 * Matches progress events to the job this window started. Events can arrive
 * before `start_job` returns the id, and a fast failure can finish the job
 * before then too.
 */
export class JobTracker {
  private current: number | null = null;
  private pending = false;
  private finished = new Set<number>();

  /** Call right before invoking start_job. */
  begin(): void {
    this.pending = true;
    this.current = null;
  }

  /** Call when start_job failed. */
  abort(): void {
    this.pending = false;
    this.current = null;
  }

  /** Call with the id start_job returned. Returns false if that job already finished. */
  started(id: number): boolean {
    this.pending = false;
    if (this.finished.has(id)) {
      this.current = null;
      return false;
    }
    this.current = id;
    return true;
  }

  get jobId(): number | null {
    return this.current;
  }

  get active(): boolean {
    return this.pending || this.current !== null;
  }

  /** Whether to show this event. Final events end tracking. */
  accept(ev: ProgressEvent): boolean {
    const mine = this.current !== null ? ev.jobId === this.current : this.pending;
    if (!mine) return false;
    if (isFinal(ev.stage)) {
      this.finished.add(ev.jobId);
      if (this.current === ev.jobId) this.current = null;
    } else if (this.pending && this.current === null) {
      // adopt the id early so cancel works before start_job returns
      this.current = ev.jobId;
    }
    return true;
  }
}
