import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { buildUsageAnalytics } from './telemetry.mjs';

test('usage analytics reuses unchanged logs and observes appends and deletion', (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'am-monitor-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const file = path.join(directory, 'transcript.jsonl');
  const sessions = [{ path: file, updated_at_ms: Date.now() }];
  const row = JSON.stringify({ type: 'PLANNER_RESPONSE', input_tokens: 12, output_tokens: 4 }) + '\n';
  fs.writeFileSync(file, row);
  const reads = t.mock.method(fs, 'readFileSync');
  assert.equal(buildUsageAnalytics(sessions).total_tokens, 16);
  assert.equal(buildUsageAnalytics(sessions).total_tokens, 16);
  assert.equal(reads.mock.callCount(), 1);
  fs.appendFileSync(file, row);
  assert.equal(buildUsageAnalytics(sessions).total_tokens, 32);
  assert.equal(reads.mock.callCount(), 2);
  fs.unlinkSync(file);
  assert.equal(buildUsageAnalytics(sessions).total_tokens, 0);
});
