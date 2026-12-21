// Tests of the judging in video-sound.mjs: each limit passes inside it and fails just outside.
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  LIMITS,
  beepLatency,
  beepLength,
  changeInRun,
  fadeStartInRun,
  returnInRun,
  judgeClick,
  judgeHeld,
  judgeLatency,
  judgeLive,
  judgeMediaState,
  judgePids,
  largestStep,
  longestGap,
  beepPeaks,
  beepsInLevels,
  judgeBeepsInLevels,
  judgeFloorInLevels,
  decoderLines,
  decoderPids,
  judgeSteps,
  within,
  withoutRunStarts,
  isSilentDecoder,
  judgeDecoders,
  judgeLevel,
  judgeLoops,
  judgeMuted,
  judgeRhythm,
  judgeSilence,
  judgeSwitch,
  pairOffsets,
  usesSound,
  whiteRuns,
} from './video-sound.mjs';

const failed = (items) => items.filter((entry) => !entry.ok).map((entry) => entry.what);
const everyOk = (items) => items.every((entry) => entry.ok);
// `n` loops of 2.02 s: a flash at the start of each, and a beep `lag` ms after it.
const loops = (n, lag = (i) => 0) => {
  const flashes = Array.from({ length: n }, (_, i) => i * 2.02);
  const beeps = flashes.map((flash, i) => flash + lag(i) / 1000);
  return { flashes, beeps, ...pairOffsets(flashes, beeps) };
};
const judge = (made) => judgeLoops('x', made.flashes, made.beeps, made.offsets);

test('equal loops with the beep on the flash pass', () => {
  assert.deepEqual(failed(judge(loops(30))), []);
});

test('the mean is limited to 16 ms and the sign does not matter', () => {
  assert.deepEqual(failed(judge(loops(30, () => 15.5))), []);
  assert.deepEqual(failed(judge(loops(30, () => -15.5))), []);
  assert.deepEqual(failed(judge(loops(30, () => 16.5))), ['x: mean sound minus picture']);
  assert.deepEqual(failed(judge(loops(30, () => -16.5))), ['x: mean sound minus picture']);
});

test('one pair over 40 ms fails, 39 ms does not', () => {
  assert.deepEqual(failed(judge(loops(30, (i) => (i === 7 ? 39.5 : 0)))), []);
  assert.deepEqual(failed(judge(loops(30, (i) => (i === 7 ? 40.5 : 0)))), ['x: every pair']);
  assert.deepEqual(failed(judge(loops(30, (i) => (i === 7 ? -40.5 : 0)))), ['x: every pair']);
});

test('a beep that slides by 12 ms over the run fails the thirds, 8 ms does not', () => {
  // Slide over the run: the means of the thirds are 2/3 of the total apart.
  const slide = (total) => (i) => (total * i) / 29 - total / 2;
  assert.deepEqual(failed(judge(loops(30, slide(14)))), []);
  assert.deepEqual(failed(judge(loops(30, slide(16)))), ['x: last third against the first']);
  // The middle of the run is late and the thirds at both ends are not: no drift. A comparison of
  // the halves would see one.
  assert.deepEqual(failed(judge(loops(30, (i) => (i >= 10 && i < 15 ? 39 : 0)))), []);
});

test('a run with fewer pairs than flashes fails whatever else is right', () => {
  const made = loops(30);
  assert.deepEqual(failed(judgeLoops('x', made.flashes, made.beeps, made.offsets.slice(0, 10))), ['x: flashes matched with a beep']);
  assert.deepEqual(failed(judge(loops(5))).includes('x: last third against the first'), true);
});

test('flashes and beeps differ by one at most', () => {
  const made = loops(30);
  assert.deepEqual(failed(judgeLoops('x', made.flashes, made.beeps.slice(1), made.offsets)), []);
  assert.deepEqual(failed(judgeLoops('x', made.flashes, made.beeps.slice(2), made.offsets)), ['x: flashes and beeps']);
  assert.deepEqual(failed(judgeLoops('x', made.flashes.slice(2), made.beeps, made.offsets)), ['x: flashes and beeps']);
});

test('a clip whose flashes find no beep fails instead of passing on nothing', () => {
  const flashes = Array.from({ length: 30 }, (_, i) => i * 2.02);
  const made = pairOffsets(flashes, []);
  assert.equal(made.offsets.length, 0);
  assert.equal(everyOk(judgeLoops('x', flashes, [], made.offsets)), false);
  assert.equal(everyOk(judgeLoops('x', [], [], [])), false);
});

test('too few pairs fail the thirds', () => {
  assert.equal(everyOk(judge(loops(4))), false);
});

test('pairs are made within half a second only', () => {
  assert.deepEqual(pairOffsets([1], [1.49]).offsets.map(Math.round), [490]);
  assert.deepEqual(pairOffsets([1], [1.51]).offsets, []);
  assert.deepEqual(pairOffsets([1], [0.6]).offsets.map(Math.round), [-400]);
});

test('the rhythm of the flashes allows two frames and fails on a restart', () => {
  const flashes = (gap) => Array.from({ length: 10 }, (_, i) => i * gap);
  assert.deepEqual(failed(judgeRhythm('x', flashes(2.02), 30)), []);
  const jitter = flashes(2.02);
  jitter[5] += 0.03;
  assert.deepEqual(failed(judgeRhythm('x', jitter, 30)), []);
  jitter[5] += 0.01;
  assert.deepEqual(failed(judgeRhythm('x', jitter, 30)), ['x: rhythm of the flashes']);
  const restart = flashes(2.02);
  restart.splice(5, 0, restart[4] + 0.7);
  assert.deepEqual(failed(judgeRhythm('x', restart, 30)), ['x: rhythm of the flashes']);
  assert.equal(everyOk(judgeRhythm('x', [0, 2], 30)), false);
});

const series = (fn, from, to, step) => {
  const times = [];
  const values = [];
  for (let t = from; t < to; t += step) {
    times.push(t);
    values.push(fn(t));
  }
  return { times, values };
};

test('only a long stretch of white is a run, not the flash of the clip', () => {
  const luma = series((t) => ((t >= 10 && t < 16) || (t >= 20 && t < 20.2) || (t >= 30 && t < 30.9) ? 235 : 16), 0, 40, 1 / 30);
  assert.deepEqual(
    whiteRuns(luma).map((run) => [Math.round(run.start), Math.round(run.end)]),
    [[10, 16]],
  );
  assert.equal(whiteRuns(series(() => 235, 0, 5, 0.1)).length, 1, 'white to the end of the recording');
  assert.equal(whiteRuns(series(() => 16, 0, 5, 0.1)).length, 0);
});

// A sound with a beep of -6 dB every 2 s from 0, silent (-100 dB) between.
const sound = (silentFrom, silentTo) => series((t) => (t >= silentFrom && t < silentTo ? -100 : t % 2 < 0.2 ? -6 : -100), 0, 40, 0.001);

test('silence inside a hidden stretch is judged from 200 ms after it starts', () => {
  const run = { start: 10, end: 20 };
  // A beep at 10 and one at 12: the one at 10.0 to 10.2 is the last of the old sound and is allowed.
  const quiet = sound(10.2, 20);
  assert.deepEqual(failed(judgeSilence('s', quiet, run, { withinMs: 200 })), []);
  // A leak at -55 dB is heard as well: the floor is -60.
  assert.equal(failed(judgeSilence('s', series(() => -55, 0, 40, 0.001), run, { withinMs: 200 })).length, 1);
  assert.deepEqual(failed(judgeSilence('s', series(() => -65, 0, 40, 0.001), run, { withinMs: 200 })), []);
  // A layer that goes on playing is heard at 12.
  assert.equal(failed(judgeSilence('s', sound(0, 0), run, { withinMs: 200 })).length, 1);
  // A beep that ends at 10.3 breaks the 100 ms limit and not the 200 ms one.
  const late = series((t) => (t < 10.3 ? -6 : -100), 0, 40, 0.001);
  assert.deepEqual(failed(judgeSilence('s', late, run, { withinMs: 400 })), []);
  assert.equal(failed(judgeSilence('s', late, run, { withinMs: 200 })).length, 1);
  assert.equal(failed(judgeSilence('s', late, run, { withinMs: 100 })).length, 1);
  // The tail is left out, for a fade that comes in before the picture shows the layer.
  const early = series((t) => (t >= 19.6 ? -6 : -100), 0, 40, 0.001);
  assert.equal(failed(judgeSilence('s', early, run, { withinMs: 200 })).length, 1);
  assert.deepEqual(failed(judgeSilence('s', early, run, { withinMs: 200, tailMs: 600 })), []);
});

test('a cut inside a flash is where the picture turns grey', () => {
  const picture = (greyFrom) => series((t) => (t >= 10 && t < 10.2 && t < greyFrom ? 235 : t >= 10 ? 188 : 16), 0, 20, 1 / 30);
  const run = { start: 10, end: 20 };
  assert.ok(Math.abs(changeInRun(picture(10.1), run) - 10.1) < 0.04);
  // The run is grey from its start: nothing to wait for.
  assert.equal(changeInRun(series((t) => (t >= 10 ? 188 : 16), 0, 20, 1 / 30), run), 10);
  // A flash that goes on past 0.2 s and 2 frames is not waited for.
  assert.equal(changeInRun(series((t) => (t >= 10 ? 235 : 16), 0, 20, 1 / 30), run), 10);
  const judged = (luma, sound) => failed(judgeSilence('s', sound, run, { withinMs: 100, changedAt: changeInRun(luma, run) }));
  // The beep of the flash, 10.0 to 10.18, ends before 100 ms after the grey.
  const beepTo = (end) => series((t) => (t < end ? -10 : -100), 0, 40, 0.001);
  assert.deepEqual(judged(picture(10.1), beepTo(10.18)), []);
  assert.deepEqual(failed(judgeSilence('s', beepTo(10.18), run, { withinMs: 100 })), ['s']);
  assert.deepEqual(judged(picture(10.1), beepTo(10.25)), ['s']);
  // Grey from the second frame: the beep to 10.18 is too late.
  assert.deepEqual(judged(picture(10.03), beepTo(10.18)), ['s']);
  // A beep far into the run.
  assert.deepEqual(judged(picture(10.1), series((t) => (t < 10.18 || (t >= 12 && t < 12.2) ? -10 : -100), 0, 40, 0.001)), ['s']);
  // Grey from the start, sound 150 ms later.
  const grey = series((t) => (t >= 10 ? 188 : 16), 0, 20, 1 / 30);
  assert.deepEqual(judged(grey, series((t) => (t < 10.15 ? -100 : t < 10.3 ? -10 : -100), 0, 40, 0.001)), ['s']);
});

test('a return to the film inside a flash ends the grey where the flash begins', () => {
  // Grey from 10, the film is back at 18 with a flash of 0.2 s: the white run goes on to 18.2.
  const picture = series((t) => (t >= 10 && t < 18 ? 188 : t >= 18 && t < 18.2 ? 235 : 16), 0, 25, 1 / 30);
  const run = { start: 10, end: 18.2 };
  const back = returnInRun(picture, run);
  assert.ok(back <= 18 + 1e-9 && back > 18 - 0.04, `returned at ${back}`);
  // A grey that lasts to the end of the run, and a bright end too long for a flash, end with the run.
  assert.equal(returnInRun(series((t) => (t >= 10 && t < 18 ? 188 : 16), 0, 25, 1 / 30), { start: 10, end: 18 }), 18);
  assert.equal(returnInRun(series((t) => (t >= 10 && t < 17 ? 188 : t >= 17 && t < 18.2 ? 235 : 16), 0, 25, 1 / 30), run), 18.2);
  const judged = (sound, returnedAt) => failed(judgeSilence('s', sound, run, { withinMs: 100, returnedAt }));
  // The beep of the flash that comes back with the film belongs to the film.
  const beep = (from, to) => series((t) => (t >= from && t < to ? -10 : -100), 0, 25, 0.001);
  assert.deepEqual(judged(beep(18.0, 18.2), back), []);
  assert.deepEqual(judged(beep(18.0, 18.2)), ['s']);
  // Sound that starts before the film is back is still sound in the other scene.
  assert.deepEqual(judged(beep(17.9, 18.1), back), ['s']);
  assert.deepEqual(judged(beep(14, 14.2), back), ['s']);
});

test('a fade that starts inside a flash is judged from where the frozen flash dims', () => {
  // The flash shows from 10. The fade starts at 10.1 and holds the flash: 235 dims to 188 over 0.5 s.
  const frozen = (from) => series((t) => (t < 10 ? 16 : t < from ? 235 : t < from + 0.5 ? 235 - (47 * (t - from)) / 0.5 : 188), 0, 20, 1 / 30);
  const run = { start: 10, end: 20 };
  const at = fadeStartInRun(frozen(10.1), run, 500);
  // Never later than the start of the fade plus half of it, as a fade from black crosses the middle.
  assert.ok(at <= 10.1 + 0.25 + 1e-9 && at > 10.1 + 0.25 - 0.07, `judged from ${at}`);
  // A fade from black: the run starts in the middle of it, and that stays.
  const fromBlack = series((t) => (t < 10 ? 16 : t < 10.5 ? 16 + (172 * (t - 10)) / 0.5 : 188), 0, 20, 1 / 30);
  const blackRun = { start: 10.267, end: 20 };
  assert.equal(fadeStartInRun(fromBlack, blackRun, 500), 10.267);
  // A flash that never dims (a white scene) gives the start of the run.
  assert.equal(fadeStartInRun(series((t) => (t >= 10 ? 235 : 16), 0, 20, 1 / 30), run, 500), 10);
  const judged = (sound) => failed(judgeSilence('s', sound, run, { withinMs: 100, changedAt: at }));
  const until = (end) => series((t) => (t >= 10 && t < end ? -10 : -100), 0, 20, 0.001);
  // The beep stops when the fade starts: fine. Today the run start fails it.
  assert.deepEqual(judged(until(10.14)), []);
  assert.deepEqual(failed(judgeSilence('s', until(10.14), run, { withinMs: 100 })), ['s']);
  // Sound 0.4 s into the fade fails, as it does in a fade from black.
  assert.deepEqual(judged(until(10.5)), ['s']);
  assert.deepEqual(failed(judgeSilence('s', series((t) => (t >= 10 && t < 10.5 ? -10 : -100), 0, 20, 0.001), blackRun, { withinMs: 100 })), ['s']);
});

test('a silence on too little sound fails', () => {
  assert.equal(everyOk(judgeSilence('s', series(() => -100, 0, 1, 0.001), { start: 0, end: 1 }, { withinMs: 0 })), false);
  assert.equal(everyOk(judgeMuted('m', series(() => -100, 0, 1, 0.001), 0, 1)), false);
  assert.equal(everyOk(judgeMuted('m', series(() => -100, 0, 5, 0.001), 0, 5)), true);
  assert.equal(everyOk(judgeMuted('m', series((t) => (t > 2 ? -50 : -100), 0, 5, 0.001), 0, 5)), false);
});

test('the level of the beeps follows the wanted one within 1 dB', () => {
  const at = (db) => series((t) => (t % 2 < 0.2 ? db : -100), 0, 20, 0.001);
  const beeps = Array.from({ length: 10 }, (_, i) => i * 2);
  assert.deepEqual(failed(judgeLevel('l', beepPeaks(at(-18), beeps), -18)), []);
  assert.deepEqual(failed(judgeLevel('l', beepPeaks(at(-17.1), beeps), -18)), []);
  assert.deepEqual(failed(judgeLevel('l', beepPeaks(at(-16.8), beeps), -18)), ['l: level of the beeps']);
  assert.deepEqual(failed(judgeLevel('l', beepPeaks(at(-19.2), beeps), -18)), ['l: level of the beeps']);
  assert.equal(everyOk(judgeLevel('l', beepPeaks(at(-100), beeps), -18)), false);
  assert.equal(everyOk(judgeLevel('l', [], -18)), false);
  // Two channels of one file: 6.02 dB more.
  assert.deepEqual(failed(judgeLevel('l', beepPeaks(at(-6 + LIMITS.twiceDb), beeps), -6 + LIMITS.twiceDb)), []);
  assert.equal(everyOk(judgeLevel('l', beepPeaks(at(-6), beeps), -6 + LIMITS.twiceDb)), false);
});

test('a decoder with sound writes an AVI and one without has -an', () => {
  const withSound = '123 ffmpeg -hide_banner -nostdin -i C:\\a\\b -filter_complex [0:V:0]fps=30[v] -map [v] -c:v rawvideo -pix_fmt nv12 -c:a pcm_f32le -f avi pipe:1';
  const silent = '124 ffmpeg -hide_banner -nostdin -an -i C:\\a\\b -vf fps=30 -pix_fmt nv12 -f rawvideo pipe:1';
  const encoder = '125 ffmpeg -f rawvideo -i - -c:v libx264 -f flv rtmp://h/live/key';
  assert.deepEqual(decoderLines([withSound, silent, encoder]), [withSound, silent]);
  assert.equal(usesSound(withSound), true);
  assert.equal(usesSound(silent), false);
  assert.equal(usesSound(`${withSound.replace(' -c:v', ' -an -c:v')}`), false, 'with -an there is no sound');
  assert.equal(isSilentDecoder(silent), true);
  assert.equal(isSilentDecoder(withSound), false);
  assert.deepEqual(failed(judgeDecoders('d', [withSound, encoder], true)), []);
  assert.deepEqual(failed(judgeDecoders('d', [silent, encoder], false)), []);
  assert.deepEqual(failed(judgeDecoders('d', [withSound, silent], true)), ['d']);
  assert.deepEqual(failed(judgeDecoders('d', [withSound], false)), ['d']);
  assert.deepEqual(failed(judgeDecoders('d', [encoder], false)), ['d'], 'no decoder at all is not a pass');
  assert.deepEqual(failed(judgeDecoders('d', [`${withSound}"`], true)), []);
});

test('the thirds are left out of a short part, and its pairs are counted', () => {
  const made = loops(4);
  assert.deepEqual(failed(judgeLoops('x', made.flashes, made.beeps, made.offsets, { minPairs: 3, thirds: false })), []);
  assert.deepEqual(failed(judgeLoops('x', made.flashes, made.beeps, made.offsets, { minPairs: 5, thirds: false })), ['x: flashes matched with a beep']);
  const late = loops(4, () => 17);
  assert.deepEqual(failed(judgeLoops('x', late.flashes, late.beeps, late.offsets, { minPairs: 3, thirds: false })), ['x: mean sound minus picture']);
});

test('the start of a white run is not a flash of the clip', () => {
  const runs = [{ start: 10, end: 16 }];
  assert.deepEqual(withoutRunStarts([2, 4, 10.03, 12.5], runs), [2, 4, 12.5]);
  assert.deepEqual(withoutRunStarts([2, 4, 10.2], runs), [2, 4, 10.2]);
  assert.deepEqual(within([1, 2, 3, 4], 2, 4), [2, 3]);
});

test('decoders are found by pid', () => {
  assert.deepEqual(decoderPids(['12 ffmpeg -an -f rawvideo pipe:1', '13 ffmpeg -f flv rtmp://x/y', '14 ffmpeg -f avi pipe:1']), [12, 14]);
});

test('the steps of a fader, a mute and the way back', () => {
  const steps = (...groups) => groups.flatMap(([db, n]) => Array(n).fill(db));
  const good = steps([-6, 4], [-18, 4], [-100, 4], [-6, 4]);
  assert.deepEqual(failed(judgeSteps('m', good)), []);
  // A beep on a change, at -12 dB under the full level, sits anywhere.
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-12, 1], [-18, 4], [-100, 1], [-100, 4], [-6, 4]))), []);
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-18, 4], [-100, 4]))), ['m: steps of the level']);
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-18, 1], [-100, 4], [-6, 4]))), ['m: steps of the level']);
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 8], [-100, 4], [-6, 4]))), ['m: steps of the level']);
  // 10 dB instead of 12 is a wrong fader; 11 is within the dB of the limit.
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-17, 4], [-100, 4], [-6, 4]))), []);
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-16, 4], [-100, 4], [-6, 4]))), ['m: fader -12 dB']);
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-18, 4], [-100, 4], [-4.5, 4]))), ['m: back at full']);
  assert.deepEqual(failed(judgeSteps('m', steps([-6, 4], [-18, 4], [-100, 4], [-5, 4]))), []);
  assert.equal(everyOk(judgeSteps('m', steps([-100, 12]))), false);
});

// Meters: 15 a second, a beep of 0.2 s every 2 s is 3 readings at -6 dB, the rest is the floor.
const meters = (from, to, { silent = false } = {}) => {
  const events = [];
  for (let at = from; at < to; at += 1000 / 15) {
    const inBeep = !silent && (at % 2000) < 200;
    events.push({ at, db: inBeep ? -6 : -60 });
  }
  return events;
};

test('beeps are runs of readings above the floor, a beep apart', () => {
  const events = meters(0, 10_000);
  assert.equal(beepsInLevels(events, 0, 10_000), 5);
  assert.equal(beepsInLevels(events, 0, 3_000), 2);
  assert.equal(beepsInLevels(events, 5_000, 5_100), 0);
  // One loud reading is one beep, and two close ones are the same.
  assert.equal(beepsInLevels([{ at: 0, db: -6 }, { at: 100, db: -6 }, { at: 900, db: -6 }], 0, 1000), 2);
});

test('the film plays on the meters when beeps come and not when they do not', () => {
  assert.deepEqual(failed(judgeBeepsInLevels('m', meters(0, 10_000), 0, 10_000, 4)), []);
  assert.deepEqual(failed(judgeBeepsInLevels('m', meters(0, 10_000), 0, 10_000, 6)), ['m: beeps in the meters']);
  assert.deepEqual(failed(judgeBeepsInLevels('m', meters(0, 10_000, { silent: true }), 0, 10_000, 4)), ['m: beeps in the meters']);
  // A faint reading (-45 dB) is not a beep.
  const faint = meters(0, 10_000).map((event) => ({ ...event, db: event.db > -60 ? -45 : -60 }));
  assert.deepEqual(failed(judgeBeepsInLevels('m', faint, 0, 10_000, 4)), ['m: beeps in the meters']);
});

test('a hidden film is on the floor with enough readings', () => {
  assert.deepEqual(failed(judgeFloorInLevels('h', meters(0, 6_000, { silent: true }), 0, 6_000)), []);
  assert.deepEqual(failed(judgeFloorInLevels('h', meters(0, 6_000), 0, 6_000)), ['h: meters on the floor']);
  // A leak just over the floor fails, half a dB is allowed for the rounding of the meter.
  assert.deepEqual(failed(judgeFloorInLevels('h', meters(0, 6_000, { silent: true }).map((e) => ({ ...e, db: -59.6 })), 0, 6_000)), []);
  assert.deepEqual(failed(judgeFloorInLevels('h', meters(0, 6_000, { silent: true }).map((e) => ({ ...e, db: -59 })), 0, 6_000)), ['h: meters on the floor']);
  // No readings at all is no proof.
  assert.deepEqual(failed(judgeFloorInLevels('h', [], 0, 6_000)), ['h: meters on the floor']);
  assert.deepEqual(failed(judgeFloorInLevels('h', meters(0, 500, { silent: true }), 0, 500)), ['h: meters on the floor']);
});

// ---------------------------------------------------------------------------------------------
// media-control

test('a held film is a long gap without a flash and without a new beep', () => {
  const flashes = [0, 2, 4, 16, 18];
  const good = judgeHeld('pause', flashes, [0, 2, 4, 16, 18], 10);
  assert.deepEqual(failed(good), []);
  assert.deepEqual(longestGap(flashes), { start: 4, end: 16 });
  // The pause came after 8 s of it only: the gap is too short.
  assert.deepEqual(failed(judgeHeld('pause', [0, 2, 4, 8, 10], [0, 2, 4, 8, 10], 10)), ['pause: picture frozen']);
  // Sound that goes on in the gap is a beep without a flash.
  assert.deepEqual(failed(judgeHeld('pause', flashes, [0, 2, 4, 9, 16, 18], 10)), ['pause: silent while held']);
  // The beep of the last flash may reach into the gap by `hiddenMs`.
  assert.deepEqual(failed(judgeHeld('pause', flashes, [0, 2, 4.1, 16, 18], 10)), []);
  assert.deepEqual(failed(judgeHeld('pause', [3], [], 10)), ['pause: picture frozen']);
});

// A pause cuts a beep: the film froze 0.081 s into it, and the rest sounds after Play. The flash of
// the cut beep began a white run, so the flash list lacks it and the gap starts 2 s early.
const beepsAt = (list) => series((t) => (list.some(([start, length]) => t >= start && t < start + length) ? -10 : -100), 0, 40, 0.001);
const FULL = 0.217;
const cutPair = ({ a = 8, la = 0.081, b = 19.1, lb = 0.13, extra = [] } = {}) => {
  const whole = [0, 2, 4, 6, 21.019, 23.019, ...extra];
  return {
    flashes: [0, 2, 4, 6, 21.019, 23.019],
    beeps: [...whole, a, b].sort((x, y) => x - y),
    sound: beepsAt([...whole.map((at) => [at, FULL]), [a, la], [b, lb]]),
  };
};
const heldCut = (options, withSound = true) => {
  const { flashes, beeps, sound } = cutPair(options);
  return failed(judgeHeld('pause', flashes, beeps, 10, withSound ? { sound } : {}));
};

test('a beep cut by the pause and finished after Play is one beep', () => {
  assert.equal(Math.round(beepLength(beepsAt([[8, 0.081]]), 8) * 1000), 81);
  assert.equal(beepLength(beepsAt([[8, 0.081]]), 9), 0);
  assert.deepEqual(heldCut({}), []);
  // Without the sound the two beeps are sound that went on after the pause, as before.
  assert.deepEqual(heldCut({}, false), ['pause: silent while held']);
});

test('each condition of a cut beep is needed', () => {
  // A full beep in the gap too.
  assert.deepEqual(heldCut({ extra: [10] }), ['pause: silent while held']);
  // The first part is not where the frozen flash was.
  assert.deepEqual(heldCut({ a: 8.5 }), ['pause: silent while held']);
  // The rest does not sit where the resumed film puts it: it would be a restart.
  assert.deepEqual(heldCut({ b: 13 }), ['pause: silent while held']);
  // The first part is not cut: a whole beep in the gap.
  assert.deepEqual(heldCut({ la: 0.2, lb: 0.017, b: 19.219 }), ['pause: silent while held']);
  // The two parts do not add up to one beep.
  assert.deepEqual(heldCut({ lb: 0.17 }), ['pause: silent while held']);
  assert.deepEqual(heldCut({ lb: FULL }), ['pause: silent while held']);
  assert.deepEqual(heldCut({ la: FULL }), ['pause: silent while held']);
  // Within the limit of 20 ms they do.
  assert.deepEqual(heldCut({ lb: 0.14 }), []);
});

test('the held time may be one second short and not more', () => {
  const at = (gap) => judgeHeld('x', [0, gap], [0, gap], 10);
  assert.deepEqual(failed(at(9)), []);
  assert.deepEqual(failed(at(8.9)), ['x: picture frozen']);
});

// A tone of 1 kHz at 48 kHz, amplitude 1000: the steady step is about 131.
const tone = (seconds, from = 0) => Array.from({ length: seconds * 48000 }, (_, i) => 1000 * Math.sin((2 * Math.PI * 1000 * (i + from)) / 48000));

test('the largest step is the one between two neighbours', () => {
  assert.equal(largestStep([0, 3, 4, -10, -9]), 14);
  assert.equal(largestStep([5]), 0);
});

test('a steady tone has no click, a jump of the sound has one', () => {
  const steady = tone(6);
  assert.deepEqual(failed(judgeClick('x', steady, 48000, 0.5, 2)), []);
  // A pause that fades to zero and a resume at the phase where it stopped: no step beyond the tone's.
  // It stops at the crest of a cycle, where the cut is largest.
  const cut = 3 * 48000 + 13;
  const faded = steady.slice(0, cut).concat(new Array(48000).fill(0), steady.slice(4 * 48000));
  const ramp = steady.slice(0, cut).map((v, i, all) => (i >= all.length - 48 ? (v * (all.length - 1 - i)) / 47 : v));
  const withTail = ramp.concat(new Array(48000).fill(0), steady.slice(4 * 48000));
  assert.deepEqual(failed(judgeClick('x', withTail, 48000, 0.5, 2)), []);
  // The same pause without the fade ends the tone at a full value: a click.
  assert.ok(Math.abs(steady[cut - 1]) > 900);
  assert.deepEqual(failed(judgeClick('x', faded, 48000, 0.5, 2)), ['x: largest step of a sample']);
  assert.deepEqual(failed(judgeClick('x', new Array(96000).fill(0), 48000, 0.5, 1)), ['x: steady tone']);
});

test('the click limit is a ratio of the steady step', () => {
  const samples = tone(3);
  const steady = largestStep(samples, 24000, 96000);
  const bump = (ratio) => {
    const copy = [...samples];
    // A step of `ratio` times the steady one, above the tone's own.
    copy[2 * 48000 + 1] = copy[2 * 48000] + steady * ratio;
    return copy;
  };
  assert.deepEqual(failed(judgeClick('x', bump(1.05), 48000, 0.5, 1)), []);
  assert.deepEqual(failed(judgeClick('x', bump(1.3), 48000, 0.5, 1)), ['x: largest step of a sample']);
});

test('latency is the time from the command to the first beep after it', () => {
  const events = [
    { at: 900, db: -10, live: true }, // a beep before the command: not the answer
    { at: 1000, db: -80, live: true },
    { at: 1280, db: -20, live: true },
  ];
  assert.equal(beepLatency(events, 1000), 280);
  assert.deepEqual(failed(judgeLatency('restart', events, 1000, LIMITS.restartMs)), []);
  assert.deepEqual(failed(judgeLatency('stop and play', events, 1000, LIMITS.stopPlayMs)), ['stop and play: command to the first beep']);
  assert.deepEqual(failed(judgeLatency('restart', events.slice(0, 2), 1000, LIMITS.restartMs)), ['restart: command to the first beep']);
});

test('the channel is live while the film plays and not while it is held', () => {
  const readings = (live, n = 10) => Array.from({ length: n }, (_, i) => ({ at: i * 67, db: -80, live }));
  assert.deepEqual(failed(judgeLive('playing', readings(true), 0, 1000, true)), []);
  assert.deepEqual(failed(judgeLive('paused', readings(false), 0, 1000, false)), []);
  assert.deepEqual(failed(judgeLive('paused', readings(true), 0, 1000, false)), ['paused: not live']);
  const one = readings(false);
  one[4].live = true;
  assert.deepEqual(failed(judgeLive('paused', one, 0, 1000, false)), ['paused: not live']);
  assert.deepEqual(failed(judgeLive('paused', readings(false, 3), 0, 1000, false)), ['paused: not live']);
});

test('the decoder after a Play is the one from before the Pause', () => {
  assert.deepEqual(failed(judgePids('play', [10], [10])), []);
  assert.deepEqual(failed(judgePids('play', [10], [11])), ['play: same decoder']);
  assert.deepEqual(failed(judgePids('play', [], [])), ['play: same decoder']);
  assert.deepEqual(failed(judgePids('play', [10, 12], [12, 10])), []);
});

test('media.state lists a film that does not play', () => {
  const films = [{ sourceId: 'a', state: 'paused' }];
  assert.deepEqual(failed(judgeMediaState('x', films, 'a', 'paused')), []);
  assert.deepEqual(failed(judgeMediaState('x', films, 'a', null)), ['x: media.state']);
  assert.deepEqual(failed(judgeMediaState('x', films, 'b', null)), []);
  assert.deepEqual(failed(judgeMediaState('x', films, 'a', 'ended')), ['x: media.state']);
});

test('a switch of the sound must not add a flash or send the film back', () => {
  const steady = [0, 2, 4, 6, 8, 10, 12];
  assert.deepEqual(failed(judgeSwitch('x', steady, 2, 30, 6)), []);
  // A slow start after the switch lengthens one gap, which passes.
  assert.deepEqual(failed(judgeSwitch('x', [0, 2, 4, 6.4, 8.4, 10.4], 2, 30, 6)), []);
  // A blank layer on a white scene is an edge between two flashes.
  assert.deepEqual(failed(judgeSwitch('x', [0, 2, 4, 4.1, 6, 8, 10], 2, 30, 6)), ['x: no flash closer than a loop']);
  // The film went back to its start: the next flash comes early.
  assert.deepEqual(failed(judgeSwitch('x', [0, 2, 4, 5, 7, 9, 11], 2, 30, 6)), ['x: no flash closer than a loop']);
  // Two frames short of the loop pass, three do not (30 fps: 1.9333 s and 1.9 s).
  assert.deepEqual(failed(judgeSwitch('x', [0, 2, 3.934, 5.934, 7.934, 9.934], 2, 30, 5)), []);
  assert.deepEqual(failed(judgeSwitch('x', [0, 2, 3.9, 5.9, 7.9, 9.9], 2, 30, 5)), ['x: no flash closer than a loop']);
  // Too few flashes: a layer that stayed dark.
  assert.deepEqual(failed(judgeSwitch('x', [0, 2], 2, 30, 6)), ['x: flashes of the clip']);
  assert.deepEqual(failed(judgeSwitch('x', [], 2, 30, 6)), ['x: flashes of the clip']);
});
