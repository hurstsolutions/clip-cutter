import { describe, expect, it } from "vitest";
import {
  ACTIVITY_CAP,
  ActivityBuffer,
  JobTracker,
  activityLineText,
  busyMeta,
  downloadLine,
  formatBytes,
  formatClock,
  formatElapsed,
  formatEta,
  formatSecs,
  formatSpeed,
  isAtBottom,
  stepFromMessage,
  toolForStage,
  type ActivityEvent,
  buildRequest,
  sectionsAvailable,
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
  startHint,
  youtubeVideoId,
  UPDATE_CHECK_EVERY_MS,
  UPDATE_RETRY_MS,
  isUpToDate,
  nextUpdateCheckMs,
  updateButtonText,
  versionsText,
  type UpdateCheck,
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
  sectionsOnly: false,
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
        sectionsOnly: false,
      },
    });
  });

  it("sends sectionsOnly only with ranges", () => {
    const on = buildRequest(form({ sectionsOnly: true }));
    expect(on.ok && on.request.sectionsOnly).toBe(true);
    const whole = buildRequest(form({ sectionsOnly: true, rangesText: " \n " }));
    expect(whole.ok && whole.request.sectionsOnly).toBe(false);
  });

  it("never sends between in separate mode", () => {
    const r = buildRequest(form({ mode: "separate", between: true }));
    expect(r.ok && r.request.between).toBe(false);
  });

  it("validates dissolve length only when used", () => {
    expect(buildRequest(form({ dissolveSecs: "9" })).ok).toBe(false);
    expect(buildRequest(form({ dissolveSecs: "0.05" })).ok).toBe(false);
    const off = buildRequest(form({ between: false, dissolveSecs: "nonsense" }));
    expect(off.ok && off.request.dissolveSecs).toBe(1);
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

describe("sectionsAvailable", () => {
  const video = { id: "dQw4w9WgXcQ", title: "t", durationSecs: 7200, thumbnail: null };
  it("needs ranges and a known length", () => {
    expect(sectionsAvailable("1:00:00 - 1:02:00", video)).toBe(true);
    expect(sectionsAvailable("  \n", video)).toBe(false);
    expect(sectionsAvailable("1-2", null)).toBe(false);
    expect(sectionsAvailable("1-2", { ...video, durationSecs: null })).toBe(false);
    expect(sectionsAvailable("1-2", { ...video, durationSecs: 0 })).toBe(false);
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
    lookingUp: false,
    queued: false,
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

  it("start can be queued while the video info loads, once", () => {
    const loading = { ...base, video: null, loading: true, lookingUp: true };
    expect(controlStates(loading, f).start).toBe(true);
    // the ranges are checked once the info is in
    expect(controlStates({ ...loading, rangesText: "zz" }, f).start).toBe(true);
    expect(controlStates({ ...loading, outputDir: "" }, f).start).toBe(false);
    expect(controlStates({ ...loading, updating: true }, f).start).toBe(false);
    const queued = controlStates({ ...loading, queued: true }, f);
    expect(queued.start).toBe(false);
    expect(queued.cancel).toBe(true);
    // a lookup for an old link that is only finishing does not count
    expect(controlStates({ ...base, video: null, loading: true }, f).start).toBe(false);
  });

  it("while running: only cancel", () => {
    const c = controlStates({ ...base, running: true }, f);
    expect(c).toMatchObject({ start: false, cancel: true, inputs: false, changeFolder: false, update: false });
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

describe("download line", () => {
  it("formats bytes in decimal units", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(999)).toBe("999 B");
    expect(formatBytes(1500)).toBe("1.5 KB");
    expect(formatBytes(45_000_000)).toBe("45 MB");
    expect(formatBytes(3_100_000)).toBe("3.1 MB");
    expect(formatBytes(5_000_000)).toBe("5 MB");
    expect(formatBytes(1_230_000_000)).toBe("1.2 GB");
    expect(formatBytes(120_400_000)).toBe("120 MB");
    expect(formatBytes(null)).toBe("");
    expect(formatBytes(undefined)).toBe("");
    expect(formatBytes(-1)).toBe("");
    expect(formatBytes(Number.NaN)).toBe("");
  });

  it("formats speed and time left", () => {
    expect(formatSpeed(3_100_000)).toBe("3.1 MB/s");
    expect(formatSpeed(null)).toBe("");
    expect(formatEta(25)).toBe("about 25 s left");
    expect(formatEta(125)).toBe("about 2 min 5 s left");
    expect(formatEta(3840)).toBe("about 1 h 4 min left");
    expect(formatEta(undefined)).toBe("");
    expect(formatSecs(60)).toBe("1 min");
    expect(formatSecs(7200)).toBe("2 h");
  });

  it("joins what is there", () => {
    const full = ev({ downloadedBytes: 45e6, totalBytes: 120e6, speedBps: 3.1e6, etaSecs: 25 });
    expect(downloadLine(full)).toBe("45 MB of 120 MB · 3.1 MB/s · about 25 s left");
    expect(downloadLine(ev({ downloadedBytes: 45e6 }))).toBe("45 MB so far");
    expect(downloadLine(ev({ totalBytes: 1.2e9, etaSecs: 90 }))).toBe("1.2 GB in total · about 1 min 30 s left");
    expect(downloadLine(ev({ speedBps: 800_000, totalBytes: null }))).toBe("800 KB/s");
    expect(downloadLine(ev())).toBe("");
  });

  it("takes the numbers out of the step when they come as fields", () => {
    const msg = "Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s, about 25 s left";
    expect(stepFromMessage(ev({ message: msg, downloadedBytes: 45e6 }))).toBe("Downloading video (1 of 2)");
    expect(stepFromMessage(ev({ message: msg }))).toBe(msg);
    // QA build 5: only the time left is known (DlProgress::describe in cc-download).
    expect(stepFromMessage(ev({ message: "Downloading video: about 25 s left", etaSecs: 25 }))).toBe("Downloading video");
    expect(stepFromMessage(ev({ message: "Joining the clips", speedBps: 1 }))).toBe("Joining the clips");
    expect(formatProgress(ev({ stage: "process", message: "Making the dissolve between clips 1 and 2" })).stageText).toBe(
      "Making the dissolve between clips 1 and 2",
    );
    expect(formatProgress(ev({ stage: "download", message: "" })).stageText).toBe("Downloading");
  });
});

describe("elapsed and stall text", () => {
  it("formats the elapsed counter", () => {
    expect(formatElapsed(0)).toBe("0:00");
    expect(formatElapsed(5_999)).toBe("0:05");
    expect(formatElapsed(754_000)).toBe("12:34");
    expect(formatElapsed(3_723_000)).toBe("1:02:03");
    expect(formatElapsed(-5)).toBe("0:00");
  });

  it("says plainly when nothing has been heard for 20 s", () => {
    const t = { startedAt: 0, lastHeardAt: 0, waitingFor: "yt-dlp" };
    expect(busyMeta({ ...t, now: 19_999 })).toEqual({ elapsed: "Elapsed 0:19", stall: "" });
    expect(busyMeta({ ...t, now: 20_000 }).stall).toBe("Still waiting for yt-dlp — no output for 20 s");
    expect(busyMeta({ ...t, lastHeardAt: 5_000, now: 30_000 })).toEqual({
      elapsed: "Elapsed 0:30",
      stall: "Still waiting for yt-dlp — no output for 25 s",
    });
    expect(busyMeta({ ...t, lastHeardAt: 25_000, now: 30_000 }).stall).toBe("");
    expect(busyMeta({ ...t, waitingFor: "ffmpeg", now: 150_000 }).stall).toBe(
      "Still waiting for ffmpeg — no output for 2 min 30 s",
    );
  });

  it("names the tool for each stage", () => {
    expect(toolForStage("info")).toBe("yt-dlp");
    expect(toolForStage("download")).toBe("yt-dlp");
    expect(toolForStage("probe")).toBe("ffprobe");
    expect(toolForStage("process")).toBe("ffmpeg");
  });
});

describe("activity buffer", () => {
  const a = (o: Partial<ActivityEvent> = {}): ActivityEvent => ({
    jobId: null,
    at: 0,
    level: "info",
    source: "app",
    text: "x",
    ...o,
  });

  it("keeps the newest lines up to the cap", () => {
    const b = new ActivityBuffer(3);
    expect(b.push(a({ text: "1" }))).toBeNull();
    b.push(a({ text: "2" }));
    b.push(a({ text: "3" }));
    expect(b.push(a({ text: "4" }))?.text).toBe("1");
    expect(b.size).toBe(3);
    expect(b.visible(true).map((e) => e.text)).toEqual(["2", "3", "4"]);
    expect(new ActivityBuffer().cap).toBe(ACTIVITY_CAP);
    expect(ACTIVITY_CAP).toBe(1000);
  });

  it("hides debug lines unless asked", () => {
    const b = new ActivityBuffer();
    b.push(a({ text: "step" }));
    b.push(a({ level: "debug", text: "[debug] x" }));
    b.push(a({ level: "warn", text: "slow" }));
    expect(b.visible(false).map((e) => e.text)).toEqual(["step", "slow"]);
    expect(b.visible(true).length).toBe(3);
  });

  it("formats lines and the clock", () => {
    const at = new Date(2026, 11, 19, 9, 5, 7).getTime();
    expect(formatClock(at)).toBe("09:05:07");
    expect(formatClock(Number.NaN)).toBe("--:--:--");
    expect(activityLineText(a({ at, source: "yt-dlp", text: "hi" }))).toBe("09:05:07 yt-dlp: hi");
    expect(activityLineText(a({ at, level: "error", source: "ffmpeg", text: "boom" }))).toBe("09:05:07 ffmpeg error: boom");
  });

  it("knows when the list is scrolled to the bottom", () => {
    expect(isAtBottom(0, 100, 100)).toBe(true);
    expect(isAtBottom(895, 1000, 100)).toBe(true);
    expect(isAtBottom(500, 1000, 100)).toBe(false);
  });
});

describe("youtubeVideoId", () => {
  const ID = "dQw4w9WgXcQ";
  it("accepts the link forms Rust accepts", () => {
    for (const u of [
      `https://www.youtube.com/watch?v=${ID}`,
      `https://youtube.com/watch?v=${ID}&t=42s`,
      `http://www.youtube.com/watch?feature=share&v=${ID}`,
      `https://m.youtube.com/watch?v=${ID}`,
      `https://music.youtube.com/watch?v=${ID}&list=RDAMVM${ID}`,
      `https://youtu.be/${ID}`,
      `https://youtu.be/${ID}?si=abc`,
      `https://www.youtube.com/shorts/${ID}`,
      `https://www.youtube.com/shorts/${ID}/`,
      `https://www.youtube.com/embed/${ID}`,
      `https://www.youtube.com/live/${ID}?feature=share`,
      `  HTTPS://WWW.YouTube.com/watch?v=${ID}#x  `,
    ]) {
      expect(youtubeVideoId(u), u).toBe(ID);
    }
  });

  it("rejects everything else", () => {
    for (const u of [
      "",
      ID,
      `ftp://youtube.com/watch?v=${ID}`,
      `https://vimeo.com/123456`,
      `https://www.youtube.com.evil.com/watch?v=${ID}`,
      `https://user@www.youtube.com/watch?v=${ID}`,
      `https://www.youtube.com:443/watch?v=${ID}`,
      `https://www.youtube.com/watch?v=${ID.slice(0, 10)}`,
      `https://www.youtube.com/watch?v=${ID}x`,
      `https://www.youtube.com/watch?v=${ID}&v=aaaaaaaaaaa`,
      `https://www.youtube.com/playlist?list=PL123`,
      `https://www.youtube.com/watch?list=PL123`,
      `https://www.youtube.com/shorts/${ID}/extra`,
      `https://youtu.be/${ID}/x`,
      `https://www.youtube.com/watch?v=${ID} x`,
      `https://www.youtube.com/watch?v=${ID}\\`,
      `https://www.youtube.com/channel/UC123`,
    ]) {
      expect(youtubeVideoId(u), u).toBeNull();
    }
  });
});

describe("startHint", () => {
  const video = { id: "dQw4w9WgXcQ", title: "t", durationSecs: 100, thumbnail: null };
  const base = { lookingUp: false, video, running: false, rangesText: "", ranges: null };
  it("says why Download is not ready", () => {
    expect(startHint({ ...base, lookingUp: true, video: null })).toBe("Loading the video info… You can press Download & cut now.");
    expect(startHint({ ...base, lookingUp: true, queued: true, video: null })).toBe("Starts as soon as the video info loads.");
    expect(startHint({ ...base, video: null })).toBe("Paste a YouTube video link above.");
    expect(startHint({ ...base, rangesText: "x", ranges: { ok: false, ranges: [], error: "bad" } })).toBe(
      "Fix the time ranges above.",
    );
    expect(startHint(base)).toBe("");
    expect(startHint({ ...base, running: true, video: null })).toBe("");
  });
});

describe("yt-dlp update check", () => {
  const ok: UpdateCheck = { current: "2026.11.01", latest: "2026.11.01", updateAvailable: false, checkedAt: 1, error: null };
  const newer: UpdateCheck = { ...ok, latest: "2026.12.12", updateAvailable: true };
  const failed: UpdateCheck = { ...ok, latest: null, error: "cannot reach GitHub" };
  const v = { ytDlp: "2026.11.01", ffmpeg: "7.1" };

  it("shows the button only when a newer release is known", () => {
    expect(updateButtonText(newer)).toBe("Update yt-dlp to 2026.12.12");
    expect(updateButtonText(ok)).toBeNull();
    expect(updateButtonText(failed)).toBeNull();
    expect(updateButtonText(null)).toBeNull();
    expect(updateButtonText({ ...newer, latest: null })).toBeNull();
  });

  it("says up to date only after a successful check for the shown version", () => {
    expect(versionsText(v, ok)).toBe("yt-dlp 2026.11.01 · up to date · ffmpeg 7.1");
    expect(versionsText(v, newer)).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    expect(versionsText(v, failed)).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    expect(versionsText(v, null)).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    expect(versionsText({ ytDlp: null, ffmpeg: null }, ok)).toBe("yt-dlp not found · ffmpeg not found");
    expect(versionsText({ ytDlp: null, ytDlpProblem: "notResponding", ffmpeg: "7.1" }, null)).toBe(
      "yt-dlp not responding · ffmpeg 7.1",
    );
    expect(versionsText({ ytDlp: null, ytDlpProblem: "notWorking", ffmpeg: "7.1" }, null)).toBe(
      "yt-dlp not working · ffmpeg 7.1",
    );
    // Not writable: the latest is known but an error is given.
    expect(isUpToDate({ ...ok, error: "not writable" }, "2026.11.01")).toBe(false);
    // An answer for another version (before the versions were refreshed) does not count.
    expect(isUpToDate(ok, "2026.12.12")).toBe(false);
  });

  it("asks again in 6 hours, or in 30 minutes after a failure", () => {
    expect(nextUpdateCheckMs(ok)).toBe(UPDATE_CHECK_EVERY_MS);
    expect(nextUpdateCheckMs(newer)).toBe(6 * 3600 * 1000);
    expect(nextUpdateCheckMs(failed)).toBe(UPDATE_RETRY_MS);
    expect(nextUpdateCheckMs(null)).toBe(30 * 60 * 1000);
  });
});
