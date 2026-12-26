// DOM wiring. Everything from Rust or yt-dlp goes in with textContent (never innerHTML).
import type { Api } from "./api";
import { errorText } from "./api";
import { clipsToText, mountPicker } from "./picker";
import {
  ActivityBuffer,
  JobTracker,
  LENGTH_UNKNOWN,
  buildRequest,
  controlStates,
  fileName,
  formatDuration,
  formatProgress,
  isFinal,
  knownLength,
  rangesSummary,
  sectionsAvailable,
  activityLineText,
  busyMeta,
  downloadLine,
  formatClock,
  isAtBottom,
  isShown,
  toolForStage,
  youtubeVideoId,
  withScheme,
  startHint,
  BAD_LINK_HINT,
  nextUpdateCheckMs,
  updateButtonText,
  versionsText,
  type ActivityEvent,
  type PreviewProgress,
  type ToolVersions,
  type UpdateCheck,
  type FormValues,
  type Mode,
  type ProgressEvent,
  type Stage,
  type UiState,
  type VideoInfo,
} from "./logic";

const ACTIVITY_OPEN_KEY = "clipcutter.activityOpen";
/** Lines kept per running task, for an error's Details when Rust sends none. */
const TASK_LINES = 40;

type BusyKind = "video" | "job" | "update" | "preview";

/** A preview left unused this long (the Pick tab closed) is deleted. */
const PREVIEW_IDLE_MS = 15 * 60 * 1000;

interface Busy {
  startedAt: number;
  lastHeardAt: number;
  waitingFor: () => string;
  matches: (ev: ActivityEvent) => boolean;
  lines: ActivityEvent[];
  last: ActivityEvent | null;
  meta: HTMLElement;
  lastEl: HTMLElement;
}

/** "Copy diagnostics" and "Open log folder", with a fallback box when the clipboard is refused. */
function helpActions(doc: Document, api: Api, prefix: string, link = false): HTMLElement {
  const box = doc.createElement("div");
  box.className = "help-actions";
  const row = doc.createElement("p");
  row.className = "row small";
  const copy = doc.createElement("button");
  copy.type = "button";
  copy.id = `${prefix}-copy-diagnostics`;
  copy.textContent = "Copy diagnostics";
  const open = doc.createElement("button");
  open.type = "button";
  open.id = `${prefix}-open-log`;
  open.textContent = "Open log folder";
  if (link) {
    copy.className = "link";
    open.className = "link";
  }
  const status = doc.createElement("span");
  status.id = `${prefix}-help-status`;
  status.setAttribute("role", "status");
  status.setAttribute("aria-live", "polite");
  row.append(copy, open, status);
  const label = doc.createElement("label");
  label.htmlFor = `${prefix}-diagnostics-text`;
  label.className = "small";
  label.textContent = "Diagnostics report (select all and copy it):";
  label.hidden = true;
  const area = doc.createElement("textarea");
  area.id = `${prefix}-diagnostics-text`;
  area.className = "diagnostics-text";
  area.readOnly = true;
  area.rows = 8;
  area.spellcheck = false;
  area.hidden = true;
  box.append(row, label, area);

  copy.addEventListener("click", async () => {
    status.textContent = "Collecting diagnostics…";
    status.classList.remove("error");
    let text: string;
    try {
      text = await api.diagnostics();
    } catch (e) {
      status.textContent = `Could not collect diagnostics: ${errorText(e)}`;
      status.classList.add("error");
      return;
    }
    try {
      const clip = doc.defaultView?.navigator.clipboard;
      if (!clip) throw new Error("no clipboard");
      await clip.writeText(text);
      status.textContent = "Diagnostics copied. Paste them into your bug report.";
      label.hidden = true;
      area.hidden = true;
    } catch {
      status.textContent = "Could not copy automatically. The report is below: select it and copy it.";
      area.value = text;
      label.hidden = false;
      area.hidden = false;
      area.focus();
      area.select();
    }
  });
  open.addEventListener("click", () => {
    status.classList.remove("error");
    api.openLogFolder().then(
      () => (status.textContent = ""),
      (e) => {
        status.textContent = `Could not open the log folder: ${errorText(e)}`;
        status.classList.add("error");
      },
    );
  });
  return box;
}

interface ErrorPanel {
  show(details: string): void;
  hide(): void;
}

/** "Details" disclosure (text only) plus, optionally, the help buttons. */
function errorPanel(doc: Document, api: Api, box: HTMLElement, prefix: string, withHelp = true): ErrorPanel {
  const details = doc.createElement("details");
  details.id = `${prefix}-details`;
  details.className = "error-details";
  const summary = doc.createElement("summary");
  summary.textContent = "Details";
  const pre = doc.createElement("pre");
  pre.id = `${prefix}-details-text`;
  pre.className = "small";
  const row = doc.createElement("p");
  row.className = "small";
  const copy = doc.createElement("button");
  copy.type = "button";
  copy.id = `${prefix}-copy-details`;
  copy.textContent = "Copy details";
  const status = doc.createElement("span");
  status.id = `${prefix}-copy-status`;
  status.setAttribute("role", "status");
  status.setAttribute("aria-live", "polite");
  row.append(copy, " ", status);
  details.append(summary, pre, row);
  box.replaceChildren(details);
  if (withHelp) box.append(helpActions(doc, api, prefix));
  box.hidden = true;

  copy.addEventListener("click", async () => {
    try {
      const clip = doc.defaultView?.navigator.clipboard;
      if (!clip) throw new Error("no clipboard");
      await clip.writeText(pre.textContent ?? "");
      status.textContent = "Copied.";
    } catch {
      status.textContent = "Could not copy. Select the text and copy it instead.";
    }
  });

  return {
    show(text: string) {
      const t = text.trim();
      pre.textContent = t;
      status.textContent = "";
      details.open = false;
      details.hidden = t === "";
      box.hidden = t === "" && !withHelp;
    },
    hide() {
      pre.textContent = "";
      status.textContent = "";
      details.open = false;
      box.hidden = true;
    },
  };
}

function $<T extends HTMLElement>(doc: Document, id: string): T {
  const el = doc.getElementById(id);
  if (!el) throw new Error(`missing #${id}`);
  return el as T;
}

export interface MountOptions {
  /** Delay before live range validation, ms. */
  debounceMs?: number;
  /** Pause in typing after which the link is looked up, ms. */
  urlDebounceMs?: number;
  /** Time after leaving the Pick tab before the preview is deleted, ms. */
  previewIdleMs?: number;
}

type Tab = "text" | "pick";

/** The preview for the Pick tab: loading, ready, failed, or waiting for a job/update/lookup. */
interface PreviewState {
  id: string;
  status: "loading" | "ready" | "failed" | "waiting";
}

interface Lookup {
  id: string;
  url: string;
}

export async function mountApp(doc: Document, api: Api, opts: MountOptions = {}) {
  const debounceMs = opts.debounceMs ?? 250;
  const urlDebounceMs = opts.urlDebounceMs ?? 600;
  const previewIdleMs = opts.previewIdleMs ?? PREVIEW_IDLE_MS;
  const el = {
    urlForm: $<HTMLFormElement>(doc, "url-form"),
    url: $<HTMLInputElement>(doc, "url"),
    urlHint: $(doc, "url-hint"),
    videoStatus: $(doc, "video-status"),
    card: $(doc, "video-card"),
    thumb: $<HTMLImageElement>(doc, "thumb"),
    title: $(doc, "video-title"),
    duration: $(doc, "video-duration"),
    ranges: $<HTMLTextAreaElement>(doc, "ranges"),
    tabText: $<HTMLButtonElement>(doc, "tab-text"),
    tabPick: $<HTMLButtonElement>(doc, "tab-pick"),
    panelText: $(doc, "panel-text"),
    panelPick: $(doc, "panel-pick"),
    pickMessage: $(doc, "pick-message"),
    pickBlocked: $(doc, "pick-blocked"),
    pickToText: $<HTMLButtonElement>(doc, "pick-to-text"),
    pickBody: $(doc, "pick-body"),
    pickVideo: $<HTMLVideoElement>(doc, "pick-video"),
    pickPreviewStatus: $(doc, "pick-preview-status"),
    pickPreviewMeta: $(doc, "pick-preview-meta"),
    pickPreviewLast: $(doc, "pick-preview-last"),
    pickPreviewRetry: $<HTMLButtonElement>(doc, "pick-preview-retry"),
    rangesStatus: $(doc, "ranges-status"),
    fadeIn: $<HTMLInputElement>(doc, "fade-in"),
    fadeOut: $<HTMLInputElement>(doc, "fade-out"),
    between: $<HTMLInputElement>(doc, "between"),
    dissolve: $<HTMLInputElement>(doc, "dissolve"),
    sectionsRow: $(doc, "sections-row"),
    sectionsOnly: $<HTMLInputElement>(doc, "sections-only"),
    folder: $<HTMLOutputElement>(doc, "folder"),
    changeFolder: $<HTMLButtonElement>(doc, "change-folder"),
    start: $<HTMLButtonElement>(doc, "start"),
    startHint: $(doc, "start-hint"),
    cancel: $<HTMLButtonElement>(doc, "cancel"),
    progressBox: $(doc, "progress-box"),
    videoMeta: $(doc, "video-meta"),
    videoLast: $(doc, "video-last"),
    videoError: $(doc, "video-error"),
    jobDownload: $(doc, "job-download"),
    jobMeta: $(doc, "job-meta"),
    jobLast: $(doc, "job-last"),
    jobError: $(doc, "job-error"),
    updateMeta: $(doc, "update-meta"),
    updateLast: $(doc, "update-last"),
    updateError: $(doc, "update-error"),
    footerHelp: $(doc, "footer-help"),
    activity: $<HTMLDetailsElement>(doc, "activity"),
    showDebug: $<HTMLInputElement>(doc, "show-debug"),
    activityLines: $<HTMLOListElement>(doc, "activity-lines"),
    activityEmpty: $(doc, "activity-empty"),
    progress: $<HTMLProgressElement>(doc, "progress"),
    stage: $(doc, "stage"),
    percent: $(doc, "percent"),
    formError: $(doc, "form-error"),
    results: $(doc, "results"),
    outputs: $<HTMLUListElement>(doc, "outputs"),
    versions: $(doc, "versions"),
    update: $<HTMLButtonElement>(doc, "update"),
    useBundled: $<HTMLButtonElement>(doc, "use-bundled"),
    updateStatus: $(doc, "update-status"),
  };
  const modeInputs = Array.from(doc.querySelectorAll<HTMLInputElement>('input[name="mode"]'));

  const state: UiState = {
    loading: false,
    video: null,
    rangesText: "",
    ranges: null,
    mode: "joined",
    outputDir: "",
    running: false,
    cancelling: false,
    updating: false,
    lookingUp: false,
    queued: false,
  };
  /** The video a queued Download & cut is for. */
  let queuedId: string | null = null;
  const tracker = new JobTracker();
  // Video info lookups. video_info has no cancel and yt-dlp runs one at a time,
  // so a lookup for a link that changed is left to finish, its result is
  // ignored, and the lookup for the new link starts after it.
  /** The video in the link field right now (null: empty or not a video link). */
  let wantedId: string | null = null;
  /** Video info that loaded, by video id (going back to a link needs no new lookup). */
  const loaded = new Map<string, VideoInfo>();
  /** Last video a lookup was started for: never the same one twice in a row. */
  let lastRequestedId: string | null = null;
  let inflight: (Lookup & { seq: number }) | null = null;
  /** Waiting for the running lookup (or a yt-dlp update) to finish. */
  let pending: Lookup | null = null;
  let lookupSeq = 0;
  /** The lookup whose result is still wanted; 0 = none. */
  let currentSeq = 0;
  let urlTimer: ReturnType<typeof setTimeout> | undefined;
  let pasted = false;
  let rangesSeq = 0;
  let rangesTimer: ReturnType<typeof setTimeout> | undefined;
  let jobStage: Stage = "info";
  let versions: ToolVersions | null = null;
  let updateCheck: UpdateCheck | null = null;
  let checkTimer: ReturnType<typeof setTimeout> | undefined;
  /** A check came due while a job or update ran. */
  let checkWanted = false;
  let tab: Tab = "text";
  /** The picker holds the clips read from the text for this visit of the Pick tab. */
  let pickLive = false;
  let preview: PreviewState | null = null;
  let previewSeq = 0;
  let previewIdle: ReturnType<typeof setTimeout> | undefined;
  /**
   * The last discard_preview call. Rust's discard stops whatever preview runs and deletes the
   * folder, so the next preview is asked for only once it is done.
   */
  let discarding: Promise<unknown> = Promise.resolve();

  const picker = mountPicker(doc, {
    duration: () => state.video?.durationSecs ?? null,
    // Only while it shows the clips read from the text: a hidden or blocked picker never writes.
    canEdit: () => !state.running && tab === "pick" && pickLive,
    write: (clips) => {
      el.ranges.value = clipsToText(clips, state.video?.durationSecs ?? null);
      scheduleRangesCheck();
    },
  });

  const videoErr = errorPanel(doc, api, el.videoError, "video");
  const retryRow = doc.createElement("p");
  retryRow.className = "row retry-row";
  const retry = doc.createElement("button");
  retry.type = "button";
  retry.id = "video-retry";
  retry.textContent = "Try again";
  retryRow.append(retry);
  el.videoError.prepend(retryRow);
  const jobErr = errorPanel(doc, api, el.jobError, "job");
  // the footer has the help buttons already
  const updateErr = errorPanel(doc, api, el.updateError, "update", false);
  el.footerHelp.replaceChildren(helpActions(doc, api, "footer", true));

  // --- what is running right now ------------------------------------------
  const busy = new Map<BusyKind, Busy>();
  let ticker: ReturnType<typeof setInterval> | undefined;

  function renderBusy(b: Busy) {
    const m = busyMeta({ startedAt: b.startedAt, lastHeardAt: b.lastHeardAt, now: Date.now(), waitingFor: b.waitingFor() });
    b.meta.textContent = m.stall ? `${m.elapsed} · ${m.stall}` : m.elapsed;
    b.meta.classList.toggle("stalled", m.stall !== "");
    b.meta.hidden = false;
    b.lastEl.textContent = b.last ? `${b.last.source}: ${b.last.text}` : "";
    b.lastEl.hidden = !b.last;
  }

  function beginBusy(kind: BusyKind, meta: HTMLElement, lastEl: HTMLElement, waitingFor: () => string, matches: (ev: ActivityEvent) => boolean) {
    const now = Date.now();
    const b: Busy = { startedAt: now, lastHeardAt: now, waitingFor, matches, lines: [], last: null, meta, lastEl };
    busy.set(kind, b);
    renderBusy(b);
    if (ticker === undefined) {
      ticker = setInterval(() => busy.forEach(renderBusy), 1000);
    }
  }

  /** Stops the counter; returns the lines heard while it ran (for Details). */
  function endBusy(kind: BusyKind): string {
    const b = busy.get(kind);
    if (!b) return "";
    busy.delete(kind);
    b.meta.hidden = true;
    b.meta.textContent = "";
    b.lastEl.hidden = true;
    b.lastEl.textContent = "";
    if (busy.size === 0 && ticker !== undefined) {
      clearInterval(ticker);
      ticker = undefined;
    }
    return b.lines.map(activityLineText).join("\n");
  }

  function heard(kind: BusyKind) {
    const b = busy.get(kind);
    if (!b) return;
    b.lastHeardAt = Date.now();
    renderBusy(b);
  }

  // --- activity log ---------------------------------------------------------
  const log = new ActivityBuffer();

  function activityItem(ev: ActivityEvent): HTMLLIElement {
    const li = doc.createElement("li");
    li.className = `level-${ev.level}`;
    const time = doc.createElement("time");
    time.className = "at";
    time.dateTime = new Date(Number.isFinite(ev.at) ? ev.at : 0).toISOString();
    time.textContent = formatClock(ev.at);
    const src = doc.createElement("span");
    src.className = "source";
    src.textContent = ev.source;
    const text = doc.createElement("span");
    text.className = "text";
    text.textContent = ev.level === "info" ? ev.text : `${ev.level}: ${ev.text}`;
    li.append(time, " ", src, " ", text);
    return li;
  }

  function stickToBottom(fn: () => void) {
    const box = el.activityLines;
    const atBottom = isAtBottom(box.scrollTop, box.scrollHeight, box.clientHeight);
    fn();
    if (atBottom) box.scrollTop = box.scrollHeight;
  }

  function renderActivity() {
    const items = log.visible(el.showDebug.checked).map(activityItem);
    el.activityLines.replaceChildren(...items);
    el.activityEmpty.hidden = items.length > 0;
    el.activityLines.scrollTop = el.activityLines.scrollHeight;
  }

  function onActivity(ev: ActivityEvent) {
    if (!ev || typeof ev.text !== "string") return;
    const showDebug = el.showDebug.checked;
    const dropped = log.push(ev);
    stickToBottom(() => {
      if (dropped && isShown(dropped, showDebug)) el.activityLines.firstElementChild?.remove();
      if (isShown(ev, showDebug)) el.activityLines.append(activityItem(ev));
    });
    el.activityEmpty.hidden = el.activityLines.childElementCount > 0;
    for (const [kind, b] of busy) {
      if (!b.matches(ev)) continue;
      if (ev.level !== "debug") {
        b.last = ev;
        b.lines.push(ev);
        if (b.lines.length > TASK_LINES) b.lines.shift();
      }
      heard(kind);
    }
  }

  const outsideJob = (ev: ActivityEvent) => ev.jobId === null;
  const ofThisJob = (ev: ActivityEvent) =>
    ev.jobId !== null && (tracker.jobId !== null ? ev.jobId === tracker.jobId : tracker.active);

  const formValues = (): FormValues => ({
    url: el.url.value,
    rangesText: el.ranges.value,
    mode: state.mode,
    fadeIn: el.fadeIn.checked,
    fadeOut: el.fadeOut.checked,
    between: el.between.checked,
    dissolveSecs: el.dissolve.value,
    outputDir: state.outputDir,
    sectionsOnly: el.sectionsOnly.checked && sectionsAvailable(el.ranges.value, state.video),
  });

  function render() {
    state.lookingUp = pending !== null || (inflight !== null && inflight.seq === currentSeq);
    if (runQueued()) return;
    const c = controlStates(state, formValues());
    el.url.disabled = !c.inputs;
    el.ranges.disabled = !c.inputs;
    modeInputs.forEach((m) => (m.disabled = !c.inputs));
    el.fadeIn.disabled = !c.inputs;
    el.fadeOut.disabled = !c.inputs;
    el.between.disabled = !c.between;
    el.dissolve.disabled = !c.dissolve;
    // Only with ranges and a known length; hidden (and not sent) otherwise.
    el.sectionsRow.hidden = !sectionsAvailable(state.rangesText, state.video);
    el.sectionsOnly.disabled = !c.inputs;
    el.changeFolder.disabled = !c.changeFolder;
    el.start.disabled = !c.start;
    el.cancel.hidden = !state.running && !state.queued;
    el.start.textContent = state.queued ? "Queued…" : "Download & cut";
    el.cancel.disabled = !c.cancel;
    el.update.disabled = !c.update;
    el.useBundled.disabled = !c.update;
    el.useBundled.hidden = !(versions?.ytDlpUpdated ?? false) && !state.updating;
    retry.disabled = state.loading || state.running;
    el.startHint.textContent = startHint({
      lookingUp: state.lookingUp,
      queued: state.queued,
      video: state.video,
      running: state.running,
      rangesText: state.rangesText,
      ranges: state.ranges,
    });
    // Shown only when a check found a newer release (and never hidden mid-update).
    const updateText = updateButtonText(updateCheck);
    el.update.hidden = updateText === null && !state.updating;
    if (updateText !== null) el.update.textContent = updateText;
    el.folder.textContent = state.outputDir || "–";
    const sum = rangesSummary(state.rangesText, state.ranges, state.video?.durationSecs != null);
    el.rangesStatus.textContent =
      state.video || state.rangesText.trim() === "" ? sum.text : "The ranges are checked once the video info has loaded.";
    el.rangesStatus.classList.toggle("error", sum.error);
    el.ranges.setAttribute("aria-invalid", sum.error ? "true" : "false");
    syncPick();
    // A lookup waiting for a yt-dlp update starts once the update is done.
    if (pending && !inflight && !state.updating && !state.running) void runLookup(pending);
    maybeStartPreview();
  }

  // --- Pick on video ----------------------------------------------------------

  function showTab(next: Tab, focus = false) {
    if (next === tab) return;
    tab = next;
    const pick = next === "pick";
    el.tabText.setAttribute("aria-selected", pick ? "false" : "true");
    el.tabPick.setAttribute("aria-selected", pick ? "true" : "false");
    el.tabText.tabIndex = pick ? -1 : 0;
    el.tabPick.tabIndex = pick ? 0 : -1;
    el.panelText.hidden = pick;
    el.panelPick.hidden = !pick;
    // Each visit reads the clips from the text again (the text is the source of truth).
    pickLive = false;
    clearTimeout(previewIdle);
    previewIdle = undefined;
    if (!pick) {
      picker.pause();
      if (preview) previewIdle = setTimeout(dropPreview, previewIdleMs);
    }
    if (focus) (pick ? el.tabPick : el.tabText).focus();
    render();
  }

  /** What the Pick tab shows: a message, "fix the text first", or the picker. */
  function syncPick() {
    if (tab !== "pick") return;
    let msg = "";
    let blocked = false;
    let body = false;
    if (!state.video) {
      msg = state.lookingUp ? "Loading the video info…" : "Paste a YouTube video link above first.";
    } else if (state.video.durationSecs === null) {
      msg = "The video's length is not known, so there is no timeline. Use the Text tab.";
    } else if (pickLive) {
      body = true;
    } else if (state.rangesText.trim() === "") {
      picker.setClips([]);
      pickLive = body = true;
    } else if (state.ranges === null) {
      msg = "Checking the ranges…";
    } else if (!state.ranges.ok) {
      // Never guess: the text keeps what the user typed until they fix it.
      blocked = true;
    } else {
      picker.setClips(state.ranges.ranges);
      pickLive = body = true;
    }
    el.pickMessage.textContent = msg;
    el.pickMessage.hidden = msg === "";
    el.pickBlocked.hidden = !blocked;
    el.pickBody.hidden = !body;
    if (body) picker.render();
  }

  function previewStatus(text: string, error = false) {
    el.pickPreviewStatus.textContent = text;
    el.pickPreviewStatus.classList.toggle("error", error);
  }

  /** Why the preview has to wait right now, or "" when it may load. */
  function previewWait(): string {
    if (state.running || state.queued) return "The preview loads after Download & cut is done.";
    if (state.updating) return "The preview loads after the yt-dlp update.";
    if (state.loading) return "The preview loads after the video info.";
    return "";
  }

  /** Load the preview once the Pick tab is open and the video info is in (not before). */
  function maybeStartPreview() {
    if (tab !== "pick" || !state.video || state.video.durationSecs === null) return;
    const id = state.video.id;
    if (youtubeVideoId(el.url.value) !== id) return;
    if (preview && preview.id === id && preview.status !== "waiting") return;
    const wait = previewWait();
    if (wait) {
      preview = { id, status: "waiting" };
      previewStatus(wait);
      return;
    }
    void loadPreview(id, withScheme(el.url.value));
  }

  async function loadPreview(id: string, url: string) {
    const seq = ++previewSeq;
    preview = { id, status: "loading" };
    el.pickPreviewRetry.hidden = true;
    previewStatus("Loading a small preview of the video…");
    endBusy("preview");
    beginBusy("preview", el.pickPreviewMeta, el.pickPreviewLast, () => "yt-dlp", outsideJob);
    let failed: string | null = null;
    try {
      await discarding;
      if (seq !== previewSeq) return;
      const r = await api.previewVideo(url);
      if (seq !== previewSeq) return;
      if (r.videoId !== id) throw new Error("The preview is for another video.");
      endBusy("preview");
      preview = { id, status: "ready" };
      previewStatus("");
      picker.setSource(api.previewSrc(r.path));
    } catch (e) {
      if (seq !== previewSeq) return;
      endBusy("preview");
      // Stopped for Download & cut (or an update): it loads again afterwards.
      if (previewWait()) {
        preview = { id, status: "waiting" };
        previewStatus(previewWait());
      } else {
        failed = errorText(e);
        preview = { id, status: "failed" };
        previewStatus(failed, !failed.startsWith("No preview:"));
        // Too long or too large: trying again would not help.
        el.pickPreviewRetry.hidden = failed.startsWith("No preview:");
      }
    }
    render();
  }

  /** Stop and delete the preview (another video, or the tab was left for a while). */
  function dropPreview() {
    previewSeq++;
    clearTimeout(previewIdle);
    previewIdle = undefined;
    if (preview) {
      preview = null;
      endBusy("preview");
      discarding = api.discardPreview().catch(() => {});
    }
    picker.setSource(null);
    previewStatus("");
    el.pickPreviewRetry.hidden = true;
  }

  function onPreviewProgress(ev: PreviewProgress) {
    if (!ev || preview?.status !== "loading" || ev.videoId !== preview.id) return;
    const pct = Number.isFinite(ev.percent) ? Math.floor(Math.min(100, Math.max(0, ev.percent))) : 0;
    previewStatus(`Loading a small preview of the video… ${pct}%`);
    heard("preview");
  }

  function clearQueue(msg = "") {
    state.queued = false;
    queuedId = null;
    el.formError.textContent = msg;
  }

  /**
   * Starts a queued job once its video info is in and the ranges are checked,
   * or drops it when that can no longer happen. True when it started the job
   * (startJob renders).
   */
  function runQueued(): boolean {
    if (!state.queued) return false;
    if (queuedId !== wantedId) {
      clearQueue();
      return false;
    }
    if (state.lookingUp) return false;
    if (!state.video) {
      clearQueue("The video info didn't load, so nothing was downloaded.");
      return false;
    }
    if (state.loading || state.updating || state.running) return false;
    if (state.rangesText.trim() !== "") {
      if (state.ranges === null) return false; // still being checked
      if (!state.ranges.ok) {
        clearQueue("Nothing was downloaded: fix the time ranges, then press Download & cut.");
        return false;
      }
    }
    clearQueue();
    void startJob();
    return true;
  }

  function queueJob() {
    el.formError.textContent = "";
    queuedId = wantedId;
    state.queued = true;
    render();
  }

  function setVideoError(msg: string) {
    if (msg === "") videoErr.hide();
    el.videoStatus.textContent = msg;
    el.videoStatus.classList.toggle("error", msg !== "");
  }

  async function checkRanges() {
    const seq = ++rangesSeq;
    state.rangesText = el.ranges.value;
    if (state.rangesText.trim() === "" || !state.video) {
      state.ranges = null;
      render();
      return;
    }
    try {
      // 0 = unknown length: Rust then checks the syntax only (no upper bound).
      const res = await api.checkRanges(state.rangesText, state.video.durationSecs ?? 0);
      if (seq !== rangesSeq) return;
      state.ranges = res;
    } catch (e) {
      if (seq !== rangesSeq) return;
      state.ranges = { ok: false, ranges: [], error: errorText(e) };
    }
    render();
  }

  function scheduleRangesCheck() {
    state.rangesText = el.ranges.value;
    state.ranges = null;
    rangesSeq++;
    render();
    clearTimeout(rangesTimer);
    rangesTimer = setTimeout(() => void checkRanges(), debounceMs);
  }

  function showCard(info: VideoInfo | null) {
    if (!info) {
      el.card.hidden = true;
      return;
    }
    el.title.textContent = info.title;
    el.duration.textContent = info.durationSecs != null ? `Length ${formatDuration(info.durationSecs)}` : LENGTH_UNKNOWN;
    if (info.thumbnail) {
      el.thumb.src = info.thumbnail;
      el.thumb.hidden = false;
    } else {
      el.thumb.removeAttribute("src");
      el.thumb.hidden = true;
    }
    el.card.hidden = false;
  }

  /** The video shown is the one in the field, or none. */
  function syncVideo() {
    const video = (wantedId !== null && loaded.get(wantedId)) || null;
    if (video === state.video) return;
    state.video = video;
    pickLive = false;
    // The preview of another video is deleted at once.
    if (preview && preview.id !== video?.id) dropPreview();
    showCard(video);
    void checkRanges();
  }

  /** Status line while a lookup runs or waits; false when none does. */
  function lookupStatus(): boolean {
    let text: string;
    if (inflight && inflight.seq === currentSeq) text = "Getting video info from YouTube…";
    else if (inflight && pending) text = "Finishing the previous lookup, then loading this link…";
    else if (inflight) text = "Finishing the previous lookup…";
    else if (pending && state.updating) text = "Waiting for the yt-dlp update to finish…";
    else if (pending) text = "Getting video info from YouTube…";
    else return false;
    setVideoError("");
    el.videoStatus.textContent = text;
    return true;
  }

  /** The field changed: which video does it name now? */
  function urlChanged() {
    const id = youtubeVideoId(el.url.value);
    wantedId = id;
    if (inflight) currentSeq = inflight.id === id ? inflight.seq : 0;
    if (pending && pending.id !== id) {
      pending = null;
      state.loading = inflight !== null;
    }
    if (id !== null || el.url.value.trim() === "") el.urlHint.textContent = "";
    syncVideo();
    // An error or status about another link goes away.
    if (!lookupStatus() && id !== lastRequestedId) setVideoError("");
    render();
  }

  /** The user stopped typing, pasted, or pressed Enter. */
  function settleUrl(force = false) {
    clearTimeout(urlTimer);
    urlTimer = undefined;
    urlChanged();
    const raw = el.url.value.trim();
    if (raw === "") return;
    const id = wantedId;
    if (id === null) {
      el.urlHint.textContent = BAD_LINK_HINT;
      return;
    }
    // A link typed without "https://" gets it, so the field shows what is used.
    const full = withScheme(raw);
    if (full !== el.url.value) el.url.value = full;
    if (inflight?.id === id || pending?.id === id || state.video) return;
    // Enter asks again for a link whose lookup failed; typing does not.
    if (id === lastRequestedId && !force) return;
    requestLookup({ id, url: full });
  }

  function requestLookup(l: Lookup) {
    lastRequestedId = l.id;
    if (inflight || state.updating) {
      pending = l;
      setVideoError("");
      lookupStatus();
      state.loading = true;
      render();
      return;
    }
    void runLookup(l);
  }

  async function runLookup(l: Lookup) {
    const seq = ++lookupSeq;
    inflight = { ...l, seq };
    currentSeq = seq;
    pending = null;
    state.loading = true;
    lookupStatus();
    endBusy("video");
    beginBusy("video", el.videoMeta, el.videoLast, () => "yt-dlp", outsideJob);
    render();
    let ok = false;
    try {
      const raw = await api.videoInfo(l.url);
      // A length of 0 means "unknown": use the unknown-length path everywhere.
      loaded.set(l.id, { ...raw, durationSecs: knownLength(raw.durationSecs) });
      ok = true;
    } catch (e) {
      const lines = endBusy("video");
      if (seq === currentSeq) {
        setVideoError(errorText(e));
        videoErr.show(lines);
      }
    }
    endBusy("video");
    inflight = null;
    state.loading = pending !== null;
    if (seq === currentSeq) {
      currentSeq = 0;
      if (ok) el.videoStatus.textContent = "";
    } else if (!lookupStatus()) {
      el.videoStatus.textContent = "";
    }
    syncVideo();
    render(); // starts the pending lookup, if any
  }

  function showOutputs(paths: string[]) {
    el.outputs.replaceChildren();
    for (const p of paths) {
      const li = doc.createElement("li");
      const name = doc.createElement("span");
      name.className = "path";
      name.textContent = fileName(p);
      name.title = p;
      const btn = doc.createElement("button");
      btn.type = "button";
      btn.textContent = "Show in folder";
      btn.setAttribute("aria-label", `Show ${fileName(p)} in folder`);
      btn.addEventListener("click", () => {
        api.revealOutput(p).catch((e) => {
          el.formError.textContent = errorText(e);
        });
      });
      li.append(name, btn);
      el.outputs.append(li);
    }
    el.results.hidden = paths.length === 0;
  }

  function onProgress(ev: ProgressEvent) {
    if (!tracker.accept(ev)) return;
    const v = formatProgress(ev);
    const final = isFinal(ev.stage);
    jobStage = ev.stage;
    el.progressBox.hidden = false;
    el.progress.value = v.value;
    el.stage.textContent = v.stageText;
    el.percent.textContent = final ? "" : v.percentText;
    el.progressBox.classList.toggle("error", ev.stage === "error");
    const dl = !final && ev.stage === "download" ? downloadLine(ev) : "";
    el.jobDownload.textContent = dl;
    el.jobDownload.hidden = dl === "";
    if (!final) {
      heard("job");
      return;
    }
    const lines = endBusy("job");
    if (ev.stage === "error") jobErr.show(ev.details?.trim() || lines);
    else jobErr.hide();
    state.running = false;
    state.cancelling = false;
    showOutputs(ev.outputs ?? []);
    render();
    el.start.focus();
    runWaitingCheck();
  }

  async function startJob() {
    el.formError.textContent = "";
    // Never download anything other than the video shown.
    const id = youtubeVideoId(el.url.value);
    if (!state.video || id === null || loaded.get(id) !== state.video) {
      el.formError.textContent = "Wait for the video info to load first.";
      return;
    }
    const built = buildRequest(formValues());
    if (!built.ok) {
      el.formError.textContent = built.error;
      return;
    }
    state.running = true;
    showOutputs([]);
    el.progressBox.hidden = false;
    el.progressBox.classList.remove("error");
    jobErr.hide();
    el.jobDownload.hidden = true;
    el.progress.value = 0;
    el.stage.textContent = "Starting…";
    el.percent.textContent = "";
    tracker.begin();
    jobStage = "info";
    beginBusy("job", el.jobMeta, el.jobLast, () => toolForStage(jobStage), ofThisJob);
    render();
    el.cancel.focus();
    try {
      const id = await api.startJob(built.request);
      if (!tracker.started(id)) return; // finished already; the final event handled it
    } catch (e) {
      tracker.abort();
      endBusy("job");
      state.running = false;
      el.progressBox.hidden = true;
      el.formError.textContent = errorText(e);
      render();
      runWaitingCheck();
    }
  }

  async function cancelJob() {
    if (state.queued) {
      clearQueue();
      render();
      el.start.focus();
      return;
    }
    const id = tracker.jobId;
    if (id === null) return;
    state.cancelling = true;
    el.stage.textContent = "Cancelling…";
    render();
    try {
      await api.cancelJob(id);
    } catch (e) {
      state.cancelling = false;
      el.formError.textContent = errorText(e);
      render();
    }
  }

  async function changeFolder() {
    try {
      const dir = await api.pickOutputDir();
      if (dir) state.outputDir = dir;
    } catch (e) {
      el.formError.textContent = errorText(e);
    }
    render();
  }

  function renderVersions() {
    if (versions) el.versions.textContent = versionsText(versions, updateCheck);
    el.useBundled.hidden = !(versions?.ytDlpUpdated ?? false) && !state.updating;
  }

  async function refreshVersions() {
    try {
      versions = await api.toolVersions();
      renderVersions();
    } catch (e) {
      versions = null;
      el.versions.textContent = `Tools: ${errorText(e)}`;
    }
  }

  /** A job or an update is running: the check waits until it is over. */
  const checkMustWait = () => state.running || state.updating;

  function scheduleUpdateCheck(ms: number) {
    clearTimeout(checkTimer);
    checkTimer = setTimeout(() => void checkForUpdate(), ms);
  }

  /** Ask Rust whether a newer yt-dlp is out. A failure only goes to the log (Rust logs it). */
  async function checkForUpdate() {
    if (checkMustWait()) {
      checkWanted = true;
      return;
    }
    checkWanted = false;
    clearTimeout(checkTimer);
    try {
      updateCheck = await api.checkYtdlpUpdate();
    } catch {
      // e.g. the tools are still being prepared: keep what we knew, try again later.
    }
    renderVersions();
    render();
    scheduleUpdateCheck(nextUpdateCheckMs(updateCheck));
  }

  /** Run a check that came due while a job or update ran. */
  function runWaitingCheck() {
    if (checkWanted && !checkMustWait()) void checkForUpdate();
  }

  async function updateYtdlp() {
    state.updating = true;
    el.updateStatus.textContent = "Updating yt-dlp…";
    el.updateStatus.classList.remove("error");
    updateErr.hide();
    beginBusy("update", el.updateMeta, el.updateLast, () => "yt-dlp", outsideJob);
    render();
    try {
      const v = await api.updateYtdlp();
      endBusy("update");
      el.updateStatus.textContent = `yt-dlp is now ${v}.`;
      await refreshVersions();
      // Rust has refreshed its cached answer: this hides the button without asking GitHub.
      checkWanted = true;
    } catch (e) {
      const lines = endBusy("update");
      el.updateStatus.textContent = `Update failed: ${errorText(e)}`;
      el.updateStatus.classList.add("error");
      updateErr.show(lines);
    } finally {
      state.updating = false;
      render();
      runWaitingCheck();
    }
  }

  /** "Use the bundled yt-dlp": drop the updated copy (shown only while one runs). */
  async function useBundledYtdlp() {
    state.updating = true;
    el.updateStatus.textContent = "Going back to the bundled yt-dlp…";
    el.updateStatus.classList.remove("error");
    updateErr.hide();
    render();
    try {
      const v = await api.useBundledYtdlp();
      el.updateStatus.textContent = `yt-dlp is now the bundled ${v}.`;
      await refreshVersions();
      checkWanted = true;
    } catch (e) {
      el.updateStatus.textContent = `Could not go back to the bundled yt-dlp: ${errorText(e)}`;
      el.updateStatus.classList.add("error");
    } finally {
      state.updating = false;
      render();
      runWaitingCheck();
    }
  }

  // events
  // Enter in the field: look the link up now (the form never submits).
  el.urlForm.addEventListener("submit", (e) => {
    e.preventDefault();
    settleUrl(true);
  });
  el.url.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" || e.isComposing) return;
    e.preventDefault();
    settleUrl(true);
  });
  el.url.addEventListener("paste", () => (pasted = true));
  el.url.addEventListener("input", (e) => {
    const type = (e as InputEvent).inputType ?? "";
    const now = pasted || type === "insertFromPaste" || type === "insertFromDrop";
    pasted = false;
    clearTimeout(urlTimer);
    el.urlHint.textContent = "";
    urlChanged();
    if (now) settleUrl();
    else urlTimer = setTimeout(() => settleUrl(), urlDebounceMs);
  });
  retry.addEventListener("click", () => {
    const id = youtubeVideoId(el.url.value);
    if (id === null || inflight || state.running) return;
    // The field may still lack "https://" (edited, typing not settled yet): Rust needs it.
    const full = withScheme(el.url.value);
    if (full !== el.url.value) el.url.value = full;
    requestLookup({ id, url: full });
  });
  el.ranges.addEventListener("input", scheduleRangesCheck);
  el.tabText.addEventListener("click", () => showTab("text"));
  el.tabPick.addEventListener("click", () => showTab("pick"));
  for (const t of [el.tabText, el.tabPick]) {
    t.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight" && e.key !== "Home" && e.key !== "End") return;
      e.preventDefault();
      const next: Tab = e.key === "Home" ? "text" : e.key === "End" ? "pick" : tab === "text" ? "pick" : "text";
      showTab(next, true);
    });
  }
  el.pickToText.addEventListener("click", () => {
    showTab("text");
    el.ranges.focus();
  });
  el.pickPreviewRetry.addEventListener("click", () => {
    if (preview) preview.status = "waiting";
    maybeStartPreview();
  });
  el.pickVideo.addEventListener("error", () => {
    if (preview?.status !== "ready") return;
    previewStatus("This preview can't be played here. You can still use the timeline.", true);
  });
  for (const m of modeInputs) {
    m.addEventListener("change", () => {
      if (m.checked) state.mode = m.value as Mode;
      render();
    });
  }
  for (const c of [el.fadeIn, el.fadeOut, el.between]) c.addEventListener("change", render);
  el.changeFolder.addEventListener("click", () => void changeFolder());
  el.start.addEventListener("click", () => {
    if (!state.video && state.lookingUp) queueJob();
    else void startJob();
  });
  el.cancel.addEventListener("click", () => void cancelJob());
  el.update.addEventListener("click", () => void updateYtdlp());
  el.useBundled.addEventListener("click", () => void useBundledYtdlp());
  el.showDebug.addEventListener("change", renderActivity);
  try {
    el.activity.open = doc.defaultView?.localStorage.getItem(ACTIVITY_OPEN_KEY) === "1";
  } catch {
    // storage blocked: stay collapsed
  }
  el.activity.addEventListener("toggle", () => {
    try {
      doc.defaultView?.localStorage.setItem(ACTIVITY_OPEN_KEY, el.activity.open ? "1" : "0");
    } catch {
      // not remembered, that is fine
    }
    if (el.activity.open) el.activityLines.scrollTop = el.activityLines.scrollHeight;
  });

  const unlistenActivity = await api.onActivity(onActivity);
  const unlisten = await api.onProgress(onProgress);
  const unlistenPreview = await api.onPreviewProgress(onPreviewProgress);
  render();
  try {
    state.outputDir = await api.defaultOutputDir();
  } catch (e) {
    el.formError.textContent = errorText(e);
  }
  render();
  // The update check needs the tools located, which tool_versions does first.
  void refreshVersions().then(() => checkForUpdate());

  /** Stop the periodic update check (tests, teardown). */
  const stopUpdateChecks = () => clearTimeout(checkTimer);

  return {
    state,
    unlisten,
    unlistenActivity,
    unlistenPreview,
    onProgress,
    onActivity,
    onPreviewProgress,
    stopUpdateChecks,
    picker,
  };
}
