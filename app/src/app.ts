// DOM wiring. Everything from Rust or yt-dlp goes in with textContent (never innerHTML).
import type { Api } from "./api";
import { errorText } from "./api";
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
  activityLineText,
  busyMeta,
  downloadLine,
  formatClock,
  isAtBottom,
  isShown,
  toolForStage,
  nextUpdateCheckMs,
  updateButtonText,
  versionsText,
  type ActivityEvent,
  type ToolVersions,
  type UpdateCheck,
  type FormValues,
  type Mode,
  type ProgressEvent,
  type Stage,
  type UiState,
} from "./logic";

const ACTIVITY_OPEN_KEY = "clipcutter.activityOpen";
/** Lines kept per running task, for an error's Details when Rust sends none. */
const TASK_LINES = 40;

type BusyKind = "video" | "job" | "update";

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
}

export async function mountApp(doc: Document, api: Api, opts: MountOptions = {}) {
  const debounceMs = opts.debounceMs ?? 250;
  const el = {
    urlForm: $<HTMLFormElement>(doc, "url-form"),
    url: $<HTMLInputElement>(doc, "url"),
    load: $<HTMLButtonElement>(doc, "load"),
    videoStatus: $(doc, "video-status"),
    card: $(doc, "video-card"),
    thumb: $<HTMLImageElement>(doc, "thumb"),
    title: $(doc, "video-title"),
    duration: $(doc, "video-duration"),
    ranges: $<HTMLTextAreaElement>(doc, "ranges"),
    rangesStatus: $(doc, "ranges-status"),
    fadeIn: $<HTMLInputElement>(doc, "fade-in"),
    fadeOut: $<HTMLInputElement>(doc, "fade-out"),
    between: $<HTMLInputElement>(doc, "between"),
    dissolve: $<HTMLInputElement>(doc, "dissolve"),
    folder: $<HTMLOutputElement>(doc, "folder"),
    changeFolder: $<HTMLButtonElement>(doc, "change-folder"),
    start: $<HTMLButtonElement>(doc, "start"),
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
  };
  const tracker = new JobTracker();
  let loadedUrl = "";
  let rangesSeq = 0;
  let rangesTimer: ReturnType<typeof setTimeout> | undefined;
  let jobStage: Stage = "info";
  let versions: ToolVersions | null = null;
  let updateCheck: UpdateCheck | null = null;
  let checkTimer: ReturnType<typeof setTimeout> | undefined;
  /** A check came due while a job or update ran. */
  let checkWanted = false;

  const videoErr = errorPanel(doc, api, el.videoError, "video");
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
  });

  function render() {
    const c = controlStates(state, formValues());
    el.load.disabled = !c.load;
    el.url.disabled = !c.inputs;
    el.ranges.disabled = !c.inputs;
    modeInputs.forEach((m) => (m.disabled = !c.inputs));
    el.fadeIn.disabled = !c.inputs;
    el.fadeOut.disabled = !c.inputs;
    el.between.disabled = !c.between;
    el.dissolve.disabled = !c.dissolve;
    el.changeFolder.disabled = !c.changeFolder;
    el.start.disabled = !c.start;
    el.cancel.hidden = !state.running;
    el.cancel.disabled = !c.cancel;
    el.update.disabled = !c.update;
    // Shown only when a check found a newer release (and never hidden mid-update).
    const updateText = updateButtonText(updateCheck);
    el.update.hidden = updateText === null && !state.updating;
    if (updateText !== null) el.update.textContent = updateText;
    el.load.textContent = state.loading ? "Loading…" : "Load";
    el.folder.textContent = state.outputDir || "–";
    const sum = rangesSummary(state.rangesText, state.ranges, state.video?.durationSecs != null);
    el.rangesStatus.textContent = state.video || state.rangesText.trim() === "" ? sum.text : "Load a video to check the ranges.";
    el.rangesStatus.classList.toggle("error", sum.error);
    el.ranges.setAttribute("aria-invalid", sum.error ? "true" : "false");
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

  async function loadVideo() {
    const url = el.url.value.trim();
    if (!url) {
      setVideoError("Enter a YouTube link.");
      el.url.focus();
      return;
    }
    state.loading = true;
    state.video = null;
    el.card.hidden = true;
    setVideoError("");
    el.videoStatus.textContent = "Getting video info from YouTube…";
    beginBusy("video", el.videoMeta, el.videoLast, () => "yt-dlp", outsideJob);
    render();
    try {
      const raw = await api.videoInfo(url);
      // A length of 0 means "unknown": use the unknown-length path everywhere.
      const info = { ...raw, durationSecs: knownLength(raw.durationSecs) };
      state.video = info;
      loadedUrl = url;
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
      el.videoStatus.textContent = "";
      endBusy("video");
    } catch (e) {
      const lines = endBusy("video");
      setVideoError(errorText(e));
      videoErr.show(lines);
    } finally {
      state.loading = false;
      render();
    }
    await checkRanges();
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
    if (el.url.value.trim() !== loadedUrl) {
      el.formError.textContent = "The link changed. Press Load first.";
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

  // events
  el.urlForm.addEventListener("submit", (e) => {
    e.preventDefault();
    void loadVideo();
  });
  el.url.addEventListener("input", () => {
    if (state.video && el.url.value.trim() !== loadedUrl) {
      state.video = null;
      state.ranges = null;
      el.card.hidden = true;
      render();
    }
  });
  el.ranges.addEventListener("input", scheduleRangesCheck);
  for (const m of modeInputs) {
    m.addEventListener("change", () => {
      if (m.checked) state.mode = m.value as Mode;
      render();
    });
  }
  for (const c of [el.fadeIn, el.fadeOut, el.between]) c.addEventListener("change", render);
  el.changeFolder.addEventListener("click", () => void changeFolder());
  el.start.addEventListener("click", () => void startJob());
  el.cancel.addEventListener("click", () => void cancelJob());
  el.update.addEventListener("click", () => void updateYtdlp());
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

  return { state, unlisten, unlistenActivity, onProgress, onActivity, stopUpdateChecks };
}
