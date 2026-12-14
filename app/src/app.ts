// DOM wiring. Everything from Rust or yt-dlp goes in with textContent (never innerHTML).
import type { Api } from "./api";
import { errorText } from "./api";
import {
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
  type FormValues,
  type Mode,
  type ProgressEvent,
  type UiState,
} from "./logic";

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
    errorDetails: $<HTMLDetailsElement>(doc, "error-details"),
    errorDetailsText: $(doc, "error-details-text"),
    copyDetails: $<HTMLButtonElement>(doc, "copy-details"),
    copyStatus: $(doc, "copy-status"),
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
    mode: "separate",
    outputDir: "",
    running: false,
    cancelling: false,
    updating: false,
  };
  const tracker = new JobTracker();
  let loadedUrl = "";
  let rangesSeq = 0;
  let rangesTimer: ReturnType<typeof setTimeout> | undefined;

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
    el.load.textContent = state.loading ? "Loading…" : "Load";
    el.folder.textContent = state.outputDir || "–";
    const sum = rangesSummary(state.rangesText, state.ranges, state.video?.durationSecs != null);
    el.rangesStatus.textContent = state.video || state.rangesText.trim() === "" ? sum.text : "Load a video to check the ranges.";
    el.rangesStatus.classList.toggle("error", sum.error);
    el.ranges.setAttribute("aria-invalid", sum.error ? "true" : "false");
  }

  function setVideoError(msg: string) {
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
    el.videoStatus.textContent = "Loading video info…";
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
    } catch (e) {
      setVideoError(errorText(e));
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

  /** Technical details of a failed job, collapsed under the message. Text only. */
  function showDetails(details: string | null | undefined) {
    const text = details?.trim() ?? "";
    el.errorDetailsText.textContent = text;
    el.copyStatus.textContent = "";
    el.errorDetails.open = false;
    el.errorDetails.hidden = text === "";
  }

  async function copyDetails() {
    const text = el.errorDetailsText.textContent ?? "";
    try {
      const clip = doc.defaultView?.navigator.clipboard;
      if (!clip) throw new Error("no clipboard");
      await clip.writeText(text);
      el.copyStatus.textContent = "Copied.";
    } catch {
      el.copyStatus.textContent = "Could not copy. Select the text and copy it instead.";
    }
  }

  function onProgress(ev: ProgressEvent) {
    if (!tracker.accept(ev)) return;
    const v = formatProgress(ev);
    el.progressBox.hidden = false;
    el.progress.value = v.value;
    el.stage.textContent = v.stageText;
    el.percent.textContent = isFinal(ev.stage) ? "" : v.percentText;
    el.progressBox.classList.toggle("error", ev.stage === "error");
    showDetails(ev.stage === "error" ? ev.details : null);
    if (isFinal(ev.stage)) {
      state.running = false;
      state.cancelling = false;
      showOutputs(ev.outputs ?? []);
      render();
      el.start.focus();
    }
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
    showDetails(null);
    el.progress.value = 0;
    el.stage.textContent = "Starting…";
    el.percent.textContent = "";
    tracker.begin();
    render();
    el.cancel.focus();
    try {
      const id = await api.startJob(built.request);
      if (!tracker.started(id)) return; // finished already; the final event handled it
    } catch (e) {
      tracker.abort();
      state.running = false;
      el.progressBox.hidden = true;
      el.formError.textContent = errorText(e);
      render();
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

  async function refreshVersions() {
    try {
      const v = await api.toolVersions();
      el.versions.textContent = `yt-dlp ${v.ytDlp ?? "not found"} · ffmpeg ${v.ffmpeg ?? "not found"}`;
    } catch (e) {
      el.versions.textContent = `Tools: ${errorText(e)}`;
    }
  }

  async function updateYtdlp() {
    state.updating = true;
    el.updateStatus.textContent = "Updating…";
    render();
    try {
      const v = await api.updateYtdlp();
      el.updateStatus.textContent = `yt-dlp is now ${v}.`;
      await refreshVersions();
    } catch (e) {
      el.updateStatus.textContent = `Update failed: ${errorText(e)}`;
    } finally {
      state.updating = false;
      render();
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
  el.copyDetails.addEventListener("click", () => void copyDetails());

  const unlisten = await api.onProgress(onProgress);
  render();
  try {
    state.outputDir = await api.defaultOutputDir();
  } catch (e) {
    el.formError.textContent = errorText(e);
  }
  render();
  void refreshVersions();

  return { state, unlisten, onProgress };
}
