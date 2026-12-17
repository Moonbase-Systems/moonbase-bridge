// Judging for the recording extras of av-check: the numbers of `runtime.stats.recording` (contract
// 1.13), the suspended recorder, and the Explorer windows of `recording.openFolder`. Pure functions:
// `av-check.mjs` collects the samples and runs the processes, and this file only decides, so the
// limits are tested on Linux (`recording-checks.test.mjs`).

export const GIB = 1024 ** 3;

export const LIMITS = {
  // `record`: `freeBytes` against what the file system says at the end of the recording. The file
  // grows by a few MB in 20 s; other programs may write too, so a GiB is the margin.
  freeBytes: GIB,
  // `record`: no sample later than this after `recording.state` is `idle`. One may be on its way.
  quietAfterIdleMs: 2000,
  // `record`: the samples of a recording come once a second. This many fewer than the seconds that
  // passed are allowed for the first and the last tick.
  missedSamples: 2,
  // `record-stalled`: the error after the suspend of the recorder. 15 s of a file that does not grow,
  // up to a tick to see it, and the grace of 15 s that the recorder gives `q` before it kills.
  stallErrorMs: 34000,
};

const item = (what, measured, limit, ok) => ({ what, measured, limit, ok });

// The samples of `log` (`{ at, payload }`) between `from` and `to` (ms, inclusive).
export const samplesBetween = (log, from, to) => log.filter((sample) => sample.at >= from && sample.at <= to);

// The same, as the `recording` numbers, for the samples that have them.
export const recordingNumbers = (log, from, to) =>
  samplesBetween(log, from, to)
    .filter((sample) => sample.payload.recording)
    .map((sample) => sample.payload.recording);

const isNumber = (value) => typeof value === 'number' && Number.isFinite(value);

// A recording without a stream: a sample every second with the numbers of the recorder, and none of
// the stream's. `freeNow` is what the file system says now.
export function judgeRecordSamples(label, log, from, to, freeNow) {
  const inWindow = samplesBetween(log, from, to);
  const recording = recordingNumbers(log, from, to);
  const wanted = Math.max(1, Math.floor((to - from) / 1000) - LIMITS.missedSamples);
  const items = [item(`${label}: samples with recording`, `${recording.length} of ${inWindow.length}`, `at least ${wanted}, all with recording`, recording.length >= wanted && recording.length === inWindow.length)];
  const sizes = recording.map((r) => r.bytes).filter(isNumber);
  const grows = sizes.length >= 2 && sizes.at(-1) > sizes[0] && sizes.every((size, i) => i === 0 || size >= sizes[i - 1]);
  items.push(item(`${label}: bytes grow`, sizes.length ? `${sizes[0]} to ${sizes.at(-1)}` : 'none', 'larger at the end, never smaller', grows));
  const skipped = recording.map((r) => r.skippedFrames).filter(isNumber);
  items.push(item(`${label}: skippedFrames`, skipped.length ? `${Math.max(...skipped)} at most` : 'none reported', '0', skipped.length > 0 && skipped.every((n) => n === 0)));
  const streamOnly = inWindow.filter((sample) => ['fps', 'bitrateKbps', 'speed', 'droppedFrames', 'encoderSkippedFrames'].some((key) => sample.payload[key] !== null && sample.payload[key] !== undefined));
  items.push(item(`${label}: stream fields while only a recording runs`, `${streamOnly.length} samples with a value`, 'null in all', streamOnly.length === 0));
  const free = recording.map((r) => r.freeBytes).filter(isNumber).at(-1);
  const gap = isNumber(free) && isNumber(freeNow) ? Math.abs(free - freeNow) : NaN;
  items.push(item(`${label}: freeBytes`, isNumber(free) ? `${free} (file system ${freeNow})` : 'none', `within ${LIMITS.freeBytes} of the file system`, gap <= LIMITS.freeBytes));
  return items;
}

// No sample after the recording ended, apart from one that was on its way.
export function judgeQuietAfter(label, log, idleAt, until) {
  const late = log.filter((sample) => sample.at > idleAt + LIMITS.quietAfterIdleMs && sample.at <= until);
  return [item(`${label}: samples after idle`, `${late.length} later than ${LIMITS.quietAfterIdleMs} ms after idle`, 'none', late.length === 0)];
}

// `record-stream`: `recording` is set in the window of a file and null in the gap between files.
export function judgeRecordingWindow(label, log, from, to, set) {
  const inWindow = samplesBetween(log, from, to);
  const wrong = inWindow.filter((sample) => (sample.payload.recording ? !set : set));
  return [item(label, `${inWindow.length - wrong.length} of ${inWindow.length} samples`, `${set ? 'recording set' : 'recording null'} in all, at least one`, inWindow.length > 0 && wrong.length === 0)];
}

// The PowerShell command that suspends (or resumes) ONE process by its PID: `NtSuspendProcess` on a
// handle of that process. Nothing else is touched, and a PID that is not a whole number is refused.
export function suspendCommand(pid, resume = false) {
  if (!Number.isInteger(pid) || pid <= 0) throw new Error(`not a PID: ${pid}`);
  const call = resume ? 'NtResumeProcess' : 'NtSuspendProcess';
  return (
    `Add-Type -Namespace Native -Name Nt -MemberDefinition '[DllImport("ntdll.dll")] public static extern int ${call}(System.IntPtr handle);'; ` +
    `$p = Get-Process -Id ${pid} -ErrorAction Stop; ` +
    `[Console]::Out.WriteLine('{0} {1}', '${call}', [Native.Nt]::${call}($p.Handle)); [Console]::Out.WriteLine('end')`
  );
}

// `NtSuspendProcess NN`: the status is 0 when it worked.
export const suspendWorked = (lines) => lines.some((line) => /^Nt(Suspend|Resume)Process 0$/.test(line.trim()));

// What the error of the stalled recorder says, and when it came.
export function judgeStall(label, failed, suspendedAt) {
  const error = failed?.payload.error;
  const ms = failed ? failed.at - suspendedAt : NaN;
  return [
    item(`${label}: recording.state error after the suspend`, failed ? `${Math.round(ms)} ms` : 'never', `within ${LIMITS.stallErrorMs} ms`, ms <= LIMITS.stallErrorMs),
    item(`${label}: what it says`, `code=${error?.code} reason=${error?.details?.reason}`, 'recording_failed, write_failed', error?.code === 'recording_failed' && error?.details?.reason === 'write_failed'),
  ];
}

// The lines `HWND path` of the open Explorer windows (Shell.Application). A line without both is skipped.
export function parseShellWindows(lines) {
  return lines
    .map((line) => /^(\d+) (.+)$/.exec(line.trim()))
    .filter(Boolean)
    .map((match) => ({ hwnd: Number(match[1]), path: match[2].trim() }));
}

const pathKey = (p, caseInsensitive) => {
  const plain = p.replace(/^\\\\\?\\/, '').replace(/[\\/]+$/, '');
  return caseInsensitive ? plain.toLowerCase() : plain;
};

// The windows in `after` that were not in `before` and show `folder`.
export function newWindowsAt(before, after, folder, caseInsensitive = true) {
  const known = new Set(before.map((window) => window.hwnd));
  const want = pathKey(folder, caseInsensitive);
  return after.filter((window) => !known.has(window.hwnd) && pathKey(window.path, caseInsensitive) === want);
}

// Two requests, one new window at our folder.
export function judgeOpened(label, opened, requests) {
  return [item(`${label}: new Explorer windows at our folder`, `${opened.length} after ${requests} requests`, '1', opened.length === 1)];
}

// A refused command: the message of `Client.request` carries the error as JSON.
export function judgeRefusal(label, message, code, reason) {
  const text = message ?? '';
  const ok = text.includes(`"code":"${code}"`) && text.includes(`"reason":"${reason}"`);
  return [item(label, ok ? `${code}, ${reason}` : text || 'accepted', `${code}, ${reason}`, ok)];
}
