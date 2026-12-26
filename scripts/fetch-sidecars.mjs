#!/usr/bin/env node
// Download the pinned yt-dlp, ffmpeg, ffprobe and deno sidecars for one or more Rust
// target triples and install them: ffmpeg, ffprobe and deno as Tauri externalBin files,
//
//   app/src-tauri/binaries/<name>-<triple>[.exe]
//
// (on Linux `clipcutter-<name>-<triple>`: the .deb installs externalBin files into /usr/bin,
// where a plain `ffmpeg` would clash with the distribution's package; see
// app/src-tauri/tauri.linux.conf.json)
//
// and yt-dlp, the unpacked ("onedir") PyInstaller build (a launcher plus `_internal/`),
// as a folder that tauri.conf.json bundles as a resource:
//
//   app/src-tauri/resources/yt-dlp-onedir/<launcher>, _internal/..., clipcutter-bundle.json
//
// The one-file builds unpack ~100 files into a new temp folder on every run, which macOS
// and Windows Defender scan each time (15-28 s per run on an Intel Mac); the onedir build
// is scanned once. The folder is the same for every target of one platform, so one run
// may only fetch targets that share it (e.g. the three macOS triples).
//
// Every download is pinned in scripts/sidecars.lock.json (exact release URL +
// SHA-256). A hash mismatch is a hard error. No dependencies: Node >= 22 only.
//
// Usage:
//   node scripts/fetch-sidecars.mjs                       # host triple (from rustc -vV)
//   node scripts/fetch-sidecars.mjs --target x86_64-pc-windows-msvc
//   node scripts/fetch-sidecars.mjs --target universal-apple-darwin,aarch64-apple-darwin,x86_64-apple-darwin
//   node scripts/fetch-sidecars.mjs --plain-dir <dir> --smoke   # also copy as ffmpeg/ffprobe/yt-dlp into <dir> and run them
//   node scripts/fetch-sidecars.mjs --update-lock --target all  # maintainers: re-hash after bumping URLs in the lock
//
// Options:
//   --target <t>[,<t>...]  Target triple(s); repeatable. "all" = every triple in the lock file.
//   --out <dir>            Output directory (default: app/src-tauri/binaries).
//   --cache <dir>          Download cache (default: target/sidecar-cache). Cached files are re-verified.
//   --plain-dir <dir>      Also write plain-named copies (ffmpeg[.exe], ffprobe[.exe], deno[.exe], and the
//                          yt-dlp folder as yt-dlp-onedir/) for the first target, e.g. to put on PATH for tests.
//   --smoke                Run each installed binary with its version flag (only for runnable targets).
//   --resources <dir>      Where the yt-dlp folder goes (default: app/src-tauri/resources).
//   --update-lock          Accept the downloaded bytes and write their SHA-256 into the lock file.
//
// deno is the JavaScript runtime yt-dlp needs for YouTube (EJS challenge solver;
// the solver scripts themselves, yt-dlp-ejs, are bundled inside the yt-dlp builds).
// deno ships as a zip; the member is extracted and its own SHA-256 checked too.
//
// Unzipping a whole folder (yt-dlp) is strict: only stored/deflated entries, no
// encryption, no zip64; names must be relative, use "/", and have no "..", "." or empty
// parts, drive letters or backslashes; no two names may differ only in case; every file
// is at most MAX_ENTRY_BYTES and all together at most MAX_TOTAL_BYTES; CRC-32 is
// checked. Symlinks are allowed only with a relative target without ".." (so they stay
// inside the folder), are created last, and nothing is written through one.
//
// Universal macOS (universal-apple-darwin) ffmpeg/ffprobe/deno are made with `lipo -create`
// (needs `lipo` from Xcode, or `llvm-lipo`; override with the LIPO env var).
//
// Behind an HTTPS proxy, run with NODE_USE_ENV_PROXY=1 so fetch() honours HTTPS_PROXY.

import { createHash } from 'node:crypto';
import { inflateRawSync, crc32 } from 'node:zlib';
import fs from 'node:fs/promises';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(SCRIPT_DIR, '..');
const LOCK_PATH = path.join(SCRIPT_DIR, 'sidecars.lock.json');
const TOOLS = ['yt-dlp', 'ffmpeg', 'ffprobe', 'deno'];
const VERSION_FLAG = { 'yt-dlp': '--version', ffmpeg: '-version', ffprobe: '-version', deno: '--version' };
const MAX_BYTES = 400 * 1024 * 1024;
// Unpacked folder limits (yt-dlp onedir: ~175 entries, ~140 MB, largest file ~41 MB).
const MAX_ENTRY_BYTES = 200 * 1024 * 1024;
const MAX_TOTAL_BYTES = 600 * 1024 * 1024;
const MAX_ENTRIES = 10000;
const YTDLP_DIR = 'yt-dlp-onedir';
const BUNDLE_MANIFEST = 'clipcutter-bundle.json';
const ALLOWED_URL = /^https:\/\/github\.com\/[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+\/releases\/download\/[^?#\s]+$/;
const SHA256_RE = /^[0-9a-f]{64}$/;

function die(msg) {
  console.error(`fetch-sidecars: error: ${msg}`);
  process.exit(1);
}

function parseArgs(argv) {
  const opts = { targets: [], out: null, cache: null, plainDir: null, resources: null, smoke: false, updateLock: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined || v.startsWith('--')) die(`${a} needs a value`);
      return v;
    };
    switch (a) {
      case '--target': opts.targets.push(...next().split(',').map((s) => s.trim()).filter(Boolean)); break;
      case '--out': opts.out = path.resolve(next()); break;
      case '--cache': opts.cache = path.resolve(next()); break;
      case '--plain-dir': opts.plainDir = path.resolve(next()); break;
      case '--resources': opts.resources = path.resolve(next()); break;
      case '--smoke': opts.smoke = true; break;
      case '--update-lock': opts.updateLock = true; break;
      case '-h': case '--help':
        console.log('usage: node scripts/fetch-sidecars.mjs [--target <triple>[,...]|all] [--out DIR] [--resources DIR] [--cache DIR] [--plain-dir DIR] [--smoke] [--update-lock]');
        process.exit(0);
        break;
      default: die(`unknown argument: ${a}`);
    }
  }
  return opts;
}

function hostTriple() {
  try {
    const out = execFileSync('rustc', ['-vV'], { encoding: 'utf8' });
    const m = out.match(/^host:\s*(\S+)$/m);
    if (m) return m[1];
  } catch { /* fall through */ }
  die('no --target given and `rustc -vV` did not report a host triple');
}

function exeSuffix(triple) {
  return triple.includes('windows') ? '.exe' : '';
}

/** The externalBin base name for `tool` on `triple`: `clipcutter-ffmpeg` on Linux, else `ffmpeg`. */
export function binName(tool, triple) {
  return triple.includes('linux') ? `clipcutter-${tool}` : tool;
}

function validateLock(lock) {
  if (lock.schema !== 1) die('unsupported lock schema');
  for (const tool of TOOLS) {
    const t = lock.tools?.[tool];
    if (!t?.version || !t.license || !t.artifacts) die(`lock: tool ${tool} is incomplete`);
    for (const [key, a] of Object.entries(t.artifacts)) {
      if (!ALLOWED_URL.test(a.url)) die(`lock: ${tool}/${key}: URL must be a github.com release asset: ${a.url}`);
      if (!SHA256_RE.test(a.sha256 ?? '')) die(`lock: ${tool}/${key}: missing or malformed sha256`);
      const dir = a.archive?.type === 'dir';
      if (tool === 'yt-dlp' && !dir) die(`lock: yt-dlp/${key}: must be an onedir zip (archive type "dir")`);
      if (dir) {
        if (tool !== 'yt-dlp') die(`lock: ${tool}/${key}: only yt-dlp is installed as a folder`);
        if (!/^[A-Za-z0-9_.-]+$/.test(a.archive.launcher ?? '')) die(`lock: ${tool}/${key}: bad launcher name`);
      } else if (a.archive !== undefined) {
        if (a.archive.type !== 'zip' || !/^[A-Za-z0-9_.-]+$/.test(a.archive.member ?? '')) die(`lock: ${tool}/${key}: bad archive spec`);
        if (!SHA256_RE.test(a.archive.sha256 ?? '')) die(`lock: ${tool}/${key}: archive member needs a sha256`);
      }
    }
  }
  for (const [triple, map] of Object.entries(lock.targets ?? {})) {
    for (const tool of TOOLS) {
      const keys = [].concat(map[tool] ?? []);
      if (keys.length === 0) die(`lock: target ${triple} has no ${tool}`);
      if (tool === 'yt-dlp' && keys.length !== 1) die(`lock: target ${triple}: yt-dlp must be one artifact (a universal build)`);
      for (const k of keys) if (!lock.tools[tool].artifacts[k]) die(`lock: target ${triple}: unknown ${tool} artifact ${k}`);
    }
  }
}

async function sha256File(file) {
  const h = createHash('sha256');
  const fh = await fs.open(file, 'r');
  try {
    for await (const chunk of fh.createReadStream()) h.update(chunk);
  } finally {
    await fh.close().catch(() => {});
  }
  return h.digest('hex');
}

async function exists(p) {
  try { await fs.access(p); return true; } catch { return false; }
}

async function downloadOnce(url, dest) {
  const res = await fetch(url, { redirect: 'follow', signal: AbortSignal.timeout(15 * 60 * 1000) });
  if (!res.ok || !res.body) throw new Error(`HTTP ${res.status} for ${url}`);
  const len = Number(res.headers.get('content-length') ?? 0);
  if (!len || len > MAX_BYTES) throw new Error(`refusing download of ${len || 'unknown'} bytes from ${url}`);
  // Buffer the whole body (assets are < 100 MB). Streaming with backpressure can
  // trip an undici assertion when Node's env proxy agent is used.
  const buf = Buffer.from(await res.arrayBuffer());
  if (buf.length !== len) throw new Error(`short download (${buf.length} of ${len} bytes): ${url}`);
  await fs.writeFile(dest, buf, { mode: 0o644 });
}

async function download(url, dest) {
  for (let attempt = 1; ; attempt++) {
    try {
      await downloadOnce(url, dest);
      return;
    } catch (e) {
      await fs.rm(dest, { force: true });
      if (attempt >= 3) throw e;
      console.warn(`  retry ${attempt}/2 after: ${e.message}`);
      await new Promise((r) => setTimeout(r, 3000 * attempt));
    }
  }
}

// Returns the path of a verified file in the cache.
async function fetchArtifact(tool, key, artifact, opts, lock) {
  const cacheFile = path.join(opts.cache, `${artifact.sha256.slice(0, 16)}-${path.basename(new URL(artifact.url).pathname)}`);
  if (!opts.updateLock && (await exists(cacheFile))) {
    if ((await sha256File(cacheFile)) === artifact.sha256) {
      console.log(`  ${tool}/${key}: cached`);
      return cacheFile;
    }
    console.warn(`  ${tool}/${key}: cached file has wrong hash, downloading again`);
    await fs.rm(cacheFile, { force: true });
  }
  const part = `${cacheFile}.${process.pid}.part`;
  console.log(`  ${tool}/${key}: ${artifact.url}`);
  await download(artifact.url, part);
  const got = await sha256File(part);
  if (got !== artifact.sha256) {
    if (!opts.updateLock) {
      await fs.rm(part, { force: true });
      die(`SHA-256 mismatch for ${tool}/${key}\n  url:      ${artifact.url}\n  expected: ${artifact.sha256}\n  actual:   ${got}`);
    }
    console.log(`  ${tool}/${key}: lock updated ${artifact.sha256} -> ${got}`);
    lock.tools[tool].artifacts[key].sha256 = got;
    const fixed = path.join(opts.cache, `${got.slice(0, 16)}-${path.basename(new URL(artifact.url).pathname)}`);
    await fs.rename(part, fixed);
    return fixed;
  }
  await fs.rename(part, cacheFile);
  return cacheFile;
}

// Minimal ZIP reader (no dependencies). Supports stored and deflated entries, which is
// what release zips use. Returns the central directory entries; `read(e)` inflates one.
function zipEntries(buf) {
  const EOCD = 0x06054b50, CEN = 0x02014b50;
  let eocd = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 22 - 0xffff); i--) {
    if (buf.readUInt32LE(i) === EOCD) { eocd = i; break; }
  }
  if (eocd < 0) throw new Error('not a zip file');
  const count = buf.readUInt16LE(eocd + 10);
  if (count === 0xffff || buf.readUInt32LE(eocd + 16) === 0xffffffff) throw new Error('zip64 archives are not supported');
  let p = buf.readUInt32LE(eocd + 16);
  const entries = [];
  for (let n = 0; n < count; n++) {
    if (p + 46 > buf.length || buf.readUInt32LE(p) !== CEN) throw new Error('corrupt zip central directory');
    const nameLen = buf.readUInt16LE(p + 28);
    const extraLen = buf.readUInt16LE(p + 30);
    const commentLen = buf.readUInt16LE(p + 32);
    entries.push({
      system: buf.readUInt8(p + 5), // "version made by" high byte: 3 = unix, 0 = DOS/Windows
      flags: buf.readUInt16LE(p + 8),
      method: buf.readUInt16LE(p + 10),
      crc: buf.readUInt32LE(p + 16),
      csize: buf.readUInt32LE(p + 20),
      usize: buf.readUInt32LE(p + 24),
      external: buf.readUInt32LE(p + 38),
      local: buf.readUInt32LE(p + 42),
      name: buf.toString('utf8', p + 46, p + 46 + nameLen),
    });
    p += 46 + nameLen + extraLen + commentLen;
  }
  return entries;
}

function zipRead(buf, e, maxBytes = MAX_BYTES) {
  const LOC = 0x04034b50;
  if (e.flags & 1) throw new Error(`zip member ${e.name}: encrypted`);
  if (e.csize === 0xffffffff || e.usize === 0xffffffff || e.local === 0xffffffff) throw new Error('zip64 entries are not supported');
  if (e.usize > maxBytes) throw new Error(`zip member ${e.name}: ${e.usize} bytes is over the ${maxBytes}-byte limit`);
  if (e.local + 30 > buf.length || buf.readUInt32LE(e.local) !== LOC) throw new Error('corrupt zip local header');
  const start = e.local + 30 + buf.readUInt16LE(e.local + 26) + buf.readUInt16LE(e.local + 28);
  if (start + e.csize > buf.length) throw new Error(`zip member ${e.name}: data runs past the end of the file`);
  const data = buf.subarray(start, start + e.csize);
  let out;
  if (e.method === 0) out = Buffer.from(data);
  else if (e.method === 8) out = inflateRawSync(data, { maxOutputLength: Math.max(1, Math.min(maxBytes, e.usize)) });
  else throw new Error(`unsupported zip compression method ${e.method}`);
  if (out.length !== e.usize) throw new Error(`zip member ${e.name}: size mismatch`);
  if (crc32(out) >>> 0 !== e.crc) throw new Error(`zip member ${e.name}: CRC-32 mismatch`);
  return out;
}

// Returns the bytes of one top-level member.
function zipExtract(buf, member) {
  const e = zipEntries(buf).find((x) => x.name === member);
  if (!e) throw new Error(`zip member ${member} not found`);
  return zipRead(buf, e);
}

const S_IFMT = 0o170000, S_IFLNK = 0o120000, S_IFDIR = 0o040000;

// The parts of a zip entry name, or an error if the name could leave the folder.
// Exported for tests (scripts/fetch-sidecars.test.mjs).
export function safeParts(name) {
  const bad = (why) => { throw new Error(`unsafe zip entry name ${JSON.stringify(name)}: ${why}`); };
  if (!name || name.length > 1024) bad('empty or too long');
  if (/[\\\0:]/.test(name)) bad('backslash, NUL or colon');
  if (name.startsWith('/')) bad('absolute path');
  const parts = name.replace(/\/$/, '').split('/');
  for (const p of parts) {
    if (p === '' || p === '.' || p === '..') bad('empty, "." or ".." part');
    if (/[\x00-\x1f]/.test(p)) bad('control character');
  }
  return parts;
}

// A symlink target that stays inside the folder: relative and without "..".
export function safeLinkTarget(target) {
  if (!target || target.startsWith('/') || /[\\\0:]/.test(target)) return false;
  return target.split('/').every((p) => p !== '..') && target.split('/').some((p) => p !== '' && p !== '.');
}

// Plan an unpack: classify and check every entry without writing anything.
export function planUnpack(entries, { maxEntry = MAX_ENTRY_BYTES, maxTotal = MAX_TOTAL_BYTES, maxEntries = MAX_ENTRIES } = {}) {
  if (entries.length > maxEntries) throw new Error(`zip has ${entries.length} entries (limit ${maxEntries})`);
  const seen = new Set();
  const plan = [];
  let total = 0;
  for (const e of entries) {
    const parts = safeParts(e.name);
    const key = parts.join('/').toLowerCase();
    if (seen.has(key)) throw new Error(`zip has two entries named ${JSON.stringify(e.name)} (ignoring case)`);
    seen.add(key);
    const mode = e.system === 3 ? (e.external >>> 16) : 0;
    let kind = 'file';
    if (e.name.endsWith('/') || (mode & S_IFMT) === S_IFDIR) kind = 'dir';
    else if ((mode & S_IFMT) === S_IFLNK) kind = 'link';
    else if (mode !== 0 && (mode & S_IFMT) !== 0o100000) throw new Error(`zip entry ${e.name}: not a file, folder or symlink`);
    if (kind !== 'dir') {
      if (e.usize > maxEntry) throw new Error(`zip entry ${e.name}: ${e.usize} bytes is over the ${maxEntry}-byte limit`);
      total += e.usize;
      if (total > maxTotal) throw new Error(`zip unpacks to more than ${maxTotal} bytes`);
    }
    plan.push({ entry: e, parts, kind, exec: (mode & 0o111) !== 0 });
  }
  // Nothing may be written through a symlink: no entry below a link.
  const links = new Set(plan.filter((x) => x.kind === 'link').map((x) => x.parts.join('/').toLowerCase()));
  for (const x of plan) {
    for (let i = 1; i < x.parts.length; i++) {
      if (links.has(x.parts.slice(0, i).join('/').toLowerCase())) throw new Error(`zip entry ${x.entry.name} is below a symlink`);
    }
  }
  return plan;
}

// Unpack a whole zip into `dest` (must not exist) with the checks of planUnpack.
async function unpackZip(buf, dest, launcher) {
  const plan = planUnpack(zipEntries(buf));
  const top = plan.find((x) => x.parts.length === 1 && x.parts[0] === launcher && x.kind === 'file');
  if (!top) throw new Error(`zip has no launcher ${launcher} at its top`);
  if (!plan.some((x) => x.parts[0] === '_internal')) throw new Error('zip has no _internal folder');
  await fs.mkdir(dest, { recursive: false });
  for (const x of plan) {
    const target = path.join(dest, ...x.parts);
    if (x.kind === 'dir') { await fs.mkdir(target, { recursive: true }); continue; }
    if (x.kind === 'link') continue;
    await fs.mkdir(path.dirname(target), { recursive: true });
    const exec = x.exec || x === top;
    await fs.writeFile(target, zipRead(buf, x.entry, MAX_ENTRY_BYTES), { mode: exec ? 0o755 : 0o644, flag: 'wx' });
  }
  for (const x of plan.filter((y) => y.kind === 'link')) {
    const linkTarget = zipRead(buf, x.entry, 4096).toString('utf8');
    if (!safeLinkTarget(linkTarget)) throw new Error(`zip symlink ${x.entry.name} points outside the folder: ${linkTarget}`);
    const at = path.join(dest, ...x.parts);
    await fs.mkdir(path.dirname(at), { recursive: true });
    await fs.symlink(linkTarget, at);
  }
}

// For archive artifacts: extract the member next to the archive and verify its own SHA-256.
async function extractArtifact(tool, key, archivePath, spec, opts, lock) {
  const outFile = path.join(opts.cache, `${spec.sha256.slice(0, 16)}-${tool}-${key}-${spec.member}`);
  if (!opts.updateLock && (await exists(outFile)) && (await sha256File(outFile)) === spec.sha256) return outFile;
  const bytes = zipExtract(await fs.readFile(archivePath), spec.member);
  const got = createHash('sha256').update(bytes).digest('hex');
  if (got !== spec.sha256) {
    if (!opts.updateLock) die(`SHA-256 mismatch for ${tool}/${key} member ${spec.member}\n  expected: ${spec.sha256}\n  actual:   ${got}`);
    console.log(`  ${tool}/${key}: lock updated (member) ${spec.sha256} -> ${got}`);
    lock.tools[tool].artifacts[key].archive.sha256 = got;
    return extractArtifact(tool, key, archivePath, { ...spec, sha256: got }, { ...opts, updateLock: false }, lock);
  }
  const tmp = `${outFile}.${process.pid}.part`;
  await fs.writeFile(tmp, bytes, { mode: 0o755 });
  await fs.rename(tmp, outFile);
  return outFile;
}

function findLipo() {
  const candidates = [process.env.LIPO, 'lipo', 'llvm-lipo', ...[21, 20, 19, 18, 17].map((v) => `llvm-lipo-${v}`)].filter(Boolean);
  for (const c of candidates) {
    try {
      execFileSync(c, ['-version'], { stdio: 'ignore' });
      return c;
    } catch (e) {
      // Apple's lipo has no -version flag but exists; ENOENT means not installed.
      if (e.code !== 'ENOENT' && e.status !== undefined) return c;
    }
  }
  die('universal-apple-darwin needs `lipo` (Xcode command line tools) or `llvm-lipo` (set LIPO=...)');
}

async function install(src, dest) {
  const tmp = `${dest}.${process.pid}.tmp`;
  await fs.copyFile(src, tmp);
  await fs.chmod(tmp, 0o755);
  await fs.rename(tmp, dest);
}

// Unpack the yt-dlp onedir zip into <resources>/yt-dlp-onedir/ (replacing what was there)
// and write clipcutter-bundle.json, which tells the app the version without running it.
async function installYtdlpDir(lock, key, zipPath, opts) {
  const tool = lock.tools['yt-dlp'];
  const artifact = tool.artifacts[key];
  const dest = path.join(opts.resources, YTDLP_DIR);
  const tmp = `${dest}.${process.pid}.tmp`;
  await fs.mkdir(opts.resources, { recursive: true });
  for (const f of await fs.readdir(opts.resources)) {
    if (f.startsWith(`${YTDLP_DIR}.`) && f.endsWith('.tmp')) await fs.rm(path.join(opts.resources, f), { recursive: true, force: true });
  }
  try {
    await unpackZip(await fs.readFile(zipPath), tmp, artifact.archive.launcher);
    const manifest = {
      version: tool.version,
      asset: path.basename(new URL(artifact.url).pathname),
      sha256: artifact.sha256,
      launcher: artifact.archive.launcher,
    };
    await fs.writeFile(path.join(tmp, BUNDLE_MANIFEST), `${JSON.stringify(manifest, null, 2)}\n`);
    await fs.rm(dest, { recursive: true, force: true });
    await fs.rename(tmp, dest);
  } catch (e) {
    await fs.rm(tmp, { recursive: true, force: true });
    throw e;
  }
  return dest;
}

function canRun(triple) {
  const host = `${process.platform}-${process.arch}`;
  if (triple === 'universal-apple-darwin') return process.platform === 'darwin';
  const map = {
    'x86_64-unknown-linux-gnu': ['linux-x64'],
    'x86_64-pc-windows-msvc': ['win32-x64', 'win32-arm64'],
    'aarch64-apple-darwin': ['darwin-arm64'],
    'x86_64-apple-darwin': ['darwin-x64'], // not darwin-arm64: Rosetta may be missing
  };
  return (map[triple] ?? []).includes(host);
}

function smoke(file, tool) {
  const out = execFileSync(file, [VERSION_FLAG[tool]], { encoding: 'utf8', timeout: 120000 });
  console.log(`  smoke ${path.basename(file)}: ${out.split(/\r?\n/)[0]}`);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const lock = JSON.parse(await fs.readFile(LOCK_PATH, 'utf8'));
  validateLock(lock);

  if (process.env.HTTPS_PROXY && !process.env.NODE_USE_ENV_PROXY) {
    console.warn('fetch-sidecars: HTTPS_PROXY is set; run with NODE_USE_ENV_PROXY=1 so downloads use it');
  }

  let targets = opts.targets.length ? opts.targets : [hostTriple()];
  if (targets.includes('all')) targets = Object.keys(lock.targets);
  targets = [...new Set(targets)];
  for (const t of targets) {
    if (!lock.targets[t]) die(`unsupported target ${t}; supported: ${Object.keys(lock.targets).join(', ')}`);
  }

  opts.out ??= path.join(ROOT, 'app', 'src-tauri', 'binaries');
  opts.cache ??= path.join(ROOT, 'target', 'sidecar-cache');
  opts.resources ??= path.join(ROOT, 'app', 'src-tauri', 'resources');
  await fs.mkdir(opts.out, { recursive: true });
  await fs.mkdir(opts.cache, { recursive: true });
  // Leftovers of interrupted runs.
  for (const f of await fs.readdir(opts.cache)) {
    if (f.endsWith('.part') || f.endsWith('.tmp')) await fs.rm(path.join(opts.cache, f), { force: true });
  }

  const fetched = new Map(); // "tool/key" -> cache path
  const get = async (tool, key) => {
    const id = `${tool}/${key}`;
    if (!fetched.has(id)) {
      let file = await fetchArtifact(tool, key, lock.tools[tool].artifacts[key], opts, lock);
      const spec = lock.tools[tool].artifacts[key].archive;
      if (spec && spec.type === 'zip') file = await extractArtifact(tool, key, file, spec, opts, lock);
      fetched.set(id, file);
    }
    return fetched.get(id);
  };

  // yt-dlp: one folder for all targets of this run.
  const ytKeys = [...new Set(targets.map((t) => lock.targets[t]['yt-dlp']))];
  let ytdlpDir = null;
  if (ytKeys.length > 1 && !opts.updateLock) {
    die(`targets ${targets.join(', ')} need different yt-dlp builds (${ytKeys.join(', ')}); the yt-dlp folder is shared, so fetch them in separate runs`);
  }
  for (const key of ytKeys) {
    console.log(`yt-dlp (${key}):`);
    const zip = await get('yt-dlp', key);
    if (ytKeys.length > 1) continue; // --update-lock across platforms: hashes only
    ytdlpDir = await installYtdlpDir(lock, key, zip, opts);
    console.log(`  -> ${path.relative(ROOT, ytdlpDir)}/`);
    const launcher = path.join(ytdlpDir, lock.tools['yt-dlp'].artifacts[key].archive.launcher);
    const runnable = targets.find((t) => canRun(t));
    if (opts.smoke && runnable) smoke(launcher, 'yt-dlp');
    else if (opts.smoke) console.log(`  (smoke test skipped: yt-dlp ${key} does not run on ${process.platform}-${process.arch})`);
    if (opts.plainDir) {
      await fs.mkdir(opts.plainDir, { recursive: true });
      const plain = path.join(opts.plainDir, YTDLP_DIR);
      await fs.rm(plain, { recursive: true, force: true });
      await fs.cp(ytdlpDir, plain, { recursive: true, verbatimSymlinks: true });
    }
  }

  for (const [i, triple] of targets.entries()) {
    console.log(`${triple}:`);
    for (const tool of TOOLS.filter((t) => t !== 'yt-dlp')) {
      const keys = [].concat(lock.targets[triple][tool]);
      const dest = path.join(opts.out, `${binName(tool, triple)}-${triple}${exeSuffix(triple)}`);
      // The unprefixed name of earlier builds (Linux) would only confuse.
      if (binName(tool, triple) !== tool) await fs.rm(path.join(opts.out, `${tool}-${triple}`), { force: true });
      if (keys.length === 1) {
        await install(await get(tool, keys[0]), dest);
      } else {
        const inputs = [];
        for (const k of keys) inputs.push(await get(tool, k));
        const tmp = `${dest}.${process.pid}.tmp`;
        execFileSync(findLipo(), ['-create', '-output', tmp, ...inputs], { stdio: 'inherit' });
        await install(tmp, dest);
        await fs.rm(tmp, { force: true });
      }
      console.log(`  -> ${path.relative(ROOT, dest)}`);
      if (opts.smoke && canRun(triple)) smoke(dest, tool);
      if (opts.plainDir && i === 0) {
        await fs.mkdir(opts.plainDir, { recursive: true });
        await install(dest, path.join(opts.plainDir, `${tool}${exeSuffix(triple)}`));
      }
    }
    // An old yt-dlp externalBin from before the onedir switch would only confuse.
    await fs.rm(path.join(opts.out, `yt-dlp-${triple}${exeSuffix(triple)}`), { force: true });
    if (opts.smoke && !canRun(triple)) console.log(`  (smoke test skipped: ${triple} does not run on ${process.platform}-${process.arch})`);
  }

  if (opts.updateLock) {
    await fs.writeFile(LOCK_PATH, `${JSON.stringify(lock, null, 2)}\n`);
    console.log(`wrote ${path.relative(ROOT, LOCK_PATH)}`);
  }
}

// Run only as a script, not when imported by the tests.
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((e) => die(e?.stack ?? String(e)));
}
