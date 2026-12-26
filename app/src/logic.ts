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
  /** Download stage only; any of these may be missing. */
  downloadedBytes?: number | null;
  totalBytes?: number | null;
  speedBps?: number | null;
  etaSecs?: number | null;
}

export type ActivityLevel = "info" | "warn" | "error" | "debug";

/** Payload of the `activity` event (docs/DESIGN.md, "Activity log"). */
export interface ActivityEvent {
  /** null for work outside a job (video info, yt-dlp update, startup checks). */
  jobId: number | null;
  /** Milliseconds since 1970 (UTC). */
  at: number;
  level: ActivityLevel;
  source: string;
  text: string;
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
  /** Download only the parts the ranges need (each plus 5 s around it). */
  sectionsOnly: boolean;
}

export interface VideoInfo {
  id: string;
  title: string;
  durationSecs: number | null;
  thumbnail: string | null;
}

/** Result of `preview_video`. */
export interface PreviewInfo {
  videoId: string;
  path: string;
  bytes: number;
}

/** Payload of the `preview-progress` event. */
export interface PreviewProgress {
  videoId: string;
  percent: number;
  message: string;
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
  /** "Download only the selected parts", as sent: false when the option is not shown. */
  sectionsOnly: boolean;
}

export const MIN_DISSOLVE = 0.1;
export const MAX_DISSOLVE = 5;
export const DEFAULT_DISSOLVE = 1;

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
      // Without ranges the whole video is wanted anyway.
      sectionsOnly: f.sectionsOnly && f.rangesText.trim() !== "",
    },
  };
}

/**
 * Whether "Download only the selected parts" applies: there are ranges and the video's
 * length is known (the parts to download are worked out from it).
 */
export function sectionsAvailable(rangesText: string, video: VideoInfo | null): boolean {
  return rangesText.trim() !== "" && video !== null && knownLength(video.durationSecs) !== null;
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
  // Rust names the current step in plain words; prefer it while running.
  if (!isFinal(ev.stage) && ev.message?.trim()) stageText = stepFromMessage(ev);
  if (ev.stage === "error" && ev.message) stageText = `Failed: ${ev.message}`;
  else if (isFinal(ev.stage) && ev.message) stageText = ev.message;
  return { value, percentText: `${Math.floor(value)}%`, stageText };
}

/** Last path component, for display. */
export function fileName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

// --- YouTube links ----------------------------------------------------------

const YT_HOSTS = new Set(["youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be"]);
const VIDEO_ID = /^[A-Za-z0-9_-]{11}$/;
const MAX_URL_LEN = 2048;

/**
 * The video id of a link that looks like one YouTube video, else null. A light
 * copy of `cc_download::validate_url` so the UI knows when to start the info
 * lookup; Rust still does the real check. Different forms of the same video
 * (youtu.be, shorts, `&t=`) give the same id.
 */
/**
 * Adds "https://" to a YouTube link typed or pasted without it, e.g.
 * "youtube.com/watch?v=…" or "youtu.be/…". Anything else is returned trimmed, unchanged.
 */
export function withScheme(input: string): string {
  const s = input.trim();
  if (/^[a-z][a-z0-9+.-]*:/i.test(s)) return s;
  if (/^((www|m|music)\.)?youtube\.com([/?#]|$)/i.test(s) || /^youtu\.be\//i.test(s)) {
    return `https://${s}`;
  }
  return s;
}

export function youtubeVideoId(input: string): string | null {
  const s = withScheme(input);
  if (s === "" || s.length > MAX_URL_LEN) return null;
  // ASCII without spaces or control characters, like Rust; no backslashes.
  if (!/^[\x21-\x7e]+$/.test(s) || s.includes("\\")) return null;
  const m = /^https?:\/\/([^/?#]*)([^?#]*)(?:\?([^#]*))?(?:#.*)?$/i.exec(s);
  if (!m) return null;
  const host = m[1].toLowerCase(); // a user name or port never matches the list
  if (!YT_HOSTS.has(host)) return null;
  let path = m[2];
  if (path.length > 1 && path.endsWith("/")) path = path.slice(0, -1);
  const query = m[3] ?? "";
  let id: string | null = null;
  if (host === "youtu.be") {
    const rest = path.startsWith("/") ? path.slice(1) : "";
    id = rest.includes("/") ? null : rest;
  } else if (path === "/watch") {
    const ids = query.split("&").filter((kv) => kv.startsWith("v="));
    id = ids.length === 1 ? ids[0].slice(2) : null;
  } else {
    for (const prefix of ["/shorts/", "/live/", "/embed/"]) {
      if (path.startsWith(prefix)) {
        const rest = path.slice(prefix.length);
        id = rest.includes("/") ? null : rest;
        break;
      }
    }
  }
  return id !== null && VIDEO_ID.test(id) ? id : null;
}

export const BAD_LINK_HINT = "That doesn't look like a YouTube video link.";

/** The short text next to "Download & cut" that says why it cannot start yet. */
export function startHint(s: {
  lookingUp: boolean;
  queued?: boolean;
  video: VideoInfo | null;
  running: boolean;
  rangesText: string;
  ranges: RangesCheck | null;
}): string {
  if (s.running) return "";
  if (s.queued) return "Starts as soon as the video info loads.";
  if (s.lookingUp) return "Loading the video info… You can press Download & cut now.";
  if (!s.video) return "Paste a YouTube video link above.";
  if (s.rangesText.trim() !== "" && s.ranges !== null && !s.ranges.ok) return "Fix the time ranges above.";
  return "";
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
  /** Info for the video in the link field is loading (or waiting to load). */
  lookingUp: boolean;
  /** Download & cut was pressed while loading: the job starts once the info is in. */
  queued: boolean;
}

export interface Controls {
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
  // Loading info and updating yt-dlp both run yt-dlp: one at a time.
  const rangesOk = s.rangesText.trim() === "" || (s.ranges !== null && s.ranges.ok);
  return {
    // While the info loads the job can be queued; the ranges are checked once it is in.
    start:
      !busy &&
      !s.queued &&
      s.outputDir.trim() !== "" &&
      ((!s.loading && s.video !== null && rangesOk) || (s.lookingUp && s.video === null)),
    cancel: (s.running && !s.cancelling) || s.queued,
    between: !s.running && s.mode === "joined",
    dissolve: !s.running && usesDissolve({ mode: s.mode, ...f }),
    changeFolder: !s.running,
    update: !busy && !s.loading,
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

// ---------------------------------------------------------------------------
// Status while something runs: step, elapsed time, stalls, download numbers.

/** Seconds without any output after which the status says it is still waiting. */
export const STALL_SECS = 20;

const hasNum = (n: number | null | undefined): n is number => typeof n === "number" && Number.isFinite(n) && n >= 0;

function hasDownloadFields(ev: ProgressEvent): boolean {
  return [ev.downloadedBytes, ev.totalBytes, ev.speedBps, ev.etaSecs].some(hasNum);
}

/**
 * The step without the numbers: "Downloading video (1 of 2): 45 MB of 120 MB, ..."
 * becomes "Downloading video (1 of 2)" when the numbers are also sent as fields
 * (they are shown on their own line, and the step line is announced to screen
 * readers, so it should not change every two seconds).
 */
export function stepFromMessage(ev: ProgressEvent): string {
  const msg = ev.message.trim();
  if (!hasDownloadFields(ev)) return msg;
  // Same split as Rust's Throttle (the step is the text before the first ": "): the numbers
  // can also start with words ("about 25 s left" when only the time left is known).
  const m = /^(.*?):\s/.exec(msg);
  return m && m[1].trim() ? m[1].trim() : msg;
}

/** Decimal units, as Finder and Explorer show sizes: 45 MB, 1.2 GB. */
export function formatBytes(n: number | null | undefined): string {
  if (!hasNum(n)) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  if (i === 0) return `${Math.round(v)} B`;
  // one decimal below 10 (3.1 MB), whole numbers above (45 MB)
  const txt = v < 10 ? v.toFixed(1).replace(/\.0$/, "") : String(Math.round(v));
  return `${txt} ${units[i]}`;
}

export function formatSpeed(bps: number | null | undefined): string {
  if (!hasNum(bps)) return "";
  return `${formatBytes(bps)}/s`;
}

/** "5 s", "2 min 5 s", "1 h 4 min". */
export function formatSecs(secs: number): string {
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s} s`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  if (h > 0) return m ? `${h} h ${m} min` : `${h} h`;
  return r ? `${m} min ${r} s` : `${m} min`;
}

export function formatEta(secs: number | null | undefined): string {
  if (!hasNum(secs)) return "";
  return `about ${formatSecs(secs)} left`;
}

/** "45 MB of 120 MB · 3.1 MB/s · about 25 s left"; parts that are missing are left out. */
export function downloadLine(ev: ProgressEvent): string {
  const parts: string[] = [];
  const got = formatBytes(ev.downloadedBytes);
  const total = formatBytes(ev.totalBytes);
  if (got && total) parts.push(`${got} of ${total}`);
  else if (got) parts.push(`${got} so far`);
  else if (total) parts.push(`${total} in total`);
  const speed = formatSpeed(ev.speedBps);
  if (speed) parts.push(speed);
  const eta = formatEta(ev.etaSecs);
  if (eta) parts.push(eta);
  return parts.join(" · ");
}

/** Elapsed counter: 0:05, 12:34, 1:02:03. */
export function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = String(total % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
}

export interface BusyTimes {
  startedAt: number;
  /** Last time anything was heard (activity line or progress event). */
  lastHeardAt: number;
  now: number;
  /** Who we are waiting for, e.g. "yt-dlp". */
  waitingFor: string;
}

/** "Elapsed 0:25", plus "Still waiting for yt-dlp — no output for 25 s" after STALL_SECS of silence. */
export function busyMeta(t: BusyTimes): { elapsed: string; stall: string } {
  const elapsed = `Elapsed ${formatElapsed(t.now - t.startedAt)}`;
  const quiet = Math.floor((t.now - Math.max(t.startedAt, t.lastHeardAt)) / 1000);
  const stall = quiet >= STALL_SECS ? `Still waiting for ${t.waitingFor} — no output for ${formatSecs(quiet)}` : "";
  return { elapsed, stall };
}

/** Which tool a job is waiting on in each stage, for the stall text. */
export function toolForStage(stage: Stage): string {
  switch (stage) {
    case "probe":
      return "ffprobe";
    case "process":
      return "ffmpeg";
    default:
      return "yt-dlp";
  }
}

// ---------------------------------------------------------------------------
// Activity log buffer.

export const ACTIVITY_CAP = 1000;

/** Local time of day, 24 h: "14:03:09". */
export function formatClock(at: number): string {
  const d = new Date(at);
  if (Number.isNaN(d.getTime())) return "--:--:--";
  const p = (n: number) => String(n).padStart(2, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/** One line for copying: "14:03:09 yt-dlp text" (warn/error/debug marked). */
export function activityLineText(ev: ActivityEvent): string {
  const lvl = ev.level === "info" ? "" : ` ${ev.level}`;
  return `${formatClock(ev.at)} ${ev.source}${lvl}: ${ev.text}`;
}

export function isShown(ev: ActivityEvent, showDebug: boolean): boolean {
  return showDebug || ev.level !== "debug";
}

/** Keeps the newest `cap` activity lines. */
export class ActivityBuffer {
  private items: ActivityEvent[] = [];
  constructor(readonly cap = ACTIVITY_CAP) {}

  /** Adds a line; returns the line dropped to stay under the cap, if any. */
  push(ev: ActivityEvent): ActivityEvent | null {
    this.items.push(ev);
    return this.items.length > this.cap ? (this.items.shift() ?? null) : null;
  }

  get size(): number {
    return this.items.length;
  }

  visible(showDebug: boolean): ActivityEvent[] {
    return this.items.filter((e) => isShown(e, showDebug));
  }
}

/** Whether a scrolled box is at (or within a few pixels of) its bottom. */
export function isAtBottom(scrollTop: number, scrollHeight: number, clientHeight: number, slack = 8): boolean {
  return scrollHeight - scrollTop - clientHeight <= slack;
}

// --- yt-dlp update check ------------------------------------------------------

/** Payload of `check_ytdlp_update` (docs/DESIGN.md). */
export interface UpdateCheck {
  current: string | null;
  latest: string | null;
  updateAvailable: boolean;
  /** When GitHub was asked, ms since 1970 (UTC). */
  checkedAt: number;
  error: string | null;
}

export interface ToolVersions {
  ytDlp: string | null;
  /** Why `ytDlp` is null: it timed out, or ran and failed; missing: not found. */
  ytDlpProblem?: "notResponding" | "notWorking" | null;
  /** The app runs a yt-dlp from "Update yt-dlp" (not the one in the app). */
  ytDlpUpdated?: boolean;
  ffmpeg: string | null;
}

/** How often the app asks again while it is open. */
export const UPDATE_CHECK_EVERY_MS = 6 * 3600 * 1000;
/** After a failed check (offline, rate-limited), ask again sooner. */
export const UPDATE_RETRY_MS = 30 * 60 * 1000;

export function nextUpdateCheckMs(check: UpdateCheck | null): number {
  return check && check.latest !== null ? UPDATE_CHECK_EVERY_MS : UPDATE_RETRY_MS;
}

/** The update button's text, or null when it is hidden (no newer release known). */
export function updateButtonText(check: UpdateCheck | null): string | null {
  if (!check || !check.updateAvailable || !check.latest) return null;
  return `Update yt-dlp to ${check.latest}`;
}

/** Checked, no error, nothing newer. A failed check says nothing (the reason is in the log). */
export function isUpToDate(check: UpdateCheck | null, shownVersion: string | null): boolean {
  return (
    check !== null &&
    check.error === null &&
    check.latest !== null &&
    !check.updateAvailable &&
    shownVersion !== null &&
    check.current === shownVersion
  );
}

/** "yt-dlp 2026.12.12 · up to date · ffmpeg 7.1". */
export function versionsText(v: ToolVersions, check: UpdateCheck | null): string {
  const upToDate = isUpToDate(check, v.ytDlp) ? " · up to date" : "";
  const missing =
    v.ytDlpProblem === "notResponding" ? "not responding" : v.ytDlpProblem === "notWorking" ? "not working" : "not found";
  return `yt-dlp ${v.ytDlp ?? missing}${upToDate} · ffmpeg ${v.ffmpeg ?? "not found"}`;
}
