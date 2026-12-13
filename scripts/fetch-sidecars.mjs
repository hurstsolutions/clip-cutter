#!/usr/bin/env node
// Download the pinned yt-dlp, ffmpeg, ffprobe and deno sidecars for one or more Rust
// target triples and install them as Tauri externalBin files:
//
//   app/src-tauri/binaries/<name>-<triple>[.exe]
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
//   --plain-dir <dir>      Also write plain-named copies (ffmpeg[.exe], ffprobe[.exe], yt-dlp[.exe], deno[.exe])
//                          for the first target, e.g. to put on PATH for tests.
//   --smoke                Run each installed binary with its version flag (only for runnable targets).
//   --update-lock          Accept the downloaded bytes and write their SHA-256 into the lock file.
//
// deno is the JavaScript runtime yt-dlp needs for YouTube (EJS challenge solver;
// the solver scripts themselves, yt-dlp-ejs, are bundled inside the standalone
// yt-dlp executables). deno ships as a zip; the member is extracted and its own
// SHA-256 checked too.
//
// Universal macOS (universal-apple-darwin) ffmpeg/ffprobe/deno are made with `lipo -create`
// (needs `lipo` from Xcode, or `llvm-lipo`; override with the LIPO env var).
//
// Behind an HTTPS proxy, run with NODE_USE_ENV_PROXY=1 so fetch() honours HTTPS_PROXY.

import { createHash } from 'node:crypto';
import { inflateRawSync } from 'node:zlib';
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
const ALLOWED_URL = /^https:\/\/github\.com\/[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+\/releases\/download\/[^?#\s]+$/;
const SHA256_RE = /^[0-9a-f]{64}$/;

function die(msg) {
  console.error(`fetch-sidecars: error: ${msg}`);
  process.exit(1);
}

function parseArgs(argv) {
  const opts = { targets: [], out: null, cache: null, plainDir: null, smoke: false, updateLock: false };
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
      case '--smoke': opts.smoke = true; break;
      case '--update-lock': opts.updateLock = true; break;
      case '-h': case '--help':
        console.log('usage: node scripts/fetch-sidecars.mjs [--target <triple>[,...]|all] [--out DIR] [--cache DIR] [--plain-dir DIR] [--smoke] [--update-lock]');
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

function validateLock(lock) {
  if (lock.schema !== 1) die('unsupported lock schema');
  for (const tool of TOOLS) {
    const t = lock.tools?.[tool];
    if (!t?.version || !t.license || !t.artifacts) die(`lock: tool ${tool} is incomplete`);
    for (const [key, a] of Object.entries(t.artifacts)) {
      if (!ALLOWED_URL.test(a.url)) die(`lock: ${tool}/${key}: URL must be a github.com release asset: ${a.url}`);
      if (!SHA256_RE.test(a.sha256 ?? '')) die(`lock: ${tool}/${key}: missing or malformed sha256`);
      if (a.archive !== undefined) {
        if (a.archive.type !== 'zip' || !/^[A-Za-z0-9_.-]+$/.test(a.archive.member ?? '')) die(`lock: ${tool}/${key}: bad archive spec`);
        if (!SHA256_RE.test(a.archive.sha256 ?? '')) die(`lock: ${tool}/${key}: archive member needs a sha256`);
      }
    }
  }
  for (const [triple, map] of Object.entries(lock.targets ?? {})) {
    for (const tool of TOOLS) {
      const keys = [].concat(map[tool] ?? []);
      if (keys.length === 0) die(`lock: target ${triple} has no ${tool}`);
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

// Minimal ZIP reader (no dependencies): returns the bytes of one top-level member.
// Supports stored and deflated entries, which is what release zips use.
function zipExtract(buf, member) {
  const EOCD = 0x06054b50, CEN = 0x02014b50, LOC = 0x04034b50;
  let eocd = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 22 - 0xffff); i--) {
    if (buf.readUInt32LE(i) === EOCD) { eocd = i; break; }
  }
  if (eocd < 0) throw new Error('not a zip file');
  const count = buf.readUInt16LE(eocd + 10);
  let p = buf.readUInt32LE(eocd + 16);
  for (let n = 0; n < count; n++) {
    if (buf.readUInt32LE(p) !== CEN) throw new Error('corrupt zip central directory');
    const method = buf.readUInt16LE(p + 10);
    const csize = buf.readUInt32LE(p + 20);
    const usize = buf.readUInt32LE(p + 24);
    const nameLen = buf.readUInt16LE(p + 28);
    const extraLen = buf.readUInt16LE(p + 30);
    const commentLen = buf.readUInt16LE(p + 32);
    const local = buf.readUInt32LE(p + 42);
    const name = buf.toString('utf8', p + 46, p + 46 + nameLen);
    p += 46 + nameLen + extraLen + commentLen;
    if (name !== member) continue;
    if (csize === 0xffffffff || usize === 0xffffffff) throw new Error('zip64 entries are not supported');
    if (buf.readUInt32LE(local) !== LOC) throw new Error('corrupt zip local header');
    const start = local + 30 + buf.readUInt16LE(local + 26) + buf.readUInt16LE(local + 28);
    const data = buf.subarray(start, start + csize);
    let out;
    if (method === 0) out = Buffer.from(data);
    else if (method === 8) out = inflateRawSync(data, { maxOutputLength: MAX_BYTES });
    else throw new Error(`unsupported zip compression method ${method}`);
    if (out.length !== usize) throw new Error(`zip member ${member}: size mismatch`);
    return out;
  }
  throw new Error(`zip member ${member} not found`);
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
      if (spec) file = await extractArtifact(tool, key, file, spec, opts, lock);
      fetched.set(id, file);
    }
    return fetched.get(id);
  };

  for (const [i, triple] of targets.entries()) {
    console.log(`${triple}:`);
    for (const tool of TOOLS) {
      const keys = [].concat(lock.targets[triple][tool]);
      const dest = path.join(opts.out, `${tool}-${triple}${exeSuffix(triple)}`);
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
    if (opts.smoke && !canRun(triple)) console.log(`  (smoke test skipped: ${triple} does not run on ${process.platform}-${process.arch})`);
  }

  if (opts.updateLock) {
    await fs.writeFile(LOCK_PATH, `${JSON.stringify(lock, null, 2)}\n`);
    console.log(`wrote ${path.relative(ROOT, LOCK_PATH)}`);
  }
}

main().catch((e) => die(e?.stack ?? String(e)));
