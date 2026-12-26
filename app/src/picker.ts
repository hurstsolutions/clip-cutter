// "Pick on video": a small player, a timeline with one bar per clip, and a list of clips.
// The ranges text stays the source of truth: the picker gets its clips from the checked text
// and writes canonical text back (app.ts). Everything is inserted as text, never as HTML.

export interface Clip {
  start: number;
  end: number;
}

/** One frame when the frame rate is not known (assume 30 fps). */
export const FRAME = 1 / 30;
/** The range checker's shortest range (cc_core MIN_RANGE); drags keep at least this. */
export const MIN_CLIP = 0.1;
/** Length of a clip made by "Add clip". */
export const NEW_CLIP_SECS = 5;

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const ms = (secs: number) => Math.round(secs * 1000) / 1000;

/** Canonical time for the ranges text: "0:10.0", "1:02.033", "1:02:03.5" (milliseconds). */
export function formatTime(secs: number): string {
  const total = Math.max(0, Math.round((Number.isFinite(secs) ? secs : 0) * 1000));
  const h = Math.floor(total / 3_600_000);
  const m = Math.floor((total % 3_600_000) / 60_000);
  const s = Math.floor((total % 60_000) / 1000);
  const frac = String(total % 1000).padStart(3, "0").replace(/0+$/, "") || "0";
  const ss = `${String(s).padStart(2, "0")}.${frac}`;
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/**
 * A time typed into a clip's start or end box, in the ranges text's forms (S, M:S, H:M:S,
 * up to 3 decimals; later fields 1–2 digits below 60). Null when it is not one. Rust checks
 * the whole text again.
 */
export function parseTime(input: string): number | null {
  const t = input.trim();
  if (t === "" || t.length > 32) return null;
  const parts = t.split(":");
  if (parts.length > 3) return null;
  const last = /^(\d*)(?:\.(\d{0,3}))?$/.exec(parts[parts.length - 1]);
  if (!last) return null;
  const lead = parts.slice(0, -1);
  if (lead.some((p) => !/^\d+$/.test(p))) return null;
  if (lead.length > 0) {
    // later fields: 1–2 digits, below 60
    if (!/^\d{1,2}$/.test(last[1])) return null;
    if (lead.slice(1).some((p) => p.length > 2 || Number(p) >= 60)) return null;
    if (Number(last[1]) >= 60) return null;
  } else if (last[1] === "" && (last[2] ?? "") === "") {
    return null;
  }
  const fields = [...lead.map(Number), Number(last[1] || "0")];
  const whole = fields.reduce((acc, f) => acc * 60 + f, 0);
  const frac = last[2] ? Number(`0.${last[2]}`) : 0;
  const v = whole + frac;
  return Number.isFinite(v) ? ms(v) : null;
}

/**
 * The ranges text for `clips`, one `start - end` per line. An end at `duration` (when it is
 * the real video length) is written as `end`.
 */
export function clipsToText(clips: Clip[], duration: number | null): string {
  return clips
    .map((c) => {
      const end = duration !== null && Math.abs(c.end - duration) < 0.0005 ? "end" : formatTime(c.end);
      return `${formatTime(c.start)} - ${end}`;
    })
    .join("\n");
}

/** A new clip at the playhead: `NEW_CLIP_SECS` long, moved back if it would pass the end. */
export function newClipAt(t: number, duration: number): Clip {
  const len = Math.min(NEW_CLIP_SECS, duration);
  const start = clamp(t, 0, Math.max(0, duration - len));
  return { start: ms(start), end: ms(Math.min(duration, start + len)) };
}

export type DragMode = "start" | "end" | "move";

/** `clip` with one end (or the whole bar) dragged to time `t`. */
export function dragClip(clip: Clip, mode: DragMode, t: number, duration: number, grab = 0): Clip {
  if (mode === "start") {
    return { start: ms(clamp(t, 0, Math.max(0, clip.end - MIN_CLIP))), end: clip.end };
  }
  if (mode === "end") {
    return { start: clip.start, end: ms(clamp(t, Math.min(duration, clip.start + MIN_CLIP), duration)) };
  }
  const len = clip.end - clip.start;
  const start = clamp(t - grab, 0, Math.max(0, duration - len));
  return { start: ms(start), end: ms(start + len) };
}

/** Row of each clip on the timeline, so overlapping clips do not cover each other. */
export function lanes(clips: Clip[]): number[] {
  const order = clips.map((c, i) => ({ c, i })).sort((a, b) => a.c.start - b.c.start || a.i - b.i);
  const laneEnds: number[] = [];
  const out = new Array<number>(clips.length).fill(0);
  for (const { c, i } of order) {
    let lane = laneEnds.findIndex((e) => e <= c.start);
    if (lane === -1) lane = laneEnds.length;
    laneEnds[lane] = c.end;
    out[i] = lane;
  }
  return out;
}

export interface PickerHost {
  /** Length of the timeline in seconds (the video's), or null when unknown. */
  duration(): number | null;
  /** Whether the ranges may change now (not while a job runs). */
  canEdit(): boolean;
  /** The clips changed in the picker: write them to the ranges text. */
  write(clips: Clip[]): void;
}

export interface Picker {
  /** Replace the clips (read from the text). The selection goes to the first clip. */
  setClips(clips: Clip[]): void;
  clips(): Clip[];
  /** The preview to play (an asset URL), or null for the timeline without video. */
  setSource(src: string | null): void;
  /** The playhead, in seconds. */
  time(): number;
  seek(t: number): void;
  selected(): number;
  render(): void;
  /** Pause playback (the tab was left). */
  pause(): void;
}

function $<T extends HTMLElement>(doc: Document, id: string): T {
  const el = doc.getElementById(id);
  if (!el) throw new Error(`missing #${id}`);
  return el as T;
}

/** Keys go to the picker except while typing in a box (or a button handles Space/Enter itself). */
function typing(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

export function mountPicker(doc: Document, host: PickerHost): Picker {
  const el = {
    panel: $(doc, "panel-pick"),
    video: $<HTMLVideoElement>(doc, "pick-video"),
    timeline: $(doc, "pick-timeline"),
    playhead: $(doc, "pick-playhead"),
    play: $<HTMLButtonElement>(doc, "pick-play"),
    time: $(doc, "pick-time"),
    setStart: $<HTMLButtonElement>(doc, "pick-set-start"),
    setEnd: $<HTMLButtonElement>(doc, "pick-set-end"),
    add: $<HTMLButtonElement>(doc, "pick-add"),
    list: $<HTMLOListElement>(doc, "pick-clips"),
    empty: $(doc, "pick-empty"),
    inputError: $(doc, "pick-input-error"),
  };
  let clips: Clip[] = [];
  let sel = -1;
  let t = 0;
  let src: string | null = null;
  let drag: { mode: DragMode | "seek"; index: number; grab: number; pointerId: number; moved: boolean } | null = null;

  const dur = () => host.duration();

  function commit() {
    host.write(clips.map((c) => ({ ...c })));
  }

  function seek(to: number) {
    const d = dur();
    t = ms(clamp(to, 0, d ?? Math.max(0, to)));
    if (src !== null) {
      try {
        el.video.currentTime = t;
      } catch {
        // not seekable yet: the playhead still moves
      }
    }
    renderTime();
  }

  function renderTime() {
    const d = dur();
    el.time.textContent = `${formatTime(t)} / ${d !== null ? formatTime(d) : "–"}`;
    el.playhead.style.left = d ? `${(t / d) * 100}%` : "0%";
  }

  function renderBars() {
    const d = dur();
    el.timeline.querySelectorAll(".bar").forEach((b) => b.remove());
    if (!d) return;
    const lane = lanes(clips);
    const rows = Math.max(1, ...lane.map((l) => l + 1));
    el.timeline.style.setProperty("--lanes", String(rows));
    clips.forEach((c, i) => {
      const bar = doc.createElement("div");
      bar.className = i === sel ? "bar selected" : "bar";
      bar.dataset.index = String(i);
      bar.style.left = `${(c.start / d) * 100}%`;
      bar.style.width = `${(Math.max(0, c.end - c.start) / d) * 100}%`;
      bar.style.top = `calc(${lane[i]} * var(--lane-h))`;
      bar.title = `Clip ${i + 1}: ${formatTime(c.start)} - ${formatTime(c.end)}`;
      const hs = doc.createElement("span");
      hs.className = "handle handle-start";
      hs.dataset.mode = "start";
      const label = doc.createElement("span");
      label.className = "bar-label";
      label.textContent = String(i + 1);
      const he = doc.createElement("span");
      he.className = "handle handle-end";
      he.dataset.mode = "end";
      bar.append(hs, label, he);
      el.timeline.append(bar);
    });
  }

  interface Row {
    li: HTMLLIElement;
    pick: HTMLButtonElement;
    start: HTMLInputElement;
    end: HTMLInputElement;
    len: HTMLElement;
    del: HTMLButtonElement;
  }
  let rows: Row[] = [];

  function timeInput(cls: string, label: string, isEnd: boolean, i: number): HTMLInputElement {
    const inp = doc.createElement("input");
    inp.type = "text";
    inp.className = cls;
    inp.spellcheck = false;
    inp.autocomplete = "off";
    inp.setAttribute("aria-label", label);
    inp.addEventListener("change", () => {
      const raw = inp.value.trim();
      const d = dur();
      const v = isEnd && raw.toLowerCase() === "end" && d !== null ? d : parseTime(raw);
      if (v === null) {
        inp.setAttribute("aria-invalid", "true");
        el.inputError.textContent = `${label}: "${raw}" is not a time. Write it like 1:05.5.`;
        return;
      }
      inp.removeAttribute("aria-invalid");
      el.inputError.textContent = "";
      const c = clips[i];
      if (!c) return;
      clips[i] = isEnd ? { start: c.start, end: v } : { start: v, end: c.end };
      inp.value = formatTime(v);
      sel = i;
      render();
      commit();
    });
    return inp;
  }

  function makeRow(i: number): Row {
    const li = doc.createElement("li");
    const pick = doc.createElement("button");
    pick.type = "button";
    pick.className = "link clip-select";
    pick.textContent = `Clip ${i + 1}`;
    pick.addEventListener("click", () => {
      if (!clips[i]) return;
      sel = i;
      seek(clips[i].start);
      render();
    });
    const start = timeInput("clip-start", `Clip ${i + 1} start`, false, i);
    const end = timeInput("clip-end", `Clip ${i + 1} end`, true, i);
    const to = doc.createElement("span");
    to.textContent = "to";
    const len = doc.createElement("span");
    len.className = "small muted clip-length";
    const del = doc.createElement("button");
    del.type = "button";
    del.className = "clip-delete";
    del.textContent = "Delete";
    del.setAttribute("aria-label", `Delete clip ${i + 1}`);
    del.addEventListener("click", () => remove(i));
    li.append(pick, start, to, end, len, del);
    return { li, pick, start, end, len, del };
  }

  /** Rows are updated in place, so a box being typed in keeps its focus and text. */
  function renderList() {
    const editable = host.canEdit();
    if (rows.length !== clips.length) {
      rows = clips.map((_, i) => makeRow(i));
      el.list.replaceChildren(...rows.map((r) => r.li));
    }
    const active = doc.activeElement;
    clips.forEach((c, i) => {
      const r = rows[i];
      r.li.className = i === sel ? "clip selected" : "clip";
      r.pick.setAttribute("aria-pressed", i === sel ? "true" : "false");
      for (const [inp, v] of [
        [r.start, c.start],
        [r.end, c.end],
      ] as const) {
        // The box being typed in keeps its text (its change event writes it).
        if (inp !== active) {
          inp.value = formatTime(v);
          inp.removeAttribute("aria-invalid");
        }
        inp.disabled = !editable;
      }
      r.len.textContent = c.end > c.start ? `(${formatTime(c.end - c.start)})` : "";
      r.del.disabled = !editable;
    });
    el.empty.hidden = clips.length > 0;
  }

  function render() {
    const editable = host.canEdit() && dur() !== null;
    el.setStart.disabled = !editable;
    el.setEnd.disabled = !editable;
    el.add.disabled = !editable;
    el.play.disabled = src === null;
    el.play.textContent = src !== null && !el.video.paused ? "Pause" : "Play";
    renderBars();
    renderList();
    renderTime();
  }

  function add() {
    const d = dur();
    if (d === null || !host.canEdit()) return;
    clips.push(newClipAt(t, d));
    sel = clips.length - 1;
    render();
    commit();
  }

  function remove(i: number) {
    if (!host.canEdit()) return;
    clips.splice(i, 1);
    if (sel >= clips.length) sel = clips.length - 1;
    render();
    commit();
  }

  function setEdge(which: "start" | "end") {
    const d = dur();
    if (d === null || !host.canEdit()) return;
    const c = clips[sel];
    if (!c) {
      // No clip yet: the first one starts (or ends) here.
      clips.push(which === "start" ? newClipAt(t, d) : { start: ms(Math.max(0, t - NEW_CLIP_SECS)), end: t });
      sel = clips.length - 1;
    } else {
      // The range checker says what is wrong if this puts the end before the start.
      clips[sel] = which === "start" ? { start: t, end: c.end } : { start: c.start, end: t };
    }
    render();
    commit();
  }

  function togglePlay() {
    if (src === null) return;
    try {
      if (el.video.paused) {
        const p = el.video.play();
        if (p && typeof p.catch === "function") p.catch(() => {});
      } else {
        el.video.pause();
      }
    } catch {
      // the webview cannot play it; the error event explains
    }
  }

  function timeAt(clientX: number): number {
    const r = el.timeline.getBoundingClientRect();
    const d = dur() ?? 0;
    if (r.width <= 0) return 0;
    return clamp(((clientX - r.left) / r.width) * d, 0, d);
  }

  el.timeline.addEventListener("pointerdown", (e) => {
    const d = dur();
    if (d === null || e.button > 0) return;
    const target = e.target as HTMLElement;
    const bar = target.closest<HTMLElement>(".bar");
    const at = timeAt(e.clientX);
    try {
      el.timeline.setPointerCapture?.(e.pointerId);
    } catch {
      // capture is optional; window listeners follow the pointer too
    }
    e.preventDefault();
    if (bar && host.canEdit()) {
      const i = Number(bar.dataset.index);
      const mode = (target.dataset.mode as DragMode | undefined) ?? "move";
      sel = i;
      drag = { mode, index: i, grab: at - clips[i].start, pointerId: e.pointerId, moved: false };
      render();
    } else {
      drag = { mode: "seek", index: -1, grab: 0, pointerId: e.pointerId, moved: false };
      seek(at);
    }
  });

  const win = doc.defaultView ?? window;
  win.addEventListener("pointermove", (e) => {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const d = dur();
    if (d === null) return;
    const at = timeAt(e.clientX);
    drag.moved = true;
    if (drag.mode === "seek") {
      seek(at);
      return;
    }
    const c = clips[drag.index];
    if (!c) return;
    clips[drag.index] = dragClip(c, drag.mode, at, d, drag.grab);
    renderBars();
    renderList();
  });
  const endDrag = (e: PointerEvent) => {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const d = drag;
    drag = null;
    if (d.mode !== "seek" && d.moved) commit();
  };
  win.addEventListener("pointerup", endDrag);
  win.addEventListener("pointercancel", endDrag);

  el.play.addEventListener("click", togglePlay);
  el.setStart.addEventListener("click", () => setEdge("start"));
  el.setEnd.addEventListener("click", () => setEdge("end"));
  el.add.addEventListener("click", add);

  el.panel.addEventListener("keydown", (e) => {
    if (typing(e.target) || e.ctrlKey || e.metaKey || e.altKey || e.isComposing) return;
    const onButton = e.target instanceof HTMLButtonElement;
    const step = (secs: number) => {
      e.preventDefault();
      seek(t + secs);
    };
    switch (e.key) {
      case "ArrowLeft":
        return step(e.shiftKey ? -FRAME : -1);
      case "ArrowRight":
        return step(e.shiftKey ? FRAME : 1);
      case ",":
        return step(-FRAME);
      case ".":
        return step(FRAME);
      case " ":
      case "Spacebar":
        if (onButton) return; // the button's own Space press
        e.preventDefault();
        togglePlay();
        return;
      case "i":
      case "I":
        e.preventDefault();
        setEdge("start");
        return;
      case "o":
      case "O":
        e.preventDefault();
        setEdge("end");
        return;
    }
  });

  el.video.addEventListener("timeupdate", () => {
    if (drag?.mode === "seek") return;
    t = ms(el.video.currentTime || 0);
    renderTime();
  });
  for (const ev of ["play", "pause", "ended", "loadedmetadata"]) {
    el.video.addEventListener(ev, () => {
      el.play.textContent = !el.video.paused && src !== null ? "Pause" : "Play";
      if (ev === "loadedmetadata" && t > 0) seek(t);
    });
  }

  return {
    setClips(next: Clip[]) {
      clips = next.map((c) => ({ start: ms(c.start), end: ms(c.end) }));
      sel = clips.length > 0 ? 0 : -1;
      el.inputError.textContent = "";
      render();
    },
    clips: () => clips.map((c) => ({ ...c })),
    setSource(next: string | null) {
      if (next === src) return;
      src = next;
      try {
        el.video.pause();
      } catch {
        // nothing was playing
      }
      if (next === null) {
        el.video.removeAttribute("src");
        el.video.hidden = true;
        try {
          el.video.load();
        } catch {
          // jsdom and old webviews
        }
      } else {
        el.video.src = next;
        el.video.hidden = false;
      }
      render();
    },
    time: () => t,
    seek,
    selected: () => sel,
    render,
    pause() {
      if (src === null || el.video.paused) return;
      try {
        el.video.pause();
      } catch {
        // not playing
      }
    },
  };
}
