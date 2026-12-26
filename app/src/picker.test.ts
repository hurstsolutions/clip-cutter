// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Api } from "./api";
import { mountApp } from "./app";
import { FRAME, clipsToText, dragClip, formatTime, lanes, newClipAt, parseTime } from "./picker";
import type { PreviewProgress, ProgressEvent, RangesCheck, VideoInfo } from "./logic";

import html from "../index.html?raw";
const body = html.slice(html.indexOf("<body>") + 6, html.indexOf("</body>"));

const ID = "dQw4w9WgXcQ";
const DURATION = 200;

describe("picker helpers", () => {
  it("formats canonical times", () => {
    expect(formatTime(10)).toBe("0:10.0");
    expect(formatTime(25.5)).toBe("0:25.5");
    expect(formatTime(62 + 1 / 30)).toBe("1:02.033");
    expect(formatTime(3723.5)).toBe("1:02:03.5");
    expect(formatTime(-3)).toBe("0:00.0");
    expect(formatTime(59.9996)).toBe("1:00.0");
  });

  it("parses times like the ranges text", () => {
    expect(parseTime("10")).toBe(10);
    expect(parseTime("1:05.5")).toBe(65.5);
    expect(parseTime("1:2:3")).toBe(3723);
    expect(parseTime(".5")).toBe(0.5);
    expect(parseTime("10.")).toBe(10);
    expect(parseTime("0:10.033")).toBe(10.033);
    for (const bad of ["", "abc", "1:60", "1:2:3:4", "1:123", "1.2345", "-1", "1::2", "1:", "end"]) {
      expect(parseTime(bad), bad).toBeNull();
    }
    // Round trip.
    for (const v of [0, 10, 25.5, 62.033, 3723.5]) expect(parseTime(formatTime(v))).toBe(v);
  });

  it("writes one range per line, `end` at the video length", () => {
    expect(clipsToText([{ start: 10, end: 25.5 }, { start: 62.5, end: 200 }], 200)).toBe("0:10.0 - 0:25.5\n1:02.5 - end");
    expect(clipsToText([{ start: 10, end: 200 }], null)).toBe("0:10.0 - 3:20.0");
    expect(clipsToText([], 200)).toBe("");
  });

  it("drags ends and whole clips within the video", () => {
    const c = { start: 10, end: 20 };
    expect(dragClip(c, "start", 5, 100)).toEqual({ start: 5, end: 20 });
    // never shorter than the checker's 0.1 s
    expect(dragClip(c, "start", 30, 100)).toEqual({ start: 19.9, end: 20 });
    expect(dragClip(c, "end", 150, 100)).toEqual({ start: 10, end: 100 });
    expect(dragClip(c, "end", 0, 100)).toEqual({ start: 10, end: 10.1 });
    expect(dragClip(c, "move", 55, 100, 5)).toEqual({ start: 50, end: 60 });
    expect(dragClip(c, "move", 99, 100, 5)).toEqual({ start: 90, end: 100 });
    expect(dragClip(c, "move", 1, 100, 5)).toEqual({ start: 0, end: 10 });
  });

  it("puts overlapping clips on separate rows and adds clips inside the video", () => {
    expect(lanes([{ start: 0, end: 10 }, { start: 5, end: 15 }, { start: 10, end: 20 }])).toEqual([0, 1, 0]);
    expect(newClipAt(10, 100)).toEqual({ start: 10, end: 15 });
    expect(newClipAt(98, 100)).toEqual({ start: 95, end: 100 });
    expect(newClipAt(1, 3)).toEqual({ start: 0, end: 3 });
  });
});

// --- the tab in the app ------------------------------------------------------------

/** A small stand-in for cc_core::parse_ranges (same messages for the cases used here). */
function check(text: string, duration: number): RangesCheck {
  const ranges: { start: number; end: number }[] = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    for (const item of lines[i].split(/[,;]/)) {
      const t = item.trim();
      if (!t) continue;
      const m = /^(.*?)\s*(?:-|to)\s*(.*)$/.exec(t);
      const start = m ? parseTime(m[1]) : null;
      const end = m ? (m[2].trim().toLowerCase() === "end" ? duration : parseTime(m[2])) : null;
      if (start === null || end === null) {
        return { ok: false, ranges: [], error: `Line ${i + 1}: expected "start - end" (for example 1:20 - 1:45), got "${t}"` };
      }
      if (end < start) return { ok: false, ranges: [], error: `Line ${i + 1}: end ${m![2]} is before start ${m![1]}` };
      if (end - start < 0.1) return { ok: false, ranges: [], error: `Line ${i + 1}: range ${t} is shorter than 0.1 s` };
      ranges.push({ start, end: Math.min(end, duration) });
    }
  }
  return { ok: true, ranges, error: null };
}

const flush = () => new Promise((r) => setTimeout(r, 0));
const settle = async () => {
  for (let i = 0; i < 4; i++) await flush();
};

function fakeApi(over: Partial<Api> = {}) {
  const info: VideoInfo = { id: ID, title: "Title", durationSecs: DURATION, thumbnail: null };
  const a = {
    videoInfo: vi.fn(async () => info),
    checkRanges: vi.fn(async (text: string, d: number) => check(text, d)),
    startJob: vi.fn(async () => 1),
    cancelJob: vi.fn(async () => {}),
    defaultOutputDir: vi.fn(async () => "/home/u/Videos/ClipCutter"),
    pickOutputDir: vi.fn(async () => null),
    revealOutput: vi.fn(async () => {}),
    toolVersions: vi.fn(async () => ({ ytDlp: "2026.11.01", ffmpeg: "7.1" })),
    updateYtdlp: vi.fn(async () => "2026.12.01"),
    checkYtdlpUpdate: vi.fn(async () => ({ current: "1", latest: "1", updateAvailable: false, checkedAt: 1, error: null })),
    onProgress: vi.fn(async () => () => {}),
    onActivity: vi.fn(async () => () => {}),
    readLog: vi.fn(async () => ""),
    openLogFolder: vi.fn(async () => {}),
    diagnostics: vi.fn(async () => ""),
    previewVideo: vi.fn(async () => ({ videoId: ID, path: `/tmp/clipcutter-preview-x/${ID}.mp4`, bytes: 1000 })),
    discardPreview: vi.fn(async () => {}),
    previewSrc: vi.fn((p: string) => `asset://localhost/${encodeURIComponent(p)}`),
    onPreviewProgress: vi.fn(async () => () => {}),
    ...over,
  };
  return a as unknown as Api & typeof a;
}

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const text = () => $<HTMLTextAreaElement>("ranges");
const video = () => $<HTMLVideoElement>("pick-video");

async function mount(over: Partial<Api> = {}, opts = {}) {
  const api = fakeApi(over);
  const app = await mountApp(document, api, { debounceMs: 0, ...opts });
  return { api, app };
}

async function loadVideo() {
  const u = $<HTMLInputElement>("url");
  u.value = `https://youtu.be/${ID}`;
  u.dispatchEvent(new Event("paste"));
  u.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
  await settle();
}

async function typeRanges(value: string) {
  text().value = value;
  text().dispatchEvent(new Event("input"));
  await settle();
}

const clipRows = () => Array.from(document.querySelectorAll<HTMLLIElement>("#pick-clips li"));
const clipValues = () =>
  clipRows().map((li) => [li.querySelector<HTMLInputElement>(".clip-start")!.value, li.querySelector<HTMLInputElement>(".clip-end")!.value]);
const bars = () => Array.from(document.querySelectorAll<HTMLElement>("#pick-timeline .bar"));

function key(k: string, init: KeyboardEventInit = {}, target: HTMLElement = $("pick-timeline")) {
  target.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...init }));
}

/** The timeline is 1000 px wide at x = 0, so x px is x / 1000 of the video. */
function sizeTimeline() {
  $("pick-timeline").getBoundingClientRect = () =>
    ({ left: 0, top: 0, width: 1000, height: 30, right: 1000, bottom: 30, x: 0, y: 0, toJSON() {} }) as DOMRect;
}

function pointer(type: string, target: Element, x: number) {
  target.dispatchEvent(new PointerEvent(type, { clientX: x, pointerId: 1, button: 0, bubbles: true, cancelable: true }));
}

describe("Pick on video tab", () => {
  beforeEach(() => {
    document.body.innerHTML = body;
    // jsdom cannot play media.
    vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
    vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => {});
    vi.spyOn(HTMLMediaElement.prototype, "play").mockImplementation(async () => {});
  });
  afterEach(() => vi.restoreAllMocks());

  it("does not download a preview until the tab is opened", async () => {
    const { api } = await mount();
    await loadVideo();
    await typeRanges("0:10 - 0:20");
    expect(api.previewVideo).not.toHaveBeenCalled();
    $("tab-pick").click();
    await settle();
    expect(api.previewVideo).toHaveBeenCalledTimes(1);
    expect(api.previewVideo).toHaveBeenCalledWith(`https://youtu.be/${ID}`);
    expect(video().getAttribute("src")).toBe(`asset://localhost/${encodeURIComponent(`/tmp/clipcutter-preview-x/${ID}.mp4`)}`);
    expect(video().hidden).toBe(false);
    // Back and forth: no second download.
    $("tab-text").click();
    $("tab-pick").click();
    await settle();
    expect(api.previewVideo).toHaveBeenCalledTimes(1);
  });

  it("waits for the video info when the tab is opened first", async () => {
    let finish: (v: VideoInfo) => void = () => {};
    const { api } = await mount({ videoInfo: vi.fn(() => new Promise<VideoInfo>((r) => (finish = r))) });
    $("tab-pick").click();
    expect($("pick-message").textContent).toBe("Paste a YouTube video link above first.");
    await loadVideo();
    expect($("pick-message").textContent).toBe("Loading the video info…");
    expect(api.previewVideo).not.toHaveBeenCalled();
    finish({ id: ID, title: "T", durationSecs: DURATION, thumbnail: null });
    await settle();
    expect(api.previewVideo).toHaveBeenCalledTimes(1);
    expect($("pick-body").hidden).toBe(false);
  });

  it("switches tabs both ways without losing the ranges", async () => {
    const { api } = await mount();
    await loadVideo();
    await typeRanges("0:10 - 0:25\n1:02.5 - end");
    $("tab-pick").click();
    await settle();
    expect($("panel-text").hidden).toBe(true);
    expect($("panel-pick").hidden).toBe(false);
    expect($("tab-pick").getAttribute("aria-selected")).toBe("true");
    expect(clipValues()).toEqual([
      ["0:10.0", "0:25.0"],
      ["1:02.5", "3:20.0"],
    ]);
    expect(bars().length).toBe(2);
    // Nothing was edited: the text is exactly what was typed.
    $("tab-text").click();
    expect($("panel-text").hidden).toBe(false);
    expect(text().value).toBe("0:10 - 0:25\n1:02.5 - end");
    expect($("ranges-status").textContent).toBe("2 ranges, total 2:32.5");
    expect(api.discardPreview).not.toHaveBeenCalled();
  });

  it("round-trips text → picker → text as canonical lines", async () => {
    const { app } = await mount();
    await loadVideo();
    await typeRanges("10-25, 1:02.5 to end");
    $("tab-pick").click();
    await settle();
    app.picker.seek(30);
    $("pick-add").click();
    await settle();
    expect(text().value).toBe("0:10.0 - 0:25.0\n1:02.5 - end\n0:30.0 - 0:35.0");
    $("tab-text").click();
    $("tab-pick").click();
    await settle();
    expect(clipValues()).toEqual([
      ["0:10.0", "0:25.0"],
      ["1:02.5", "3:20.0"],
      ["0:30.0", "0:35.0"],
    ]);
  });

  it("blocks the picker on bad text without changing it", async () => {
    const { api } = await mount();
    await loadVideo();
    await typeRanges("0:10 - 0:25\nbanana");
    $("tab-pick").click();
    await settle();
    expect($("pick-blocked").hidden).toBe(false);
    expect($("pick-body").hidden).toBe(true);
    expect($("pick-blocked").textContent).toContain("Fix the text ranges first.");
    // Nothing in the hidden picker can overwrite the text meanwhile.
    $("pick-add").click();
    key("i", {}, $("pick-to-text"));
    await settle();
    expect(text().value).toBe("0:10 - 0:25\nbanana");
    expect($("ranges-status").textContent).toContain("Line 2");
    $("pick-to-text").click();
    expect($("panel-text").hidden).toBe(false);
    expect(document.activeElement).toBe(text());
    expect(text().value).toBe("0:10 - 0:25\nbanana");
    // Fixed: the picker opens with the clips.
    await typeRanges("0:10 - 0:25\n0:30 - 0:40");
    $("tab-pick").click();
    await settle();
    expect($("pick-blocked").hidden).toBe(true);
    expect(clipValues().length).toBe(2);
    expect(api.checkRanges).toHaveBeenLastCalledWith("0:10 - 0:25\n0:30 - 0:40", DURATION);
  });

  it("sets start and end at the playhead with buttons and I / O", async () => {
    const { app } = await mount();
    await loadVideo();
    await typeRanges("0:10 - 0:25");
    $("tab-pick").click();
    await settle();
    app.picker.seek(12.5);
    $("pick-set-start").click();
    await settle();
    expect(text().value).toBe("0:12.5 - 0:25.0");
    app.picker.seek(40);
    $("pick-set-end").click();
    await settle();
    expect(text().value).toBe("0:12.5 - 0:40.0");
    app.picker.seek(5);
    key("i");
    await settle();
    expect(text().value).toBe("0:05.0 - 0:40.0");
    app.picker.seek(9);
    key("O");
    await settle();
    expect(text().value).toBe("0:05.0 - 0:09.0");
    // An end before the start: the range checker's message, nothing dropped.
    app.picker.seek(2);
    key("o");
    await settle();
    expect(text().value).toBe("0:05.0 - 0:02.0");
    expect($("ranges-status").textContent).toContain("is before start");
    expect($("pick-body").hidden).toBe(false);
    expect(clipValues()).toEqual([["0:05.0", "0:02.0"]]);
  });

  it("adds and deletes clips; Set start with no clips adds one", async () => {
    const { app } = await mount();
    await loadVideo();
    $("tab-pick").click();
    await settle();
    expect($("pick-empty").hidden).toBe(false);
    app.picker.seek(20);
    key("i");
    await settle();
    expect(text().value).toBe("0:20.0 - 0:25.0");
    app.picker.seek(198);
    $("pick-add").click();
    await settle();
    expect(text().value).toBe("0:20.0 - 0:25.0\n3:15.0 - end");
    expect(app.picker.selected()).toBe(1);
    clipRows()[0].querySelector<HTMLButtonElement>(".clip-delete")!.click();
    await settle();
    expect(text().value).toBe("3:15.0 - end");
    clipRows()[0].querySelector<HTMLButtonElement>(".clip-delete")!.click();
    await settle();
    expect(text().value).toBe("");
    expect($("ranges-status").textContent).toBe("No ranges: the whole video will be saved.");
  });

  it("edits a clip in its time boxes and refuses bad times", async () => {
    await mount();
    await loadVideo();
    await typeRanges("0:10 - 0:25");
    $("tab-pick").click();
    await settle();
    const start = clipRows()[0].querySelector<HTMLInputElement>(".clip-start")!;
    start.value = "1:2:3:4";
    start.dispatchEvent(new Event("change"));
    expect(start.getAttribute("aria-invalid")).toBe("true");
    expect($("pick-input-error").textContent).toContain("is not a time");
    expect(text().value).toBe("0:10 - 0:25");
    start.value = "0:12.25";
    start.dispatchEvent(new Event("change"));
    await settle();
    expect(text().value).toBe("0:12.25 - 0:25.0");
    expect($("pick-input-error").textContent).toBe("");
    const end = clipRows()[0].querySelector<HTMLInputElement>(".clip-end")!;
    end.value = "end";
    end.dispatchEvent(new Event("change"));
    await settle();
    expect(text().value).toBe("0:12.25 - end");
  });

  it("drags clip ends and whole clips, and seeks on a click", async () => {
    const { app } = await mount();
    await loadVideo();
    await typeRanges("0:20 - 0:40");
    $("tab-pick").click();
    await settle();
    sizeTimeline();
    // Click on the empty timeline: seek (500 px = 100 s).
    pointer("pointerdown", $("pick-timeline"), 500);
    pointer("pointerup", $("pick-timeline"), 500);
    expect(app.picker.time()).toBe(100);
    expect(text().value).toBe("0:20 - 0:40");
    // Drag the end handle from 40 s (200 px) to 60 s (300 px).
    pointer("pointerdown", bars()[0].querySelector(".handle-end")!, 200);
    pointer("pointermove", document.body, 250);
    pointer("pointermove", document.body, 300);
    expect(clipValues()).toEqual([["0:20.0", "1:00.0"]]);
    expect(text().value).toBe("0:20 - 0:40"); // written once the drag ends
    pointer("pointerup", document.body, 300);
    await settle();
    expect(text().value).toBe("0:20.0 - 1:00.0");
    // The start handle, past the end: stops 0.1 s before it.
    pointer("pointerdown", bars()[0].querySelector(".handle-start")!, 100);
    pointer("pointermove", document.body, 900);
    pointer("pointerup", document.body, 900);
    await settle();
    expect(text().value).toBe("0:59.9 - 1:00.0");
    // Move the whole clip by grabbing its middle (label): +10 s = 50 px.
    await typeRanges("0:20 - 0:40");
    $("tab-text").click();
    $("tab-pick").click();
    await settle();
    sizeTimeline();
    pointer("pointerdown", bars()[0].querySelector(".bar-label")!, 150);
    pointer("pointermove", document.body, 200);
    pointer("pointerup", document.body, 200);
    await settle();
    expect(text().value).toBe("0:30.0 - 0:50.0");
    expect(app.picker.selected()).toBe(0);
  });

  it("moves the playhead with the keyboard, not while typing", async () => {
    const { app } = await mount();
    await loadVideo();
    await typeRanges("0:10 - 0:25");
    $("tab-pick").click();
    await settle();
    app.picker.seek(10);
    key("ArrowRight");
    expect(app.picker.time()).toBe(11);
    key("ArrowLeft");
    key("ArrowLeft");
    expect(app.picker.time()).toBe(9);
    key("ArrowRight", { shiftKey: true });
    expect(app.picker.time()).toBeCloseTo(9 + FRAME, 3);
    key(",");
    expect(app.picker.time()).toBeCloseTo(9, 3);
    key(".");
    key(".");
    expect(app.picker.time()).toBeCloseTo(9 + 2 * FRAME, 2);
    app.picker.seek(0);
    key("ArrowLeft");
    expect(app.picker.time()).toBe(0);
    app.picker.seek(DURATION);
    key("ArrowRight");
    expect(app.picker.time()).toBe(DURATION);
    // In a time box the keys are the box's own.
    app.picker.seek(50);
    const box = clipRows()[0].querySelector<HTMLInputElement>(".clip-start")!;
    key("ArrowRight", {}, box);
    key("i", {}, box);
    expect(app.picker.time()).toBe(50);
    expect(text().value).toBe("0:10 - 0:25");
    // Keys outside the picker do nothing to it.
    key("ArrowRight", {}, $("url"));
    expect(app.picker.time()).toBe(50);
    // Space plays and pauses the preview.
    await settle();
    key(" ");
    expect(HTMLMediaElement.prototype.play).toHaveBeenCalled();
  });

  it("shows preview progress and lets the timeline work when the preview is refused", async () => {
    let progress: (e: PreviewProgress) => void = () => {};
    let fail: (e: string) => void = () => {};
    const { app } = await mount({
      previewVideo: vi.fn(() => new Promise<never>((_, rej) => (fail = rej))),
      onPreviewProgress: vi.fn(async (cb: (e: PreviewProgress) => void) => {
        progress = cb;
        return () => {};
      }),
    });
    await loadVideo();
    $("tab-pick").click();
    await settle();
    expect($("pick-preview-status").textContent).toBe("Loading a small preview of the video…");
    expect($("pick-preview-meta").hidden).toBe(false);
    expect($("pick-preview-meta").textContent).toMatch(/^Elapsed 0:0\d/);
    progress({ videoId: ID, percent: 42.7, message: "Downloading video" });
    expect($("pick-preview-status").textContent).toBe("Loading a small preview of the video… 42%");
    progress({ videoId: "AAAAAAAAAAA", percent: 90, message: "" });
    expect($("pick-preview-status").textContent).toBe("Loading a small preview of the video… 42%");
    fail("No preview: the video is longer than 3 hours. You can still use the timeline.");
    await settle();
    expect($("pick-preview-status").textContent).toBe("No preview: the video is longer than 3 hours. You can still use the timeline.");
    expect($("pick-preview-retry").hidden).toBe(true);
    expect($("pick-preview-meta").hidden).toBe(true);
    expect(video().hidden).toBe(true);
    // The timeline and buttons still work.
    app.picker.seek(30);
    $("pick-add").click();
    await settle();
    expect(text().value).toBe("0:30.0 - 0:35.0");
  });

  it("offers Try again after a failed preview", async () => {
    const previewVideo = vi.fn(async () => Promise.reject("yt-dlp failed: HTTP Error 403"));
    const { api } = await mount({ previewVideo });
    await loadVideo();
    $("tab-pick").click();
    await settle();
    expect($("pick-preview-status").textContent).toBe("yt-dlp failed: HTTP Error 403");
    expect($("pick-preview-retry").hidden).toBe(false);
    previewVideo.mockImplementation(async () => ({ videoId: ID, path: "/p.mp4", bytes: 1 }) as never);
    $("pick-preview-retry").click();
    await settle();
    expect(api.previewVideo).toHaveBeenCalledTimes(2);
    expect($("pick-preview-status").textContent).toBe("");
    expect(video().hidden).toBe(false);
  });

  it("deletes the preview when the link changes to another video", async () => {
    const { api } = await mount();
    await loadVideo();
    $("tab-pick").click();
    await settle();
    expect(api.previewVideo).toHaveBeenCalledTimes(1);
    const u = $<HTMLInputElement>("url");
    u.value = "https://youtu.be/AAAAAAAAAAA";
    u.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
    await settle();
    expect(api.discardPreview).toHaveBeenCalledTimes(1);
    expect(video().hasAttribute("src")).toBe(false);
  });

  it("asks for the next preview only after the old one is deleted", async () => {
    const OTHER = "AAAAAAAAAAA";
    let discarded: () => void = () => {};
    const order: string[] = [];
    const { api } = await mount({
      videoInfo: vi.fn(async (url: string) => ({
        id: url.includes(OTHER) ? OTHER : ID,
        title: "T",
        durationSecs: DURATION,
        thumbnail: null,
      })),
      previewVideo: vi.fn(async (url: string) => {
        const id = url.includes(OTHER) ? OTHER : ID;
        order.push(`preview ${id}`);
        return { videoId: id, path: `/tmp/clipcutter-preview-x/${id}.mp4`, bytes: 1 };
      }),
      discardPreview: vi.fn(() => {
        order.push("discard");
        return new Promise<void>((r) => (discarded = r));
      }),
    });
    await loadVideo();
    $("tab-pick").click();
    await settle();
    const u = $<HTMLInputElement>("url");
    const paste = async (v: string) => {
      u.value = v;
      u.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
      await settle();
    };
    await paste(`https://youtu.be/${OTHER}`);
    discarded();
    await settle();
    expect(order).toEqual([`preview ${ID}`, "discard", `preview ${OTHER}`]);
    // Back to the first video: its info is known, so the preview is asked for at once,
    // but Rust must not start it while the discard (which stops and deletes) still runs.
    await paste(`https://youtu.be/${ID}`);
    expect(order).toEqual([`preview ${ID}`, "discard", `preview ${OTHER}`, "discard"]);
    discarded();
    await settle();
    expect(order).toEqual([`preview ${ID}`, "discard", `preview ${OTHER}`, "discard", `preview ${ID}`]);
    expect(video().getAttribute("src")).toBe(`asset://localhost/${encodeURIComponent(`/tmp/clipcutter-preview-x/${ID}.mp4`)}`);
    expect(api.previewVideo).toHaveBeenCalledTimes(3);
  });

  it("deletes the preview a while after the tab is left", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const { api } = await mount({}, { previewIdleMs: 1000 });
      await loadVideo();
      $("tab-pick").click();
      await settle();
      $("tab-text").click();
      expect(api.discardPreview).not.toHaveBeenCalled();
      // Coming back in time keeps it.
      $("tab-pick").click();
      await vi.advanceTimersByTimeAsync(1500);
      expect(api.discardPreview).not.toHaveBeenCalled();
      $("tab-text").click();
      await vi.advanceTimersByTimeAsync(1500);
      expect(api.discardPreview).toHaveBeenCalledTimes(1);
      // Opening the tab again downloads it again.
      $("tab-pick").click();
      await settle();
      expect(api.previewVideo).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("lets Download & cut go first and loads the preview after the job", async () => {
    let handler: (e: ProgressEvent) => void = () => {};
    let stop: (e: string) => void = () => {};
    const previewVideo = vi.fn(() => new Promise<never>((_, rej) => (stop = rej)));
    const { api } = await mount({
      previewVideo,
      onProgress: vi.fn(async (cb: (e: ProgressEvent) => void) => {
        handler = cb;
        return () => {};
      }),
    });
    await loadVideo();
    $("tab-pick").click();
    await settle();
    expect(previewVideo).toHaveBeenCalledTimes(1);
    $("start").click();
    await settle();
    expect(api.startJob).toHaveBeenCalledTimes(1);
    // Rust stops the preview when the job starts.
    stop("The preview download was stopped.");
    await settle();
    expect($("pick-preview-status").textContent).toBe("The preview loads after Download & cut is done.");
    // Editing is off while the job runs.
    expect($<HTMLButtonElement>("pick-add").disabled).toBe(true);
    previewVideo.mockImplementation(async () => ({ videoId: ID, path: "/p.mp4", bytes: 1 }) as never);
    handler({ jobId: 1, stage: "done", percent: 100, clip: null, clipCount: null, message: "Done", outputs: [] });
    await settle();
    expect(previewVideo).toHaveBeenCalledTimes(2);
    expect($<HTMLButtonElement>("pick-add").disabled).toBe(false);
  });

  it("explains a video without a known length", async () => {
    const { api } = await mount({
      videoInfo: vi.fn(async () => ({ id: ID, title: "Premiere", durationSecs: null, thumbnail: null })),
    });
    await loadVideo();
    $("tab-pick").click();
    await settle();
    expect($("pick-message").textContent).toContain("length is not known");
    expect($("pick-body").hidden).toBe(true);
    expect(api.previewVideo).not.toHaveBeenCalled();
  });

  it("moves between the tabs with the arrow keys", async () => {
    await mount();
    $("tab-text").dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    expect($("tab-pick").getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe($("tab-pick"));
    $("tab-pick").dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true }));
    expect($("tab-text").getAttribute("aria-selected")).toBe("true");
  });
});
