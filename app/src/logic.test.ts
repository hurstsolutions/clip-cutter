import { describe, expect, it } from "vitest";
import {
  JobTracker,
  buildRequest,
  controlStates,
  fileName,
  formatDuration,
  knownLength,
  formatProgress,
  parseDissolve,
  rangesSummary,
  type FormValues,
  type ProgressEvent,
  type UiState,
} from "./logic";

const form = (o: Partial<FormValues> = {}): FormValues => ({
  url: " https://youtu.be/dQw4w9WgXcQ ",
  rangesText: "0:10 - 0:25",
  mode: "joined",
  fadeIn: false,
  fadeOut: false,
  between: true,
  dissolveSecs: "0.5",
  outputDir: "/home/u/Videos/ClipCutter",
  ...o,
});

const ev = (o: Partial<ProgressEvent> = {}): ProgressEvent => ({
  jobId: 1,
  stage: "download",
  percent: 0,
  clip: null,
  clipCount: null,
  message: "",
  outputs: [],
  ...o,
});

describe("buildRequest", () => {
  it("maps the form to a JobRequest", () => {
    const r = buildRequest(form({ fadeIn: true, dissolveSecs: "1.25" }));
    expect(r).toEqual({
      ok: true,
      request: {
        url: "https://youtu.be/dQw4w9WgXcQ",
        rangesText: "0:10 - 0:25",
        mode: "joined",
        fadeIn: true,
        fadeOut: false,
        between: true,
        dissolveSecs: 1.25,
        outputDir: "/home/u/Videos/ClipCutter",
      },
    });
  });

  it("never sends between in separate mode", () => {
    const r = buildRequest(form({ mode: "separate", between: true }));
    expect(r.ok && r.request.between).toBe(false);
  });

  it("validates dissolve length only when used", () => {
    expect(buildRequest(form({ dissolveSecs: "9" })).ok).toBe(false);
    expect(buildRequest(form({ dissolveSecs: "0.05" })).ok).toBe(false);
    const off = buildRequest(form({ between: false, dissolveSecs: "nonsense" }));
    expect(off.ok && off.request.dissolveSecs).toBe(0.5);
    expect(buildRequest(form({ mode: "separate", fadeOut: true, dissolveSecs: "" })).ok).toBe(false);
  });

  it("requires url and output folder", () => {
    expect(buildRequest(form({ url: "  " }))).toEqual({ ok: false, error: "Enter a YouTube link." });
    expect(buildRequest(form({ outputDir: "" }))).toEqual({ ok: false, error: "Choose an output folder." });
  });

  it("keeps empty ranges text (whole video)", () => {
    const r = buildRequest(form({ rangesText: "" }));
    expect(r.ok && r.request.rangesText).toBe("");
  });
});

describe("parseDissolve", () => {
  it("accepts 0.1..5", () => {
    expect(parseDissolve("0.1")).toBe(0.1);
    expect(parseDissolve(" 5 ")).toBe(5);
    expect(parseDissolve(".5")).toBe(0.5);
  });
  it("rejects other input", () => {
    for (const s of ["", ".", "0", "5.01", "-1", "1e0", "abc", "Infinity", "0x1"]) {
      expect(parseDissolve(s)).toBeNull();
    }
  });
});

describe("knownLength", () => {
  it("treats 0, negative and non-finite lengths as unknown", () => {
    expect(knownLength(212)).toBe(212);
    expect(knownLength(0.5)).toBe(0.5);
    expect(knownLength(0)).toBeNull();
    expect(knownLength(-1)).toBeNull();
    expect(knownLength(NaN)).toBeNull();
    expect(knownLength(Infinity)).toBeNull();
    expect(knownLength(null)).toBeNull();
    expect(knownLength(undefined)).toBeNull();
  });
});

describe("formatDuration", () => {
  it("formats", () => {
    expect(formatDuration(0)).toBe("0:00");
    expect(formatDuration(75.5)).toBe("1:15.5");
    expect(formatDuration(3723)).toBe("1:02:03");
    expect(formatDuration(59.96)).toBe("1:00");
    expect(formatDuration(null)).toBe("–");
    expect(formatDuration(NaN)).toBe("–");
    expect(formatDuration(-1)).toBe("–");
  });
});

describe("rangesSummary", () => {
  it("empty means whole video", () => {
    expect(rangesSummary("  \n", null).text).toMatch(/whole video/);
  });
  it("counts and totals", () => {
    const s = rangesSummary("x", { ok: true, ranges: [{ start: 10, end: 25 }, { start: 60, end: 90.5 }], error: null });
    expect(s).toEqual({ text: "2 ranges, total 0:45.5", error: false });
    expect(rangesSummary("x", { ok: true, ranges: [{ start: 0, end: 1 }], error: null }).text).toBe("1 range, total 0:01");
  });
  it("shows the error", () => {
    expect(rangesSummary("x", { ok: false, ranges: [], error: "line 2: end before start" })).toEqual({
      text: "line 2: end before start",
      error: true,
    });
    expect(rangesSummary("x", null).text).toBe("Checking…");
  });
  it("does not show a total when the length is unknown", () => {
    const ok = { ok: true, ranges: [{ start: 60, end: 360000 }], error: null };
    expect(rangesSummary("1:00 - end", ok, false)).toEqual({
      text: "1 range. Length unknown — ranges will be checked after download.",
      error: false,
    });
    expect(rangesSummary("x", { ok: false, ranges: [], error: "bad" }, false).error).toBe(true);
  });
});

describe("formatProgress", () => {
  it("clamps and formats percent", () => {
    expect(formatProgress(ev({ percent: 42.7 }))).toEqual({ value: 42.7, percentText: "42%", stageText: "Downloading" });
    expect(formatProgress(ev({ percent: 140 })).value).toBe(100);
    expect(formatProgress(ev({ percent: -3 })).value).toBe(0);
    expect(formatProgress(ev({ percent: NaN })).value).toBe(0);
  });
  it("names clips and final states", () => {
    expect(formatProgress(ev({ stage: "process", clip: 2, clipCount: 3 })).stageText).toBe("Processing clip 2 of 3");
    expect(formatProgress(ev({ stage: "process", clip: 1, clipCount: 1 })).stageText).toBe("Processing");
    expect(formatProgress(ev({ stage: "error", message: "yt-dlp failed: 403" })).stageText).toBe("Failed: yt-dlp failed: 403");
    expect(formatProgress(ev({ stage: "done", message: "Done: 2 files saved." })).stageText).toBe("Done: 2 files saved.");
    expect(formatProgress(ev({ stage: "cancelled" })).stageText).toBe("Cancelled");
  });
});

describe("fileName", () => {
  it("takes the last component on any OS", () => {
    expect(fileName("/a/b/c.mp4")).toBe("c.mp4");
    expect(fileName("C:\\x\\y.mp4")).toBe("y.mp4");
  });
});

describe("controlStates", () => {
  const base: UiState = {
    loading: false,
    video: { id: "dQw4w9WgXcQ", title: "t", durationSecs: 100, thumbnail: null },
    rangesText: "",
    ranges: null,
    mode: "separate",
    outputDir: "/o",
    running: false,
    cancelling: false,
    updating: false,
  };
  const f = { fadeIn: false, fadeOut: false, between: false };

  it("start needs a loaded video, valid ranges and a folder", () => {
    expect(controlStates(base, f).start).toBe(true);
    expect(controlStates({ ...base, video: null }, f).start).toBe(false);
    expect(controlStates({ ...base, outputDir: "" }, f).start).toBe(false);
    expect(controlStates({ ...base, rangesText: "1-2", ranges: null }, f).start).toBe(false);
    expect(controlStates({ ...base, rangesText: "x", ranges: { ok: false, ranges: [], error: "bad" } }, f).start).toBe(false);
    expect(controlStates({ ...base, rangesText: "1-2", ranges: { ok: true, ranges: [{ start: 1, end: 2 }], error: null } }, f).start).toBe(true);
    expect(controlStates({ ...base, loading: true }, f).start).toBe(false);
    expect(controlStates({ ...base, updating: true }, f).start).toBe(false);
  });

  it("while running: only cancel", () => {
    const c = controlStates({ ...base, running: true }, f);
    expect(c).toMatchObject({ start: false, cancel: true, load: false, inputs: false, changeFolder: false, update: false });
    expect(controlStates({ ...base, running: true, cancelling: true }, f).cancel).toBe(false);
    expect(controlStates(base, f).cancel).toBe(false);
  });

  it("between only in joined mode; dissolve only when a transition is on", () => {
    expect(controlStates(base, f).between).toBe(false);
    expect(controlStates({ ...base, mode: "joined" }, f).between).toBe(true);
    expect(controlStates(base, f).dissolve).toBe(false);
    expect(controlStates(base, { ...f, between: true }).dissolve).toBe(false);
    expect(controlStates({ ...base, mode: "joined" }, { ...f, between: true }).dissolve).toBe(true);
    expect(controlStates(base, { ...f, fadeOut: true }).dissolve).toBe(true);
  });
});

describe("JobTracker", () => {
  it("ignores events when idle and from other jobs", () => {
    const t = new JobTracker();
    expect(t.accept(ev())).toBe(false);
    t.begin();
    expect(t.started(5)).toBe(true);
    expect(t.accept(ev({ jobId: 4 }))).toBe(false);
    expect(t.accept(ev({ jobId: 5 }))).toBe(true);
    expect(t.accept(ev({ jobId: 5, stage: "done" }))).toBe(true);
    expect(t.active).toBe(false);
    expect(t.accept(ev({ jobId: 5 }))).toBe(false);
  });

  it("adopts the id from early events", () => {
    const t = new JobTracker();
    t.begin();
    expect(t.accept(ev({ jobId: 9, stage: "info" }))).toBe(true);
    expect(t.jobId).toBe(9);
    expect(t.started(9)).toBe(true);
  });

  it("handles a job that finished before start_job returned", () => {
    const t = new JobTracker();
    t.begin();
    expect(t.accept(ev({ jobId: 2, stage: "error", message: "x" }))).toBe(true);
    expect(t.started(2)).toBe(false);
    expect(t.active).toBe(false);
  });

  it("abort resets", () => {
    const t = new JobTracker();
    t.begin();
    t.abort();
    expect(t.active).toBe(false);
    expect(t.accept(ev())).toBe(false);
  });
});
