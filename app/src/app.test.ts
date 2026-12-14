// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Api } from "./api";
import { mountApp } from "./app";
import type { ProgressEvent } from "./logic";

import html from "../index.html?raw";
const body = html.slice(html.indexOf("<body>") + 6, html.indexOf("</body>"));

const flush = () => new Promise((r) => setTimeout(r, 0));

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
    onProgress: vi.fn(async () => () => {}),
    ...over,
  };
  return a as unknown as Api & typeof a;
}

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

async function loadVideo() {
  $<HTMLInputElement>("url").value = "https://youtu.be/dQw4w9WgXcQ";
  $<HTMLFormElement>("url-form").dispatchEvent(new Event("submit", { cancelable: true }));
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
    expect($("versions").textContent).toBe("yt-dlp 2026.11.01 · ffmpeg 7.1");
    expect($<HTMLButtonElement>("start").disabled).toBe(true);
    expect($<HTMLInputElement>("between").disabled).toBe(true);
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
      expect.objectContaining({ url: "https://youtu.be/dQw4w9WgXcQ", mode: "separate", fadeIn: true, between: false }),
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
      const d = $<HTMLDetailsElement>("error-details");
      expect(d.hidden).toBe(false);
      expect(d.open).toBe(false);
      expect(d.querySelector("summary")!.textContent).toBe("Technical details");
      expect($("error-details-text").textContent).toBe('<img src=x onerror="alert(1)">\nError opening output');
      expect(d.querySelector("img")).toBeNull();
      expect($("stage").textContent).toBe("Failed: ffmpeg failed.");
    });

    it("stays hidden without details and is cleared by the next job", async () => {
      await failWith({ details: null });
      expect($("error-details").hidden).toBe(true);
      document.body.innerHTML = body;
      await failWith({ details: "trace" });
      expect($("error-details").hidden).toBe(false);
      $("start").click();
      await flush();
      expect($("error-details").hidden).toBe(true);
      expect($("error-details-text").textContent).toBe("");
    });

    it("copies the details", async () => {
      const writeText = vi.fn(async () => {});
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      await failWith({ details: "stderr tail" });
      $("copy-details").click();
      await flush();
      expect(writeText).toHaveBeenCalledWith("stderr tail");
      expect($("copy-status").textContent).toBe("Copied.");
    });

    it("says so when copying fails", async () => {
      const writeText = vi.fn(async () => Promise.reject(new Error("denied")));
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      await failWith({ details: "stderr tail" });
      $("copy-details").click();
      await flush();
      expect($("copy-status").textContent).toBe("Could not copy. Select the text and copy it instead.");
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
    const api = fakeApi();
    await mountApp(document, api, { debounceMs: 0 });
    $("change-folder").click();
    await flush();
    expect($("folder").textContent).toBe("/tmp/out");
    $("update").click();
    await flush();
    await flush();
    expect($("update-status").textContent).toBe("yt-dlp is now 2026.12.01.");
  });
});
