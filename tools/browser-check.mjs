// The test page and the judging of the `browser` case of av-check (stage 10, browser source, step S7).
//
// Everything here is a pure function of numbers that av-check read from the picture of Program
// (frames from `/program.mjpeg` and from the RTMP stream), from its own little HTTP server and from the
// list of processes. The functions return lists of `{ what, measured, limit, ok }`, which av-check
// prints with its own `check`. They run on any machine, so `browser-check.test.mjs` tests the limits
// without Windows, a Bridge or a browser.
//
// A frame row is the RGB bytes (3 per pixel, `SIZE.width` pixels) of one line of the picture.

export const SIZE = { width: 640, height: 360 };
// The scene's background, under the page. The page itself is transparent where it draws nothing.
export const BG = { r: 32, g: 96, b: 144 };
export const BG_HEX = '#206090';

export const LIMITS = {
  patchLevels: 12, // the plan: patches within 12 levels of the colour that the page draws
  uniquePct: 95, // the plan: at least 95 % of the frames that the Program rate promises
  readablePct: 95, // at least this many of the frames show a counter that can be read
  mjpegMaxFps: 15, // `GET /program.mjpeg` gives 15 frames a second at most (FPS_MAX in preview.rs)
  gapFrames: 3, // `browser`, crash: the longest gap between two frames of the stream, in periods
  backSeconds: 10, // the plan: a page whose process was killed is back within this
  frozenSeconds: 1, // a page picture that does not move for longer than this is a frozen one
  awaySeconds: 3, // the scene is left for this long
};

// ---------------------------------------------------------------------------------------------
// The page. Its layout is one table, used for the HTML and for the reading of a frame.

// Opaque patches, a half transparent one, and an empty place. All 80 x 80, centred on y = 60.
export const PATCH_Y = 20;
export const PATCH_SIZE = 80;
export const PATCHES = [
  { name: 'red', x: 20, rgb: { r: 230, g: 40, b: 40 } },
  { name: 'green', x: 120, rgb: { r: 40, g: 200, b: 70 } },
  { name: 'blue', x: 220, rgb: { r: 50, g: 80, b: 230 } },
  { name: 'yellow', x: 320, rgb: { r: 240, g: 200, b: 30 } },
  { name: 'half red', x: 420, rgb: { r: 230, g: 40, b: 40 }, alpha: 0.5 },
  { name: 'empty', x: 520, rgb: null },
];

// The counter: the number of the document, then the page's own count, in black and white cells.
export const DOC_CELLS = 6;
export const COUNTER_CELLS = 16;
export const CELL_X = 12;
export const CELL_WIDTH = 28;
export const CELL_Y = 300;
export const CELL_HEIGHT = 40;
export const PATCH_ROW = PATCH_Y + PATCH_SIZE / 2;
export const CELL_ROW = CELL_Y + CELL_HEIGHT / 2;

export const blend = (alpha, fg, bg) => ({
  r: Math.round(alpha * fg.r + (1 - alpha) * bg.r),
  g: Math.round(alpha * fg.g + (1 - alpha) * bg.g),
  b: Math.round(alpha * fg.b + (1 - alpha) * bg.b),
});

// What Program must show in the middle of each patch.
export function wantedPatches() {
  return PATCHES.map((patch) => ({
    name: patch.name,
    x: patch.x + PATCH_SIZE / 2,
    want: patch.rgb === null ? BG : patch.alpha === undefined ? patch.rgb : blend(patch.alpha, patch.rgb, BG),
  }));
}

// The page that the test server sends. `doc` is the number of this document (the server counts the
// requests), so that a frame says which load it belongs to. `opaque` is the mutation of the step: a
// white page background, which hides the scene and makes the half transparent patch pink.
export function pageHtml({ doc, opaque = false }) {
  const patches = PATCHES.map((patch) => {
    if (patch.rgb === null) return '';
    const { r, g, b } = patch.rgb;
    const colour = patch.alpha === undefined ? `rgb(${r},${g},${b})` : `rgba(${r},${g},${b},${patch.alpha})`;
    return `<div class="p" style="left:${patch.x}px;background:${colour}"></div>`;
  }).join('');
  const cells = Array.from({ length: DOC_CELLS + COUNTER_CELLS }, (_, i) => `<div class="c" style="left:${CELL_X + i * CELL_WIDTH}px"></div>`).join('');
  return `<!doctype html>
<html><head><meta charset="utf-8"><title>moonbase browser check</title>
<style>
html,body{margin:0;width:${SIZE.width}px;height:${SIZE.height}px;overflow:hidden;background:${opaque ? '#ffffff' : 'transparent'}}
.p{position:absolute;top:${PATCH_Y}px;width:${PATCH_SIZE}px;height:${PATCH_SIZE}px}
.c{position:absolute;top:${CELL_Y}px;width:${CELL_WIDTH}px;height:${CELL_HEIGHT}px;background:#000}
</style></head><body>${patches}${cells}
<script>
const DOC = ${doc};
const ID = Math.random().toString(36).slice(2);
const cells = document.querySelectorAll('.c');
let count = 0;
const show = (value, from, bits) => {
  for (let i = 0; i < bits; i++) cells[from + i].style.background = (value >> (bits - 1 - i)) & 1 ? '#fff' : '#000';
};
show(DOC, 0, ${DOC_CELLS});
const tick = () => {
  count = (count + 1) & 0xffff;
  show(count, ${DOC_CELLS}, ${COUNTER_CELLS});
  requestAnimationFrame(tick);
};
requestAnimationFrame(tick);
setInterval(() => {
  new Image().src = 'b?doc=' + DOC + '&id=' + ID + '&n=' + count + '&v=' + document.visibilityState;
}, 500);
</script></body></html>`;
}

// ---------------------------------------------------------------------------------------------
// Reading a frame

const luma = (r, g, b) => 0.2126 * r + 0.7152 * g + 0.0722 * b;

// The mean colour of 5 pixels around `x` of one row.
function colourAt(row, x) {
  let r = 0;
  let g = 0;
  let b = 0;
  for (let dx = -2; dx <= 2; dx++) {
    const at = (x + dx) * 3;
    r += row[at];
    g += row[at + 1];
    b += row[at + 2];
  }
  return { r: r / 5, g: g / 5, b: b / 5 };
}

const near = (a, b, tol) => Math.max(Math.abs(a.r - b.r), Math.abs(a.g - b.g), Math.abs(a.b - b.b)) <= tol;
const worstOf = (a, b) => Math.max(Math.abs(a.r - b.r), Math.abs(a.g - b.g), Math.abs(a.b - b.b));

// `patchRow` is the line of the picture at `PATCH_ROW`, `cellRow` the one at `CELL_ROW`. Returns the
// colour in the middle of each patch, the number of the document and the count (both null when a cell is
// neither black nor white), and whether the cells are all background (an empty layer).
export function readFrame(patchRow, cellRow) {
  const colours = wantedPatches().map((patch) => ({ name: patch.name, got: colourAt(patchRow, patch.x) }));
  let readable = true;
  let allBackground = true;
  const bits = [];
  for (let i = 0; i < DOC_CELLS + COUNTER_CELLS; i++) {
    const c = colourAt(cellRow, CELL_X + i * CELL_WIDTH + CELL_WIDTH / 2);
    const l = luma(c.r, c.g, c.b);
    if (!near(c, BG, LIMITS.patchLevels)) allBackground = false;
    if (l >= 192) bits.push(1);
    else if (l <= 64) bits.push(0);
    else readable = false;
  }
  const number = (from, n) => bits.slice(from, from + n).reduce((v, bit) => v * 2 + bit, 0);
  return {
    colours,
    readable,
    doc: readable ? number(0, DOC_CELLS) : null,
    count: readable ? number(DOC_CELLS, COUNTER_CELLS) : null,
    cellsEmpty: allBackground,
  };
}

// 'page' (the patches are right and the counter reads), 'empty' (only the scene's background where the
// page draws, the opaque patches and the cells), 'other' (anything else: a page that is not right, or a
// frame between two).
export function classify(frame, tol = LIMITS.patchLevels) {
  const wanted = wantedPatches();
  const opaque = frame.colours.filter((c) => PATCHES.find((p) => p.name === c.name)?.alpha === undefined && PATCHES.find((p) => p.name === c.name)?.rgb);
  if (frame.cellsEmpty && opaque.every((c) => near(c.got, BG, tol))) return 'empty';
  const patchesOk = frame.colours.every((c) => near(c.got, wanted.find((w) => w.name === c.name).want, tol));
  return patchesOk && frame.readable ? 'page' : 'other';
}

// ---------------------------------------------------------------------------------------------
// Judging

const item = (what, measured, limit, ok) => ({ what, measured, limit, ok });
const f1 = (x) => (Number.isFinite(x) ? x.toFixed(1) : String(x));
const median = (values) => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted.length ? sorted[Math.floor(sorted.length / 2)] : NaN;
};
const rgb = (c) => `${Math.round(c.r)},${Math.round(c.g)},${Math.round(c.b)}`;

// The median colour of each patch over the frames that are a page, against the colour the page draws.
export function judgePatches(label, frames, tol = LIMITS.patchLevels) {
  const pages = frames.filter((frame) => frame.readable && !frame.cellsEmpty);
  const wanted = wantedPatches();
  if (pages.length === 0) return wanted.map((w) => item(`${label}: patch ${w.name}`, 'no frame with a readable counter', `${rgb(w.want)} +/-${tol}`, false));
  return wanted.map((w) => {
    const got = {
      r: median(pages.map((f) => f.colours.find((c) => c.name === w.name).got.r)),
      g: median(pages.map((f) => f.colours.find((c) => c.name === w.name).got.g)),
      b: median(pages.map((f) => f.colours.find((c) => c.name === w.name).got.b)),
    };
    return item(`${label}: patch ${w.name}`, `${rgb(got)} in ${pages.length} frames`, `${rgb(w.want)} +/-${tol}`, worstOf(got, w.want) <= tol);
  });
}

// Changes of the (document, count) pair from one readable frame to the next, in the time between the
// first and the last readable frame. `frames` are `{ at (seconds), doc, count }`.
export function uniqueRate(frames) {
  const readable = frames.filter((f) => f.doc !== null && f.count !== null);
  if (readable.length < 2) return { rate: 0, changes: 0, seconds: 0, readable: readable.length };
  let changes = 0;
  for (let i = 1; i < readable.length; i++) {
    if (readable[i].doc !== readable[i - 1].doc || readable[i].count !== readable[i - 1].count) changes++;
  }
  const seconds = readable.at(-1).at - readable[0].at;
  return { rate: seconds > 0 ? changes / seconds : 0, changes, seconds, readable: readable.length };
}

// The frames of a stream against the rate the Program promises (`promisedFps`, for the mjpeg the least
// of it and 15). At least 95 % of them are different pictures of the page, and 95 % can be read.
export function judgeFrames(label, frames, promisedFps, limits = LIMITS) {
  const { rate, changes, seconds, readable } = uniqueRate(frames);
  const need = (promisedFps * limits.uniquePct) / 100;
  const share = frames.length ? (100 * readable) / frames.length : 0;
  return [
    item(`${label}: frames with a readable counter`, `${readable} of ${frames.length} (${f1(share)} %)`, `at least ${limits.readablePct} %`, frames.length > 0 && share >= limits.readablePct),
    item(`${label}: different pictures of the page a second`, `${f1(rate)} (${changes} in ${f1(seconds)} s)`, `at least ${f1(need)}, ${limits.uniquePct} % of ${promisedFps}`, readable >= 2 && rate >= need),
  ];
}

// The count that the page itself reached while the stream was watched: a page that is throttled does not
// count fast. Only for the log.
export function pageCountRate(frames) {
  const readable = frames.filter((f) => f.doc !== null && f.count !== null);
  if (readable.length < 2) return NaN;
  const first = readable[0];
  const last = readable.at(-1);
  if (first.doc !== last.doc) return NaN;
  const span = (last.count - first.count + 65536) % 65536;
  return span / (last.at - first.at);
}

// Time of the longest gap between two frames, in ms, and the limit for the stream's rate.
export function judgeGaps(label, times, fps, limits = LIMITS) {
  let worst = 0;
  for (let i = 1; i < times.length; i++) worst = Math.max(worst, (times[i] - times[i - 1]) * 1000);
  const limit = (limits.gapFrames * 1000) / fps;
  return [item(`${label}: longest gap between two frames`, `${f1(worst)} ms in ${times.length} frames`, `${f1(limit)} ms (${limits.gapFrames} frames)`, times.length > 1 && worst <= limit)];
}

// Away and back without `refreshOnActivate`: the server served the document once, and every readable
// frame, before the scene was left and after the return, shows that document, with a count that went on.
export function judgeNoReload(label, served, before, after) {
  const docs = new Set([...before, ...after].filter((f) => f.doc !== null).map((f) => f.doc));
  const last = before.filter((f) => f.count !== null).at(-1);
  const first = after.filter((f) => f.count !== null)[0];
  const went = last && first ? first.count > last.count : false;
  return [
    item(`${label}: documents served`, `${served}`, '1 (no reload)', served === 1),
    item(`${label}: documents seen in the picture`, `${[...docs].join(', ') || 'none'}`, 'one', docs.size === 1),
    item(`${label}: count after the return against before`, last && first ? `${last.count} then ${first.count}` : 'no readable frame', 'higher (the page went on)', went),
  ];
}

// Away and back with `refreshOnActivate`: exactly one more document, and no frame of the old one after
// the return (the old picture is gone before the new page shows).
export function judgeReload(label, servedBefore, servedAfter, oldDoc, after) {
  const readable = after.filter((f) => f.doc !== null);
  const old = readable.filter((f) => f.doc === oldDoc).length;
  const fresh = readable.filter((f) => f.doc !== oldDoc).length;
  return [
    item(`${label}: documents served by the return`, `${servedAfter - servedBefore}`, '1 (one reload)', servedAfter - servedBefore === 1),
    item(`${label}: frames of the old document after the return`, `${old} of ${readable.length}`, '0', readable.length > 0 && old === 0),
    item(`${label}: frames of the new document after the return`, `${fresh}`, 'at least 1', fresh >= 1),
  ];
}

// The page process was killed at `killAt` seconds. `samples` are `{ at, state, doc, count }` in order, with
// the state of `classify`. The layer is empty at some time, the page is back (a new document, moving)
// within `backSeconds`, and no stretch of a page picture that stands still lasts more than `frozenSeconds`.
export function judgeCrash(label, samples, killAt, limits = LIMITS) {
  const after = samples.filter((s) => s.at >= killAt);
  const empty = after.find((s) => s.state === 'empty');
  const before = samples.filter((s) => s.at < killAt && s.doc !== null).at(-1);
  const back = after.find((s) => s.state === 'page' && (!empty || s.at > empty.at) && before && s.doc !== before.doc);
  let frozen = 0;
  let from = null;
  for (const s of after) {
    const same = from && s.state === 'page' && s.doc === from.doc && s.count === from.count;
    if (same) frozen = Math.max(frozen, s.at - from.at);
    else from = s.state === 'page' ? s : null;
  }
  return [
    item(`${label}: the layer is empty after the kill`, empty ? `at ${f1(empty.at - killAt)} s` : 'never', 'empty at some time', Boolean(empty)),
    item(`${label}: the page is back after the kill`, back ? `at ${f1(back.at - killAt)} s, document ${back.doc}` : 'never', `a new document within ${limits.backSeconds} s`, Boolean(back) && back.at - killAt <= limits.backSeconds),
    item(`${label}: longest stretch of a page that stands still`, `${f1(frozen)} s`, `at most ${limits.frozenSeconds} s`, frozen <= limits.frozenSeconds),
  ];
}

// The token of the address in the logs: none, in logs that are not empty.
export function judgeToken(label, token, files) {
  const bytes = files.reduce((sum, file) => sum + file.text.length, 0);
  const hits = files.reduce((sum, file) => sum + file.text.split(token).length - 1, 0);
  return [
    item(`${label}: log text read`, `${bytes} characters in ${files.length} files`, 'not empty', bytes > 0),
    item(`${label}: occurrences of the token in the logs`, `${hits}`, '0', hits === 0),
  ];
}

// ---------------------------------------------------------------------------------------------
// Processes. A line is `PID PARENT NAME COMMAND LINE`.

export function parseProcessLines(lines) {
  const rows = [];
  for (const line of lines) {
    const match = /^(\d+) (\d+) (\S+)(?: (.*))?$/.exec(line.trim());
    if (match) rows.push({ pid: Number(match[1]), parent: Number(match[2]), name: match[3], command: match[4] ?? '' });
  }
  return rows;
}

// Every process below `root`, at any depth.
export function descendants(rows, root) {
  const found = new Set();
  let grew = true;
  while (grew) {
    grew = false;
    for (const row of rows) {
      if (!found.has(row.pid) && row.pid !== root && (row.parent === root || found.has(row.parent))) {
        found.add(row.pid);
        grew = true;
      }
    }
  }
  return rows.filter((row) => found.has(row.pid));
}

// WebView2 on Windows. On Linux every process of the engine is Bridge's helper. The program comes from the
// command line there, because the name in /proc is cut to 15 characters. Chromium writes the command lines
// of its children anew, with spaces between the arguments, so the program ends at the first ` --`.
export const isBrowserProcess = (row) =>
  row.name.toLowerCase() === 'msedgewebview2.exe' || /^\/.*\/moonbase-bridge-browser$/.test(row.command.split(' --')[0]);
export const processType = (row) => (/--type=([\w-]+)/.exec(row.command)?.[1] ?? 'browser');

// The processes of the page itself (not the browser, the GPU or the network).
export function pageProcesses(rows, root) {
  return descendants(rows, root).filter((row) => isBrowserProcess(row) && processType(row) === 'renderer');
}

// The browser processes of one Bridge, and whether they are gone after it ended.
export function judgeLeft(label, before, running) {
  const left = before.filter((pid) => running.includes(pid));
  return [
    item(`${label}: browser processes while Bridge ran`, `${before.length}`, 'at least 1', before.length > 0),
    item(`${label}: browser processes left after Bridge ended`, `${left.length}${left.length ? ` (${left.join(', ')})` : ''}`, '0', left.length === 0),
  ];
}
