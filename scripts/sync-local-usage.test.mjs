import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const script = new URL('./sync-local-usage.mjs', import.meta.url);

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'am-local-usage-sync-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const source = join(root, 'source');
  const tools = join(root, 'tools');
  const vendor = join(tools, 'src-tauri', 'vendor');
  mkdirSync(join(source, 'src'), { recursive: true });
  mkdirSync(join(source, 'tests'));
  mkdirSync(join(tools, 'scripts'), { recursive: true });
  mkdirSync(join(tools, 'src-tauri'));
  writeFileSync(join(source, 'Cargo.toml'), '[package]\r\nname = "am-local-usage"\r\n');
  writeFileSync(join(source, 'LICENSE'), 'Fixture license\n');
  writeFileSync(join(source, 'src', 'lib.rs'), 'pub const EXAMPLE: u8 = 7;\r\n');
  writeFileSync(join(source, 'tests', 'report.rs'), '// fixture test\n');
  writeFileSync(join(source, 'Cargo.lock'), 'must not be copied');
  const copiedScript = join(tools, 'scripts', 'sync-local-usage.mjs');
  copyFileSync(script, copiedScript);
  const run = (...args) => spawnSync(process.execPath, [copiedScript, ...args], { encoding: 'utf8' });
  const pass = (...args) => {
    const result = run(...args);
    assert.equal(result.status, 0, result.stderr);
  };
  const fail = (...args) => {
    const result = run(...args);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /local usage snapshot/i);
  };
  return { source, vendor, pass, fail };
}

test('pins exact bytes and refuses to overwrite drift', (t) => {
  const { source, vendor, pass, fail } = fixture(t);
  const manifest = join(vendor, 'am-local-usage.snapshot.json');
  const target = join(vendor, 'am-local-usage');
  const lib = join(target, 'src', 'lib.rs');
  pass('--source', source);
  pass('--check');
  const pinned = readFileSync(manifest);
  const original = readFileSync(join(source, 'src', 'lib.rs'));
  assert.deepEqual(readFileSync(lib), original);
  assert.deepEqual(readFileSync(join(target, 'Cargo.toml')), readFileSync(join(source, 'Cargo.toml')));
  assert.throws(() => readFileSync(join(target, 'Cargo.lock')), { code: 'ENOENT' });

  writeFileSync(lib, 'local edit');
  fail('--check');
  fail('--source', source);
  assert.equal(readFileSync(lib, 'utf8'), 'local edit');
  assert.deepEqual(readFileSync(manifest), pinned);
  writeFileSync(lib, original);
  writeFileSync(join(target, 'extra'), 'unexpected file');
  fail('--check');
  rmSync(join(target, 'extra'));
  rmSync(lib);
  fail('--check');
  writeFileSync(lib, original);

  writeFileSync(join(source, 'src', 'lib.rs'), 'pub const EXAMPLE: u8 = 8;\n');
  pass('--source', source);
  pass('--check');
  assert.equal(readFileSync(lib, 'utf8'), 'pub const EXAMPLE: u8 = 8;\n');
  assert.notDeepEqual(readFileSync(manifest), pinned);
});

test('rejects a linked file in either inventory', { skip: process.platform === 'win32' }, (t) => {
  const { source, vendor, pass, fail } = fixture(t);
  const link = join(source, 'src', 'alias.rs');
  symlinkSync('lib.rs', link);
  fail('--source', source);
  rmSync(link);
  pass('--source', source);
  symlinkSync('lib.rs', join(vendor, 'am-local-usage', 'src', 'alias.rs'));
  fail('--check');
});
