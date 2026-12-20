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
  // `media-control` (stage 10, media.control). Starting values: the owner tightens them on Windows.
  clickRatio: 1.1, // the largest step of a sample, at a pause, a resume or a restart, against the steady tone
  restartMs: 500, // restart: from the command to the first beep of the film in audio.levels
  stopPlayMs: 100, // stop, then play: the same
  heldSlackSec: 1, // a held film shows no flash for the time it was held, less this
  liveReadings: 5, // `live` is judged on at least this many audio.levels readings
  // `media-control-switch`: the sound of a playing film switched on and off.
  switchFrames: 2, // two flashes are at least a loop apart, less this many frames
  // A pause that cuts a beep: its two parts add up to the whole beep within this.
  cutBeepMs: 20,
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

// The sound under `silentDb` from `withinMs` after the picture changed until `tailMs` before it ends.
// `changedAt` is when the picture changed, `run.start` unless the run began inside a flash (`changeInRun`).
// `returnedAt` is when the film came back, `run.end` unless a flash came back with it (`returnInRun`).
export function judgeSilence(label, sound, run, { withinMs, tailMs = 0, changedAt = run.start, returnedAt = run.end }, limits = LIMITS) {
  const part = slice(sound, changedAt + withinMs / 1000, returnedAt - tailMs / 1000);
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

// How long the beep that starts at `start` lasts, in seconds: the samples above `floorDb` from its
// first one, found within 20 ms before to 50 ms after `start`. 0 when the sound has no beep there.
export function beepLength({ times, values }, start, floorDb = -40) {
  let i = times.findIndex((time) => time >= start - 0.02);
  if (i < 0) return 0;
  while (i < times.length && times[i] <= start + 0.05 && values[i] <= floorDb) i++;
  if (i >= times.length || times[i] > start + 0.05) return 0;
  let end = i;
  while (end < times.length && values[end] > floorDb) end++;
  return (times[Math.min(end, times.length - 1)] - times[i]);
}

// Where the picture of a white run turns into something else, when the run begins with a flash of
// the clip. A flash is brighter than the scene it is cut away to (235 against 188 for the grey
// scene of `video-sound-scene`'s cut), so the cut is the first sample at or below `flashAbove`, at
// most 0.2 s and two frames after the start. A run that does not begin with a flash, or whose
// brightness does not drop in that time, changes at its start.
export function changeInRun({ times, values }, run, flashAbove = 212) {
  const first = times.findIndex((time) => time >= run.start);
  if (first < 0 || values[first] <= flashAbove) return run.start;
  const step = times.length > 1 ? times[1] - times[0] : 0;
  const latest = run.start + 0.2 + 2 * step + 1e-9;
  for (let i = first + 1; i < times.length && times[i] <= latest; i++) {
    if (values[i] <= flashAbove) return times[i];
  }
  return run.start;
}

// Where the film comes back at the end of a white run, when it comes back with a flash: the run then
// goes on through the flash, brighter than the grey scene, and the flash's beep is the film's. The
// return is the first sample of that bright end, when it lasts at most 0.2 s and two frames. A run that
// does not end bright, or ends bright for longer, ends at its end.
export function returnInRun({ times, values }, run, flashAbove = 212) {
  const inside = [];
  for (let i = 0; i < times.length; i++) if (times[i] >= run.start && times[i] < run.end) inside.push(i);
  if (!inside.length || values[inside.at(-1)] <= flashAbove) return run.end;
  const step = times.length > 1 ? times[1] - times[0] : 0;
  let k = inside.length - 1;
  while (k > 0 && values[inside[k - 1]] > flashAbove) k--;
  if (k === 0) return run.end;
  const back = times[inside[k]];
  return run.end - back <= 0.2 + 2 * step + 1e-9 ? back : run.end;
}

// When to judge the silence of a fade into the grey scene from. A fade from black crosses the middle
// of the grey half way through, and the run starts there. A fade that starts inside a flash holds the
// flash, and the white run starts with the flash, earlier than the fade: then the fade starts a frame
// before the held flash dims by more than `dropBy`, and the silence is judged from half way through
// the fade after that, as for a fade from black. A flash that does not dim within 0.2 s, two frames and
// the fade gives the start of the run.
export function fadeStartInRun({ times, values }, run, fadeMs, flashAbove = 212, dropBy = 2) {
  const first = times.findIndex((time) => time >= run.start);
  if (first < 0 || values[first] <= flashAbove) return run.start;
  const step = times.length > 1 ? times[1] - times[0] : 0;
  const latest = run.start + 0.2 + 2 * step + fadeMs / 1000 + 1e-9;
  for (let i = first + 1; i < times.length && times[i] <= latest && times[i] < run.end; i++) {
    if (values[i] < values[first] - dropBy) return Math.max(run.start, times[i] - step) + fadeMs / 2000;
  }
  return run.start;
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

// ---------------------------------------------------------------------------------------------
// `media-control`: pause, stop, restart and play of a film, and `media-control-hold`.

// The longest stretch of the recording where the clip does not flash, between two flashes. A film
// that is held shows its frame, so a held clip is a long gap. Returns `{ start, end }` or null.
export function longestGap(flashes) {
  let best = null;
  for (let i = 1; i < flashes.length; i++) {
    const gap = { start: flashes[i - 1], end: flashes[i] };
    if (!best || gap.end - gap.start > best.end - best.start) best = gap;
  }
  return best;
}

// A film held for `holdSeconds`: the picture shows no flash for that long and no beep starts in it
// (the beep of a flash that came with the pause may last `hiddenMs` into it). A beep that starts
// without a flash is sound that went on after the pause.
//
// A pause in the middle of a flash cuts its beep: the film froze `la` seconds into it and the rest
// sounds after Play. The flash begins a white run, so `withoutRunStarts` took it away and the gap
// starts a period early. With `sound`, two beeps `a` and `b` in the gap are the two parts of one cut
// beep when: `a` sits where the frozen flash was (a period after the gap starts); `a` is shorter than
// a whole beep; the two add up to a whole beep within `cutBeepMs`; and `b` sits where the film that
// resumed puts it (a period less `la` before the gap ends), so the film did not start again.
export function judgeHeld(label, flashes, beeps, holdSeconds, { sound = null } = {}, limits = LIMITS) {
  const gap = longestGap(flashes);
  const need = holdSeconds - limits.heldSlackSec;
  const length = gap ? gap.end - gap.start : 0;
  const out = [item(`${label}: picture frozen`, `${f1(length)} s without a flash`, `at least ${f1(need)} s`, length >= need)];
  if (!gap) return out;
  const inGap = (beep) => beep > gap.start + limits.hiddenMs / 1000 && beep < gap.end - 0.05;
  const inside = beeps.filter(inGap);
  let measured = `${inside.length} beeps in the gap`;
  let silent = inside.length === 0;
  if (sound && inside.length === 2) {
    const [a, b] = inside;
    const periods = flashes.slice(1).map((time, i) => time - flashes[i]);
    periods.splice(periods.indexOf(gap.end - gap.start), 1);
    const wholes = beeps.filter((beep) => !inGap(beep)).map((beep) => beepLength(sound, beep)).filter((long) => long > 0);
    if (periods.length > 0 && wholes.length > 0) {
      const period = median(periods);
      const full = median(wholes);
      const la = beepLength(sound, a);
      const lb = beepLength(sound, b);
      const pairMs = limits.pairMs / 1000;
      const cutMs = limits.cutBeepMs / 1000;
      const cut =
        Math.abs(a - (gap.start + period)) <= pairMs &&
        la < full - cutMs &&
        Math.abs(la + lb - full) <= cutMs &&
        Math.abs(gap.end - b - (period - la)) <= pairMs;
      if (cut) {
        silent = true;
        measured = `0 beeps in the gap, one beep cut by the pause (${f1(la * 1000)} ms, then ${f1(lb * 1000)} ms after Play)`;
      }
    }
  }
  out.push(item(`${label}: silent while held`, measured, `none from ${limits.hiddenMs} ms after the pause`, silent));
  return out;
}

// The largest difference between two samples next to each other.
export function largestStep(samples, from = 0, to = samples.length) {
  let largest = 0;
  for (let i = Math.max(1, from); i < Math.min(to, samples.length); i++) {
    largest = Math.max(largest, Math.abs(samples[i] - samples[i - 1]));
  }
  return largest;
}

// A steady tone has a largest step of its own (amplitude times 2 pi over its samples per cycle). A
// click is a step beyond it. The tone is steady in `[steadyFrom, steadyTo)` seconds; every step of
// the recording after `steadyTo` is held to `clickRatio` times the steady one.
export function judgeClick(label, samples, rate, steadyFrom, steadyTo, limits = LIMITS) {
  const steady = largestStep(samples, Math.round(steadyFrom * rate), Math.round(steadyTo * rate));
  if (steady === 0) return [item(`${label}: steady tone`, 'no tone before the first command', 'a tone', false)];
  const worst = largestStep(samples, Math.round(steadyTo * rate));
  return [
    item(
      `${label}: largest step of a sample`,
      `${f1(worst / steady)}x the steady tone (${f1(steady)} to ${f1(worst)})`,
      `at most ${limits.clickRatio}x`,
      worst <= steady * limits.clickRatio,
    ),
  ];
}

// The time from a command to the first beep of the film in audio.levels. Events are
// `{ at, db, live }`; `sentAt` is on the same clock. NaN when no beep came after it.
export function beepLatency(events, sentAt, aboveDb = LIMITS.silentDb + 20) {
  const first = events.find((event) => event.at >= sentAt && event.db > aboveDb);
  return first ? first.at - sentAt : NaN;
}

export function judgeLatency(label, events, sentAt, limitMs) {
  const latency = beepLatency(events, sentAt);
  return [item(`${label}: command to the first beep`, Number.isFinite(latency) ? `${f1(latency)} ms` : 'no beep', `under ${limitMs} ms`, latency < limitMs)];
}

// The channel of a film is live (or not) in every reading between `from` and `to`.
export function judgeLive(label, events, from, to, wantLive, limits = LIMITS) {
  const part = events.filter((event) => event.at >= from && event.at < to);
  const wrong = part.filter((event) => event.live !== wantLive).length;
  return [
    item(
      `${label}: ${wantLive ? 'live' : 'not live'}`,
      `${wrong} of ${part.length} readings are ${wantLive ? 'not live' : 'live'}`,
      `none, at least ${limits.liveReadings} readings`,
      part.length >= limits.liveReadings && wrong === 0,
    ),
  ];
}

// The decoders after a Play are the ones from before the Pause: a held film is not decoded again.
export function judgePids(label, before, after) {
  const same = before.length > 0 && before.length === after.length && [...before].sort().join() === [...after].sort().join();
  return [item(`${label}: same decoder`, `${before.join(',') || 'none'} then ${after.join(',') || 'none'}`, 'the same, at least one', same)];
}

// What the last media.state says of a source: `state` is paused, stopped or ended, or null when
// the film plays and is not listed.
export function judgeMediaState(label, films, sourceId, state) {
  const listed = films.find((film) => film.sourceId === sourceId)?.state ?? null;
  return [item(`${label}: media.state`, listed ?? 'not listed (plays)', state ?? 'not listed (plays)', listed === state)];
}

// `media-control-switch`: a film that loops with `periodSec` between its flashes, while its sound is
// switched on and off. A switch must not blank the layer (the white scene behind it adds a rising
// edge) and must not send the film back to its start (the next flash comes early). Both shorten a
// gap, so no gap may be shorter than the loop less `switchFrames` frames. A start that is slow only
// lengthens a gap, which is not judged here: `longest` is only reported.
export function judgeSwitch(label, flashes, periodSec, fps, minFlashes, limits = LIMITS) {
  const gaps = flashes.slice(1).map((time, i) => time - flashes[i]);
  const out = [item(`${label}: flashes of the clip`, `${flashes.length}`, `at least ${minFlashes}`, flashes.length >= minFlashes)];
  if (gaps.length === 0) return out;
  const allowed = periodSec - limits.switchFrames / fps;
  const shortest = Math.min(...gaps);
  const longest = Math.max(...gaps);
  out.push(
    item(
      `${label}: no flash closer than a loop`,
      `shortest gap ${f1(shortest * 1000)} ms (longest ${f1(longest * 1000)} ms)`,
      `at least ${f1(allowed * 1000)} ms`,
      shortest >= allowed,
    ),
  );
  return out;
}
