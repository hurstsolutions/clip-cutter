// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Api } from "./api";
import { mountApp } from "./app";
import { UPDATE_CHECK_EVERY_MS, UPDATE_RETRY_MS, type ActivityEvent, type ProgressEvent, type UpdateCheck, type VideoInfo } from "./logic";

import html from "../index.html?raw";
const body = html.slice(html.indexOf("<body>") + 6, html.indexOf("</body>"));

const flush = () => new Promise((r) => setTimeout(r, 0));

const upToDate: UpdateCheck = { current: "2026.11.01", latest: "2026.11.01", updateAvailable: false, checkedAt: 1, error: null };
const newer: UpdateCheck = { current: "2026.11.01", latest: "2026.12.01", updateAvailable: true, checkedAt: 1, error: null };

function fakeApi(over: Partial<Api> = {}) {
  const a = {
    videoInfo: vi.fn(async () => ({
      id: "dQw4w9WgXcQ",
      title: '<img src=x onerror="alert(1)">Title',
      durationSecs: 212,
      thumbnail: "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg",
    })),
    checkRanges: vi.fn(async () => ({ ok: true, ranges: [{ start: 10, end: 25 }], error: null })),
    startJob: vi.fn(async () => 1),
    cancelJob: vi.fn(async () => {}),
    defaultOutputDir: vi.fn(async () => "/home/u/Videos/ClipCutter"),
    pickOutputDir: vi.fn(async () => "/tmp/out"),
    revealOutput: vi.fn(async () => {}),
    toolVersions: vi.fn(async () => ({ ytDlp: "2026.11.01", ffmpeg: "7.1" })),
    updateYtdlp: vi.fn(async () => "2026.12.01"),
    useBundledYtdlp: vi.fn(async () => "2026.11.01"),
    checkYtdlpUpdate: vi.fn(async (): Promise<UpdateCheck> => upToDate),
    onProgress: vi.fn(async () => () => {}),
    onActivity: vi.fn(async () => () => {}),
    readLog: vi.fn(async () => ""),
    openLogFolder: vi.fn(async () => {}),
    diagnostics: vi.fn(async () => "ClipCutter 0.1.0\nmacOS 15.2 arm64"),
    previewVideo: vi.fn(async () => ({ videoId: "dQw4w9WgXcQ", path: "/tmp/clipcutter-preview-x/dQw4w9WgXcQ.mp4", bytes: 1000 })),
    discardPreview: vi.fn(async () => {}),
    previewSrc: vi.fn((p: string) => `asset://localhost/${encodeURIComponent(p)}`),
    onPreviewProgress: vi.fn(async () => () => {}),
    ...over,
  };
  return a as unknown as Api & typeof a;
}

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

/** Puts a link in the field as typing (one input event) or pasting does. */
function typeUrl(value: string, how: "type" | "paste" = "type") {
  const u = $<HTMLInputElement>("url");
  u.value = value;
  if (how === "paste") u.dispatchEvent(new Event("paste"));
  u.dispatchEvent(new InputEvent("input", { inputType: how === "paste" ? "insertFromPaste" : "insertText" }));
}

function pressEnter() {
  $("url").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", cancelable: true }));
}

async function loadVideo() {
  typeUrl("https://youtu.be/dQw4w9WgXcQ", "paste");
  await flush();
  await flush();
}

describe("app", () => {
  beforeEach(() => {
    document.body.innerHTML = body;
  });

  it("shows defaults and tool versions", async () => {
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    expect($("folder").textContent).toBe("/home/u/Videos/ClipCutter");
    expect($("versions").textContent).toBe("yt-dlp 2026.11.01 · up to date · ffmpeg 7.1");
    // Checked after the tool versions; nothing newer, so no update button.
    expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.toolVersions).mock.invocationCallOrder[0]).toBeLessThan(vi.mocked(api.checkYtdlpUpdate).mock.invocationCallOrder[0]);
    expect($("update").hidden).toBe(true);
    expect($<HTMLButtonElement>("start").disabled).toBe(true);
    // One joined video is the default, so "Cross dissolve between clips" is available.
    expect($<HTMLInputElement>("between").disabled).toBe(false);
  });

  it("inserts video titles as text, not HTML", async () => {
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    expect($("video-title").textContent).toBe('<img src=x onerror="alert(1)">Title');
    expect($("video-card").querySelectorAll("img").length).toBe(1);
    expect($("video-duration").textContent).toBe("Length 3:32");
    expect($<HTMLButtonElement>("start").disabled).toBe(false);
  });

  it("shows a friendly load error", async () => {
    const api = fakeApi({ videoInfo: vi.fn(async () => Promise.reject("video unavailable: private")) });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    expect($("video-status").textContent).toBe("video unavailable: private");
    expect($("video-card").hidden).toBe(true);
  });

  it("validates ranges live", async () => {
    const api = fakeApi({
      checkRanges: vi.fn(async () => ({ ok: false, ranges: [], error: "line 1: bad timecode" })),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    const ta = $<HTMLTextAreaElement>("ranges");
    ta.value = "zz";
    ta.dispatchEvent(new Event("input"));
    await new Promise((r) => setTimeout(r, 5));
    await flush();
    expect(api.checkRanges).toHaveBeenLastCalledWith("zz", 212);
    expect($("ranges-status").textContent).toBe("line 1: bad timecode");
    expect(ta.getAttribute("aria-invalid")).toBe("true");
    expect($<HTMLButtonElement>("start").disabled).toBe(true);
  });

  it("allows starting when yt-dlp reports no length", async () => {
    const api = fakeApi({
      videoInfo: vi.fn(async () => ({ id: "dQw4w9WgXcQ", title: "Premiere", durationSecs: null, thumbnail: null })),
      checkRanges: vi.fn(async () => ({ ok: true, ranges: [{ start: 60, end: 360000 }], error: null })),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    expect($("video-duration").textContent).toBe("Length unknown — ranges will be checked after download");
    const ta = $<HTMLTextAreaElement>("ranges");
    ta.value = "1:00 - end";
    ta.dispatchEvent(new Event("input"));
    await new Promise((r) => setTimeout(r, 5));
    await flush();
    expect(api.checkRanges).toHaveBeenLastCalledWith("1:00 - end", 0);
    expect($("ranges-status").textContent).toBe("1 range. Length unknown — ranges will be checked after download.");
    expect($<HTMLButtonElement>("start").disabled).toBe(false);
    // The parts to download are worked out from the length: not offered without it.
    expect($("sections-row").hidden).toBe(true);
  });

  it("adds https:// to a pasted link without it and loads it", async () => {
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    typeUrl("youtu.be/dQw4w9WgXcQ", "paste");
    await flush();
    expect($<HTMLInputElement>("url").value).toBe("https://youtu.be/dQw4w9WgXcQ");
    expect(api.videoInfo).toHaveBeenCalledWith("https://youtu.be/dQw4w9WgXcQ");
  });

  it("offers downloading only the selected parts with ranges and a known length", async () => {
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    const row = $("sections-row");
    const box = $<HTMLInputElement>("sections-only");
    // Off by default, and hidden until there is a video with a length and some ranges.
    expect(box.checked).toBe(false);
    expect(row.hidden).toBe(true);
    await loadVideo();
    expect(row.hidden).toBe(true);
    const ta = $<HTMLTextAreaElement>("ranges");
    ta.value = "0:10 - 0:25";
    ta.dispatchEvent(new Event("input"));
    await new Promise((r) => setTimeout(r, 5));
    await flush();
    expect(row.hidden).toBe(false);
    box.click();
    $("start").click();
    await flush();
    expect(api.startJob).toHaveBeenLastCalledWith(expect.objectContaining({ sectionsOnly: true }));
  });

  it("does not send sectionsOnly once the ranges are cleared", async () => {
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    const ta = $<HTMLTextAreaElement>("ranges");
    ta.value = "0:10 - 0:25";
    ta.dispatchEvent(new Event("input"));
    await new Promise((r) => setTimeout(r, 5));
    await flush();
    $<HTMLInputElement>("sections-only").click();
    ta.value = "";
    ta.dispatchEvent(new Event("input"));
    await new Promise((r) => setTimeout(r, 5));
    await flush();
    expect($("sections-row").hidden).toBe(true);
    $("start").click();
    await flush();
    expect(api.startJob).toHaveBeenLastCalledWith(expect.objectContaining({ sectionsOnly: false, rangesText: "" }));
  });

  it("starts with One joined video selected", async () => {
    await mountApp(document, fakeApi(), { debounceMs: 0 });
    const picked = document.querySelector<HTMLInputElement>('input[name="mode"]:checked');
    expect(picked?.value).toBe("joined");
  });

  it("runs a job, shows progress and outputs as text", async () => {
    let handler: (e: ProgressEvent) => void = () => {};
    const api = fakeApi({
      onProgress: vi.fn(async (cb: (e: ProgressEvent) => void) => {
        handler = cb;
        return () => {};
      }),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    $<HTMLInputElement>("fade-in").click();
    $("start").click();
    await flush();
    expect(api.startJob).toHaveBeenCalledWith(
      expect.objectContaining({ url: "https://youtu.be/dQw4w9WgXcQ", mode: "joined", fadeIn: true, between: false }),
    );
    expect($("cancel").hidden).toBe(false);
    expect($<HTMLButtonElement>("start").disabled).toBe(true);

    const base = { jobId: 1, clip: null, clipCount: null, message: "", outputs: [] };
    handler({ ...base, stage: "process", percent: 75, clip: 2, clipCount: 2 });
    expect($<HTMLProgressElement>("progress").value).toBe(75);
    expect($("stage").textContent).toBe("Processing clip 2 of 2");

    $("cancel").click();
    await flush();
    expect(api.cancelJob).toHaveBeenCalledWith(1);

    handler({ ...base, stage: "done", percent: 100, message: "Done", outputs: ["/o/<b>x<i>.mp4"] });
    const items = $("outputs").querySelectorAll("li");
    expect(items.length).toBe(1);
    expect(items[0].querySelector("span")!.textContent).toBe("<b>x<i>.mp4");
    expect(items[0].querySelector("b")).toBeNull();
    items[0].querySelector("button")!.click();
    expect(api.revealOutput).toHaveBeenCalledWith("/o/<b>x<i>.mp4");
    expect($("cancel").hidden).toBe(true);
    expect($<HTMLButtonElement>("start").disabled).toBe(false);
  });

  it("treats a length of 0 as unknown", async () => {
    const api = fakeApi({
      videoInfo: vi.fn(async () => ({ id: "dQw4w9WgXcQ", title: "Odd", durationSecs: 0, thumbnail: null })),
      checkRanges: vi.fn(async () => ({ ok: true, ranges: [{ start: 60, end: 360000 }], error: null })),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    expect($("video-duration").textContent).toBe("Length unknown — ranges will be checked after download");
    const ta = $<HTMLTextAreaElement>("ranges");
    ta.value = "1:00 - end";
    ta.dispatchEvent(new Event("input"));
    await new Promise((r) => setTimeout(r, 5));
    await flush();
    expect(api.checkRanges).toHaveBeenLastCalledWith("1:00 - end", 0);
    expect($("ranges-status").textContent).toBe("1 range. Length unknown — ranges will be checked after download.");
    expect($("ranges-status").textContent).not.toContain("total");
  });

  describe("error details", () => {
    async function failWith(ev: Partial<ProgressEvent>) {
      let handler: (e: ProgressEvent) => void = () => {};
      const api = fakeApi({
        onProgress: vi.fn(async (cb: (e: ProgressEvent) => void) => {
          handler = cb;
          return () => {};
        }),
      });
      await mountApp(document, api, { debounceMs: 0 });
      await loadVideo();
      $("start").click();
      await flush();
      const base = { jobId: 1, clip: null, clipCount: null, percent: 0, outputs: [] };
      handler({ ...base, stage: "error", message: "ffmpeg failed.", ...ev } as ProgressEvent);
      return { api, handler };
    }

    it("shows details collapsed, as text only", async () => {
      await failWith({ details: '<img src=x onerror="alert(1)">\nError opening output' });
      const d = $<HTMLDetailsElement>("job-details");
      expect($("job-error").hidden).toBe(false);
      expect(d.hidden).toBe(false);
      expect(d.open).toBe(false);
      expect(d.querySelector("summary")!.textContent).toBe("Details");
      expect($("job-copy-diagnostics").textContent).toBe("Copy diagnostics");
      expect($("job-open-log").textContent).toBe("Open log folder");
      expect($("job-details-text").textContent).toBe('<img src=x onerror="alert(1)">\nError opening output');
      expect(d.querySelector("img")).toBeNull();
      expect($("stage").textContent).toBe("Failed: ffmpeg failed.");
    });

    it("without details: buttons only; cleared by the next job", async () => {
      await failWith({ details: null });
      expect($("job-error").hidden).toBe(false);
      expect($("job-details").hidden).toBe(true);
      expect($("job-copy-diagnostics")).not.toBeNull();
      document.body.innerHTML = body;
      await failWith({ details: "trace" });
      expect($("job-details").hidden).toBe(false);
      $("start").click();
      await flush();
      expect($("job-error").hidden).toBe(true);
      expect($("job-details-text").textContent).toBe("");
    });

    it("copies the details", async () => {
      const writeText = vi.fn(async () => {});
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      await failWith({ details: "stderr tail" });
      $("job-copy-details").click();
      await flush();
      expect(writeText).toHaveBeenCalledWith("stderr tail");
      expect($("job-copy-status").textContent).toBe("Copied.");
    });

    it("says so when copying fails", async () => {
      const writeText = vi.fn(async () => Promise.reject(new Error("denied")));
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      await failWith({ details: "stderr tail" });
      $("job-copy-details").click();
      await flush();
      expect($("job-copy-status").textContent).toBe("Could not copy. Select the text and copy it instead.");
    });
  });

  it("shows start_job refusal", async () => {
    const api = fakeApi({ startJob: vi.fn(async () => Promise.reject("A job is already running.")) });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    $("start").click();
    await flush();
    await flush();
    expect($("form-error").textContent).toBe("A job is already running.");
    expect($("cancel").hidden).toBe(true);
  });

  it("changes folder and updates yt-dlp", async () => {
    const api = fakeApi({ checkYtdlpUpdate: vi.fn(async () => newer) });
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    $("change-folder").click();
    await flush();
    expect($("folder").textContent).toBe("/tmp/out");
    expect($("update").hidden).toBe(false);
    expect($("update").textContent).toBe("Update yt-dlp to 2026.12.01");
    expect($("versions").textContent).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    // After the update Rust answers from its refreshed cache: the button goes away.
    vi.mocked(api.toolVersions).mockImplementation(async () => ({ ytDlp: "2026.12.01", ffmpeg: "7.1" }));
    vi.mocked(api.checkYtdlpUpdate).mockImplementation(async () => ({ ...newer, current: "2026.12.01", updateAvailable: false }));
    $("update").click();
    await flush();
    await flush();
    await flush();
    expect($("update-status").textContent).toBe("yt-dlp is now 2026.12.01.");
    expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(2);
    expect($("update").hidden).toBe(true);
    expect($("versions").textContent).toBe("yt-dlp 2026.12.01 · up to date · ffmpeg 7.1");
  });

  it("goes back to the bundled yt-dlp from an update", async () => {
    const api = fakeApi({
      toolVersions: vi.fn(async () => ({ ytDlp: "2026.12.01", ytDlpUpdated: true, ffmpeg: "7.1" })),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    expect($("use-bundled").hidden).toBe(false);
    vi.mocked(api.toolVersions).mockImplementation(async () => ({ ytDlp: "2026.11.01", ytDlpUpdated: false, ffmpeg: "7.1" }));
    $("use-bundled").click();
    await flush();
    await flush();
    await flush();
    expect(api.useBundledYtdlp).toHaveBeenCalledTimes(1);
    expect($("update-status").textContent).toBe("yt-dlp is now the bundled 2026.11.01.");
    expect($("use-bundled").hidden).toBe(true);
    expect($("versions").textContent).toContain("yt-dlp 2026.11.01");
  });

  it("does not offer the bundled yt-dlp when it already runs", async () => {
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    expect($("use-bundled").hidden).toBe(true);
  });

  it("says nothing extra when the update check fails", async () => {
    const offline: UpdateCheck = { current: "2026.11.01", latest: null, updateAvailable: false, checkedAt: 1, error: "cannot reach GitHub (offline?)" };
    const api = fakeApi({ checkYtdlpUpdate: vi.fn(async () => offline) });
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    expect($("versions").textContent).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    expect($("update").hidden).toBe(true);
    expect(document.body.textContent).not.toContain("GitHub");
    // The command itself failing is not shown either.
    document.body.innerHTML = body;
    const api2 = fakeApi({ checkYtdlpUpdate: vi.fn(async () => Promise.reject("The bundled tools are still being prepared.")) });
    await mountApp(document, api2, { debounceMs: 0 });
    await flush();
    expect($("versions").textContent).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    expect($("update").hidden).toBe(true);
  });

  it("hides the button when the copy cannot be updated", async () => {
    const stuck: UpdateCheck = { ...newer, updateAvailable: false, error: "yt-dlp cannot be updated: the app data folder is not writable." };
    const api = fakeApi({ checkYtdlpUpdate: vi.fn(async () => stuck) });
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    expect($("update").hidden).toBe(true);
    expect($("versions").textContent).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
  });

  describe("status while busy", () => {
    beforeEach(() => {
      vi.useFakeTimers();
      vi.setSystemTime(new Date(2026, 11, 19, 14, 0, 0));
    });
    afterEach(() => {
      vi.useRealTimers();
    });
    const tick = (ms: number) => vi.advanceTimersByTimeAsync(ms);

    it("checks for an update every 6 hours, sooner after a failure", async () => {
      const failed: UpdateCheck = { current: "2026.11.01", latest: null, updateAvailable: false, checkedAt: 1, error: "offline" };
      const api = fakeApi({ checkYtdlpUpdate: vi.fn(async () => failed) });
      const app = await mountApp(document, api, { debounceMs: 0 });
      await tick(0);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(1);
      vi.mocked(api.checkYtdlpUpdate).mockImplementation(async () => newer);
      await tick(UPDATE_RETRY_MS);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(2);
      expect($("update").hidden).toBe(false);
      await tick(UPDATE_CHECK_EVERY_MS - 1000);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(2);
      await tick(1000);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(3);
      app.stopUpdateChecks();
    });

    it("never checks while a job runs; checks right after it", async () => {
      let progress: (e: ProgressEvent) => void = () => {};
      const api = fakeApi({
        onProgress: vi.fn(async (cb: (e: ProgressEvent) => void) => {
          progress = cb;
          return () => {};
        }),
      });
      const app = await mountApp(document, api, { debounceMs: 0 });
      await tick(0);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(1);
      $<HTMLInputElement>("url").value = "https://youtu.be/dQw4w9WgXcQ";
      $<HTMLFormElement>("url-form").dispatchEvent(new Event("submit", { cancelable: true }));
      await tick(0);
      await tick(0);
      $("start").click();
      await tick(0);
      await tick(UPDATE_CHECK_EVERY_MS + 1000);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(1);
      progress({ jobId: 1, stage: "done", percent: 100, message: "Done", outputs: [] });
      await tick(0);
      expect(api.checkYtdlpUpdate).toHaveBeenCalledTimes(2);
      app.stopUpdateChecks();
    });

    it("counts elapsed time while loading video info, then says it is waiting", async () => {
      let activity: (e: ActivityEvent) => void = () => {};
      let resolve: (v: VideoInfo) => void = () => {};
      const api = fakeApi({
        onActivity: vi.fn(async (cb: (e: ActivityEvent) => void) => {
          activity = cb;
          return () => {};
        }),
        videoInfo: vi.fn(() => new Promise<VideoInfo>((r) => (resolve = r))),
      });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://youtu.be/dQw4w9WgXcQ", "paste");
      await tick(0);
      expect($("video-status").textContent).toBe("Getting video info from YouTube…");
      expect($("video-status").getAttribute("aria-live")).toBe("polite");
      expect($("video-meta").textContent).toBe("Elapsed 0:00");
      await tick(5000);
      expect($("video-meta").textContent).toBe("Elapsed 0:05");
      activity({ jobId: null, at: Date.now(), level: "info", source: "yt-dlp", text: "[youtube] dQw4w9WgXcQ: Downloading webpage" });
      activity({ jobId: null, at: Date.now(), level: "debug", source: "yt-dlp", text: "[debug] noise" });
      expect($("video-last").textContent).toBe("yt-dlp: [youtube] dQw4w9WgXcQ: Downloading webpage");
      await tick(25000);
      expect($("video-meta").textContent).toBe("Elapsed 0:30 · Still waiting for yt-dlp — no output for 25 s");
      expect($("video-meta").classList.contains("stalled")).toBe(true);
      resolve({ id: "dQw4w9WgXcQ", title: "T", durationSecs: 10, thumbnail: null });
      await tick(0);
      expect($("video-meta").hidden).toBe(true);
      expect($("video-last").hidden).toBe(true);
      expect($("video-status").textContent).toBe("");
    });

    it("shows the download line for a job and job-only activity", async () => {
      let progress: (e: ProgressEvent) => void = () => {};
      let activity: (e: ActivityEvent) => void = () => {};
      const api = fakeApi({
        onProgress: vi.fn(async (cb: (e: ProgressEvent) => void) => {
          progress = cb;
          return () => {};
        }),
        onActivity: vi.fn(async (cb: (e: ActivityEvent) => void) => {
          activity = cb;
          return () => {};
        }),
      });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://youtu.be/dQw4w9WgXcQ", "paste");
      await tick(0);
      await tick(0);
      $("start").click();
      await tick(0);
      progress({
        jobId: 1,
        stage: "download",
        percent: 37.5,
        message: "Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s, about 25 s left",
        outputs: [],
        downloadedBytes: 45_000_000,
        totalBytes: 120_000_000,
        speedBps: 3_100_000,
        etaSecs: 25,
      });
      expect($("stage").textContent).toBe("Downloading video (1 of 2)");
      expect($("job-download").textContent).toBe("45 MB of 120 MB · 3.1 MB/s · about 25 s left");
      activity({ jobId: null, at: Date.now(), level: "info", source: "app", text: "startup check" });
      activity({ jobId: 1, at: Date.now(), level: "info", source: "yt-dlp", text: "[download] 37.5%" });
      expect($("job-last").textContent).toBe("yt-dlp: [download] 37.5%");
      await tick(21000);
      expect($("job-meta").textContent).toBe("Elapsed 0:21 · Still waiting for yt-dlp — no output for 21 s");
      progress({ jobId: 1, stage: "process", percent: 50, clip: 1, clipCount: 2, message: "Cutting clip 1 of 2", outputs: [] });
      expect($("stage").textContent).toBe("Cutting clip 1 of 2");
      expect($("job-download").hidden).toBe(true);
      expect($("job-meta").textContent).toBe("Elapsed 0:21");
      await tick(20000);
      expect($("job-meta").textContent).toContain("Still waiting for ffmpeg");
      progress({ jobId: 1, stage: "done", percent: 100, message: "Done", outputs: [] });
      expect($("job-meta").hidden).toBe(true);
    });
  });

  describe("activity log", () => {
    const line = (o: Partial<ActivityEvent> = {}): ActivityEvent => ({
      jobId: null,
      at: Date.UTC(2026, 11, 19, 13, 0, 0),
      level: "info",
      source: "yt-dlp",
      text: "hello",
      ...o,
    });

    async function mountWithActivity() {
      let activity: (e: ActivityEvent) => void = () => {};
      const api = fakeApi({
        onActivity: vi.fn(async (cb: (e: ActivityEvent) => void) => {
          activity = cb;
          return () => {};
        }),
      });
      await mountApp(document, api, { debounceMs: 0 });
      return { api, send: (e: ActivityEvent) => activity(e) };
    }

    beforeEach(() => localStorage.clear());

    it("is collapsed by default and remembers open/closed", async () => {
      await mountWithActivity();
      const d = $<HTMLDetailsElement>("activity");
      expect(d.open).toBe(false);
      expect(d.querySelector("summary")!.textContent).toBe("Activity");
      d.open = true;
      d.dispatchEvent(new Event("toggle"));
      expect(localStorage.getItem("clipcutter.activityOpen")).toBe("1");
      document.body.innerHTML = body;
      await mountWithActivity();
      expect($<HTMLDetailsElement>("activity").open).toBe(true);
    });

    it("shows lines as text, hides debug lines unless asked", async () => {
      const { send } = await mountWithActivity();
      expect($("activity-empty").hidden).toBe(false);
      send(line({ text: '<img src=x onerror="alert(1)">' }));
      send(line({ level: "debug", text: "[debug] Command-line config" }));
      send(line({ level: "error", source: "ffmpeg", text: "boom" }));
      const list = $("activity-lines");
      expect(list.children.length).toBe(2);
      expect(list.querySelector("img")).toBeNull();
      expect(list.children[0].querySelector(".text")!.textContent).toBe('<img src=x onerror="alert(1)">');
      expect(list.children[0].querySelector(".source")!.textContent).toBe("yt-dlp");
      expect(list.children[0].querySelector("time")!.textContent).toMatch(/^\d\d:\d\d:\d\d$/);
      expect(list.children[1].textContent).toContain("error: boom");
      expect($("activity-empty").hidden).toBe(true);
      const debug = $<HTMLInputElement>("show-debug");
      debug.checked = true;
      debug.dispatchEvent(new Event("change"));
      expect(list.children.length).toBe(3);
      expect(list.children[1].textContent).toContain("[debug] Command-line config");
    });

    it("keeps at most 1000 lines", async () => {
      const { send } = await mountWithActivity();
      for (let i = 0; i < 1005; i++) send(line({ text: `line ${i}` }));
      const list = $("activity-lines");
      expect(list.children.length).toBe(1000);
      expect(list.firstElementChild!.querySelector(".text")!.textContent).toBe("line 5");
      expect(list.lastElementChild!.querySelector(".text")!.textContent).toBe("line 1004");
    });
  });

  describe("diagnostics and log folder", () => {
    it("copies diagnostics from the footer", async () => {
      const writeText = vi.fn(async () => {});
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      $("footer-copy-diagnostics").click();
      await flush();
      await flush();
      expect(api.diagnostics).toHaveBeenCalled();
      expect(writeText).toHaveBeenCalledWith("ClipCutter 0.1.0\nmacOS 15.2 arm64");
      expect($("footer-help-status").textContent).toBe("Diagnostics copied. Paste them into your bug report.");
      expect($("footer-diagnostics-text").hidden).toBe(true);
    });

    it("shows the report in a read-only box when the clipboard is refused", async () => {
      const writeText = vi.fn(async () => Promise.reject(new Error("denied")));
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      $("footer-copy-diagnostics").click();
      await flush();
      await flush();
      const area = $<HTMLTextAreaElement>("footer-diagnostics-text");
      expect(area.hidden).toBe(false);
      expect(area.readOnly).toBe(true);
      expect(area.value).toBe("ClipCutter 0.1.0\nmacOS 15.2 arm64");
      expect($("footer-help-status").textContent).toContain("Could not copy automatically");
    });

    it("also falls back when there is no clipboard at all", async () => {
      Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
      await mountApp(document, fakeApi(), { debounceMs: 0 });
      $("footer-copy-diagnostics").click();
      await flush();
      await flush();
      expect($<HTMLTextAreaElement>("footer-diagnostics-text").hidden).toBe(false);
    });

    it("says when diagnostics or the log folder fail", async () => {
      const api = fakeApi({
        diagnostics: vi.fn(async () => Promise.reject("no log dir")),
        openLogFolder: vi.fn(async () => Promise.reject("Finder refused")),
      });
      await mountApp(document, api, { debounceMs: 0 });
      $("footer-copy-diagnostics").click();
      await flush();
      expect($("footer-help-status").textContent).toBe("Could not collect diagnostics: no log dir");
      $("footer-open-log").click();
      await flush();
      await flush();
      expect(api.openLogFolder).toHaveBeenCalled();
      expect($("footer-help-status").textContent).toBe("Could not open the log folder: Finder refused");
    });
  });

  it("shows a video load error with the lines heard and the help buttons", async () => {
    let activity: (e: ActivityEvent) => void = () => {};
    const api = fakeApi({
      onActivity: vi.fn(async (cb: (e: ActivityEvent) => void) => {
        activity = cb;
        return () => {};
      }),
      videoInfo: vi.fn(async () => {
        activity({ jobId: null, at: Date.now(), level: "error", source: "yt-dlp", text: "ERROR: timed out" });
        return Promise.reject("Getting video info timed out after 180 s.");
      }),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await loadVideo();
    expect($("video-status").textContent).toBe("Getting video info timed out after 180 s.");
    expect($("video-error").hidden).toBe(false);
    expect($("video-details").hidden).toBe(false);
    expect($("video-details-text").textContent).toContain("yt-dlp error: ERROR: timed out");
    expect($("video-copy-diagnostics")).not.toBeNull();
    $("video-open-log").click();
    await flush();
    expect(api.openLogFolder).toHaveBeenCalled();
    // Try again repeats the lookup and clears it
    expect($("video-retry").textContent).toBe("Try again");
    vi.mocked(api.videoInfo).mockImplementation(async () => ({ id: "dQw4w9WgXcQ", title: "T", durationSecs: 10, thumbnail: null }));
    $("video-retry").click();
    await flush();
    await flush();
    expect(api.videoInfo).toHaveBeenCalledTimes(2);
    expect($("video-error").hidden).toBe(true);
    expect($("video-card").hidden).toBe(false);
  });

  it("shows a failed yt-dlp update with details", async () => {
    let activity: (e: ActivityEvent) => void = () => {};
    let reject: (e: unknown) => void = () => {};
    const api = fakeApi({
      onActivity: vi.fn(async (cb: (e: ActivityEvent) => void) => {
        activity = cb;
        return () => {};
      }),
      updateYtdlp: vi.fn(() => new Promise<string>((_r, j) => (reject = j))),
      checkYtdlpUpdate: vi.fn(async () => newer),
    });
    await mountApp(document, api, { debounceMs: 0 });
    await flush();
    $("update").click();
    await flush();
    expect($("update-status").textContent).toBe("Updating yt-dlp…");
    expect($("update-meta").hidden).toBe(false);
    expect($("update-meta").textContent).toMatch(/^Elapsed 0:0\d$/);
    activity({ jobId: null, at: Date.now(), level: "info", source: "yt-dlp", text: "Updating to stable@2026.12.01" });
    activity({ jobId: null, at: Date.now(), level: "error", source: "yt-dlp", text: "ERROR: Unable to write to ~/Library/..." });
    expect($("update-last").textContent).toBe("yt-dlp: ERROR: Unable to write to ~/Library/...");
    reject("yt-dlp update failed: exit status 1");
    await flush();
    await flush();
    expect($("update-status").textContent).toBe("Update failed: yt-dlp update failed: exit status 1");
    expect($("update-meta").hidden).toBe(true);
    expect($("update-error").hidden).toBe(false);
    expect($("update-details-text").textContent).toContain("Unable to write");
    expect($("update-details").querySelector("summary")!.textContent).toBe("Details");
    // help buttons live in the footer right next to it
    expect($("footer-copy-diagnostics")).not.toBeNull();
    expect($("footer-open-log")).not.toBeNull();
    expect($<HTMLButtonElement>("update").disabled).toBe(false);
    // Still offered after a failed update, so the user can try again.
    expect($("update").hidden).toBe(false);
  });

  describe("loading the video by itself", () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());
    const tick = (ms = 0) => vi.advanceTimersByTimeAsync(ms);
    const ID = "dQw4w9WgXcQ";
    const info = (id: string, title = id): VideoInfo => ({ id, title, durationSecs: 100, thumbnail: null });

    /** videoInfo calls that the test resolves or rejects by hand. */
    function manualLookups() {
      const calls: { url: string; resolve: (v: VideoInfo) => void; reject: (e: unknown) => void }[] = [];
      let running = 0;
      let maxRunning = 0;
      const videoInfo = vi.fn(
        (url: string) =>
          new Promise<VideoInfo>((resolve, reject) => {
            running++;
            maxRunning = Math.max(maxRunning, running);
            const done = <T,>(f: (x: T) => void) => (x: T) => {
              running--;
              f(x);
            };
            calls.push({ url, resolve: done(resolve), reject: done(reject) });
          }),
      );
      return { calls, videoInfo, maxRunning: () => maxRunning };
    }

    it("has no Load button and keeps the field's label", async () => {
      await mountApp(document, fakeApi(), { debounceMs: 0 });
      expect(document.getElementById("load")).toBeNull();
      expect(document.querySelector('label[for="url"]')!.textContent).toBe("YouTube link");
      expect($("video-status").getAttribute("aria-live")).toBe("polite");
      expect($("start").textContent).toBe("Download & cut");
    });

    it("starts right away on paste and shows that it is busy", async () => {
      const m = manualLookups();
      const api = fakeApi({ videoInfo: m.videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      expect(api.videoInfo).toHaveBeenCalledWith(`https://youtu.be/${ID}`);
      expect($("video-status").textContent).toBe("Getting video info from YouTube…");
      expect($("video-meta").hidden).toBe(false);
      expect($("start-hint").textContent).toBe("Loading the video info… You can press Download & cut now.");
      expect($<HTMLButtonElement>("start").disabled).toBe(false);
      m.calls[0].resolve(info(ID, "Song"));
      await tick();
      expect($("video-title").textContent).toBe("Song");
      expect($("video-meta").hidden).toBe(true);
      expect($("start-hint").textContent).toBe("");
      expect($<HTMLButtonElement>("start").disabled).toBe(false);
      // never downloads by itself
      await tick(5000);
      expect(api.startJob).not.toHaveBeenCalled();
      $("start").click();
      await tick();
      expect(api.startJob).toHaveBeenCalledTimes(1);
    });

    it("queues Download & cut pressed while loading and starts it once the info is in", async () => {
      const m = manualLookups();
      const api = fakeApi({ videoInfo: m.videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      $("start").click();
      await tick();
      expect(api.startJob).not.toHaveBeenCalled();
      expect($("start").textContent).toBe("Queued…");
      expect($<HTMLButtonElement>("start").disabled).toBe(true);
      expect($("cancel").hidden).toBe(false);
      expect($("start-hint").textContent).toBe("Starts as soon as the video info loads.");
      // settings changed while queued are the ones used
      $<HTMLInputElement>("fade-in").click();
      m.calls[0].resolve(info(ID, "Song"));
      await tick();
      await tick();
      expect(api.startJob).toHaveBeenCalledTimes(1);
      expect(api.startJob).toHaveBeenCalledWith(expect.objectContaining({ url: `https://youtu.be/${ID}`, fadeIn: true }));
      expect($("start").textContent).toBe("Download & cut");
    });

    it("waits for the ranges check, and does not start with bad ranges", async () => {
      const m = manualLookups();
      const api = fakeApi({
        videoInfo: m.videoInfo,
        checkRanges: vi.fn(async () => ({ ok: false, ranges: [], error: "line 1: past the end" })),
      });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      const ta = $<HTMLTextAreaElement>("ranges");
      ta.value = "9:00 - 9:30";
      ta.dispatchEvent(new Event("input"));
      $("start").click();
      m.calls[0].resolve(info(ID));
      await tick(10);
      await tick();
      expect(api.checkRanges).toHaveBeenCalledWith("9:00 - 9:30", 100);
      expect(api.startJob).not.toHaveBeenCalled();
      expect($("form-error").textContent).toBe("Nothing was downloaded: fix the time ranges, then press Download & cut.");
      expect($("start").textContent).toBe("Download & cut");
      expect($("cancel").hidden).toBe(true);
    });

    it("drops the queued job when the lookup fails, the link changes, or Cancel is pressed", async () => {
      const m = manualLookups();
      const api = fakeApi({ videoInfo: m.videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      // fails
      typeUrl(`https://youtu.be/${ID}`, "paste");
      $("start").click();
      m.calls[0].reject("Video unavailable");
      await tick();
      expect($("form-error").textContent).toBe("The video info didn't load, so nothing was downloaded.");
      expect($("start").textContent).toBe("Download & cut");
      // link changes
      const OTHER = "aaaaaaaaaaa";
      typeUrl(`https://youtu.be/${OTHER}`, "paste");
      $("start").click();
      expect($("start").textContent).toBe("Queued…");
      typeUrl(`https://youtu.be/${ID}`, "paste");
      expect($("start").textContent).toBe("Download & cut");
      m.calls[1].resolve(info(OTHER));
      await tick();
      // Cancel
      $("start").click();
      expect($("start").textContent).toBe("Queued…");
      $("cancel").click();
      await tick();
      expect($("start").textContent).toBe("Download & cut");
      expect($("cancel").hidden).toBe(true);
      expect(api.cancelJob).not.toHaveBeenCalled();
      m.calls[2].resolve(info(ID));
      await tick();
      expect(api.startJob).not.toHaveBeenCalled();
      expect($("video-card").hidden).toBe(false);
    });

    it("shows the loading messages below Download & cut", async () => {
      await mountApp(document, fakeApi(), { debounceMs: 0 });
      const start = $("start");
      for (const id of ["video-status", "video-meta", "video-last", "video-error"]) {
        expect(start.compareDocumentPosition($(id)) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
      }
      expect($<HTMLInputElement>("dissolve").value).toBe("1");
    });

    it("starts 600 ms after typing stops", async () => {
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://youtu.be/dQw4w9W");
      await tick(300);
      typeUrl(`https://youtu.be/${ID}`);
      await tick(599);
      expect(api.videoInfo).not.toHaveBeenCalled();
      expect($("url-hint").textContent).toBe("");
      await tick(1);
      expect(api.videoInfo).toHaveBeenCalledTimes(1);
      await tick();
      expect($("video-card").hidden).toBe(false);
    });

    it("Enter starts right away", async () => {
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://www.youtube.com/watch?v=${ID}`);
      pressEnter();
      expect(api.videoInfo).toHaveBeenCalledTimes(1);
      await tick(1000);
      expect(api.videoInfo).toHaveBeenCalledTimes(1);
    });

    it("does not look up the same video twice in a row, in any link form", async () => {
      const api = fakeApi({ videoInfo: vi.fn(async () => info(ID)) });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      await tick();
      for (const u of [`https://www.youtube.com/watch?v=${ID}&t=42s`, `https://www.youtube.com/shorts/${ID}`, `https://youtu.be/${ID}`]) {
        typeUrl(u, "paste");
        await tick(1000);
        pressEnter();
        await tick();
        expect($("video-card").hidden).toBe(false);
      }
      expect(api.videoInfo).toHaveBeenCalledTimes(1);
    });

    it("ignores a stale result and loads the new link after it, one lookup at a time", async () => {
      const m = manualLookups();
      const api = fakeApi({ videoInfo: m.videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://youtu.be/aaaaaaaaaaa", "paste");
      typeUrl("https://youtu.be/bbbbbbbbbbb", "paste");
      expect(api.videoInfo).toHaveBeenCalledTimes(1);
      expect($("video-status").textContent).toBe("Finishing the previous lookup, then loading this link…");
      expect($("start-hint").textContent).toBe("Loading the video info… You can press Download & cut now.");
      m.calls[0].resolve(info("aaaaaaaaaaa", "Old"));
      await tick();
      expect($("video-title").textContent).not.toBe("Old");
      expect(api.videoInfo).toHaveBeenCalledTimes(2);
      expect(m.calls[1].url).toBe("https://youtu.be/bbbbbbbbbbb");
      expect($("video-card").hidden).toBe(true);
      expect($("video-status").textContent).toBe("Getting video info from YouTube…");
      m.calls[1].resolve(info("bbbbbbbbbbb", "New"));
      await tick();
      expect($("video-title").textContent).toBe("New");
      expect($("video-card").hidden).toBe(false);
      expect(m.maxRunning()).toBe(1);
    });

    it("ignores a stale error too", async () => {
      const m = manualLookups();
      const api = fakeApi({ videoInfo: m.videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://youtu.be/aaaaaaaaaaa", "paste");
      typeUrl("https://youtu.be/bbbbbbbbbbb", "paste");
      m.calls[0].reject("video unavailable");
      await tick();
      expect($("video-status").textContent).toBe("Getting video info from YouTube…");
      expect($("video-error").hidden).toBe(true);
      m.calls[1].resolve(info("bbbbbbbbbbb", "New"));
      await tick();
      expect($("video-title").textContent).toBe("New");
    });

    it("clearing the field clears the video card", async () => {
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      await tick();
      expect($("video-card").hidden).toBe(false);
      typeUrl("");
      expect($("video-card").hidden).toBe(true);
      expect($<HTMLButtonElement>("start").disabled).toBe(true);
      expect($("start-hint").textContent).toBe("Paste a YouTube video link above.");
      await tick(1000);
      expect($("url-hint").textContent).toBe("");
    });

    it("a changed link disables Download at once, before its lookup", async () => {
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      await tick();
      expect($<HTMLButtonElement>("start").disabled).toBe(false);
      typeUrl("https://youtu.be/bbbbbbbbbbb");
      expect($<HTMLButtonElement>("start").disabled).toBe(true);
      $("start").click();
      await tick();
      expect(api.startJob).not.toHaveBeenCalled();
    });

    it("hints at an invalid link only after typing stops or on paste, without a lookup", async () => {
      const api = fakeApi();
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://vimeo.com/123456");
      await tick(300);
      expect($("url-hint").textContent).toBe("");
      await tick(300);
      expect($("url-hint").textContent).toBe("That doesn't look like a YouTube video link.");
      typeUrl("https://vimeo.com/1234567");
      expect($("url-hint").textContent).toBe("");
      document.body.innerHTML = body;
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl("https://www.youtube.com/playlist?list=PL1", "paste");
      expect($("url-hint").textContent).toBe("That doesn't look like a YouTube video link.");
      expect(api.videoInfo).not.toHaveBeenCalled();
    });

    it("Try again repeats a failed lookup; typing the same link does not", async () => {
      const videoInfo = vi.fn(async (): Promise<VideoInfo> => Promise.reject("Getting video info timed out after 180 s."));
      const api = fakeApi({ videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      await tick();
      expect($("video-status").textContent).toBe("Getting video info timed out after 180 s.");
      expect($("video-error").hidden).toBe(false);
      expect($("video-copy-diagnostics")).not.toBeNull();
      typeUrl(`https://youtu.be/${ID}?t=1`);
      await tick(1000);
      expect(videoInfo).toHaveBeenCalledTimes(1);
      expect($("video-status").textContent).toBe("Getting video info timed out after 180 s.");
      videoInfo.mockImplementation(async () => info(ID, "Back"));
      $("video-retry").click();
      await tick();
      expect(videoInfo).toHaveBeenCalledTimes(2);
      expect($("video-title").textContent).toBe("Back");
      expect($("video-error").hidden).toBe(true);
      expect($<HTMLButtonElement>("start").disabled).toBe(false);
    });

    it("Try again adds https:// to a link edited without it", async () => {
      const videoInfo = vi.fn(async (): Promise<VideoInfo> => Promise.reject("Getting video info timed out after 180 s."));
      const api = fakeApi({ videoInfo });
      await mountApp(document, api, { debounceMs: 0 });
      typeUrl(`https://youtu.be/${ID}`, "paste");
      await tick();
      // The same video without the scheme, and Try again before typing settles.
      typeUrl(`youtu.be/${ID}`);
      expect($("video-error").hidden).toBe(false);
      videoInfo.mockImplementation(async () => info(ID, "Back"));
      $("video-retry").click();
      await tick();
      expect(videoInfo).toHaveBeenLastCalledWith(`https://youtu.be/${ID}`);
      expect($<HTMLInputElement>("url").value).toBe(`https://youtu.be/${ID}`);
      expect($("video-title").textContent).toBe("Back");
      await tick(1000);
      expect(videoInfo).toHaveBeenCalledTimes(2);
    });

    it("waits for a yt-dlp update before looking up", async () => {
      let finish: (v: string) => void = () => {};
      const api = fakeApi({ updateYtdlp: vi.fn(() => new Promise<string>((r) => (finish = r))) });
      await mountApp(document, api, { debounceMs: 0 });
      $("update").click();
      await tick();
      typeUrl(`https://youtu.be/${ID}`, "paste");
      expect(api.videoInfo).not.toHaveBeenCalled();
      expect($("video-status").textContent).toBe("Waiting for the yt-dlp update to finish…");
      finish("2026.12.12");
      await tick();
      expect(api.videoInfo).toHaveBeenCalledTimes(1);
    });
  });
});
