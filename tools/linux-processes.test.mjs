// node --test tools/linux-processes.test.mjs
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import test from 'node:test';

import { childLines, parseStat, processLines, rollupBytes, running, suspend, usageLines } from './linux-processes.mjs';

const linux = { skip: process.platform !== 'linux' && 'needs /proc' };

test('a name with brackets and spaces does not move the fields', () => {
  const row = parseStat('42 (a (b) c) S 7 42 42 0 -1 4194560 1 0 0 0 150 50 0 0 20 0 1 0 5 6 7');
  assert.deepEqual(row, { name: 'a (b) c', state: 'S', parent: 7, cpuMs: 2000 });
});

test('memory is the sum of the named fields', () => {
  const text = 'Rss:                100 kB\nPrivate_Clean:       10 kB\nPrivate_Dirty:       20 kB\nPrivate_Hugetlb:      0 kB\n';
  assert.equal(rollupBytes(text, ['Private_Clean', 'Private_Dirty']), 30 * 1024);
  assert.equal(rollupBytes(text, ['SwapPss']), 0);
});

test('a child is listed, measured, suspended, resumed and gone', linux, async () => {
  const child = spawn('sleep', ['61.5']);
  try {
    await once(child, 'spawn');
    assert.ok(childLines(process.pid).includes(`${child.pid} sleep 61.5`));
    assert.ok(processLines().some((line) => line === `${child.pid} ${process.pid} sleep sleep 61.5`));
    const [pid, workingSet, privateBytes, handles, cpuMs] = usageLines([child.pid])[0].split(' ').map(Number);
    assert.equal(pid, child.pid);
    assert.ok(workingSet >= privateBytes && privateBytes > 0 && handles >= 3 && cpuMs >= 0);
    assert.equal(await suspend(child.pid), true);
    assert.deepEqual(running([child.pid]), [child.pid]);
    assert.equal(await suspend(child.pid, true), true);
  } finally {
    child.kill('SIGKILL');
  }
  await once(child, 'exit');
  assert.deepEqual(running([child.pid]), []);
  assert.deepEqual(usageLines([child.pid]), []);
});

test('only a PID is taken', async () => {
  await assert.rejects(suspend(-1), /not a PID/);
  await assert.rejects(suspend(0), /not a PID/);
});
