import assert from 'node:assert/strict';
import test from 'node:test';

import {
  BG,
  CELL_WIDTH,
  CELL_X,
  COUNTER_CELLS,
  DOC_CELLS,
  LIMITS,
  PATCHES,
  PATCH_SIZE,
  SIZE,
  blend,
  classify,
  descendants,
  isBrowserProcess,
  judgeCrash,
  judgeFrames,
  judgeGaps,
  judgeLeft,
  judgeNoReload,
  judgePatches,
  judgeReload,
  judgeToken,
  pageHtml,
  pageProcesses,
  parseProcessLines,
  readFrame,
  uniqueRate,
  wantedPatches,
} from './browser-check.mjs';

const failed = (items) => items.filter((entry) => !entry.ok).map((entry) => entry.what);
const everyOk = (items) => items.every((entry) => entry.ok);

// The two lines of a picture of the page: `colour(name)` for each patch, `bits` for the cells.
function rows({ colour = (name, want) => want, doc = 1, count = 0, background = false, cell = null } = {}) {
  const patchRow = new Uint8Array(SIZE.width * 3);
  const cellRow = new Uint8Array(SIZE.width * 3);
  const paint = (row, x0, width, c) => {
    for (let x = x0; x < x0 + width; x++) [row[x * 3], row[x * 3 + 1], row[x * 3 + 2]] = [c.r, c.g, c.b];
  };
  paint(patchRow, 0, SIZE.width, BG);
  paint(cellRow, 0, SIZE.width, BG);
  for (const w of wantedPatches()) paint(patchRow, w.x - PATCH_SIZE / 2, PATCH_SIZE, background ? BG : colour(w.name, w.want));
  if (!background) {
    const bits = [];
    for (let i = DOC_CELLS - 1; i >= 0; i--) bits.push((doc >> i) & 1);
    for (let i = COUNTER_CELLS - 1; i >= 0; i--) bits.push((count >> i) & 1);
    bits.forEach((bit, i) => {
      const grey = cell ? cell(i, bit) : bit ? 255 : 0;
      paint(cellRow, CELL_X + i * CELL_WIDTH, CELL_WIDTH, { r: grey, g: grey, b: grey });
    });
  }
  return readFrame(patchRow, cellRow);
}

test('the half transparent patch is the blend of its colour and the background', () => {
  const half = wantedPatches().find((w) => w.name === 'half red').want;
  assert.deepEqual(half, blend(0.5, { r: 230, g: 40, b: 40 }, BG));
  assert.notDeepEqual(half, PATCHES[0].rgb);
  assert.deepEqual(wantedPatches().find((w) => w.name === 'empty').want, BG);
});

test('the page draws what the table says and has a transparent background', () => {
  const html = pageHtml({ doc: 3 });
  for (const patch of PATCHES.filter((p) => p.rgb)) assert.ok(html.includes(`left:${patch.x}px`));
  assert.ok(html.includes('background:transparent'));
  assert.ok(html.includes('const DOC = 3;'));
  assert.ok(pageHtml({ doc: 1, opaque: true }).includes('background:#ffffff'));
});

test('a frame gives its colours, document and count', () => {
  const frame = rows({ doc: 5, count: 1234 });
  assert.equal(frame.doc, 5);
  assert.equal(frame.count, 1234);
  assert.equal(frame.readable, true);
  assert.equal(classify(frame), 'page');
});

test('a cell that is neither black nor white makes the counter unreadable', () => {
  const frame = rows({ count: 7, cell: (i, bit) => (i === 10 ? 128 : bit ? 255 : 0) });
  assert.equal(frame.readable, false);
  assert.equal(frame.count, null);
  assert.equal(classify(frame), 'other');
});

test('an empty layer is the background everywhere', () => {
  assert.equal(classify(rows({ background: true })), 'empty');
});

test('patches are judged within 12 levels and not within 13', () => {
  const shifted = (by) => Array.from({ length: 5 }, (_, i) => rows({ count: i, colour: (name, want) => (name === 'red' ? { ...want, r: want.r - by } : want) }));
  assert.deepEqual(failed(judgePatches('x', shifted(12))), []);
  assert.deepEqual(failed(judgePatches('x', shifted(13))), ['x: patch red']);
});

test('an opaque page background fails the half transparent patch and the empty place', () => {
  const white = (name, want) => (name === 'half red' ? { r: 255, g: 128, b: 128 } : name === 'empty' ? { r: 255, g: 255, b: 255 } : want);
  const frames = Array.from({ length: 5 }, (_, i) => rows({ count: i, colour: white }));
  assert.deepEqual(failed(judgePatches('x', frames)), ['x: patch half red', 'x: patch empty']);
});

test('a page that is straight alpha (red stays full) fails the half transparent patch', () => {
  const straight = (name, want) => (name === 'half red' ? { r: 230, g: 40, b: 40 } : want);
  assert.deepEqual(failed(judgePatches('x', [rows({ colour: straight })])), ['x: patch half red']);
});

test('no readable frame is a failure of every patch, not a pass', () => {
  assert.equal(failed(judgePatches('x', [])).length, PATCHES.length);
  assert.equal(failed(judgePatches('x', [rows({ background: true })])).length, PATCHES.length);
});

// `n` frames a second for `seconds`, the page's count going up by `step` each.
const stream = (fps, seconds, { step = 1, same = 1 } = {}) =>
  Array.from({ length: fps * seconds }, (_, i) => ({ at: i / fps, doc: 1, count: Math.floor(i / same) * step }));

test('sixty different pictures a second pass at 60 fps and 57 is the edge', () => {
  assert.deepEqual(failed(judgeFrames('x', stream(60, 10), 60)), []);
  assert.deepEqual(failed(judgeFrames('x', stream(60, 10, { step: 3 }), 60)), []);
  const at57 = stream(60, 10).filter((f, i) => i % 60 < 57);
  assert.equal(uniqueRate(at57).rate > 56, true);
  // 50 different pictures a second: every sixth picture is a repeat (the Windows capture of the trial).
  const fifty = stream(60, 10, { same: 1 }).map((f, i) => ({ ...f, count: i - Math.floor(i / 6) }));
  assert.deepEqual(failed(judgeFrames('x', fifty, 60)), ['x: different pictures of the page a second']);
});

test('doubled pictures count once', () => {
  const thirty = stream(60, 10, { same: 2 });
  assert.ok(Math.abs(uniqueRate(thirty).rate - 30) < 0.5);
  assert.deepEqual(failed(judgeFrames('x', thirty, 60)), ['x: different pictures of the page a second']);
  assert.deepEqual(failed(judgeFrames('x', thirty, 30)), []);
});

test('a reload is a change of picture too, and unreadable frames are not unique pictures', () => {
  const frames = [
    { at: 0, doc: 1, count: 5 },
    { at: 1, doc: 2, count: 5 },
    { at: 2, doc: null, count: null },
  ];
  assert.equal(uniqueRate(frames).changes, 1);
  const half = stream(60, 10).map((f, i) => (i % 2 ? { ...f, doc: null, count: null } : f));
  assert.deepEqual(failed(judgeFrames('x', half, 60)), ['x: frames with a readable counter', 'x: different pictures of the page a second']);
  assert.deepEqual(failed(judgeFrames('x', [], 60)).length, 2);
});

test('the limit follows the rate that the Program promises', () => {
  assert.deepEqual(failed(judgeFrames('x', stream(15, 6), 15)), []);
  assert.deepEqual(failed(judgeFrames('x', stream(14, 6), 15)), ['x: different pictures of the page a second']);
});

test('a gap of three periods passes and one more fails', () => {
  const times = (gap) => [0, 1 / 60, 2 / 60, 2 / 60 + gap, 3 / 60 + gap];
  assert.deepEqual(failed(judgeGaps('x', times(2.9 / 60), 60)), []);
  assert.deepEqual(failed(judgeGaps('x', times(3.2 / 60), 60)), ['x: longest gap between two frames']);
  assert.deepEqual(failed(judgeGaps('x', [0], 60)), ['x: longest gap between two frames']);
});

test('away and back without a reload: one document, and the count goes on', () => {
  const before = [{ doc: 1, count: 100 }, { doc: 1, count: 200 }];
  const after = [{ doc: 1, count: 900 }];
  assert.ok(everyOk(judgeNoReload('x', 1, before, after)));
  assert.deepEqual(failed(judgeNoReload('x', 2, before, [{ doc: 2, count: 3 }])), ['x: documents served', 'x: documents seen in the picture', 'x: count after the return against before']);
  assert.deepEqual(failed(judgeNoReload('x', 1, before, [])), ['x: count after the return against before']);
});

test('a reload on return: one more document and no picture of the old one', () => {
  assert.ok(everyOk(judgeReload('x', 2, 3, 2, [{ doc: 3, count: 1 }, { doc: 3, count: 2 }])));
  assert.deepEqual(failed(judgeReload('x', 2, 2, 2, [{ doc: 2, count: 1 }])), ['x: documents served by the return', 'x: frames of the old document after the return', 'x: frames of the new document after the return']);
  assert.deepEqual(failed(judgeReload('x', 2, 3, 2, [{ doc: 2, count: 1 }, { doc: 3, count: 1 }])), ['x: frames of the old document after the return']);
  assert.deepEqual(failed(judgeReload('x', 2, 3, 2, [])), ['x: frames of the old document after the return', 'x: frames of the new document after the return']);
});

test('a killed page: empty, then a new document within ten seconds', () => {
  const page = (at, doc, count) => ({ at, state: 'page', doc, count });
  const empty = (at) => ({ at, state: 'empty', doc: null, count: null });
  const good = [page(1, 1, 10), page(2, 1, 20), page(3.5, 1, 30), empty(4), empty(6), page(8, 2, 5), page(8.5, 2, 15)];
  assert.ok(everyOk(judgeCrash('x', good, 3.2)));
  // The last picture stays on air: a frozen page, never empty, never back.
  const frozen = [page(1, 1, 10), page(2, 1, 20), page(3.5, 1, 30), page(5, 1, 30), page(8, 1, 30)];
  assert.deepEqual(failed(judgeCrash('x', frozen, 3.2)), ['x: the layer is empty after the kill', 'x: the page is back after the kill', 'x: longest stretch of a page that stands still']);
  const late = [page(1, 1, 10), empty(4), page(14, 2, 5), page(14.5, 2, 9)];
  assert.deepEqual(failed(judgeCrash('x', late, 3.2)), ['x: the page is back after the kill']);
  // The same document again (the old page came back without a reload) is not a reopened page.
  const same = [page(1, 1, 10), empty(4), page(6, 1, 500), page(6.5, 1, 600)];
  assert.deepEqual(failed(judgeCrash('x', same, 3.2)), ['x: the page is back after the kill']);
});

test('the token in the logs is zero, and logs that are empty prove nothing', () => {
  assert.ok(everyOk(judgeToken('x', 'abc123', [{ name: 'a', text: 'a log line about nothing' }])));
  assert.deepEqual(failed(judgeToken('x', 'abc123', [{ name: 'a', text: 'GET /abc123/page.html and abc123' }])), ['x: occurrences of the token in the logs']);
  assert.deepEqual(failed(judgeToken('x', 'abc123', [])), ['x: log text read']);
});

const table = parseProcessLines([
  '10 1 explorer.exe',
  '100 10 moonbase-bridge.exe C:\\bridge\\moonbase-bridge.exe --port 9573',
  '200 100 msedgewebview2.exe "msedgewebview2.exe" --embedded-browser-webview=1',
  '201 200 msedgewebview2.exe "msedgewebview2.exe" --type=gpu-process',
  '202 200 msedgewebview2.exe "msedgewebview2.exe" --type=renderer --lang=en',
  '203 200 msedgewebview2.exe "msedgewebview2.exe" --type=utility',
  '300 10 msedgewebview2.exe "msedgewebview2.exe" --type=renderer',
  '400 100 ffmpeg.exe ffmpeg -i x',
  'garbage',
]);

test('process lines give PID, parent, name and command', () => {
  assert.equal(table.length, 8);
  assert.deepEqual(table[0], { pid: 10, parent: 1, name: 'explorer.exe', command: '' });
});

test('only what is below our Bridge counts, at any depth', () => {
  assert.deepEqual(descendants(table, 100).map((r) => r.pid), [200, 201, 202, 203, 400]);
  assert.deepEqual(pageProcesses(table, 100).map((r) => r.pid), [202]);
  assert.deepEqual(pageProcesses(table, 999), []);
});

// As /proc shows them: the helper as it was started, its children as Chromium names them.
const helper = '/home/a user/.local/bin/moonbase-bridge-browser';
const linuxTable = parseProcessLines([
  '100 10 moonbase-bridge /home/a user/.local/bin/moonbase-bridge --port 9573',
  `200 100 moonbase-bridge ${helper} --socket 3`,
  `201 200 moonbase-bridge ${helper} --type=zygote --no-zygote-sandbox`,
  `202 201 moonbase-bridge ${helper} --type=gpu-process --ozone-platform=headless`,
  `203 201 moonbase-bridge ${helper} --type=renderer --lang=en`,
  `204 200 moonbase-bridge ${helper} --type=utility --utility-sub-type=network.mojom.NetworkService`,
  `300 10 moonbase-bridge ${helper} --type=renderer`,
  '400 100 ffmpeg ffmpeg -i /tmp/moonbase-bridge-browser',
  '401 100 sh sh -c ls --color /moonbase-bridge-browser',
]);

test('on Linux the helper of Bridge is the browser, and its renderers are the pages', () => {
  assert.deepEqual(descendants(linuxTable, 100).filter(isBrowserProcess).map((r) => r.pid), [200, 201, 202, 203, 204]);
  assert.deepEqual(pageProcesses(linuxTable, 100).map((r) => r.pid), [203]);
});

test('processes left after Bridge ended are a failure, and none to start with proves nothing', () => {
  assert.ok(everyOk(judgeLeft('x', [200, 201], [])));
  assert.deepEqual(failed(judgeLeft('x', [200, 201], [201])), ['x: browser processes left after Bridge ended']);
  assert.deepEqual(failed(judgeLeft('x', [], [])), ['x: browser processes while Bridge ran']);
});

test('limits are the plan values', () => {
  assert.equal(LIMITS.patchLevels, 12);
  assert.equal(LIMITS.uniquePct, 95);
  assert.equal(LIMITS.backSeconds, 10);
});
