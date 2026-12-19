#!/usr/bin/env node
import { createHash } from 'node:crypto';
import {
  constants, closeSync, fstatSync, lstatSync, mkdirSync, mkdtempSync, openSync,
  readFileSync, readdirSync, realpathSync, renameSync, rmSync, writeFileSync,
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const crate = 'am-local-usage';
const manifestName = `${crate}.snapshot.json`;
const srcTauri = fileURLToPath(new URL('../src-tauri/', import.meta.url));
const vendor = join(srcTauri, 'vendor');
const target = join(vendor, crate);
const manifest = join(vendor, manifestName);
const files = ['Cargo.toml', 'LICENSE'];
const directories = ['src', 'tests'];

function stat(path) {
  return lstatSync(path, { throwIfNoEntry: false });
}

function requireDirectory(path) {
  if (!stat(path)?.isDirectory()) throw new Error(`Expected a real directory: ${path}`);
}

function readRegular(path) {
  const info = stat(path);
  if (!info?.isFile() || info.nlink !== 1) throw new Error(`Expected an unlinked regular file: ${path}`);
  const fd = openSync(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
  try {
    const opened = fstatSync(fd);
    if (!opened.isFile() || opened.nlink !== 1 || opened.dev !== info.dev || opened.ino !== info.ino) {
      throw new Error(`File changed while opening: ${path}`);
    }
    return readFileSync(fd);
  } finally {
    closeSync(fd);
  }
}

function inventory(root, { source = false, copyTo } = {}) {
  requireDirectory(root);
  const hashes = new Map();
  function file(relative) {
    const bytes = readRegular(join(root, relative));
    hashes.set(relative, createHash('sha256').update(bytes).digest('hex'));
    if (copyTo) writeFileSync(join(copyTo, relative), bytes, { flag: 'wx' });
  }
  function walk(relative, allowEmpty) {
    const directory = join(root, relative);
    requireDirectory(directory);
    if (copyTo) mkdirSync(join(copyTo, relative));
    const entries = readdirSync(directory);
    if (!allowEmpty && entries.length === 0) throw new Error(`Unexpected empty directory: ${relative}`);
    for (const name of entries) {
      if (name.includes('\\')) throw new Error(`Invalid snapshot path: ${name}`);
      const child = `${relative}/${name}`;
      if (stat(join(root, child))?.isDirectory()) walk(child, false);
      else file(child);
    }
  }
  if (!source) {
    for (const name of readdirSync(root)) {
      if (!files.includes(name) && !directories.includes(name)) throw new Error(`Unexpected snapshot entry: ${name}`);
    }
  }
  for (const name of files) file(name);
  for (const name of directories) walk(name, true);
  return Object.fromEntries([...hashes.keys()].sort().map((name) => [name, hashes.get(name)]));
}

function verify(root, expected) {
  const actual = inventory(root);
  const names = Object.keys(actual);
  if (typeof expected !== 'object' || expected === null || Array.isArray(expected) ||
      names.length !== Object.keys(expected).length ||
      names.some((name) => !Object.hasOwn(expected, name) || expected[name] !== actual[name])) {
    throw new Error('Snapshot file inventory or SHA-256 does not match');
  }
}

function verifyInstalled() {
  requireDirectory(vendor);
  verify(target, JSON.parse(readRegular(manifest)));
}

function sync(source) {
  requireDirectory(source);
  requireDirectory(srcTauri);
  if (!stat(vendor)) mkdirSync(vendor);
  requireDirectory(vendor);
  const replacing = !!(stat(target) || stat(manifest));
  if (replacing) verifyInstalled();
  if (realpathSync(source) === realpathSync(vendor) ||
      (replacing && realpathSync(source) === realpathSync(target))) {
    throw new Error('Use the canonical Manager crate as the source, not the Tools snapshot');
  }

  const stage = mkdtempSync(join(vendor, '.local-usage-'));
  const stagedTree = join(stage, crate);
  const stagedManifest = join(stage, manifestName);
  const previousTree = join(stage, 'previous-tree');
  const previousManifest = join(stage, 'previous-manifest');
  let savedTree = false, savedManifest = false, installedTree = false, preserveStage = false;
  try {
    mkdirSync(stagedTree);
    const hashes = inventory(source, { source: true, copyTo: stagedTree });
    verify(stagedTree, inventory(source, { source: true }));
    writeFileSync(stagedManifest, `${JSON.stringify(hashes, null, 2)}\n`, { flag: 'wx' });
    verify(stagedTree, JSON.parse(readRegular(stagedManifest)));

    // Recheck before touching the old pair; keep both backups until publication succeeds.
    if (replacing) {
      verifyInstalled();
      renameSync(target, previousTree);
      savedTree = true;
      renameSync(manifest, previousManifest);
      savedManifest = true;
    } else if (stat(target) || stat(manifest)) {
      throw new Error('A snapshot appeared during sync; check it before updating');
    }
    renameSync(stagedTree, target);
    installedTree = true;
    renameSync(stagedManifest, manifest);
  } catch (error) {
    try {
      if (installedTree) renameSync(target, stagedTree);
      if (savedTree) renameSync(previousTree, target);
      if (savedManifest) renameSync(previousManifest, manifest);
    } catch (rollbackError) {
      preserveStage = true;
      throw new Error(`Update failed; recover the previous snapshot from ${stage}: ${rollbackError.message}`);
    }
    throw error;
  } finally {
    if (!preserveStage) rmSync(stage, { recursive: true, force: true });
  }
}

try {
  const args = process.argv.slice(2);
  if (args.length === 1 && args[0] === '--check') {
    requireDirectory(srcTauri);
    verifyInstalled();
  } else if (args.length === 2 && args[0] === '--source') {
    sync(resolve(args[1]));
  } else {
    throw new Error('Usage: node scripts/sync-local-usage.mjs --check | --source <Manager crate directory>');
  }
  console.log('Local usage snapshot verified');
} catch (error) {
  console.error(`Local usage snapshot: ${error.message}`);
  process.exitCode = 1;
}
