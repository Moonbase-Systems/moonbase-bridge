// The judging of the `video-sound*` cases of av-check (stage 10, step 8), apart from the stream.
//
// Everything here is a pure function of numbers that av-check read from a recording: flashes and
// beeps, the mean luma of each picture, the peak level of the sound in 1 ms windows, the command
// lines of Bridge's children. The functions return lists of `{ what, measured, limit, ok }`, which
// av-check prints with its own `check`. They run on any machine, so `video-sound.test.mjs` tests the
// limits without Windows, an RTMP server or a Bridge.
//
// A series is `{ times, values }`, as av-check's `readPrints` makes it.

// The limits of section 3.6 of the plan, and of the other cases of section 10.
export const LIMITS = {
  meanMs: 16, // mean of sound minus picture, at 30 fps
  pairMs: 40, // every pair
  thirdsMs: 10, // the mean of the last third against the first third
  countSlack: 1, // flashes and beeps differ by this many at most
  silentDb: -60, // the floor of audio.levels: a silent layer stays under it
  levelDb: 1, // a level follows the fader within this
  twiceDb: 6.02, // two channels of one file: twice the amplitude
  rhythmFrames: 2, // the flashes of a looping clip keep their spacing within this many frames
  hiddenMs: 200, // `video-sound-hidden`: silence this long after the picture is gone
  sceneMs: 100, // `video-sound-scene`: the same for a change of scene (`routingSwitchMs`)
  minSilentMs: 2000, // a silence is judged on at least this much sound
};

const sum = (values) => values.reduce((a, b) => a + b, 0);
export const mean = (values) => (values.length ? sum(values) / values.length : NaN);
export const median = (values) => {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = sorted.length >> 1;
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
};
const f1 = (value) => (Number.isFinite(value) ? value.toFixed(1) : String(value));
const item = (what, measured, limit, ok) => ({ what, measured, limit, ok: Boolean(ok) });

// The values of a series from `from` (inclusive) to `to` (exclusive), in seconds.
export function slice({ times, values }, from, to) {
  const out = [];
  for (let i = 0; i < times.length; i++) if (times[i] >= from && times[i] < to) out.push(values[i]);
  return out;
}

// Sound minus picture, in ms, of every flash that has a beep within `windowSec`, and the times of
// those flashes.
export function pairOffsets(flashes, beeps, windowSec = 0.5) {
  const offsets = [];
  const matched = [];
  for (const flash of flashes) {
    const nearest = beeps.reduce((best, beep) => (Math.abs(beep - flash) < Math.abs(best - flash) ? beep : best), Infinity);
    if (Math.abs(nearest - flash) < windowSec) {
      offsets.push((nearest - flash) * 1000);
      matched.push(flash);
    }
  }
  return { offsets, matched };
}

// `video-sound`: the flashes and beeps of a looping clip. `limits` can only be tightened.
// `options.minPairs`: the pairs a part of a run needs (a whole run needs a flash for every loop but
// one). `options.thirds: false` leaves the drift out, for a part too short to have thirds.
export function judgeLoops(label, flashes, beeps, offsets, options = {}, limits = LIMITS) {
  const n = offsets.length;
  const { minPairs = null, thirds = true } = options;
  const out = [];
  out.push(
    item(
      `${label}: flashes and beeps`,
      `${flashes.length} flashes, ${beeps.length} beeps`,
      `equal +/-${limits.countSlack}, and at least one`,
      flashes.length > 0 && Math.abs(flashes.length - beeps.length) <= limits.countSlack,
    ),
  );
  const need = minPairs ?? Math.max(6, flashes.length - 1);
  out.push(item(`${label}: flashes matched with a beep`, `${n}`, `at least ${need}`, n >= need));
  if (n === 0) return out;
  const average = mean(offsets);
  out.push(item(`${label}: mean sound minus picture`, `${f1(average)} ms`, `+/-${limits.meanMs} ms`, Math.abs(average) <= limits.meanMs));
  const worst = Math.max(...offsets.map(Math.abs));
  out.push(item(`${label}: every pair`, `worst ${f1(worst)} ms`, `+/-${limits.pairMs} ms`, worst <= limits.pairMs));
  const third = Math.floor(n / 3);
  if (!thirds) return out;
  if (third >= 2) {
    const drift = mean(offsets.slice(n - third)) - mean(offsets.slice(0, third));
    out.push(item(`${label}: last third against the first`, `${f1(drift)} ms`, `+/-${limits.thirdsMs} ms`, Math.abs(drift) <= limits.thirdsMs));
  } else {
    out.push(item(`${label}: last third against the first`, `${n} pairs`, 'at least 6 pairs', false));
  }
  return out;
}

// The flashes of the clip: the rising edges of the picture, without those that start a white run.
// A hidden layer or a white scene is a rising edge too, and no flash of the clip.
export function withoutRunStarts(edges, runs, slackSec = 0.1) {
  return edges.filter((edge) => !runs.some((run) => Math.abs(edge - run.start) < slackSec));
}

// The flashes and beeps of `from` to `to` seconds.
export function within(times, from, to) {
  return times.filter((time) => time >= from && time < to);
}

// The flashes of a looping clip come at the period of the loop. A restart of the clip shows as a
// gap that is off by far more than a frame.
export function judgeRhythm(label, flashes, fps, limits = LIMITS) {
  const gaps = flashes.slice(1).map((time, i) => (time - flashes[i]) * 1000);
  if (gaps.length < 3) return [item(`${label}: rhythm of the flashes`, `${gaps.length} gaps`, 'at least 3', false)];
  const spread = Math.max(...gaps) - Math.min(...gaps);
  const allowed = (limits.rhythmFrames * 1000) / fps;
  return [item(`${label}: rhythm of the flashes`, `gaps ${f1(Math.min(...gaps))} to ${f1(Math.max(...gaps))} ms`, `within ${f1(allowed)} ms of each other`, spread <= allowed)];
}

// The stretches where the mean luma of the picture is above `high` for at least `minSeconds`: the
// white scene, or the white background of a scene whose layer is hidden. The 0.2 s flash of the clip
// is far shorter.
export function whiteRuns({ times, values }, high = 126, minSeconds = 1) {
  const runs = [];
  let start = null;
  const close = (end) => {
    if (start !== null && end - start >= minSeconds) runs.push({ start, end });
    start = null;
  };
  for (let i = 0; i < values.length; i++) {
    if (values[i] > high) start ??= times[i];
    else close(times[i]);
  }
  close(times.at(-1) ?? 0);
  return runs;
}

// The sound under `silentDb` from `withinMs` after the run starts until `tailMs` before it ends.
export function judgeSilence(label, sound, run, { withinMs, tailMs = 0 }, limits = LIMITS) {
  const part = slice(sound, run.start + withinMs / 1000, run.end - tailMs / 1000);
  const loudest = part.reduce((a, b) => Math.max(a, b), -Infinity);
  return [
    item(
      label,
      `${f1(loudest)} dB at most in ${part.length} ms`,
      `under ${limits.silentDb} dB, from ${withinMs} ms after the picture changed, at least ${limits.minSilentMs} ms`,
      part.length >= limits.minSilentMs && loudest < limits.silentDb,
    ),
  ];
}

// The loudest 1 ms window of the sound within 0.2 s of each beep: the level of the clip. `beeps` that
// have no sound in them give -Infinity.
export function beepPeaks(sound, beeps) {
  return beeps.map((beep) => slice(sound, beep - 0.02, beep + 0.22).reduce((a, b) => Math.max(a, b), -Infinity));
}

// The level of the beeps in a part of the recording against `wanted` dB.
export function judgeLevel(label, peaks, wanted, limits = LIMITS) {
  if (peaks.length < 2) return [item(`${label}: level of the beeps`, `${peaks.length} beeps`, 'at least 2', false)];
  const level = median(peaks);
  return [item(`${label}: level of the beeps`, `${f1(level)} dB`, `${f1(wanted)} +/-${limits.levelDb} dB`, Math.abs(level - wanted) <= limits.levelDb)];
}

// A beep part that must be silent: no beep above the floor.
export function judgeMuted(label, sound, from, to, limits = LIMITS) {
  const part = slice(sound, from, to);
  const loudest = part.reduce((a, b) => Math.max(a, b), -Infinity);
  return [item(label, `${f1(loudest)} dB at most in ${part.length} ms`, `under ${limits.silentDb} dB, at least ${limits.minSilentMs} ms`, part.length >= limits.minSilentMs && loudest < limits.silentDb)];
}

// The children of Bridge that decode a video: their command line ends with `pipe:1`.
export function decoderLines(lines) {
  return lines.filter((line) => line.trim().replace(/"$/, '').endsWith('pipe:1'));
}

// A decoder with sound writes an AVI of picture and sound. One without sound has `-an`.
export const usesSound = (line) => /\s-f\s+avi\s+"?pipe:1"?\s*$/.test(line) && !/\s-an(\s|$)/.test(line);
export const isSilentDecoder = (line) => /\s-an(\s|$)/.test(line) && !/\s-f\s+avi(\s|$)/.test(line);

export function judgeDecoders(label, lines, wantSound) {
  const decoders = decoderLines(lines);
  const ok = decoders.length >= 1 && decoders.every((line) => (wantSound ? usesSound(line) : isSilentDecoder(line)));
  return [item(label, `${decoders.length} decoders, ${decoders.filter(usesSound).length} with sound`, wantSound ? 'at least 1, all with sound (-f avi)' : 'at least 1, all with -an and no sound', ok)];
}

// The `PID command line` lines that are decoders, as their PIDs.
export function decoderPids(lines) {
  return decoderLines(lines).map((line) => Number(/^\s*(\d+)\s/.exec(line)?.[1]));
}

// `video-sound-mixer`: the level of each beep, in the order of the flashes, goes from the full level
// to 12 dB under it, to silence, and back to the full level. Each step holds at least two beeps, and
// a beep that falls on a step may be anywhere in between. `peaks` are in dB, silence is under the floor.
export function judgeSteps(label, peaks, limits = LIMITS) {
  const loud = peaks.filter((peak) => peak > limits.silentDb).reduce((a, b) => Math.max(a, b), -Infinity);
  if (!Number.isFinite(loud)) return [item(`${label}: steps of the level`, `${peaks.length} beeps, none audible`, 'full, -12 dB, silent, full', false)];
  const kind = (peak) => (peak <= limits.silentDb ? 'silent' : Math.abs(peak - loud) <= 3 ? 'full' : Math.abs(peak - (loud - 12)) <= 3 ? '-12 dB' : 'other');
  const runs = [];
  for (const peak of peaks) {
    const name = kind(peak);
    if (runs.at(-1)?.name === name) runs.at(-1).peaks.push(peak);
    else runs.push({ name, peaks: [peak] });
  }
  // One beep between two steps may sit on the change.
  const steps = runs.filter((run) => !(run.name === 'other' && run.peaks.length === 1));
  const merged = [];
  for (const run of steps) {
    if (merged.at(-1)?.name === run.name) merged.at(-1).peaks.push(...run.peaks);
    else merged.push({ name: run.name, peaks: [...run.peaks] });
  }
  const names = merged.map((run) => `${run.name} x${run.peaks.length}`);
  const want = ['full', '-12 dB', 'silent', 'full'];
  const shape = merged.length === 4 && merged.every((run, i) => run.name === want[i] && run.peaks.length >= 2);
  const out = [item(`${label}: steps of the level`, names.join(', '), 'full, -12 dB, silent, full, two beeps or more each', shape)];
  if (!shape) return out;
  const [full, low, , back] = merged.map((run) => median(run.peaks));
  out.push(item(`${label}: fader -12 dB`, `${f1(low - full)} dB`, `-12 +/-${limits.levelDb} dB`, Math.abs(low - full + 12) <= limits.levelDb));
  out.push(item(`${label}: back at full`, `${f1(back - full)} dB`, `0 +/-${limits.levelDb} dB`, Math.abs(back - full) <= limits.levelDb));
  return out;
}

// ---------------------------------------------------------------------------------------------
// `video-sound-idle`: the meters of the film's channel, read from audio.levels with no stream.
// An event is `{ at, db }`, `at` in milliseconds on one clock, `db` the peak of the channel.

// How many beeps the events between `from` and `to` hold: runs of events above `aboveDb`, a
// beep apart (the meters come about 15 times a second, so one beep of 0.2 s is a few events).
export function beepsInLevels(events, from, to, aboveDb = LIMITS.silentDb + 20, gapMs = 500) {
  let count = 0;
  let last = -Infinity;
  for (const event of events) {
    if (event.at < from || event.at >= to || event.db <= aboveDb) continue;
    if (event.at - last > gapMs) count++;
    last = event.at;
  }
  return count;
}

// The channel rises well above the floor on each beep: at least `minBeeps` of them, each over -40 dB
// (20 dB over the floor).
export function judgeBeepsInLevels(label, events, from, to, minBeeps, limits = LIMITS) {
  const part = events.filter((event) => event.at >= from && event.at < to);
  const beeps = beepsInLevels(events, from, to);
  const loudest = part.reduce((a, event) => Math.max(a, event.db), -Infinity);
  return [
    item(
      `${label}: beeps in the meters`,
      `${beeps} beeps in ${part.length} readings, loudest ${f1(loudest)} dB`,
      `at least ${minBeeps}, each over ${limits.silentDb + 20} dB`,
      beeps >= minBeeps,
    ),
  ];
}

// The channel stays on the floor: enough readings, none above `silentDb` (plus half a dB).
export function judgeFloorInLevels(label, events, from, to, limits = LIMITS) {
  const part = events.filter((event) => event.at >= from && event.at < to);
  const loudest = part.reduce((a, event) => Math.max(a, event.db), -Infinity);
  return [
    item(
      `${label}: meters on the floor`,
      `${part.length} readings, loudest ${f1(loudest)} dB`,
      `at least 15 readings, none over ${limits.silentDb + 0.5} dB`,
      part.length >= 15 && loudest <= limits.silentDb + 0.5,
    ),
  ];
}
