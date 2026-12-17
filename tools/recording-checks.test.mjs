// Tests of the judging in recording-checks.mjs: each limit passes inside it and fails just outside.
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  GIB,
  LIMITS,
  judgeOpened,
  judgeQuietAfter,
  judgeRecordSamples,
  judgeRecordingWindow,
  judgeRefusal,
  judgeStall,
  newWindowsAt,
  parseShellWindows,
  suspendCommand,
  suspendWorked,
} from './recording-checks.mjs';

const failed = (items) => items.filter((entry) => !entry.ok).map((entry) => entry.what);
const recording = (bytes, extra = {}) => ({ bytes, fps: 30, speed: 1, skippedFrames: 0, filledMs: 0, droppedMs: 0, freeBytes: 100 * GIB, ...extra });
// One sample a second from 1000 ms, `n` of them.
const log = (n, make = (i) => recording(1000 * (i + 1))) =>
  Array.from({ length: n }, (_, i) => ({ at: 1000 * (i + 1), payload: { fps: null, bitrateKbps: null, speed: null, droppedFrames: null, encoderSkippedFrames: null, recording: make(i) } }));

test('a healthy recording passes every check', () => {
  assert.deepEqual(failed(judgeRecordSamples('r', log(15), 1000, 15000, 100 * GIB)), []);
});

test('samples without the recording field fail the count', () => {
  const samples = log(15, (i) => (i === 7 ? null : recording(1000 * (i + 1))));
  assert.deepEqual(failed(judgeRecordSamples('r', samples, 1000, 15000, 100 * GIB)), ['r: samples with recording']);
  assert.deepEqual(failed(judgeRecordSamples('r', log(3), 1000, 15000, 100 * GIB)), ['r: samples with recording']);
});

test('bytes that do not grow, or shrink, fail', () => {
  assert.deepEqual(failed(judgeRecordSamples('r', log(15, () => recording(500)), 1000, 15000, 100 * GIB)), ['r: bytes grow']);
  const shrinks = log(15, (i) => recording(i === 9 ? 10 : 1000 * (i + 1)));
  assert.deepEqual(failed(judgeRecordSamples('r', shrinks, 1000, 15000, 100 * GIB)), ['r: bytes grow']);
});

test('one skipped frame fails, and so does no number at all', () => {
  const one = log(15, (i) => recording(1000 * (i + 1), { skippedFrames: i === 14 ? 1 : 0 }));
  assert.deepEqual(failed(judgeRecordSamples('r', one, 1000, 15000, 100 * GIB)), ['r: skippedFrames']);
  const none = log(15, (i) => recording(1000 * (i + 1), { skippedFrames: null }));
  assert.deepEqual(failed(judgeRecordSamples('r', none, 1000, 15000, 100 * GIB)), ['r: skippedFrames']);
});

test('freeBytes is judged within a GiB of the file system', () => {
  assert.deepEqual(failed(judgeRecordSamples('r', log(15), 1000, 15000, 100 * GIB - LIMITS.freeBytes)), []);
  assert.deepEqual(failed(judgeRecordSamples('r', log(15), 1000, 15000, 100 * GIB - LIMITS.freeBytes - 1)), ['r: freeBytes']);
  const missing = log(15, (i) => recording(1000 * (i + 1), { freeBytes: null }));
  assert.deepEqual(failed(judgeRecordSamples('r', missing, 1000, 15000, 100 * GIB)), ['r: freeBytes']);
});

test('a stream field with a value while only a recording runs fails', () => {
  const samples = log(15);
  samples[4].payload.fps = 30;
  assert.deepEqual(failed(judgeRecordSamples('r', samples, 1000, 15000, 100 * GIB)), ['r: stream fields while only a recording runs']);
});

test('a sample later than two seconds after idle fails', () => {
  const samples = [{ at: 11999, payload: {} }, { at: 12000, payload: {} }];
  assert.deepEqual(failed(judgeQuietAfter('r', samples, 10000, 14000)), []);
  samples.push({ at: 12001, payload: {} });
  assert.deepEqual(failed(judgeQuietAfter('r', samples, 10000, 14000)), ['r: samples after idle']);
});

test('recording is set in a file and null between files', () => {
  const samples = [...log(5), ...log(5, () => null).map((sample) => ({ ...sample, at: sample.at + 10000 }))];
  assert.deepEqual(failed(judgeRecordingWindow('in', samples, 1000, 5000, true)), []);
  assert.deepEqual(failed(judgeRecordingWindow('gap', samples, 11000, 15000, false)), []);
  assert.deepEqual(failed(judgeRecordingWindow('gap', samples, 4000, 12000, false)), ['gap']);
  assert.deepEqual(failed(judgeRecordingWindow('in', samples, 1000, 12000, true)), ['in']);
  assert.deepEqual(failed(judgeRecordingWindow('empty', samples, 50000, 60000, true)), ['empty'], 'no sample is not a pass');
});

test('the suspend command names one PID and refuses anything else', () => {
  assert.match(suspendCommand(4242), /Get-Process -Id 4242 /);
  assert.match(suspendCommand(4242), /NtSuspendProcess/);
  assert.match(suspendCommand(4242, true), /NtResumeProcess/);
  for (const bad of [0, -1, 1.5, NaN, '12; calc', null, undefined]) assert.throws(() => suspendCommand(bad), /not a PID/);
  assert.equal(suspendWorked(['NtSuspendProcess 0', 'end']), true);
  assert.equal(suspendWorked(['NtSuspendProcess -1073741790', 'end']), false);
  assert.equal(suspendWorked(['end']), false);
});

test('the stall error comes with write_failed within 34 s', () => {
  const error = { code: 'recording_failed', details: { reason: 'write_failed' } };
  assert.deepEqual(failed(judgeStall('s', { at: 1000 + LIMITS.stallErrorMs, payload: { error } }, 1000)), []);
  assert.deepEqual(failed(judgeStall('s', { at: 1001 + LIMITS.stallErrorMs, payload: { error } }, 1000)), ['s: recording.state error after the suspend']);
  assert.deepEqual(failed(judgeStall('s', { at: 2000, payload: { error: { code: 'recording_failed', details: { reason: 'exited' } } } }, 1000)), ['s: what it says']);
  assert.deepEqual(failed(judgeStall('s', null, 1000)), ['s: recording.state error after the suspend', 's: what it says']);
});

test('one new window at our folder is a pass, none or two are not', () => {
  const before = parseShellWindows(['100 C:\\Users\\a\\Videos', '101 C:\\Other', 'end', '  ']);
  assert.deepEqual(before, [{ hwnd: 100, path: 'C:\\Users\\a\\Videos' }, { hwnd: 101, path: 'C:\\Other' }]);
  const folder = 'C:\\tools\\recordings';
  const one = [...before, { hwnd: 200, path: 'c:\\TOOLS\\recordings\\' }];
  assert.deepEqual(newWindowsAt(before, one, folder).map((w) => w.hwnd), [200]);
  assert.deepEqual(failed(judgeOpened('o', newWindowsAt(before, one, folder), 2)), []);
  assert.deepEqual(failed(judgeOpened('o', newWindowsAt(before, before, folder), 2)), ['o: new Explorer windows at our folder']);
  const two = [...one, { hwnd: 201, path: folder }];
  assert.deepEqual(failed(judgeOpened('o', newWindowsAt(before, two, folder), 2)), ['o: new Explorer windows at our folder']);
  // A window that was there before is not ours to count, nor to close.
  const old = [...before, { hwnd: 300, path: folder }];
  assert.deepEqual(newWindowsAt(old, [...old, { hwnd: 301, path: folder }], folder).map((w) => w.hwnd), [301]);
});

test('a refusal needs the code and the reason', () => {
  const message = 'recording.openFolder refused: {"code":"recording_failed","message":"x","details":{"reason":"folder_unavailable"}}';
  assert.deepEqual(failed(judgeRefusal('f', message, 'recording_failed', 'folder_unavailable')), []);
  assert.deepEqual(failed(judgeRefusal('f', message, 'recording_failed', 'disk_low')), ['f']);
  assert.deepEqual(failed(judgeRefusal('f', undefined, 'recording_failed', 'folder_unavailable')), ['f']);
});
