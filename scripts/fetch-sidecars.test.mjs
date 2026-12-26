// Tests for the zip safety rules of fetch-sidecars.mjs: node --test scripts/fetch-sidecars.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { safeParts, safeLinkTarget, planUnpack, binName } from './fetch-sidecars.mjs';

const file = (name, size = 1, mode = 0o100644) => ({ name, usize: size, system: 3, external: (mode << 16) >>> 0 });

test('names that could leave the folder are refused', () => {
  for (const bad of ['/etc/passwd', '../x', 'a/../../x', 'a/./b', 'a//b', 'C:/x', 'a\\..\\x', '', '..', 'a/\u0001b']) {
    assert.throws(() => safeParts(bad), /unsafe/, bad);
  }
  assert.deepEqual(safeParts('_internal/a.so'), ['_internal', 'a.so']);
  assert.deepEqual(safeParts('_internal/'), ['_internal']);
});

test('symlink targets must stay inside', () => {
  for (const ok of ['Versions/Current/Python', '3.15']) assert.ok(safeLinkTarget(ok), ok);
  for (const bad of ['/usr/lib/x', '../x', 'a/../../x', '', '.', 'C:\\x']) assert.ok(!safeLinkTarget(bad), bad);
});

test('plan checks sizes, duplicates and entries below links', () => {
  const good = [file('yt-dlp_linux', 10, 0o100755), file('_internal/', 0, 0o040755), file('_internal/a.so', 5, 0o100755)];
  const plan = planUnpack(good);
  assert.equal(plan.find((x) => x.entry.name === '_internal/').kind, 'dir');
  assert.ok(plan.find((x) => x.entry.name === '_internal/a.so').exec);
  assert.throws(() => planUnpack(good, { maxEntry: 6 }), /limit/);
  assert.throws(() => planUnpack(good, { maxTotal: 12 }), /more than/);
  assert.throws(() => planUnpack(good, { maxEntries: 2 }), /entries/);
  assert.throws(() => planUnpack([...good, file('_internal/A.so')]), /two entries/);
  assert.throws(() => planUnpack([...good, file('_internal/l', 3, 0o120777), file('_internal/l/x')]), /below a symlink/);
  assert.throws(() => planUnpack([...good, file('dev', 0, 0o020644)]), /not a file/);
  // Windows-made zips carry no unix mode: plain files.
  assert.equal(planUnpack([{ name: 'yt-dlp.exe', usize: 1, system: 0, external: 0x20 }])[0].kind, 'file');
});

test('Linux externalBin names do not clash with the distribution ffmpeg in /usr/bin', () => {
  assert.equal(binName('ffmpeg', 'x86_64-unknown-linux-gnu'), 'clipcutter-ffmpeg');
  assert.equal(binName('deno', 'aarch64-unknown-linux-gnu'), 'clipcutter-deno');
  assert.equal(binName('ffmpeg', 'universal-apple-darwin'), 'ffmpeg');
  assert.equal(binName('ffprobe', 'x86_64-pc-windows-msvc'), 'ffprobe');
});
