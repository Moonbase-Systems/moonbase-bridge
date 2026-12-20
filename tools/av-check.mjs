// Automated check of audio files and overlay sounds on a live stream (stage 9, steps J and K).
//
// It runs on the Windows PC with the Windows Node (22 or later: it has a global `WebSocket`),
// because WSL cannot reach the Windows loopback. `just av-check-win` builds Bridge, copies
// everything into %LOCALAPPDATA%/MoonBase/Bridge/av-check and starts this file there.
//
//   node av-check.mjs --rtmp rtmp://HOST:1935/live [--minutes N] [--fps N] [--size WxH] [case ...]
//
//   Without a name these cases run, in about 11 minutes: file, file-missing, overlay,
//   overlay-policy, routing, ffmpeg-killed, sync, sync-effects, sync-offset, fade, and then, in
//   about 5 more, the recordings of step R10: record, record-stream, record-rtmp-killed,
//   record-killed, record-stalled, record-bridge-killed, record-profile. By name only: sync-long,
//   record-long and open-folder.
//   The sync cases and the record cases start Bridge with `--av-sync-test`, also for the cases
//   before them: its devices open only when a document names them. `--minutes` is the length of
//   `file` (1) and of `sync-long` and `record-long` (3 or more), `--fps` runs one frame rate of the
//   sync cases and the record cases, `--size` is the picture of `sync-long`, `record-long` and the
//   record cases (320x180).
//
//   The soak of the milestone: sync-long --minutes 120 --fps 30 --size 1920x1080. It records one
//   minute at the start, in the middle and at the end, and reads the memory, handles and CPU of
//   its own Bridge and ffmpeg once a minute. From 30 minutes on it also checks that they stay flat.
//   `record-long` is the same soak with a recording of the Program for the whole time as well: the
//   file is measured for sync in the same three places once it is finished, and its size is
//   given in GB per hour. Its numbers for 1080p30 and 1080p60 (`--fps 60`) are the ones that
//   decide whether the quality values of the recording stay; `record --size 1920x1080 --fps 60`
//   prints the CPU of the recorder, the speed of the file and its GB per hour in 20 s.
//
//   The benchmark of the setup wizard (stage 10, step B) has three cases that run without names, in about
//   a minute with one encoder (8.5 s more for each other one): `bench` (a whole run, a socket that joins in the
//   middle and one after the end, a second start, a cancel, a cancel without a run, the last socket leaving),
//   `bench-preempt` (a real stream start and a real recording start end a running benchmark, answer without a
//   delay and work) and `bench-refuse` (no benchmark during a recording or a stream, which are not disturbed).
//   They print the measured numbers as INFO. `bench-preempt` and `bench-refuse` need `recording` as well;
//   every one says FAIL when Bridge does not advertise `benchmark`.
//
//   `browser` (stage 10, browser source, step S7; by name only until S8 and S9 exist) shows a page of its own
//   little server on 127.0.0.1 (a random token in the address, no sound, nothing from outside) on Program and
//   on RTMP, over a scene of a known colour: opaque patches (+/-12 levels), a half transparent one, an empty
//   place, and a counter in black and white cells whose changes are the different pictures a second (at least
//   95 % of the Program rate; `/program.mjpeg` gives 15 at most). Then away and back without a reload, the
//   token in Bridge's logs (none), a reload on return with `refreshOnActivate` and a killed page process
//   (both judged, and marked "waits for S8" or "waits for S9" in their line while they fail), and the
//   browser processes below our Bridge after it was ended (none). The judging is in browser-check.mjs, with
//   tests. `--mutation opaque-page` makes the page background white and must fail the patch checks. It
//   writes a picture of Program and of the stream into `evidence` beside the script.
//
//   `--monitor` starts Bridge without `--no-monitor`, so that its monitor plays (on the default output:
//   the speakers of the PC). Without it nothing sounds. Meant for `video-sound-idle`.
//
//   The sound of video layers (stage 10, step 8) has nine cases that run without names, in about 11
//   minutes: video-sound-idle (no stream, recording or monitor: the film's meters must still move, then
//   the stream starts), video-sound (a 2 s clip with sound in a loop for a minute), video-sound-fps (the same at the
//   rate of `--fps`, 60 without it, with a project update in the middle), video-sound-uneven (sound of
//   1.5 s and of 2.5 s with 2 s of picture; it needs ffmpeg 8 or later in Bridge), video-sound-hidden,
//   video-sound-scene (by a cut and by a fade), video-sound-twice, video-sound-mixer and video-sound-off.
//   `video-sound-long` is the soak of `sync-long` with such a clip, by name only. Their judging is in
//   video-sound.mjs (beside this file), which has tests that run without Windows. Each says FAIL when
//   Bridge does not advertise `visual_audio`.
//
//   `media.control` (stage 10) has five cases that run without names, in about 6 minutes:
//   media-control (pause, play, restart, stop and play of a film: the picture and the sound stop and go on
//   together, the same decoder, `live` in audio.levels, the latency of restart and of stop then play),
//   media-control-click (a steady tone: no step of a sample beyond the tone's own, in raw samples),
//   media-control-once (a film that plays once: listed as ended, and play and restart start it again) and
//   media-control-hold (a paused film stays paused through a fader change, the sound off and on, and 15 s
//   in another scene), and media-control-switch (the sound of a playing film switched off and on, at 5 s
//   and at 15 s: the layer does not go blank and the film does not go back, judged by the gaps between the
//   flashes). Each says FAIL when Bridge does not advertise `media_control`. Their limits are
//   starting values (video-sound.mjs). `video-sound-twice` is not changed: two sources with one file
//   still share one decoder, and are controlled together.
//
//   `record` and `record-stream` also read `runtime.stats.recording` (contract 1.13): the numbers of the
//   recorder during each file, null between files, bytes that grow, no skipped frames, free space within
//   1 GiB of the file system, and no sample 2 s after the end. `record-stalled` suspends the recorder's
//   ffmpeg (by its PID only, with NtSuspendProcess) and expects `write_failed` within 34 s, the process
//   gone, the stream's counters flat and a new recording that works. `open-folder` opens a window on the
//   desktop, so it runs by name only: two `recording.openFolder` give one new Explorer window at our
//   folder (read through Shell.Application, and only that window is closed), and a Bridge with a folder
//   that does not exist refuses it. A suspended process is not a hung disk, and none of this covers a
//   power cut, whether Explorer comes to the front, or NVENC and Quick Sync.
//
//   The record cases need the feature `recording`; without it they say FAIL and nothing else does.
//   Bridge writes into `recordings` beside this script (`--recording-dir`), and every file that
//   a case measures is there. `record` and `record-bridge-killed` start Bridge again: the first
//   with a folder that cannot be made, the second after ending it by its PID.
//
// What it does, in plain words:
//   1. Starts its OWN Bridge on port 9573 with its own log and asset folders, keeps that PID.
//   2. Makes short WAV files with ffmpeg (a beep, a tone burst, a one-second tone loop).
//   3. Loads a document that has only colour scenes, audio FILE sources and overlay sounds.
//      No device, no microphone, no camera, no system audio, no screen: nothing sounds anywhere.
//      The sync cases use the synthetic camera and microphone of Bridge instead.
//   4. Starts a stream to RTMP, records it back with `ffmpeg -c copy`, finds the flashes in the
//      picture and the beeps in the sound with the same filters as crates/bridge-encoder/tests/e2e.rs,
//      and compares the times with the limits of the plan.
//   5. Prints one line per measurement, PASS or FAIL, and exits non-zero when anything failed.
//
// Safety: only processes started here are stopped, by PID, in every exit path (done, failed,
// exception, Ctrl+C). `ffmpeg-killed` also stops one process that Bridge started: the child of our
// Bridge that publishes to our stream key. `record-rtmp-killed` stops that one, `record-killed` the
// child that writes our recording file (exactly one match by parent PID and path, or nothing is
// killed), and `record-bridge-killed` our Bridge itself, by its PID. It never uses taskkill by image
// name and never touches Windows volume.

import { spawn, spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  LIMITS as VIDEO_LIMITS,
  beepPeaks,
  changeInRun,
  fadeStartInRun,
  returnInRun,
  decoderLines,
  decoderPids,
  judgeBeepsInLevels,
  judgeDecoders,
  judgeFloorInLevels,
  judgeLevel,
  judgeLoops,
  judgeMuted,
  judgeRhythm,
  judgeClick,
  judgeHeld,
  judgeLatency,
  judgeLive,
  judgeMediaState,
  judgePids,
  judgeSilence,
  judgeSteps,
  judgeSwitch,
  longestGap,
  median as videoMedian,
  pairOffsets,
  whiteRuns,
  withoutRunStarts,
  within,
} from './video-sound.mjs';
import {
  BG_HEX,
  CELL_ROW,
  LIMITS as BROWSER_LIMITS,
  PATCH_ROW,
  SIZE as BROWSER_SIZE,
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
  pageCountRate,
  pageHtml,
  pageProcesses,
  parseProcessLines,
  readFrame,
} from './browser-check.mjs';
import {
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

// ---------------------------------------------------------------------------------------------
// Settings

const PORT = 9573;
const DIR = path.dirname(fileURLToPath(import.meta.url));
const LOG_DIR = path.join(DIR, 'logs');
const ASSET_DIR = path.join(DIR, 'assets');
// Bridge makes this folder only when a recording starts. It is named here so that no run writes into
// the user's Videos folder.
const RECORDING_DIR = path.join(DIR, 'recordings');
const WORK_DIR = path.join(DIR, 'work');
// `--monitor`: Bridge starts without `--no-monitor` and plays the monitor on the default output, so
// the film of `video-sound-idle` can be heard. Never by default: it sounds on the speakers.
let ALLOW_MONITOR = false;
const EXE = process.platform === 'win32' ? '.exe' : '';
const BRIDGE_EXE = path.join(DIR, `moonbase-bridge${EXE}`);
const FFMPEG_EXE = path.join(DIR, `ffmpeg${EXE}`);
const STREAM_KEY = `av-check-${process.pid}`;

const FRAME_SIZE = { width: 320, height: 180 };
const FRAME_RATE = 30;

// `sync-long`: one sample of our processes a minute. The first ten minutes are the warm-up, and
// the ten after it are compared with the last ten, so a check of growth needs 30 minutes.
const SAMPLE_MS = 60000;
const WARMUP_MINUTES = 10;
const WINDOW_MINUTES = 10;
const SOAK_MINUTES = WARMUP_MINUTES + 2 * WINDOW_MINUTES;

// Ids in the document. They look like the ids of the Studio fixtures.
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const BLACK = uuid(2);
const WHITE = uuid(3);
const FADE = uuid(80); // the fade that the white scene of `fade` enters with
const FADE_MS = 500;
const FADE_CYCLES = 3; // `fade`: black to white and back, this many times, at each frame rate

// The id of the synthetic camera and microphone of `moonbase-bridge --av-sync-test`.
const SYNC_DEVICE = 'moonbase:sync-test';
const SYNC_SCENE = uuid(4);
const SYNC_SECONDS = 60; // length of one recording of the `sync` cases

// Limits.
const LIMITS = {
  beepSpacingMs: 5, // `file`: every beep is 5.000 s after the one before, +/- this
  firstLastMs: 10, // `file`: first and last beep of the recording are consistent within this
  recoverSeconds: 5, // `file-missing`: source.recovered arrives within this after the upload
  overlayStartMs: 50, // `overlay`: sound within this of the picture
  silenceMs: 1000, // `overlay-policy`: silence within this after the socket closes
  syncMeanMs: 8, // `sync*`: mean of sound minus picture within this (of the wanted offset)
  syncOffsetMs: 10, // `sync-offset`: the mean follows `syncOffsetMs` within this
  syncLongMs: 5, // `sync-long`: the means at the start and later differ by less than this
  privateMb: 50, // `sync-long`: private memory of Bridge grows less than this after the warm-up
  handles: 20, // `sync-long`: handles of Bridge grow less than this after the warm-up
  silentDb: -60, // `routing`: a silent channel stays under this, the floor of audio.levels
  // `routing`: sound and picture of a scene change. The audio control thread looks for a new scene
  // every 50 ms, the mixer plays it from its next block (10 ms), the picture from its next frame (33 ms).
  routingSwitchMs: 100,
  toneDb: 1, // `routing`, `ffmpeg-killed`: a steady tone keeps its level, as the meters of the milestone
  // `ffmpeg-killed`: rtmp.state error after the kill. Bridge sees the exit at once and waits up to
  // 500 ms for the last lines of ffmpeg. The rest is for the two processes and the socket.
  killErrorMs: 1000,
  // `ffmpeg-killed`: longest pause in audio.levels. They come every 67 ms, so this is three of them.
  levelsGapMs: 200,
  resumeSeconds: 10, // `ffmpeg-killed`: live after stream.resume. Bridge itself gives up after this
  // `fade`: a picture is black or white when its mean luma is this near (in levels) to that of the
  // flat scenes, and the ramp may fall back by this much. A flat colour keeps its level through
  // the encode, so this is the noise of the coder, not of the picture. The first and the last mixed
  // frame are 7 levels (60 fps) or 15 (30 fps) from black and white, so they stay outside it.
  fadeLumaLevels: 2,
  // `fade`: the mixed frames and the length of the ramp may differ from the rule of transition.rs
  // by this many frames. The encode and the recording can move each of the two edges of the ramp by
  // one frame, and no more: the edge frame is one step of the ramp (7 or 15 levels) from the flat colour.
  fadeFrames: 2,
  // `fade`: the gap between two frames of the recording, against the period. The stamps are whole
  // ms in RTMP, so a 33.33 ms period shows as 33 or 34 ms. A frame that was dropped or doubled is
  // a whole period away, far outside this.
  frameGapMs: 1.5,
  // `record*`: the plan's table. Frames of a file against fps * seconds: 600 +/-3% in 20 s at 30 fps.
  recordFramesPct: 3,
  // `record`: request to the first frame in the file. The first recording after Bridge starts took
  // 0.8 s on Windows with a cold AMF encoder (0.25 s for later ones).
  recordStartUpMs: 1000,
  // `record`: the picture of a scene change is late by the render, so the start-up can read a little under 0.
  recordStartUpSlackMs: 200,
  // `record*`: skipped frames in a file, from its stamps. A hole in them is a frame the recorder lost.
  skippedFrames: 0,
  // `record*`: the flash of the sync camera repeats every 2.005 s of Program time. The span of n of them
  // in a file is right within one frame: an edge is placed on a frame, so each end is off by up to
  // one, and two of them cancel to under one in the span (and 1.5 ms for the stamps, as `frameGapMs`).
  cadenceFrames: 1,
  // `record`: a known colour decoded with an explicit BT.709 matrix. The e2e of the encoder reads
  // (33,255,136) as (32,254,135) after the YUV round trip; 3 levels leave room for 4:2:0 and the
  // encoder, and are far from the 19 to 30 levels that a BT.601 file shows (14,225,133).
  colourLevels: 3,
  // `record`: recording.state error when the folder cannot be made. Bridge makes it as the recording
  // starts, and its own calls to the disk have 5 s (FS_CALL_TIMEOUT in recorder.rs), so it is quicker.
  recordErrorMs: 5000,
  // `record-killed`: recording.state error after the kill of the recorder: the plan's table. Bridge
  // sees the exit at once; the rest is for the process and the report of its last lines.
  recordKillErrorMs: 3000,
  // `record-killed`, `record-bridge-killed`: the file decodes to at least the time that passed minus
  // this: the plan's table. A cluster is 1 s (-cluster_time_limit), so a kill costs about that.
  killedLossSeconds: 3,
  // `record-bridge-killed`: none of our processes left after this: the plan's table (child_guard).
  orphanSeconds: 5,
  // `bench*`: the whole benchmark, from the ack of benchmark.start to `completed`. Bridge ends a run that takes
  // longer with `failed` (`timed_out`), so a `completed` is inside it; the 2 s are for this script and the socket.
  benchSeconds: 62,
  // `bench*`: a cancel, or a stream or recording start that ends a benchmark, answers after the encoder
  // process is gone. Bridge waits for it 1 s at most (STOP_WAIT in benchmark.rs); the rest is for the command.
  benchStopMs: 2000,
  // `bench*`: after a refused benchmark.start, or a cancel without a run, nothing is published within this.
  benchQuietMs: 500,
  // `bench`: the last tab is gone: Bridge waits 1 s for a new one (NO_CLIENTS_GRACE), looks every 250 ms and
  // waits up to 1 s for the process, so the run has ended well inside this.
  benchGoneSeconds: 4,
};

// ---------------------------------------------------------------------------------------------
// Small helpers

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const now = () => performance.now();

function summary(values) {
  const sum = values.reduce((a, b) => a + b, 0);
  return { n: values.length, mean: sum / values.length, min: Math.min(...values), max: Math.max(...values) };
}
// Numbers print without a minus sign on a zero.
const round = (x, digits) => (Math.abs(x) < 0.5 * 10 ** -digits ? 0 : x).toFixed(digits);
const f1 = (x) => (Number.isFinite(x) ? round(x, 1) : String(x));
// A long list shows its first and last ten.
const list = (values, digits = 1) => {
  const text = (v) => round(v, digits);
  if (values.length <= 24) return `[${values.map(text).join(', ')}]`;
  return `[${values.slice(0, 10).map(text).join(', ')}, ... ${values.length - 20} more ..., ${values.slice(-10).map(text).join(', ')}]`;
};

function median(values) {
  const sorted = values.filter(Number.isFinite).sort((a, b) => a - b);
  return sorted.length ? sorted[Math.floor(sorted.length / 2)] : NaN;
}

// ---------------------------------------------------------------------------------------------
// Process bookkeeping. Everything this script starts is listed here and killed by PID on exit.

const owned = new Map(); // pid -> label

function track(child, label) {
  if (child.pid !== undefined) {
    owned.set(child.pid, label);
    child.once('exit', () => owned.delete(child.pid));
  }
  return child;
}

// Synchronous, so it also works inside the `exit` event. `/T` takes the children of that PID
// (Bridge's own ffmpeg) and nothing else.
function killOwned() {
  for (const pid of [...owned.keys()]) {
    if (process.platform === 'win32') {
      spawnSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore' });
    } else {
      try {
        process.kill(pid, 'SIGKILL');
      } catch {
        // already gone
      }
    }
    owned.delete(pid);
  }
}

// The PIDs of Bridges this script ended on purpose, so that their exit is not reported as a crash.
const endedOnPurpose = new Set();

// Ends one PID and nothing else: no `/T`, so on Windows the children of a Bridge are left to
// Bridge's own guard (`child_guard`). That is what `record-bridge-killed` tests.
function killOne(pid) {
  endedOnPurpose.add(pid);
  process.kill(pid, 'SIGKILL');
}
process.on('exit', killOwned);
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGBREAK']) {
  process.on(signal, () => {
    console.error(`\n${signal}: stopping what this script started`);
    killOwned();
    process.exit(130);
  });
}

// Runs a command to the end and returns its exit code and the end of its stderr.
function run(command, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = track(spawn(command, args, { stdio: ['ignore', 'ignore', 'pipe'], windowsHide: true, ...options }), command);
    let tail = '';
    child.stderr.on('data', (chunk) => {
      tail = (tail + chunk).slice(-2000);
    });
    child.once('error', reject);
    child.once('exit', (code) => resolve({ code, tail }));
  });
}

async function ffmpeg(args, cwd = WORK_DIR) {
  const { code, tail } = await run(FFMPEG_EXE, ['-v', 'error', '-y', ...args], { cwd });
  if (code !== 0) throw new Error(`ffmpeg ${args.join(' ')} exited ${code}: ${tail}`);
}

// Runs one PowerShell command and returns the lines it wrote. It is ended when it takes too long.
function powershell(command, timeoutMs = 20000) {
  return new Promise((resolve, reject) => {
    const args = ['-NoProfile', '-NonInteractive', '-Command', command];
    const child = track(spawn('powershell.exe', args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true }), 'powershell');
    let out = '';
    let tail = '';
    child.stdout.on('data', (chunk) => (out += chunk));
    child.stderr.on('data', (chunk) => (tail = (tail + chunk).slice(-500)));
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`powershell gave no answer in ${timeoutMs} ms`));
    }, timeoutMs);
    child.once('error', (error) => (clearTimeout(timer), reject(error)));
    child.once('close', () => {
      clearTimeout(timer);
      const lines = out.split(/\r?\n/).filter((line) => line.trim() !== '');
      if (lines.length) resolve(lines);
      else reject(new Error(`powershell wrote nothing: ${tail.trim()}`));
    });
  });
}

// The PIDs in `PID command line` lines whose command line ends with `output`, as that of an encoder
// does. A decoder of Bridge ends with `pipe:1`.
function pidsWithOutput(lines, output) {
  return lines
    .map((line) => /^(\d+) (.*)$/.exec(line.trim()))
    .filter((match) => match && match[2].trim().replace(/"$/, '').endsWith(`/${output}`))
    .map((match) => Number(match[1]));
}

// The `PID command line` lines of the children of OUR Bridge, whatever they run.
function bridgeChildLines(env) {
  return powershell(
    `Get-CimInstance Win32_Process -Filter 'ParentProcessId=${env.bridgePid}' | ` +
      `ForEach-Object { [Console]::Out.WriteLine('{0} {1}', $_.ProcessId, $_.CommandLine) }`,
  );
}

// The ffmpeg that publishes for OUR Bridge: a child of its PID that writes to our stream key.
async function findEncoder(env) {
  const lines = await bridgeChildLines(env);
  const pids = pidsWithOutput(lines, STREAM_KEY);
  if (pids.length !== 1) throw new Error(`${pids.length} encoders among the ${lines.length} children of Bridge, expected 1`);
  return pids[0];
}

// A path as one comparable string: Windows ignores case and writes the long form `\\?\` for some.
const samePathKey = (p) => {
  const plain = path.resolve(p.replace(/^\\\\\?\\/, ''));
  return process.platform === 'win32' ? plain.toLowerCase() : plain;
};

// The PIDs whose command line ends with `file:` and `file`, as that of a recorder does.
function pidsWritingFile(lines, file) {
  const want = samePathKey(file);
  return lines
    .map((line) => /^(\d+) (.*)$/.exec(line.trim()))
    .filter((match) => {
      if (!match) return false;
      const command = match[2].trim().replace(/"$/, '');
      const at = command.lastIndexOf('file:');
      return at >= 0 && samePathKey(command.slice(at + 5)) === want;
    })
    .map((match) => Number(match[1]));
}

// The ffmpeg that records for OUR Bridge: a child of its PID that writes to this file, in our own
// recording folder. Exactly one match, or nothing is returned and nothing is killed.
async function findRecorder(env, file) {
  const lines = await bridgeChildLines(env);
  const pids = pidsWritingFile(lines, file);
  if (pids.length !== 1) throw new Error(`${pids.length} recorders for ${file} among the ${lines.length} children of Bridge, expected 1`);
  return pids[0];
}

// The PIDs among `pids` that still run. The command prints a last line of its own, so that an
// empty answer is an answer and not a failure of PowerShell.
async function stillRunning(pids) {
  const lines = await powershell(
    `Get-Process -Id ${pids.join(',')} -ErrorAction SilentlyContinue | ForEach-Object { [Console]::Out.WriteLine($_.Id) }; ` +
      `[Console]::Out.WriteLine('end')`,
  );
  return lines.map((line) => Number(line.trim())).filter((pid) => pids.includes(pid));
}

// One row per PID that runs: memory in bytes, handles, CPU time in ms. Whole numbers only, because
// a Windows in Polish writes a decimal comma.
function parseProcesses(lines) {
  const rows = new Map();
  for (const line of lines) {
    const [pid, workingSet, privateBytes, handles, cpuMs] = line.trim().split(' ').map(Number);
    if ([pid, workingSet, privateBytes, handles, cpuMs].every(Number.isFinite)) rows.set(pid, { workingSet, privateBytes, handles, cpuMs });
  }
  return rows;
}

async function readProcesses(pids) {
  return parseProcesses(
    await powershell(
      `Get-Process -Id ${pids.join(',')} -ErrorAction SilentlyContinue | ForEach-Object { ` +
        `[Console]::Out.WriteLine([string]::Join(' ', @($_.Id, $_.WorkingSet64, $_.PrivateMemorySize64, $_.HandleCount, ` +
        `([long]$_.TotalProcessorTime.TotalMilliseconds)))) }`,
    ),
  );
}

// ---------------------------------------------------------------------------------------------
// Results

const results = []; // { name, ok }
let currentCase = '';

// One measurement line: case, what, measured numbers, limit, PASS or FAIL.
function check(what, measured, limit, ok) {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${currentCase.padEnd(14)} ${what}: ${measured}  (limit ${limit})`);
  results.push({ name: `${currentCase}: ${what}`, ok });
  return ok;
}
function info(what, text) {
  console.log(`INFO  ${currentCase.padEnd(14)} ${what}: ${text}`);
}

// ---------------------------------------------------------------------------------------------
// WebSocket client. Keeps every event in a list, except runtime.stats (the last one stays) and
// audio.levels (15 a second): those only go to `levels` while a case has put a list there.

class Client {
  constructor(name) {
    this.name = name;
    this.events = [];
    this.waiters = [];
    this.pending = new Map();
    this.counter = 0;
    this.stats = null;
    this.statsAt = -Infinity;
    this.statsLog = []; // every runtime.stats: { at, payload }
    this.levels = null; // [{ at, masterDb }]
    this.liveAt = null; // when `rtmp.state` said live
    this.liveMark = 0; // events from here on belong to the run that is live
    this.closing = false;
    this.closedAt = null;
    this.hello = null;
  }

  static async connect(name, timeoutMs = 20000) {
    const deadline = now() + timeoutMs;
    for (;;) {
      try {
        const client = new Client(name);
        await client.open();
        return client;
      } catch (error) {
        if (now() > deadline) throw new Error(`cannot connect to Bridge on port ${PORT}: ${error.message}`);
        await sleep(300);
      }
    }
  }

  open() {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${PORT}/ws`);
      this.ws = ws;
      let opened = false;
      ws.onerror = () => {
        if (!opened) reject(new Error('socket error'));
      };
      ws.onclose = () => {
        this.closedAt = now();
        for (const [, p] of this.pending) p.reject(new Error(`${this.name}: socket closed`));
        this.pending.clear();
        for (const w of this.waiters) w.reject(new Error(`${this.name}: socket closed`));
        this.waiters = [];
        if (!opened) reject(new Error('socket closed'));
      };
      ws.onmessage = (event) => this.onMessage(JSON.parse(event.data));
      ws.onopen = async () => {
        opened = true;
        try {
          // Bridge speaks first with bridge.hello.
          const hello = await this.waitFor((e) => e.type === 'bridge.hello', 5000, 'bridge.hello');
          this.hello = hello.payload;
          await this.request('hello', { contract: { major: 1, minor: 7 }, client: { name: 'av-check', version: '0' } });
          resolve();
        } catch (error) {
          reject(error);
        }
      };
    });
  }

  onMessage(message) {
    const at = now();
    const { type, id, payload } = message;
    if (type === 'audio.levels') {
      this.levels?.push({ at, masterDb: payload.master.peakDb, channels: payload.channels });
      return;
    }
    if (type === 'runtime.stats') {
      this.stats = payload;
      this.statsAt = at;
      this.statsLog.push({ at, payload });
      return;
    }
    if ((type === 'ack' || type === 'error') && id && this.pending.has(id)) {
      const p = this.pending.get(id);
      this.pending.delete(id);
      if (type === 'ack') p.resolve({ at, payload });
      else p.reject(new Error(`${p.command} refused: ${JSON.stringify(payload)}`));
      return;
    }
    const event = { at, type, payload };
    this.events.push(event);
    this.waiters = this.waiters.filter((w) => {
      if (!w.predicate(event)) return true;
      clearTimeout(w.timer);
      w.resolve(event);
      return false;
    });
  }

  // Sends a command now and returns a promise for its ack.
  request(type, payload = {}, timeoutMs = 15000) {
    const id = `${this.name}-${++this.counter}`;
    const promise = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${type}: no answer in ${timeoutMs} ms`)), timeoutMs);
      this.pending.set(id, {
        command: type,
        resolve: (v) => (clearTimeout(timer), resolve(v)),
        reject: (e) => (clearTimeout(timer), reject(e)),
      });
    });
    this.ws.send(JSON.stringify({ type, id, payload }));
    return promise;
  }

  // The next event (or one already seen after `from`) that matches.
  waitFor(predicate, timeoutMs, label, from = 0) {
    const seen = this.events.slice(from).find(predicate);
    if (seen) return Promise.resolve(seen);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.waiters = this.waiters.filter((w) => w !== waiter);
        reject(new Error(`timeout waiting for ${label} (${timeoutMs} ms)`));
      }, timeoutMs);
      const waiter = { predicate, resolve, reject, timer };
      this.waiters.push(waiter);
    });
  }

  mark() {
    return this.events.length;
  }

  // Why the stream is not live any more, or null while it is.
  broken() {
    if (this.closedAt !== null && !this.closing) return 'the socket closed';
    const error = this.events.slice(this.liveMark).find((e) => e.type === 'rtmp.state' && e.payload.state === 'error');
    return error ? `rtmp.state error: ${error.payload.error?.message ?? ''}` : null;
  }

  close() {
    this.closing = true;
    try {
      this.ws.close();
    } catch {
      // already closed
    }
  }
}

// ---------------------------------------------------------------------------------------------
// Media made with ffmpeg

const wavHeaderBytes = 44;

// A stereo 48 kHz 16-bit WAV of exactly `samples` samples, made from an ffmpeg audio graph.
async function makeWav(name, graph, samples) {
  const file = path.join(WORK_DIR, `${name}.wav`);
  await ffmpeg(['-f', 'lavfi', '-i', graph, '-fflags', '+bitexact', '-flags:a', '+bitexact', '-ar', '48000', '-ac', '2', '-c:a', 'pcm_s16le', `${name}.wav`]);
  const bytes = fs.statSync(file).size;
  if (bytes !== wavHeaderBytes + samples * 4) {
    throw new Error(`${name}.wav has ${bytes} bytes, expected ${wavHeaderBytes + samples * 4} (${samples} samples)`);
  }
  const data = fs.readFileSync(file);
  return { name, file, bytes, sha256: createHash('sha256').update(data).digest('hex'), data, durationMs: (samples / 48000) * 1000 };
}

// The loudest sample of a WAV from makeWav, in dBFS.
function wavPeakDb(media) {
  let peak = 0;
  for (let at = wavHeaderBytes; at + 1 < media.data.length; at += 2) peak = Math.max(peak, Math.abs(media.data.readInt16LE(at)));
  return 20 * Math.log10(peak / 32768);
}

// One second of a steady 1 kHz tone. A whole number of periods, so a loop of it has no seam.
async function makeTone(name) {
  return makeWav(name, 'sine=frequency=1000:sample_rate=48000:duration=1,aformat=channel_layouts=stereo,volume=4', 48000);
}

// A beep (-6 dBFS, 1 kHz or `hz`) of 0.2 s that starts at `startSec` in a file of `lengthSec`.
function beepGraph(hz, startSec, lengthSec) {
  const ms = Math.round(startSec * 1000);
  return (
    `sine=frequency=${hz}:sample_rate=48000:duration=0.2,aformat=channel_layouts=stereo,volume=4,` +
    `adelay=${ms}|${ms},apad=whole_len=${Math.round(lengthSec * 48000)}`
  );
}

// ---------------------------------------------------------------------------------------------
// The document: the elements-all fixture with scenes, sources, assets and the mixer replaced.

function loadFixture() {
  for (const candidate of [
    path.join(DIR, 'elements-all.json'),
    path.join(DIR, '..', 'crates', 'bridge-project', 'tests', 'fixtures', 'studio', 'elements-all.json'),
  ]) {
    if (fs.existsSync(candidate)) return JSON.parse(fs.readFileSync(candidate, 'utf8'));
  }
  throw new Error('elements-all.json is not beside the script and not in the repository');
}

const colorScene = (id, name, color) => ({
  id,
  name,
  settings: { defaultTransitionId: null },
  groups: [],
  background: { kind: 'color', color },
  elements: [],
});

// An element over the whole picture.
const fullScreenElement = (id, name, { width, height }, fields) => ({
  id,
  name,
  parentGroupId: null,
  transform: {
    x: 0, y: 0, width, height, scaleX: 1, scaleY: 1, rotation: 0,
    anchorX: 0.5, anchorY: 0.5, flipX: false, flipY: false, keepAspectRatio: false,
  },
  crop: { left: 0, right: 0, top: 0, bottom: 0 },
  appearance: { opacity: 1 },
  effects: [],
  visibility: true,
  locked: false,
  ...fields,
});

// `files`: audio assets used as FILE sources, one channel each. `sounds`: overlay sounds.
// Both are media objects from makeWav with an `assetId`. `onlyInScene`: the channels are not global
// and have their `audioVisual` element in this scene alone.
function buildDocument({ rtmpUrl, files = [], sounds = [], onlyInScene = null, frameRate = FRAME_RATE, size = FRAME_SIZE, sync = null, fadeMs = null }) {
  const doc = loadFixture();
  const project = doc.project;
  project.settings.outputProfile = { ...project.settings.outputProfile, ...size, frameRate };
  // No monitorDeviceId: nothing may sound on the operator's speakers.
  project.settings.audio = { sampleRate: 48000, channels: 2 };
  project.settings.output = {
    destination: { service: 'custom', url: rtmpUrl, streamKey: STREAM_KEY },
    // A bigger picture gets the default bitrate of Studio.
    video: { bitrateKbps: size.width > FRAME_SIZE.width ? 4500 : 1500, encoder: 'auto', keyframeIntervalSec: 1 },
    audio: { bitrateKbps: 160 },
  };
  project.scenes = [colorScene(BLACK, 'Black', '#000000'), colorScene(WHITE, 'White', '#ffffff')];
  project.sources = files.map((file, i) => ({ id: uuid(10 + i), name: file.name, type: 'audio', assetId: file.assetId }));
  project.assets = [...files, ...sounds].map((media) => ({
    id: media.assetId,
    name: `${media.name}.wav`,
    type: 'audio',
    location: { kind: 'storageKey', key: `assets/${media.name}.wav` },
    availability: 'available',
    metadata: { mimeType: 'audio/wav', byteSize: media.bytes, durationMs: media.durationMs, sha256: media.sha256 },
  }));
  project.transitions = [];
  if (fadeMs !== null) {
    // Only the white scene has an entry transition: the way back to black is a cut.
    project.transitions.push({ id: FADE, durationMs: fadeMs, easing: 'linear', type: 'fade', settings: { curve: 'linear' } });
    project.scenes.find((scene) => scene.id === WHITE).settings.defaultTransitionId = FADE;
  }
  project.audioMixer = {
    master: { volume: 1, muted: false, effects: [] },
    channels: files.map((file, i) => ({
      id: uuid(20 + i),
      name: file.name,
      sourceIds: [uuid(10 + i)],
      trimDb: 0,
      faderDb: 0,
      pan: 0,
      muted: false,
      solo: false,
      monitoring: 'off',
      syncOffsetMs: 0,
      global: onlyInScene === null, // plays in every scene
      filters: [],
      effects: [],
    })),
    presets: [],
    overlay: {
      faderDb: 0,
      muted: false,
      solo: false,
      monitoring: 'off',
      effects: [],
      sounds: sounds.map((media, i) => ({
        id: uuid(40 + i),
        name: media.name,
        assetId: media.assetId,
        volumeDb: 0,
        muted: false,
        loop: false,
        startTimeSec: 0,
        playbackRate: 1,
      })),
    },
  };
  if (onlyInScene !== null) {
    const scene = project.scenes.find((s) => s.id === onlyInScene);
    scene.elements = project.audioMixer.channels.map((channel, i) =>
      fullScreenElement(uuid(60 + i), channel.name, size, { type: 'audioVisual', channelId: channel.id, settings: {} }),
    );
  }
  if (sync) addSyncDevices(project, size, sync);
  assertNoDevices(doc);
  return doc;
}

const effect = (n, name, type, parameters) => ({ id: uuid(50 + n), name, enabled: true, type, parameters });
const limiter = (n) => effect(n, 'Limiter', 'limiter', { ceilingDb: -1, releaseMs: 80, lookaheadMs: 5 });
const compressor = (n) =>
  effect(n, 'Compressor', 'compressor', { thresholdDb: -18, kneeDb: 12, ratio: 3, attackMs: 10, releaseMs: 120, makeupDb: 0 });

// The synthetic camera is a full-screen element of the Program scene, the synthetic microphone is
// the only channel. `effects`: a compressor and a limiter on the channel and a limiter on the master.
function addSyncDevices(project, size, { effects = false, syncOffsetMs = 0 }) {
  const cameraSource = uuid(10);
  const micSource = uuid(11);
  project.scenes = [
    {
      ...colorScene(SYNC_SCENE, 'Sync', '#000000'),
      elements: [
        fullScreenElement(uuid(12), 'Sync camera', size, {
          type: 'camera',
          sourceId: cameraSource,
          settings: { fitMode: 'cover', cornerRadius: 0, maskSourceId: null, mirror: false, preferredAspectRatio: null },
        }),
      ],
    },
    ...project.scenes,
  ];
  project.sources = [
    { id: cameraSource, name: 'Sync camera', type: 'camera', deviceId: SYNC_DEVICE },
    { id: micSource, name: 'Sync microphone', type: 'audio', deviceId: SYNC_DEVICE },
  ];
  project.audioMixer.master.effects = effects ? [limiter(3)] : [];
  project.audioMixer.channels = [
    {
      id: uuid(20),
      name: 'Sync microphone',
      sourceIds: [micSource],
      trimDb: 0,
      faderDb: 0,
      pan: 0,
      muted: false,
      solo: false,
      monitoring: 'off',
      syncOffsetMs,
      global: true,
      filters: [],
      effects: effects ? [compressor(1), limiter(2)] : [],
    },
  ];
}

// The address that a `browser` source may have: the test server of the `browser` case, else none.
let BROWSER_ORIGIN = null;

// The document must not open any device. Checked on every document this script builds.
function assertNoDevices(doc) {
  const forbidden = ['deviceId', 'monitorDeviceId', 'audioInputDeviceId', 'videoInputDeviceId', 'displayId', 'windowId', 'captureTarget'];
  const walk = (value, where) => {
    if (Array.isArray(value)) value.forEach((v, i) => walk(v, `${where}[${i}]`));
    else if (value && typeof value === 'object') {
      for (const [key, inner] of Object.entries(value)) {
        // Only the synthetic devices of `--av-sync-test` are allowed, and only as `deviceId`.
        if (key === 'deviceId' && inner === SYNC_DEVICE) continue;
        if (forbidden.includes(key)) throw new Error(`the test document has ${where}.${key}`);
        walk(inner, `${where}.${key}`);
      }
    }
  };
  walk(doc, 'doc');
  for (const source of doc.project.sources) {
    if (source.deviceId === SYNC_DEVICE) continue;
    // The `browser` case: a page on the little server of this script, and no other address.
    if (source.type === 'browser' && BROWSER_ORIGIN !== null && source.url.startsWith(`${BROWSER_ORIGIN}/`)) continue;
    const film = source.type === 'animation' && source.mediaKind === 'video';
    const file = (source.type === 'audio' || source.type === 'video' || film) && source.assetId;
    if (!file) throw new Error(`source ${source.name} is not an audio or video file source`);
  }
}

// ---------------------------------------------------------------------------------------------
// Assets: PUT /assets/{sha256}, like Studio

const httpBase = `http://127.0.0.1:${PORT}`;

async function uploadAsset(media) {
  const response = await fetch(`${httpBase}/assets/${media.sha256}`, { method: 'PUT', body: media.data });
  if (response.status !== 204) throw new Error(`PUT /assets/${media.sha256} answered ${response.status}`);
}

function assetFile(media) {
  return path.join(ASSET_DIR, media.sha256);
}

// ---------------------------------------------------------------------------------------------
// Recording and analysis

// Records the stream with `-c copy` until `stop()`, or for `seconds` and then `finished()` waits for it.
async function startRecorder(env, name, seconds) {
  const file = path.join(WORK_DIR, `${name}.mkv`);
  const url = `${env.rtmp}/${STREAM_KEY}`;
  for (let attempt = 1; attempt <= 6; attempt++) {
    fs.rmSync(file, { force: true });
    const args = ['-v', 'error', '-y', '-i', url, '-c', 'copy'];
    if (seconds) args.push('-t', String(seconds));
    args.push(file);
    const child = track(spawn(FFMPEG_EXE, args, { stdio: ['pipe', 'ignore', 'pipe'], windowsHide: true, cwd: WORK_DIR }), 'recorder');
    let tail = '';
    child.stderr.on('data', (c) => (tail = (tail + c).slice(-2000)));
    child.stdin.on('error', () => {}); // it ended while `stop` wrote to it
    const exited = new Promise((resolve) => {
      child.once('exit', (code) => resolve(code));
      child.once('error', (error) => resolve(error.message));
    });
    let early = null;
    exited.then((code) => (early = code));
    // The recording has started when the file has bytes in it. A short one may end before that.
    const written = () => fs.existsSync(file) && fs.statSync(file).size > 0;
    for (let i = 0; i < 100 && early === null && !written(); i++) await sleep(100);
    if (early === null || (early === 0 && written())) {
      const recorder = {
        file,
        // Waits for the end of a recording of `seconds`. A server that stops sending must not hang
        // the check, so half a minute later the recording is ended as it is.
        async finished() {
          const end = await Promise.race([exited, sleep((seconds + 30) * 1000).then(() => 'timeout')]);
          if (end !== 'timeout') return;
          info('recorder', `${name} did not end by itself`);
          await recorder.stop();
        },
        // Asks ffmpeg to finish the file ('q'), and kills it by PID if it does not.
        async stop() {
          if (early !== null) return;
          try {
            child.stdin.write('q');
          } catch {
            // already gone
          }
          const code = await Promise.race([exited, sleep(10000).then(() => 'timeout')]);
          if (code === 'timeout') {
            spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
            await exited;
          }
        },
      };
      return recorder;
    }
    console.log(`recorder attempt ${attempt} ended with ${early}: ${tail.trim().split('\n').pop()}`);
    await sleep(1000);
  }
  throw new Error('the recorder could not read the stream');
}

// `[time, value]` series of a metadata=mode=print file, as two arrays.
function readPrints(file) {
  const times = [];
  const values = [];
  let at = 0;
  for (const line of fs.readFileSync(file, 'utf8').split('\n')) {
    const time = line.split('pts_time:')[1];
    if (time !== undefined) at = Number.parseFloat(time);
    else if (line.includes('=')) {
      const text = line.split('=')[1].trim();
      times.push(at);
      values.push(/inf/i.test(text) ? (text.startsWith('-') ? -Infinity : Infinity) : Number.parseFloat(text));
    }
  }
  return { times, values };
}

// Times at which the values rise above `high` after having been at or below `low` (as in e2e.rs).
function risingEdges({ times, values }, low, high) {
  const edges = [];
  let armed = false;
  for (let i = 0; i < values.length; i++) {
    if (values[i] <= low) armed = true;
    else if (values[i] > high && armed) {
      armed = false;
      edges.push(times[i]);
    }
  }
  return edges;
}

// The input of an analysis: the whole file, or `window.seconds` of it from `window.from` (a seek
// before the input, so a file of two hours is not decoded from its start). The file is a full path:
// the recordings of Bridge are in its own folder, not in the work folder.
function inputOf(recording, window) {
  return [...(window ? ['-ss', String(window.from), '-t', String(window.seconds)] : []), '-i', recording];
}

// Peak level of the sound in 1 ms windows.
async function audioWindows(recording, tag, window = null) {
  const out = `audio-${tag}.txt`;
  const filter = `asetnsamples=n=48:p=0,astats=metadata=1:reset=1,ametadata=mode=print:key=lavfi.astats.Overall.Peak_level:file=${out}`;
  await ffmpeg([...inputOf(recording, window), '-vn', '-af', filter, '-f', 'null', '-']);
  return readPrints(path.join(WORK_DIR, out));
}

// Mean luma of each picture.
async function videoLuma(recording, tag, window = null) {
  const out = `video-${tag}.txt`;
  const filter = `signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=${out}`;
  await ffmpeg([...inputOf(recording, window), '-an', '-vf', filter, '-f', 'null', '-']);
  return readPrints(path.join(WORK_DIR, out));
}

// Stretches where the sound is above `floorDb`, joined when the pause is shorter than `mergeSec`.
function segments({ times, values }, floorDb = -40, mergeSec = 0.15) {
  const found = [];
  for (let i = 0; i < values.length; i++) {
    if (!(values[i] > floorDb)) continue;
    const last = found[found.length - 1];
    if (last && times[i] - last.end < mergeSec) last.end = times[i] + 0.001;
    else found.push({ start: times[i], end: times[i] + 0.001 });
  }
  return found;
}

function slice({ times, values }, from, to) {
  const out = [];
  for (let i = 0; i < times.length; i++) if (times[i] >= from && times[i] < to) out.push(values[i]);
  return out;
}

// A recording of a steady tone (`wanted`, its peak in dB): its level is that of the file, and no
// 1 ms window of it is 15 dB under the level.
async function steadyTone(label, recording, tag, wanted) {
  const sound = await audioWindows(recording, tag);
  const part = slice(sound, 0.5, (sound.times.at(-1) ?? 0) - 0.5); // a recording starts and ends inside a packet
  const level = median(part);
  check(`${label}: level of the recorded tone`, `${f1(level)} dB`, `${f1(wanted)} +/-${LIMITS.toneDb} dB, as in the file`, Math.abs(level - wanted) <= LIMITS.toneDb);
  const gaps = part.filter((v) => v < level - 15).length;
  check(`${label}: gaps (1 ms windows 15 dB under the level)`, `${gaps} in ${part.length} ms`, '0, at least 3000 ms', gaps === 0 && part.length >= 3000);
}

// ---------------------------------------------------------------------------------------------
// Running a stream

// Loads `doc`, starts the stream, waits until it is live, starts the recorder, and runs `body`.
// Always stops the recorder and the stream afterwards.
async function withStream(env, tag, doc, { recordSeconds, record = true, sceneId = BLACK, checkLive = true }, body) {
  const client = await Client.connect(`${tag}-client`);
  let recorder = null;
  let streaming = false;
  try {
    const before = client.mark();
    client.revision = Date.now() * 1000 + (env.revision += 1);
    await client.request('session.load', { revision: client.revision, project: doc });
    await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 15000, 'session.state ready', before);
    await client.request('program.setScene', { sceneId });
    const mark = client.mark();
    await client.request('stream.start', {});
    streaming = true;
    const live = await client.waitFor((e) => e.type === 'rtmp.state' && e.payload.state === 'live', 30000, 'rtmp.state live', mark);
    client.liveAt = live.at;
    client.liveMark = mark;
    if (record) {
      await sleep(1000); // the server needs a moment before it serves a new stream
      recorder = await startRecorder(env, tag, recordSeconds);
    }
    const result = await body(client, recorder);
    // A publication that broke (for example the RTMP server restarted) shows as an rtmp.state error.
    // A case that ends Bridge itself has nothing left to say about the stream (`checkLive: false`).
    if (checkLive) {
      const broken = client.broken();
      check('stream stayed live', broken ?? 'no rtmp error', 'no rtmp.state error', broken === null);
    }
    return result;
  } finally {
    if (recorder) await recorder.stop().catch(() => {});
    await endRecording(client);
    if (streaming && client.closedAt === null) {
      const stopping = client.mark();
      await client.request('stream.stop', {}).catch(() => {});
      await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 10000, 'ready after stop', stopping).catch(() => {});
    }
    client.close();
    // Let MediaMTX forget the path before the next case publishes to it again.
    await sleep(2000);
  }
}

function reportStats(client) {
  const audio = client.stats?.audio;
  if (!audio) return info('runtime.stats audio', 'none received');
  info('runtime.stats audio', `filledMs=${audio.filledMs} droppedMs=${audio.droppedMs} programDelayMs=${audio.programDelayMs}`);
}

// The counters of the last runtime.stats, or null when none came in the last 5 s (one comes every second).
function counters(client) {
  if (!client.stats?.audio || now() - client.statsAt > 5000) return null;
  const { filledMs, droppedMs } = client.stats.audio;
  return { filledMs, droppedMs, encoderSkippedFrames: client.stats.encoderSkippedFrames };
}

// The counters at least 1 s after the stream went live: what happens while it starts is not growth.
async function startCounters(client) {
  while (client.statsAt < client.liveAt + 1000) {
    if (now() > client.liveAt + 6000) return null;
    await sleep(100);
  }
  return counters(client);
}

// Sound that Bridge filled or dropped, and frames ffmpeg did not take, between two snapshots: none.
// A count that went down belongs to another ffmpeg run, so it fails too.
function checkGrowth(label, from, to) {
  for (const key of ['filledMs', 'droppedMs', 'encoderSkippedFrames']) {
    const known = Number.isFinite(from?.[key]) && Number.isFinite(to?.[key]);
    check(`${label}: ${key}`, known ? `${from[key]} to ${to[key]}` : 'missing in runtime.stats', 'no growth', known && to[key] === from[key]);
  }
}

// ---------------------------------------------------------------------------------------------
// Cases. Each one is `async (env) => void` and calls check() for every measurement.
// The table at the end names them.

// A 5.000 s file with a beep at 1 s, played as a looping file source.
async function caseFile(env) {
  const media = await makeWav('beep5', beepGraph(1000, 1, 5), 240000);
  media.assetId = uuid(30);
  await uploadAsset(media);
  const doc = buildDocument({ rtmpUrl: env.rtmp, files: [media] });
  const seconds = Math.round(env.minutes * 60);
  await withStream(env, 'file', doc, { recordSeconds: seconds }, async (client, recorder) => {
    const from = await startCounters(client);
    await recorder.finished();
    checkGrowth('whole run', from, counters(client));
    reportStats(client);
    const sound = await audioWindows(recorder.file, 'file');
    const edges = risingEdges(sound, -40, -20);
    const wanted = Math.floor(seconds / 5) - 3;
    check('beeps found', `${edges.length}`, `at least ${wanted}`, edges.length >= wanted);
    if (edges.length < 2) return;
    const offsets = edges.slice(1).map((edge, i) => (edge - edges[i] - 5) * 1000);
    const s = summary(offsets);
    check(
      'beep spacing minus 5000 ms',
      `n=${s.n} mean=${f1(s.mean)} min=${f1(s.min)} max=${f1(s.max)} ms, offsets=${list(offsets)}`,
      `+/-${LIMITS.beepSpacingMs} ms each`,
      offsets.every((o) => Math.abs(o) <= LIMITS.beepSpacingMs),
    );
    const drift = (edges[edges.length - 1] - edges[0] - (edges.length - 1) * 5) * 1000;
    check('first and last beep consistent', `${f1(drift)} ms over ${edges.length - 1} beeps`, `+/-${LIMITS.firstLastMs} ms`, Math.abs(drift) <= LIMITS.firstLastMs);
  });
}

// The file is not in the cache when the document loads, then it arrives.
async function caseFileMissing(env) {
  const media = await makeWav('missing', beepGraph(500, 1, 5), 240000);
  media.assetId = uuid(31);
  fs.rmSync(assetFile(media), { force: true }); // the file is not there
  const doc = buildDocument({ rtmpUrl: env.rtmp, files: [media] });
  const sourceId = doc.project.sources[0].id;
  // Bridge only opens sources of a running program, so this case streams too. It does not record.
  await withStream(env, 'file-missing', doc, { record: false }, async (client) => {
    const error = await client
      .waitFor((e) => e.type === 'source.error' && e.payload.sourceId === sourceId, 10000, 'source.error')
      .catch(() => null);
    const p = error?.payload;
    check(
      'source.error while the file is missing',
      p ? `code=${p.code} assetId=${p.assetId} sourceId=${p.sourceId}` : 'none',
      `code asset_missing, assetId ${media.assetId}`,
      Boolean(p) && p.code === 'asset_missing' && p.assetId === media.assetId,
    );
    const mark = client.mark();
    await uploadAsset(media);
    const uploaded = now();
    const recovered = await client
      .waitFor((e) => e.type === 'source.recovered' && e.payload.sourceId === sourceId, LIMITS.recoverSeconds * 1000, 'source.recovered', mark)
      .catch(() => null);
    const seconds = recovered ? (recovered.at - uploaded) / 1000 : NaN;
    check('source.recovered after the file is put back', recovered ? `${seconds.toFixed(2)} s` : 'never', `within ${LIMITS.recoverSeconds} s`, Boolean(recovered) && seconds <= LIMITS.recoverSeconds);
    reportStats(client);
  });
}

// A tone burst and a switch to a white scene, sent together, ten times.
async function caseOverlay(env) {
  const burst = await makeWav('burst', 'sine=frequency=1000:sample_rate=48000:duration=0.3,aformat=channel_layouts=stereo,volume=4', 14400);
  burst.assetId = uuid(32);
  await uploadAsset(burst);
  const doc = buildDocument({ rtmpUrl: env.rtmp, sounds: [burst] });
  const ids = [];
  await withStream(env, 'overlay', doc, { recordSeconds: 120 }, async (client, recorder) => {
    await sleep(3000); // let the picture and the sound settle
    const before = await startCounters(client);
    const from = client.mark();
    for (let i = 0; i < 10; i++) {
      const instanceId = `ov-${i}`;
      ids.push(instanceId);
      // Both frames leave in the same tick, so the picture and the sound are asked for together.
      const started = client.request('overlay.voice.start', {
        instanceId,
        assetId: burst.assetId,
        volumeDb: -6,
        muted: false,
        loop: false,
        playbackRate: 1,
        startTimeSec: 0,
      });
      const switched = client.request('program.setScene', { sceneId: WHITE });
      await Promise.all([started, switched]);
      await sleep(700);
      await client.request('program.setScene', { sceneId: BLACK });
      await sleep(1300);
    }
    await sleep(1000);
    const ended = client.events.slice(from).filter((e) => e.type === 'overlay.voice.ended');
    const counts = ids.map((id) => ended.filter((e) => e.payload.instanceId === id));
    const bad = counts.filter((c) => c.length !== 1 || c[0].payload.reason !== 'ended');
    check('overlay.voice.ended', `once each: ${counts.map((c) => c.map((e) => e.payload.reason).join('+') || 'none').join(' ')}`, 'exactly one `ended` for each of 10', bad.length === 0 && ended.length === 10);
    checkGrowth('whole run', before, counters(client));
    reportStats(client);
    await recorder.stop();
    const luma = await videoLuma(recorder.file, 'overlay');
    const sound = await audioWindows(recorder.file, 'overlay');
    const flashes = risingEdges(luma, 126, 126);
    const beeps = risingEdges(sound, -40, -20);
    if (!check('flashes and beeps found', `${flashes.length} flashes, ${beeps.length} beeps`, '10 and 10', flashes.length === 10 && beeps.length === 10)) return;
    const offsets = beeps.map((beep, i) => (beep - flashes[i]) * 1000); // positive: the sound is later
    const s = summary(offsets);
    check(
      'sound minus picture',
      `n=${s.n} mean=${f1(s.mean)} min=${f1(s.min)} max=${f1(s.max)} ms, offsets=${list(offsets)}`,
      `+/-${LIMITS.overlayStartMs} ms each`,
      offsets.every((o) => Math.abs(o) <= LIMITS.overlayStartMs),
    );
  });
}

// Loop, gain, stop, five scene switches, and a closed socket.
async function caseOverlayPolicy(env) {
  const tone = await makeTone('tone1s');
  tone.assetId = uuid(33);
  await uploadAsset(tone);
  const doc = buildDocument({ rtmpUrl: env.rtmp, sounds: [tone] });
  const start = (client, instanceId) =>
    client.request('overlay.voice.start', {
      instanceId,
      assetId: tone.assetId,
      volumeDb: -6,
      muted: false,
      loop: true,
      playbackRate: 1,
      startTimeSec: 0,
    });
  await withStream(env, 'overlay-policy', doc, { recordSeconds: 120 }, async (client, recorder) => {
    await sleep(2000);
    const marks = {}; // wall-clock moments, in ms of now()
    const from = client.mark();

    // First voice: loop, then a gain change, then five scene switches, then stop.
    marks.loopStart = now();
    await start(client, 'pol-loop');
    await sleep(1500);
    marks.gain = now();
    await client.request('overlay.voice.gain', { instanceId: 'pol-loop', volumeDb: -12, muted: false });
    await sleep(1500);
    marks.switchFirst = now();
    for (let i = 0; i < 5; i++) {
      await client.request('program.setScene', { sceneId: i % 2 === 0 ? WHITE : BLACK });
      await sleep(300);
    }
    marks.switchLast = now();
    await sleep(1000);
    marks.stop = now();
    await client.request('overlay.voice.stop', { instanceId: 'pol-loop' });
    await sleep(2000);
    const stopped = client.events.slice(from).filter((e) => e.type === 'overlay.voice.ended' && e.payload.instanceId === 'pol-loop');
    check('overlay.voice.ended after stop', stopped.map((e) => e.payload.reason).join('+') || 'none', 'one `stopped`', stopped.length === 1 && stopped[0].payload.reason === 'stopped');

    // Second voice: loop, then the socket closes. A reconnect afterwards stops the stream.
    marks.closeLoopStart = now();
    await start(client, 'pol-close');
    await sleep(2500);
    marks.close = now();
    client.close();
    await sleep(4000);
    const second = await Client.connect('policy-after');
    // The first socket is closed, so the stream is stopped through a new one.
    await sleep(1500);
    reportStats(second);
    await second.request('stream.stop', {}).catch(() => {});
    await second.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 10000, 'ready after stop').catch(() => {});
    second.close();
    await recorder.stop();

    // Analysis.
    const sound = await audioWindows(recorder.file, 'overlay-policy');
    const found = segments(sound);
    if (!check('tone stretches found', `${found.length} (${found.map((s) => `${s.start.toFixed(2)}-${s.end.toFixed(2)} s`).join(', ')})`, '2 (one per voice)', found.length === 2)) return;
    const [one, two] = found;
    // The sound of a command appears in the recording a little after the command was sent. The start
    // of each stretch gives that delay, and the other moments follow from it.
    const rec = (stretch, startMark, mark) => stretch.start + (mark - startMark) / 1000;

    const interior = (stretch) => slice(sound, stretch.start + 0.05, stretch.end - 0.05);
    for (const [label, stretch] of [['first loop', one], ['second loop', two]]) {
      const level = median(interior(stretch));
      const gaps = interior(stretch).filter((v) => v < level - 15).length;
      check(`gaps in the ${label} (1 ms windows 15 dB under the median ${f1(level)} dB)`, `${gaps}`, '0', gaps === 0);
    }
    const levelOf = (from, to) => median(slice(sound, from, to));
    const before = levelOf(rec(one, marks.loopStart, marks.gain) - 1.0, rec(one, marks.loopStart, marks.gain) - 0.2);
    const after = levelOf(rec(one, marks.loopStart, marks.gain) + 0.5, rec(one, marks.loopStart, marks.gain) + 1.3);
    check('gain change -6 dB to -12 dB', `${f1(after - before)} dB (${f1(before)} to ${f1(after)} dB)`, '-6 +/-2 dB', Math.abs(after - before + 6) <= 2);
    const switchFrom = rec(one, marks.loopStart, marks.switchFirst);
    const switchTo = rec(one, marks.loopStart, marks.switchLast) + 0.3;
    const level = median(interior(one));
    const switchGaps = slice(sound, switchFrom, switchTo).filter((v) => v < level - 15).length;
    check('gaps in the loop during the 5 scene switches', `${switchGaps}`, '0', switchGaps === 0);
    const silenceAfterStop = (one.end - rec(one, marks.loopStart, marks.stop)) * 1000;
    check('silence after overlay.voice.stop', `${f1(silenceAfterStop)} ms`, `within ${LIMITS.silenceMs} ms`, silenceAfterStop <= LIMITS.silenceMs);
    const silenceAfterClose = (two.end - rec(two, marks.closeLoopStart, marks.close)) * 1000;
    check('silence after the socket closes', `${f1(silenceAfterClose)} ms`, `within ${LIMITS.silenceMs} ms`, silenceAfterClose <= LIMITS.silenceMs);
  });
}

// A channel without `global` whose `audioVisual` is only in the white scene: the program is silent in
// the black one, plays in the white one, and is silent again after going back (milestone 4).
async function caseRouting(env) {
  const tone = await makeTone('routing');
  tone.assetId = uuid(34);
  await uploadAsset(tone);
  const doc = buildDocument({ rtmpUrl: env.rtmp, files: [tone], onlyInScene: WHITE });
  await withStream(env, 'routing', doc, { recordSeconds: 120 }, async (client, recorder) => {
    const from = await startCounters(client);
    await sleep(3000);
    await client.request('program.setScene', { sceneId: WHITE });
    await sleep(4000);
    await client.request('program.setScene', { sceneId: BLACK });
    await sleep(4000);
    checkGrowth('whole run', from, counters(client));
    const errors = client.events.filter((e) => e.type === 'source.error');
    check('the file source plays', errors.length ? errors.map((e) => e.payload.code).join(', ') : 'no source.error', 'no source.error', errors.length === 0);
    await recorder.stop();

    const luma = await videoLuma(recorder.file, 'routing');
    const sound = await audioWindows(recorder.file, 'routing');
    const taken = risingEdges(luma, 126, 126);
    const left = risingEdges({ times: luma.times, values: luma.values.map((v) => -v) }, -126, -126);
    if (!check('scene changes in the picture', `${taken.length} to white, ${left.length} to black`, '1 and 1', taken.length === 1 && left.length === 1)) return;
    // The edges of the sound are measured apart, so the levels leave them out.
    const margin = LIMITS.routingSwitchMs / 1000;
    const wanted = wavPeakDb(tone);
    const silent = (label, part) => {
      const loudest = part.reduce((a, b) => Math.max(a, b), -Infinity);
      check(label, `${f1(loudest)} dB at most in ${part.length} ms`, `under ${LIMITS.silentDb} dB, at least 1000 ms`, part.length >= 1000 && loudest < LIMITS.silentDb);
    };
    silent('before its scene: silence', slice(sound, 0, taken[0] - margin));
    const playing = slice(sound, taken[0] + margin, left[0] - margin);
    const level = median(playing);
    check('in its scene: level', `${f1(level)} dB`, `${f1(wanted)} +/-${LIMITS.toneDb} dB, as in the file`, Math.abs(level - wanted) <= LIMITS.toneDb);
    const gaps = playing.filter((v) => v < level - 15).length;
    check('in its scene: gaps (1 ms windows 15 dB under the level)', `${gaps} in ${playing.length} ms`, '0', gaps === 0 && playing.length >= 1000);
    silent('after going back: silence', slice(sound, left[0] + margin, Infinity));
    const heard = segments(sound);
    if (!check('tone stretches found', `${heard.length}`, '1', heard.length === 1)) return;
    const edges = [heard[0].start - taken[0], heard[0].end - left[0]].map((seconds) => seconds * 1000);
    check('sound minus picture when the scene comes and goes', `${edges.map(f1).join(' and ')} ms`, `+/-${LIMITS.routingSwitchMs} ms`, edges.every((ms) => Math.abs(ms) <= LIMITS.routingSwitchMs));
  });
}

// The encoder ffmpeg of OUR Bridge ends while the stream is live (milestone 12). Bridge says
// `rtmp.state` error and stays there: nothing retries by itself. The operator resumes in Studio, which
// sends `stream.resume`, and so does this case.
async function caseFfmpegKilled(env) {
  const tone = await makeTone('killed');
  tone.assetId = uuid(35);
  await uploadAsset(tone);
  const wanted = wavPeakDb(tone);
  const doc = buildDocument({ rtmpUrl: env.rtmp, files: [tone] });
  const steady = (label, name) => steadyTone(label, path.join(WORK_DIR, `${name}.mkv`), name, wanted);
  await withStream(env, 'killed-before', doc, { recordSeconds: 5 }, async (client, recorder) => {
    await recorder.finished();
    // Only this one PID, just found as the child of our Bridge that writes to our key. The search
    // starts PowerShell, which can hold this script up, so it comes before the meters are timed.
    const encoder = await findEncoder(env);
    client.levels = [];
    const levelsFrom = now();
    await sleep(1000);
    const killed = client.mark();
    const killedAt = now();
    process.kill(encoder, 'SIGKILL');
    info('killed', `ffmpeg PID ${encoder}, child of Bridge ${env.bridgePid}`);
    const isRtmp = (state) => (e) => e.type === 'rtmp.state' && e.payload.state === state;
    const failed = await client.waitFor(isRtmp('error'), 10000, 'rtmp.state error', killed).catch(() => null);
    const errorMs = failed ? failed.at - killedAt : NaN;
    const error = failed?.payload.error;
    check('rtmp.state error after the kill', failed ? `${f1(errorMs)} ms` : 'never', `within ${LIMITS.killErrorMs} ms`, errorMs <= LIMITS.killErrorMs);
    if (!failed) return;
    check('what it says', `code=${error?.code} reason=${error?.details?.reason} exitCode=${error?.details?.exitCode}`, 'output_failed, exited', error?.code === 'output_failed' && error?.details?.reason === 'exited');

    // Without an encoder the mixer goes on, and Bridge waits for the operator.
    await sleep(3000);
    const states = client.events.slice(killed);
    const alone = states.filter((e) => e.type === 'rtmp.state').map((e) => e.payload.state);
    check('rtmp.state until stream.resume', alone.join(', '), 'error, once: no retry by itself', alone.length === 1);
    const session = states.filter((e) => e.type === 'session.state' && e.payload.state !== 'running');
    check('session', session.length ? session.map((e) => e.payload.state).join(', ') : 'running', 'running', session.length === 0);

    const resumed = client.mark();
    const resumedAt = now();
    await client.request('stream.resume', {});
    const back = await client
      .waitFor((e) => isRtmp('live')(e) || isRtmp('error')(e), (LIMITS.resumeSeconds + 2) * 1000, 'rtmp.state live', resumed)
      .catch(() => null);
    const live = back?.payload.state === 'live';
    const seconds = live ? (back.at - resumedAt) / 1000 : NaN;
    check('live after stream.resume', live ? `${seconds.toFixed(2)} s` : `${back?.payload.state ?? 'never'}`, `within ${LIMITS.resumeSeconds} s`, seconds <= LIMITS.resumeSeconds);

    // The meters of the program, from a second before the kill until the stream is back.
    const levels = client.levels;
    client.levels = null;
    const times = [levelsFrom, ...levels.map((l) => l.at), now()];
    const longest = times.slice(1).reduce((max, at, i) => Math.max(max, at - times[i]), 0);
    check('longest pause in audio.levels', `${f1(longest)} ms, ${levels.length} events`, `${LIMITS.levelsGapMs} ms`, longest <= LIMITS.levelsGapMs);
    const quietest = levels.reduce((min, l) => Math.min(min, l.masterDb), Infinity);
    const loudest = levels.reduce((max, l) => Math.max(max, l.masterDb), -Infinity);
    check('master in audio.levels', `${f1(quietest)} to ${f1(loudest)} dB`, `${f1(wanted)} +/-${LIMITS.toneDb} dB`, levels.length > 0 && quietest >= wanted - LIMITS.toneDb && loudest <= wanted + LIMITS.toneDb);
    if (!live) return;

    // From here on the new run must hold like any other: the error above was asked for.
    client.liveAt = back.at;
    client.liveMark = resumed;
    const from = await startCounters(client);
    const second = await startRecorder(env, 'killed-after', 30);
    try {
      await sleep(1000);
      for (let i = 0; i < 3; i++) {
        await client.request('program.setScene', { sceneId: WHITE });
        await sleep(700);
        await client.request('program.setScene', { sceneId: BLACK });
        await sleep(1300);
      }
      checkGrowth('after the resume', from, counters(client));
    } finally {
      await second.stop();
    }
    const flashes = risingEdges(await videoLuma(second.file, 'killed-after'), 126, 126);
    check('after the resume: flashes in the picture', `${flashes.length}`, '3', flashes.length === 3);
    await steady('before the kill', 'killed-before');
    await steady('after the resume', 'killed-after');
  });
}

// ---------------------------------------------------------------------------------------------
// Step K: picture and sound of the synthetic camera and microphone (`--av-sync-test`). Both flash
// and beep from the same schedule, so the recording shows how far the sound lags the picture
// (positive: the sound is later). The document uses the camera as a full-screen element and the
// microphone as the only channel, so the path is the real one: managers, renderer, mixer, encoder.

// Sound minus picture, in ms, of every flash that has a beep within half a second.
async function measureSync(recording, tag, window = null) {
  const luma = await videoLuma(recording, tag, window);
  const sound = await audioWindows(recording, tag, window);
  const flashes = risingEdges(luma, 126, 126);
  const beeps = risingEdges(sound, -40, -20);
  const offsets = [];
  const matched = []; // the flashes that have a beep: the picture can show a flash that is none (a scene change)
  for (const flash of flashes) {
    const nearest = beeps.reduce((best, beep) => (Math.abs(beep - flash) < Math.abs(best - flash) ? beep : best), Infinity);
    if (Math.abs(nearest - flash) < 0.5) {
      offsets.push((nearest - flash) * 1000);
      matched.push(flash);
    }
  }
  return { flashes: flashes.length, beeps: beeps.length, offsets, matched, luma };
}

// Checks one measurement. `wanted` is the offset the document asks for with `syncOffsetMs`.
function checkSync(label, measured, { fps, seconds, wanted = 0, meanMs = LIMITS.syncMeanMs }) {
  const need = Math.floor(seconds / 2.005) - 3;
  const { offsets } = measured;
  if (!check(`${label}: flashes matched with a beep`, `${offsets.length} (${measured.flashes} flashes, ${measured.beeps} beeps)`, `at least ${need}`, offsets.length >= need)) return;
  const s = summary(offsets);
  const frameMs = 1000 / fps;
  check(`${label}: mean sound minus picture`, `n=${s.n} mean=${f1(s.mean)} min=${f1(s.min)} max=${f1(s.max)} ms`, `${wanted} +/-${meanMs} ms`, Math.abs(s.mean - wanted) <= meanMs);
  check(`${label}: every flash`, `offsets=${list(offsets)}`, `${wanted} +/-${f1(frameMs)} ms (one frame)`, offsets.every((o) => Math.abs(o - wanted) < frameMs));
}

// One stream at `fps`: `SYNC_SECONDS` of recording.
async function syncStream(env, tag, { fps, effects = false }) {
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, sync: { effects } });
  await withStream(env, tag, doc, { recordSeconds: SYNC_SECONDS, sceneId: SYNC_SCENE }, async (client, recorder) => {
    const from = await startCounters(client);
    await recorder.finished();
    const to = counters(client);
    checkSync(`${fps} fps`, await measureSync(recorder.file, tag), { fps, seconds: SYNC_SECONDS });
    checkGrowth(`${fps} fps`, from, to);
    reportStats(client);
  });
}

async function caseSync(env) {
  for (const fps of env.fps ? [env.fps] : [30, 60]) await syncStream(env, `sync-${fps}`, { fps });
}

async function caseSyncEffects(env) {
  await syncStream(env, 'sync-effects', { fps: env.fps ?? 30, effects: true });
}

// `syncOffsetMs` 200, then back to 0 with `project.update` while the stream runs.
async function caseSyncOffset(env) {
  const fps = env.fps ?? 30;
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, sync: { syncOffsetMs: 200 } });
  await withStream(env, 'sync-offset', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    const from = await startCounters(client);
    let recorder = await startRecorder(env, 'sync-offset-a', 30);
    await recorder.finished();
    checkSync('at 200 ms', await measureSync(recorder.file, 'sync-offset-a'), { fps, seconds: 30, wanted: 200, meanMs: LIMITS.syncOffsetMs });
    const back = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, sync: { syncOffsetMs: 0 } });
    const revision = client.revision + 1;
    await client.request('project.update', { revision, baseRevision: client.revision, project: back });
    client.revision = revision;
    await sleep(3000); // the picture and the sound settle
    recorder = await startRecorder(env, 'sync-offset-b', 30);
    await recorder.finished();
    checkSync('back at 0 ms', await measureSync(recorder.file, 'sync-offset-b'), { fps, seconds: 30 });
    checkGrowth('whole run', from, counters(client));
    reportStats(client);
  });
}

// Mixed frames of a fade of `FADE_MS` at `fps`, by the rule of crates/bridge-render/src/transition.rs:
// frame k after the change is mixed while k * period is under the duration. 14 at 30 fps, 29 at 60.
const mixedFrames = (fps) => Math.ceil((FADE_MS * fps) / 1000 - 1e-6) - 1;

// What the mean luma of each recorded frame says about the scenes: the picture is black, white, or
// a mix of both. `black` and `white` are the medians of the two halves, as the levels are those of
// the encode (16 and 235 for full black and white).
function fadeShape(luma) {
  const dark = luma.values.filter((v) => v < 126);
  const light = luma.values.filter((v) => v >= 126);
  const black = median(dark);
  const white = median(light);
  const kind = (v) => (v <= black + LIMITS.fadeLumaLevels ? 'black' : v >= white - LIMITS.fadeLumaLevels ? 'white' : 'mixed');
  const frames = luma.values.map((v, i) => ({ t: luma.times[i], v, kind: kind(v) }));
  // Every stretch of mixed frames, with the flat picture before and after it.
  const runs = [];
  for (let i = 0; i < frames.length; i++) {
    if (frames[i].kind !== 'mixed') continue;
    let end = i;
    while (end + 1 < frames.length && frames[end + 1].kind === 'mixed') end++;
    runs.push({ before: frames[i - 1] ?? null, mixed: frames.slice(i, end + 1), after: frames[end + 1] ?? null });
    i = end;
  }
  const cuts = frames.filter((f, i) => i > 0 && frames[i - 1].kind === 'white' && f.kind === 'black').length;
  return { black, white, frames, runs, cuts };
}

// One stream at `fps`: black to white with a fade and back with a cut, `FADE_CYCLES` times, with a
// tone playing in both scenes.
async function fadeStream(env, tag, fps, tone) {
  const doc = buildDocument({ rtmpUrl: env.rtmp, files: [tone], frameRate: fps, fadeMs: FADE_MS });
  await withStream(env, tag, doc, { recordSeconds: 120 }, async (client, recorder) => {
    await sleep(3000); // let the picture and the sound settle
    const from = await startCounters(client);
    for (let i = 0; i < FADE_CYCLES; i++) {
      await client.request('program.setScene', { sceneId: WHITE });
      await sleep(2000);
      await client.request('program.setScene', { sceneId: BLACK });
      await sleep(2000);
    }
    checkGrowth(`${fps} fps`, from, counters(client));
    reportStats(client);
    await recorder.stop();

    const label = `${fps} fps`;
    const period = 1000 / fps;
    const luma = await videoLuma(recorder.file, tag);
    const shape = fadeShape(luma);
    if (!check(`${label}: black and white pictures`, `black ${f1(shape.black)}, white ${f1(shape.white)}, ${luma.values.length} frames`, 'both found, and 100 levels apart', shape.white - shape.black > 100)) return;
    const fades = shape.runs.filter((run) => run.before?.kind === 'black' && run.after?.kind === 'white');
    if (!check(`${label}: fades from black to white`, `${fades.length}`, `${FADE_CYCLES}`, fades.length === FADE_CYCLES)) return;

    const want = mixedFrames(fps);
    const counts = fades.map((run) => run.mixed.length);
    check(`${label}: mixed frames in each fade`, `${list(counts, 0)}`, `${want} +/-${LIMITS.fadeFrames}, the rule of transition.rs`, counts.every((n) => Math.abs(n - want) <= LIMITS.fadeFrames));
    // From the last black frame to the first white one: 15 periods for 500 ms at 30 fps.
    const lengths = fades.map((run) => (run.after.t - run.before.t) * 1000);
    check(`${label}: length of each fade`, `${list(lengths)} ms`, `${FADE_MS} +/-${f1(LIMITS.fadeFrames * period)} ms (${LIMITS.fadeFrames} frames)`, lengths.every((ms) => Math.abs(ms - FADE_MS) <= LIMITS.fadeFrames * period));
    // The luma goes up: no frame is lower than an earlier one by more than a few levels.
    const falls = fades.map((run) => {
      const ramp = [run.before, ...run.mixed, run.after].map((f) => f.v);
      return ramp.reduce((worst, v, i) => Math.max(worst, Math.max(...ramp.slice(0, i)) - v), 0);
    });
    check(`${label}: luma never falls in a fade`, `deepest fall ${list(falls)} levels`, `at most ${LIMITS.fadeLumaLevels} levels`, falls.every((fall) => fall <= LIMITS.fadeLumaLevels));

    // The way back is a cut: white is followed by black, and no mixed frame is anywhere else.
    check(`${label}: cuts from white to black`, `${shape.cuts}`, `${FADE_CYCLES}`, shape.cuts === FADE_CYCLES);
    const stray = shape.runs.filter((run) => !fades.includes(run)).reduce((sum, run) => sum + run.mixed.length, 0);
    check(`${label}: mixed frames outside the fades`, `${stray}`, '0', stray === 0);

    // No frame dropped or doubled: every gap between stamps is one period.
    const gaps = shape.frames.slice(1).map((f, i) => (f.t - shape.frames[i].t) * 1000);
    const off = gaps.filter((gap) => Math.abs(gap - period) > LIMITS.frameGapMs);
    check(`${label}: gaps between frames`, `${gaps.length} gaps, ${off.length} off (${list(off)} ms)`, `${f1(period)} +/-${LIMITS.frameGapMs} ms, all`, gaps.length > 0 && off.length === 0);

    await steadyTone(label, recorder.file, tag, wavPeakDb(tone));
  });
}

// A fade of 500 ms from black to white, three times, and a cut back each time: at 30 and 60 fps, with a
// tone playing. Bridge must advertise `scene_transitions`, or the case fails at once.
async function caseFade(env) {
  const advertised = env.features.includes('scene_transitions');
  if (!check('feature scene_transitions', advertised ? 'advertised' : 'missing: no fade can be tested', 'advertised', advertised)) return;
  const tone = await makeTone('fade');
  tone.assetId = uuid(36);
  await uploadAsset(tone);
  for (const fps of env.fps ? [env.fps] : [30, 60]) await fadeStream(env, `fade-${fps}`, fps, tone);
}

// Megabytes, and CPU cores used between two samples of one process. '-' when a sample failed.
const mb = (bytes) => f1(bytes / 1e6);
function cores(from, to, name) {
  if (!from?.[name] || !to?.[name]) return '-';
  return round((to[name].cpuMs - from[name].cpuMs) / (to.at - from.at), 2);
}

// Samples our Bridge and its encoder once a minute, by PID, and prints a line each time, so a reader
// of the log sees that the run is alive. A sample that fails is only a line. The two PowerShell calls
// have 20 s each, so one sample ends before the next one starts.
function startSampling(env, client, { recordingFile = null } = {}) {
  const rows = [];
  let encoder = null;
  let recorder = null;
  const sample = async () => {
    const row = {
      at: now(),
      minute: (now() - client.liveAt) / 60000,
      counters: counters(client),
      speed: client.stats?.speed ?? null,
      driftPpm: (client.stats?.audio?.sources ?? []).map((source) => source.driftPpm),
      bridge: null,
      ffmpeg: null,
      recorder: null,
    };
    let problem = '';
    try {
      // After a sample without it the encoder is looked for again.
      encoder ??= await findEncoder(env).catch((error) => ((problem = `; ${error.message}`), null));
      if (recordingFile) recorder ??= await findRecorder(env, recordingFile).catch((error) => ((problem += `; ${error.message}`), null));
      const pids = [env.bridgePid, ...[encoder, recorder].filter((pid) => pid !== null)];
      row.at = now();
      const found = await readProcesses(pids);
      row.bridge = found.get(env.bridgePid) ?? null;
      row.ffmpeg = found.get(encoder) ?? null;
      row.recorder = found.get(recorder) ?? null;
      if (!row.ffmpeg) encoder = null;
      if (!row.recorder) recorder = null;
    } catch (error) {
      problem = `; sample failed: ${error.message}`;
    }
    const previous = rows.at(-1);
    rows.push(row);
    const c = row.counters;
    info(
      `${f1(row.minute)} min`,
      `bridge ${row.bridge ? `${mb(row.bridge.privateBytes)} MB, ${row.bridge.handles} handles` : '-'}, ${cores(previous, row, 'bridge')} cores; ` +
        `ffmpeg ${cores(previous, row, 'ffmpeg')} cores; ` +
        (recordingFile ? `recorder ${cores(previous, row, 'recorder')} cores; ` : '') +
        (c ? `filledMs=${c.filledMs} droppedMs=${c.droppedMs} skipped=${c.encoderSkippedFrames}` : 'no runtime.stats') +
        `${client.broken() ? `; ${client.broken()}` : ''}${problem}`,
    );
    if (rows.length > 1 && (rows.length - 1) % WINDOW_MINUTES === 0) printTable(rows[rows.length - 1 - WINDOW_MINUTES], row);
  };
  let busy = sample();
  const timer = setInterval(() => (busy = sample()), SAMPLE_MS);
  return {
    rows,
    async stop() {
      clearInterval(timer);
      await busy;
      // The last minutes have no sample on the minute: take one more and close with a table line.
      await sample();
      if ((rows.length - 1) % WINDOW_MINUTES !== 0) printTable(rows[Math.max(0, rows.length - 1 - WINDOW_MINUTES)], rows.at(-1));
    },
  };
}

// The line for the last ten minutes. The columns are named in each one, the log is long.
function printTable(from, to) {
  const side = (name) => {
    const p = to[name];
    return p ? `${mb(p.privateBytes)} MB private, ${mb(p.workingSet)} MB working set, ${p.handles} handles, ${cores(from, to, name)} cores` : 'no sample';
  };
  const drift = to.driftPpm.length ? to.driftPpm.map((ppm) => f1(ppm)).join(', ') : '-';
  const recorder = to.recorder ? ` | recorder ${side('recorder')}` : '';
  info(`table ${Math.round(to.minute)} min`, `| bridge ${side('bridge')} | ffmpeg ${side('ffmpeg')}${recorder} | speed ${to.speed ?? '-'} | driftPpm ${drift} |`);
}

// Memory and handles of Bridge: the median of the ten minutes after the warm-up against the last ten.
function checkFlat(rows) {
  const sampled = rows.filter((row) => row.bridge);
  const end = rows.at(-1)?.minute ?? 0;
  const first = sampled.filter((row) => row.minute >= WARMUP_MINUTES && row.minute < WARMUP_MINUTES + WINDOW_MINUTES);
  const last = sampled.filter((row) => row.minute > end - WINDOW_MINUTES);
  const need = WINDOW_MINUTES / 2; // half of the samples may fail
  if (!check('samples of Bridge after the warm-up and at the end', `${first.length} and ${last.length}`, `at least ${need} each`, first.length >= need && last.length >= need)) return;
  const medians = (read) => [first, last].map((part) => median(part.map((row) => read(row.bridge))));
  const [memoryFrom, memoryTo] = medians((bridge) => bridge.privateBytes);
  const grownMb = (memoryTo - memoryFrom) / 1e6;
  check('private memory of Bridge', `${mb(memoryFrom)} to ${mb(memoryTo)} MB`, `grows less than ${LIMITS.privateMb} MB`, grownMb < LIMITS.privateMb);
  const [handlesFrom, handlesTo] = medians((bridge) => bridge.handles);
  check('handles of Bridge', `${handlesFrom} to ${handlesTo}`, `grow less than ${LIMITS.handles}`, handlesTo - handlesFrom < LIMITS.handles);
}

// Waits until `at`. Returns early when the stream broke: nothing is left to wait for then.
async function waitWhileLive(client, at) {
  while (now() < at && client.broken() === null) await sleep(Math.min(1000, Math.max(0, at - now())));
}

// The same three places for every soak: the start, the middle (no middle under 5 minutes) and the end.
const soakParts = (minutes) => ['start', ...(minutes >= 5 ? ['middle'] : []), 'end'];

// The soak of `sync-long` and `record-long`: a stream for `--minutes` (3 or more), three recordings of
// the stream of `SYNC_SECONDS` at the start, in the middle and at the end, and samples of our own
// processes all the time. `record` also records the Program to a file for the whole time, and the
// file is measured in the same three places once it is finished. The stream is measured after the
// last counters are taken, so decoding cannot disturb it.
async function soak(env, name, { record, video = null }) {
  const minutes = env.longMinutes;
  if (!(minutes >= 3)) throw new Error(`${name} needs --minutes 3 or more`);
  const fps = env.fps ?? 30;
  // `video`: a clip that loops with its sound (`video-sound-long`) instead of the synthetic camera.
  const doc = video
    ? buildVideoDocument(env, { clips: [video], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }], frameRate: fps, size: env.size })
    : buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, size: env.size, sync: {} });
  info('plan', `${minutes} min at ${env.size.width}x${env.size.height}, ${fps} fps${record ? ', with a recording of the whole time' : ''}`);
  await withStream(env, name, doc, { record: false, sceneId: video ? VIDEO_SCENE : SYNC_SCENE }, async (client) => {
    const from = await startCounters(client);
    const recording = record ? await startRecording(client) : null; // after `from`: any harm to the stream counts
    const endAt = client.liveAt + minutes * 60000;
    const parts = soakParts(minutes).map((label) => ({
      label,
      at: label === 'start' ? 0 : label === 'middle' ? (client.liveAt + endAt) / 2 - (SYNC_SECONDS / 2) * 1000 : endAt - (SYNC_SECONDS + 2) * 1000,
    }));
    const sampling = startSampling(env, client, { recordingFile: recording?.file ?? null });
    let to = null;
    try {
      for (const part of parts) {
        await waitWhileLive(client, part.at);
        if (client.broken() !== null) break;
        try {
          const recorder = await startRecorder(env, `${name}-${part.label}`, SYNC_SECONDS);
          part.file = recorder.file;
          await recorder.finished();
          info('recording', `${part.label}: done`);
        } catch (error) {
          info('recording', `${part.label}: ${error.message}`); // the run goes on, the check below fails
        }
      }
      to = counters(client);
    } finally {
      await sampling.stop();
    }
    const ended = recording ? await stopRecording(client, recording) : null;
    const { rows } = sampling;

    for (const part of parts) {
      if (!check(`${part.label}: recording`, part.file ? 'made' : 'none', 'made', Boolean(part.file))) continue;
      const measured = video ? await measureVideoSound(part.file, `${name}-${part.label}`) : await measureSync(part.file, `${name}-${part.label}`);
      if (video) {
        // The limits of section 3.6 of the plan, for one minute at each place.
        report(judgeLoops(part.label, measured.flashes, measured.beeps, measured.offsets));
        report(judgeRhythm(part.label, measured.flashes, fps));
      } else {
        checkSync(part.label, measured, { fps, seconds: SYNC_SECONDS });
      }
      if (measured.offsets.length) part.mean = summary(measured.offsets).mean;
      if (part.label === 'start' || part.mean === undefined || parts[0].mean === undefined) continue;
      const diff = part.mean - parts[0].mean;
      const limit = video ? VIDEO_LIMITS.thirdsMs : LIMITS.syncLongMs;
      check(`means at the start and at the ${part.label} of ${minutes} min`, `${f1(diff)} ms`, `under ${limit} ms`, Math.abs(diff) < limit);
    }
    if (recording) await soakFile(name, { fps, minutes, recording, ended });
    checkGrowth('whole run', from, to);
    const warm = rows.find((row) => row.minute >= WARMUP_MINUTES && row.counters);
    if (minutes >= SOAK_MINUTES) {
      checkGrowth('after the warm-up', warm?.counters ?? null, to);
      checkFlat(rows);
    }
    const sampled = rows.filter((row) => row.bridge && row.ffmpeg && row.minute >= (warm?.minute ?? 0));
    const recorderCores = record ? `, recorder ${cores(sampled[0], sampled.at(-1), 'recorder')}` : '';
    info('CPU cores', `bridge ${cores(sampled[0], sampled.at(-1), 'bridge')}, ffmpeg ${cores(sampled[0], sampled.at(-1), 'ffmpeg')}${recorderCores}${warm ? ' after the warm-up' : ''}`);
    const speeds = rows.map((row) => row.speed).filter(Number.isFinite);
    if (speeds.length) info('encoder speed', `min=${Math.min(...speeds)} max=${Math.max(...speeds)}`);
    const drifts = rows.flatMap((row) => row.driftPpm).filter(Number.isFinite);
    if (drifts.length) info('driftPpm', `min=${f1(Math.min(...drifts))} max=${f1(Math.max(...drifts))}`);
    reportStats(client);
  });
}

// The file of `record-long`, finished: how it ended, GB per hour, and the sync of `SYNC_SECONDS` of it
// at the start, in the middle and at the end, cut out with a seek (the finished file has an index).
async function soakFile(name, { fps, minutes, recording, ended }) {
  check('recording ended', ended.state.state, 'idle, with no error on the way', ended.state.state === 'idle' && !recording.states().includes('error'));
  const bytes = fs.statSync(recording.file).size;
  const probe = await probeFile(recording.file);
  if (!check('length of the file', probe.seconds === null ? 'unknown' : `${f1(probe.seconds)} s`, `at least ${minutes - 1} min`, probe.seconds >= (minutes - 1) * 60)) return;
  info('size of the file', `${f1(bytes / 1e6)} MB in ${f1(probe.seconds)} s: ${round((bytes / 1e9 / probe.seconds) * 3600, 3)} GB per hour`);
  const means = {};
  for (const label of soakParts(minutes)) {
    const at = label === 'start' ? 3 : label === 'middle' ? probe.seconds / 2 - SYNC_SECONDS / 2 : probe.seconds - SYNC_SECONDS - 3;
    const measured = await measureSync(recording.file, `${name}-file-${label}`, { from: at, seconds: SYNC_SECONDS });
    checkSync(`file, ${label}`, measured, { fps, seconds: SYNC_SECONDS });
    checkSkipped(`file, ${label}`, measured.luma, fps, measured.matched);
    if (measured.offsets.length) means[label] = summary(measured.offsets).mean;
    if (label === 'start' || means[label] === undefined || means.start === undefined) continue;
    const diff = means[label] - means.start;
    check(`file: means at the start and at the ${label} of ${minutes} min`, `${f1(diff)} ms`, `under ${LIMITS.syncLongMs} ms`, Math.abs(diff) < LIMITS.syncLongMs);
  }
}

async function caseSyncLong(env) {
  await soak(env, 'sync-long', { record: false });
}

// By name only: a stream and a recording for the whole time (`sync-long`, and the file as well).
async function caseRecordLong(env) {
  if (!needRecording(env)) return;
  await soak(env, 'record-long', { record: true });
}

// ---------------------------------------------------------------------------------------------
// Stage 10, step R10: recordings of the Program to a file (`recording.start`, `recording.state`).
// Every file is in the folder of `--recording-dir`, which is `RECORDING_DIR`: `recordingPath` refuses
// a file anywhere else. There is no ffprobe on Windows, so a file is measured by decoding it, or from
// the text of `ffmpeg -i`. Counters of the recorder are not in the contract yet (step R11): skipped
// frames are measured from the file, from its frame stamps and from the flash pattern.

// A green that BT.601 and BT.709 turn into very different YUV (ADR-012: 33,255,136 as 601 is 14,225,133).
const COLOUR_RGB = { r: 33, g: 255, b: 136 };
const COLOUR_SCENE = uuid(5);
const RECORD_SECONDS = 20; // `record`
const COLOUR_SECONDS = 3; // `record`: the colour scene is on air this long, then the sync camera
const CYCLES = 3; // `record-stream`: recordings started and stopped while the stream is live
const CYCLE_SECONDS = 14; // `record-stream`: one of them
const FLASH_PERIOD_MS = 2005; // crates/bridge-platform/src/sync_test.rs FLASH_PERIOD_NS

function needRecording(env) {
  const ok = env.features.includes('recording');
  return check('feature recording', ok ? 'advertised' : 'missing: nothing can be recorded', 'advertised', ok);
}

// The sync document, plus one scene of the colour above.
function recordingDocument(env, { frameRate = env.fps ?? FRAME_RATE, size = env.size } = {}) {
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate, size, sync: {} });
  const hex = (n) => n.toString(16).padStart(2, '0');
  doc.project.scenes.push(colorScene(COLOUR_SCENE, 'Colour', `#${hex(COLOUR_RGB.r)}${hex(COLOUR_RGB.g)}${hex(COLOUR_RGB.b)}`));
  return doc;
}

const sleepUntil = (at) => sleep(Math.max(0, at - now()));
const isRecordingState = (...names) => (e) => e.type === 'recording.state' && names.includes(e.payload.state);
const stateNames = (events) => events.filter((e) => e.type === 'recording.state').map((e) => e.payload.state);

// A session without a stream: loads `doc`, puts `sceneId` on air and runs `body`. A recording left
// running is ended afterwards.
async function withSession(env, tag, doc, { sceneId = SYNC_SCENE }, body) {
  const client = await Client.connect(`${tag}-client`);
  try {
    const before = client.mark();
    client.revision = Date.now() * 1000 + (env.revision += 1);
    await client.request('session.load', { revision: client.revision, project: doc });
    await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 15000, 'session.state ready', before);
    await client.request('program.setScene', { sceneId });
    return await body(client);
  } finally {
    await endRecording(client);
    client.close();
  }
}

// Stops a recording that is still going, so that the next case can start its own.
async function endRecording(client) {
  if (client.closedAt !== null) return;
  const last = client.events.findLast((e) => e.type === 'recording.state')?.payload.state;
  if (last !== 'starting' && last !== 'recording') return;
  const mark = client.mark();
  await client.request('recording.stop', {}).catch(() => {});
  await client.waitFor(isRecordingState('idle', 'error'), 25000, 'the recording to end', mark).catch(() => {});
}

// The path of a file named by `recording.state`: only in our own recording folder.
function recordingPath(payload) {
  const ours = Boolean(payload.folder && payload.file) && samePathKey(payload.folder) === samePathKey(RECORDING_DIR);
  check('recording is in our folder', `${payload.folder}`, RECORDING_DIR, ours);
  if (!ours) throw new Error(`the file is not in ${RECORDING_DIR}; it is not touched`);
  return path.join(RECORDING_DIR, payload.file);
}

// recording.start, and the wait until data is in the file. `at` is when the state said so.
async function startRecording(client) {
  const mark = client.mark();
  const asked = now();
  await client.request('recording.start', {});
  const event = await client.waitFor(isRecordingState('recording', 'error'), 20000, 'recording.state recording', mark);
  if (event.payload.state === 'error') throw new Error(`recording.state error: ${JSON.stringify(event.payload.error)}`);
  const lag = client.events.slice(mark).filter((e) => e.type === 'recording.state').map((e) => `${e.payload.state} ${f1(e.at - asked)}`).join(', ');
  info('recording.start', `states after ${lag} ms`);
  return { mark, asked, at: event.at, file: recordingPath(event.payload), name: event.payload.file, states: () => stateNames(client.events.slice(mark)) };
}

// recording.stop, and the wait until the file is finished.
async function stopRecording(client, recording) {
  const mark = client.mark();
  const askedAt = now();
  await client.request('recording.stop', {});
  const end = await client.waitFor(isRecordingState('idle', 'error'), 25000, 'recording.state idle', mark);
  return { at: end.at, ms: end.at - askedAt, state: end.payload };
}

// Runs ffmpeg and returns all of its stderr (`-i` alone prints the streams and ends with an error).
function ffmpegText(args) {
  return new Promise((resolve, reject) => {
    const child = track(spawn(FFMPEG_EXE, ['-hide_banner', ...args], { stdio: ['ignore', 'ignore', 'pipe'], windowsHide: true, cwd: WORK_DIR }), 'probe');
    let text = '';
    child.stderr.on('data', (chunk) => (text += chunk));
    child.once('error', reject);
    child.once('exit', () => resolve(text));
  });
}

// What `ffmpeg -i file` says of the picture: codec, size, frame rate, the colour tag, and the length
// of a finished file (null for one without it).
async function probeFile(file) {
  const text = await ffmpegText(['-i', file]);
  const video = /Stream #\d+:\d+[^\n]*: Video: ([^\n]*)/.exec(text)?.[1] ?? '';
  const size = /, (\d+)x(\d+)/.exec(video);
  // `yuv420p(tv, bt709, progressive)`: range, then colorspace (or colorspace/primaries/transfer when
  // they differ), then the field order. A part that is not there is not printed.
  const tag = (/(?:yuv|nv)\w*\(([^)]*)\)/.exec(video)?.[1] ?? '').split(', ');
  const time = /Duration: (\d+):(\d+):(\d+(?:\.\d+)?)/.exec(text);
  return {
    codec: video.split(/[ ,]/)[0],
    width: size ? Number(size[1]) : null,
    height: size ? Number(size[2]) : null,
    fps: Number.parseFloat(/([\d.]+) fps/.exec(video)?.[1]),
    range: tag.find((part) => part === 'tv' || part === 'pc') ?? null,
    matrix: tag.find((part) => /^(bt|smpte|unknown|fcc|ycgco|gbr)/.test(part))?.split('/')[0] ?? null,
    seconds: time ? Number(time[1]) * 3600 + Number(time[2]) * 60 + Number(time[3]) : null,
  };
}

// The RGB of the middle of the picture at `at` seconds, decoded with an explicit matrix, so that the
// answer does not depend on the tag of the file. 4:2:0 and a flat scene: the middle is flat.
async function decodedColour(file, tag, { width, height }, at, matrix = 'bt709') {
  const out = `colour-${tag}.rgb`;
  await ffmpeg(['-ss', String(at), '-i', file, '-an', '-frames:v', '1', '-vf', `scale=in_color_matrix=${matrix}:in_range=tv,format=rgb24`, '-f', 'rawvideo', out]);
  const data = fs.readFileSync(path.join(WORK_DIR, out));
  const offset = ((height >> 1) * width + (width >> 1)) * 3;
  return { r: data[offset], g: data[offset + 1], b: data[offset + 2] };
}

// The picture of a file: H.264 at the wanted size and rate, tagged BT.709, limited range.
function checkPicture(label, probe, { width, height, fps }) {
  check(`${label}: codec`, `${probe.codec}`, 'h264', probe.codec === 'h264');
  check(`${label}: size`, `${probe.width}x${probe.height}`, `${width}x${height}`, probe.width === width && probe.height === height);
  check(`${label}: frame rate in the header`, `${probe.fps}`, `${fps} +/-3%`, Math.abs(probe.fps - fps) <= (fps * LIMITS.recordFramesPct) / 100);
}

// The tag of the colour, and a known colour of the scene decoded as BT.709 (as in the e2e of the encoder).
async function checkColour(label, file, tag, probe, at, matrix = 'bt709') {
  check(`${label}: colour tag`, `range ${probe.range}, matrix ${probe.matrix}`, 'range tv, matrix bt709', probe.range === 'tv' && probe.matrix === 'bt709');
  const got = await decodedColour(file, tag, probe, at, matrix);
  const worst = Math.max(Math.abs(got.r - COLOUR_RGB.r), Math.abs(got.g - COLOUR_RGB.g), Math.abs(got.b - COLOUR_RGB.b));
  check(
    `${label}: known colour, decoded as BT.709`,
    `${got.r},${got.g},${got.b}`,
    `${COLOUR_RGB.r},${COLOUR_RGB.g},${COLOUR_RGB.b} +/-${LIMITS.colourLevels}`,
    worst <= LIMITS.colourLevels,
  );
}

// Skipped frames of a file, from the file alone. The recorder takes frames at `-framerate`, so a frame
// it did not get may leave no hole in the stamps: the flashes of the sync camera come every 2.005 s of
// Program time, so their spacing in the file shows frames that are missing (or doubled), as far as
// the edge of a flash can be placed: to one frame.
function frameFacts(luma, fps, flashes = risingEdges(luma, 126, 126)) {
  const period = 1000 / fps;
  const gaps = luma.times.slice(1).map((time, i) => (time - luma.times[i]) * 1000);
  const missing = gaps.reduce((sum, gap) => (gap > period + LIMITS.frameGapMs ? sum + Math.max(1, Math.round(gap / period) - 1) : sum), 0);
  const doubled = gaps.filter((gap) => gap < period - LIMITS.frameGapMs).length;
  // The first flash is left out: a camera that opens during it shows it late (a measured 105 ms).
  // The flashes in the list may not be all of them (one without a beep is left out), so the number
  // of periods between the first and the last is the nearest whole one.
  const edges = flashes.slice(1);
  const spanMs = (edges.at(-1) - edges[0]) * 1000;
  const cadenceMs = Math.round(spanMs / FLASH_PERIOD_MS) * FLASH_PERIOD_MS;
  return { period, gaps: gaps.length, missing, doubled, flashes: flashes.length, offFrames: edges.length > 1 ? (spanMs - cadenceMs) / period : NaN, used: edges.length };
}

// A moving picture, no stamp with a hole in it, and the flash cadence of the Program. `flashes`: the
// times of the flashes to use, when the picture has others (a measurement of sync lists the right ones).
function checkSkipped(label, luma, fps, flashes) {
  const facts = frameFacts(luma, fps, flashes);
  const lo = Math.min(...luma.values);
  const hi = Math.max(...luma.values);
  check(`${label}: moving picture`, `${facts.flashes} flashes, luma ${f1(lo)} to ${f1(hi)}`, 'at least 2 flashes, black and white', facts.flashes >= 2 && lo < 126 && hi > 126);
  check(`${label}: frames missing or doubled in the stamps`, `${facts.missing} missing, ${facts.doubled} doubled in ${facts.gaps} gaps`, `${LIMITS.skippedFrames}`, facts.missing === LIMITS.skippedFrames && facts.doubled === 0);
  // Edges sit on frames: the span of n flashes is right within one frame, plus the rounding of two stamps.
  const ok = Math.abs(facts.offFrames) <= LIMITS.cadenceFrames + LIMITS.frameGapMs / facts.period;
  check(`${label}: flash cadence in the file`, `${f1(facts.offFrames)} frames off over ${facts.used} flashes`, `+/-${LIMITS.cadenceFrames} frame, at least 2 flashes after the first`, ok);
  return facts;
}

// Frames in a file against what the time asked for.
// `startUpMs`: the count starts at the request of a recording, and ffmpeg may take its first frame that
// much later. A lost end looks the same here; `record` tells the two apart with its change of scene.
function checkFrameCount(label, luma, fps, seconds, startUpMs = 0) {
  const want = fps * seconds;
  const n = luma.values.length;
  const margin = (want * LIMITS.recordFramesPct) / 100;
  const late = (fps * startUpMs) / 1000;
  const limit = `${f1(want)} +/-${LIMITS.recordFramesPct}%${late ? `, and up to ${f1(late)} fewer for the start-up` : ''}`;
  check(`${label}: frames`, `${n}`, limit, n >= want - margin - late && n <= want + margin);
}

// Seconds of picture and of sound that a file decodes to, also when it has no index (a killed file).
async function decodedSeconds(file, tag, fps) {
  const luma = await videoLuma(file, tag);
  const sound = await audioWindows(file, tag);
  return { video: luma.times.length ? luma.times.at(-1) + 1 / fps : 0, audio: sound.times.length ? sound.times.at(-1) + 0.001 : 0, luma };
}

// A file that was cut short: it decodes to at least `elapsed` minus `LIMITS.killedLossSeconds`.
async function checkSurvived(label, file, tag, fps, elapsedSeconds) {
  const bytes = fs.existsSync(file) ? fs.statSync(file).size : 0;
  if (!check(`${label}: the file is there`, `${bytes} bytes`, 'not empty', bytes > 0)) return;
  const got = await decodedSeconds(file, tag, fps);
  const need = elapsedSeconds - LIMITS.killedLossSeconds;
  check(`${label}: picture decodes to`, `${f1(got.video)} s of ${f1(elapsedSeconds)} s`, `at least ${f1(need)} s`, got.video >= need);
  check(`${label}: sound decodes to`, `${f1(got.audio)} s of ${f1(elapsedSeconds)} s`, `at least ${f1(need)} s`, got.audio >= need);
}

// The session states since `mark`: none that is not `state`.
function checkSession(client, mark, state, label = 'session') {
  const other = client.events.slice(mark).filter((e) => e.type === 'session.state' && e.payload.state !== state);
  check(label, other.length ? other.map((e) => e.payload.state).join(', ') : state, `stays ${state}`, other.length === 0);
}

// CPU of Bridge and of the recorder between two samples: information for the choice of the quality.
async function loadSample(env, file) {
  try {
    const recorder = await findRecorder(env, file);
    const found = await readProcesses([env.bridgePid, recorder]);
    return { at: now(), bridge: found.get(env.bridgePid) ?? null, recorder: found.get(recorder) ?? null };
  } catch (error) {
    info('load', `no sample: ${error.message}`);
    return null;
  }
}

// ---------------------------------------------------------------------------------------------
// The cases.

// 20 s with no stream. The picture of the first seconds is a colour scene, then the sync camera.
async function caseRecord(env) {
  if (!needRecording(env)) return;
  const fps = env.fps ?? FRAME_RATE;
  const { width, height } = env.size;
  await withSession(env, 'record', recordingDocument(env), { sceneId: COLOUR_SCENE }, async (client) => {
    const sessionMark = client.mark();
    const recording = await startRecording(client);
    // The seconds count from the request: the file takes the frames from then on, and the state
    // `recording` comes about a second later, when ffmpeg has written the first data.
    await sleepUntil(recording.asked + 2000);
    const before = await loadSample(env, recording.file);
    await sleepUntil(recording.asked + COLOUR_SECONDS * 1000);
    await client.request('program.setScene', { sceneId: SYNC_SCENE });
    const sceneAt = now(); // the answer to the request: the load sample above may have delayed it
    await sleepUntil(recording.asked + (RECORD_SECONDS - 3) * 1000);
    const after = await loadSample(env, recording.file);
    await sleepUntil(recording.asked + RECORD_SECONDS * 1000);
    const ended = await stopRecording(client, recording);

    check('recording ended', ended.state.state, 'idle', ended.state.state === 'idle');
    check('recording.state on the way', recording.states().join(', '), 'starting, recording, stopping, idle', /^(starting, )*recording, stopping, idle$/.test(recording.states().join(', ')));
    checkSession(client, sessionMark, 'ready');
    // runtime.stats.recording (contract 1.13): numbers of the recorder while the session is `ready`, and
    // no sample once the recording has ended.
    report(judgeRecordSamples('stats', client.statsLog, recording.at + 1500, ended.at - ended.ms, freeBytesOf(RECORDING_DIR)));
    await sleepUntil(ended.at + 3500);
    report(judgeQuietAfter('stats', client.statsLog, ended.at, now()));
    const bytes = fs.statSync(recording.file).size;
    const probe = await probeFile(recording.file);
    checkPicture('file', probe, { width, height, fps });
    await checkColour('file', recording.file, 'record', probe, 1);
    const luma = await videoLuma(recording.file, 'record'); // the whole file: frames and holes in the stamps
    // The colour scene ends where the picture first goes dark. The sync camera opens after that, and
    // its first flash can be seen late, when the camera opens during it: the sync is measured from
    // a flash period (and a margin for the opening) later.
    const dark = luma.values.findIndex((v, i) => i > 0 && v < 126 && luma.values[i - 1] >= 126);
    if (!check('colour scene first, then the sync camera', dark > 0 ? `${f1(luma.times[dark])} s` : 'no change of scene', 'a change of scene in the file', dark > 0)) return;
    // (a) The scene was changed (sceneAt) this long after the request, and the file shows the change
    // luma.times[dark] after its first frame: the difference is the time ffmpeg took to accept the
    // first frame. (b) From the change to the stop request the file must have every frame.
    const startUp = (sceneAt - recording.asked) / 1000 - luma.times[dark];
    check('file: first frame after the request', `${f1(startUp * 1000)} ms`, `0 to ${LIMITS.recordStartUpMs} ms`, startUp * 1000 >= -LIMITS.recordStartUpSlackMs && startUp * 1000 <= LIMITS.recordStartUpMs);
    const stopAt = ended.at - ended.ms;
    checkFrameCount('file: change of scene to the stop request', { values: luma.values.slice(dark) }, fps, (stopAt - sceneAt) / 1000);
    const from = luma.times[dark] + 2.5;
    const length = Math.floor(luma.times.at(-1) - from - 0.5);
    const measured = await measureSync(recording.file, 'record', { from, seconds: length });
    checkSkipped('file', luma, fps, measured.matched);
    checkSync('file', measured, { fps, seconds: length });
    const seconds = luma.times.at(-1) + 1 / fps;
    info('timing', `stop answered ${f1(ended.ms)} ms after the request; the file is ${f1(seconds)} s`);
    info('file', `${recording.name}: ${f1(bytes / 1e6)} MB in ${f1(seconds)} s = ${round((bytes / 1e9 / seconds) * 3600, 3)} GB per hour`);
    if (before?.recorder && after?.recorder) {
      info('load', `recorder ${cores(before, after, 'recorder')} cores, Bridge ${cores(before, after, 'bridge')} cores; file seconds per second ${f1(seconds / ((ended.at - recording.asked - ended.ms) / 1000))}`);
    }
  });
  await recordFolderError(env);
}

// Free bytes of the disk of `dir`, as the file system says.
function freeBytesOf(dir) {
  const stat = fs.statfsSync(dir);
  return Number(stat.bavail) * Number(stat.bsize);
}

// The recording folder cannot be made: a file stands where the folder should go. Bridge is started
// again for this with that folder, and again with the right one afterwards.
async function recordFolderError(env) {
  const blocker = path.join(WORK_DIR, 'not-a-folder');
  const folder = path.join(blocker, 'recordings');
  fs.writeFileSync(blocker, 'a file where a folder is wanted');
  await restartBridge(env, folder);
  try {
    await withSession(env, 'record-folder', recordingDocument(env), {}, async (client) => {
      const mark = client.mark();
      const asked = now();
      await client.request('recording.start', {}); // ack: accepted; the failure comes as a state
      const failed = await client.waitFor(isRecordingState('error'), LIMITS.recordErrorMs, 'recording.state error', mark).catch(() => null);
      check('folder that cannot be made: recording.state error', failed ? `${f1(failed.at - asked)} ms` : 'never', `within ${LIMITS.recordErrorMs} ms`, Boolean(failed));
      const error = failed?.payload.error;
      check('what it says', `code=${error?.code} reason=${error?.details?.reason}`, 'recording_failed, folder_unavailable', error?.code === 'recording_failed' && error?.details?.reason === 'folder_unavailable');
      check('nothing was made', fs.existsSync(folder) ? 'the folder is there' : 'no folder', 'no folder', !fs.existsSync(folder));
      checkSession(client, mark, 'ready');
    });
  } finally {
    await restartBridge(env);
    fs.rmSync(blocker, { force: true });
  }
}

// Three recordings, started and stopped while the stream is live. The stream goes on as before, and
// the file of the stream and every recording are in sync.
async function caseRecordStream(env) {
  if (!needRecording(env)) return;
  const fps = env.fps ?? FRAME_RATE;
  const { width, height } = env.size;
  const doc = recordingDocument(env);
  await withStream(env, 'record-stream', doc, { recordSeconds: SYNC_SECONDS, sceneId: SYNC_SCENE }, async (client, recorder) => {
    const from = await startCounters(client);
    const sessionMark = client.mark();
    const files = [];
    for (let i = 0; i < CYCLES; i++) {
      const recording = await startRecording(client);
      files.push(recording);
      await sleepUntil(recording.asked + CYCLE_SECONDS * 1000);
      const ended = await stopRecording(client, recording);
      check(`recording ${i + 1} ended`, ended.state.state, 'idle', ended.state.state === 'idle');
      // `recording` is set in the file and null between the files, while the stream's samples go on.
      report(judgeRecordingWindow(`recording ${i + 1}: runtime.stats.recording set`, client.statsLog, recording.at + 1500, ended.at - ended.ms, true));
      await sleep(3500);
      report(judgeRecordingWindow(`after recording ${i + 1}: runtime.stats.recording null`, client.statsLog, ended.at + 2000, now(), false));
    }
    const to = counters(client);
    checkSession(client, sessionMark, 'running', 'session while recording');
    checkGrowth('stream during three recordings', from, to);
    reportStats(client);
    const names = new Set(files.map((recording) => recording.name));
    check('files', `${files.map((recording) => recording.name).join(', ')}`, `${CYCLES} different names`, names.size === CYCLES);
    await recorder.finished();
    checkSync('stream', await measureSync(recorder.file, 'record-stream'), { fps, seconds: SYNC_SECONDS });
    for (const [i, recording] of files.entries()) {
      const label = `file ${i + 1}`;
      const measured = await measureSync(recording.file, `record-stream-${i + 1}`);
      checkPicture(label, await probeFile(recording.file), { width, height, fps });
      checkFrameCount(label, measured.luma, fps, CYCLE_SECONDS, LIMITS.recordStartUpMs);
      checkSkipped(label, measured.luma, fps, measured.matched);
      checkSync(label, measured, { fps, seconds: CYCLE_SECONDS });
    }
  });
}

// The publishing ffmpeg is killed while a recording runs, and the stream is resumed. The recording
// does not notice, and its sound and picture stay in sync.
async function caseRecordRtmpKilled(env) {
  if (!needRecording(env)) return;
  const fps = env.fps ?? FRAME_RATE;
  const doc = recordingDocument(env);
  await withStream(env, 'record-rtmp-killed', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    await startCounters(client);
    const recording = await startRecording(client);
    await sleepUntil(recording.at + 6000);
    const encoder = await findEncoder(env); // searched before the kill is timed
    const killed = client.mark();
    killOne(encoder);
    info('killed', `ffmpeg PID ${encoder} of the stream, child of Bridge ${env.bridgePid}`);
    const failed = await client.waitFor((e) => e.type === 'rtmp.state' && e.payload.state === 'error', 10000, 'rtmp.state error', killed).catch(() => null);
    check('the stream ended (rtmp.state error)', failed ? 'error' : 'never', 'error: the kill did something', Boolean(failed));
    await sleep(3000);
    const resumed = client.mark();
    await client.request('stream.resume', {});
    const back = await client.waitFor((e) => e.type === 'rtmp.state' && ['live', 'error'].includes(e.payload.state), (LIMITS.resumeSeconds + 2) * 1000, 'live', resumed).catch(() => null);
    check('live after stream.resume', back?.payload.state ?? 'never', 'live', back?.payload.state === 'live');
    client.liveMark = resumed; // the error above was asked for
    await sleepUntil(recording.asked + 20000);
    const states = recording.states();
    const ended = await stopRecording(client, recording);
    check('recording.state while the stream died and came back', states.join(', '), 'recording, nothing else', states.every((state) => state === 'starting' || state === 'recording'));
    check('recording ended', ended.state.state, 'idle', ended.state.state === 'idle');
    const measured = await measureSync(recording.file, 'record-rtmp-killed');
    checkFrameCount('file', measured.luma, fps, 20, LIMITS.recordStartUpMs);
    checkSkipped('file', measured.luma, fps, measured.matched);
    checkSync('file', measured, { fps, seconds: 20 });
  });
}

// The recorder's ffmpeg is suspended (by its PID, and nothing else): the file stops growing while the
// process stays alive, as with a drive that does not answer. Bridge ends the recording with
// `write_failed` (15 s without growth, then the stop with its 15 s grace), the stream does not notice,
// the process is gone, and a new recording works. A suspended process is not a hung disk: this checks
// the watchdog, not the drive.
async function caseRecordStalled(env) {
  if (!needRecording(env)) return;
  const doc = recordingDocument(env);
  await withStream(env, 'record-stalled', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    const from = await startCounters(client);
    const recording = await startRecording(client);
    await sleepUntil(recording.at + 6000);
    const pid = await findRecorder(env, recording.file); // searched before the suspend is timed
    const marked = client.mark();
    const suspendedAt = now();
    let suspended = false;
    try {
      suspended = suspendWorked(await powershell(suspendCommand(pid)));
      check('the recorder is suspended', `PID ${pid}`, 'NtSuspendProcess answered 0', suspended);
      if (!suspended) return;
      info('suspended', `ffmpeg PID ${pid} of the recording, child of Bridge ${env.bridgePid}`);
      const failed = await client.waitFor(isRecordingState('error'), 45000, 'recording.state error', marked).catch(() => null);
      report(judgeStall('stalled recorder', failed, suspendedAt));
      await sleep(2000);
      const left = await stillRunning([pid]);
      check('the suspended recorder is gone', left.length ? 'still running' : 'gone', 'gone', left.length === 0);
    } finally {
      // Never leave it suspended: a Bridge that failed to end it would hold the file.
      if (suspended && (await stillRunning([pid]).catch(() => [pid])).length) await powershell(suspendCommand(pid, true)).catch(() => {});
    }
    checkGrowth('stream while the recorder was stalled', from, counters(client));
    const again = await startRecording(client);
    await sleepUntil(again.at + 4000);
    const ended = await stopRecording(client, again);
    check('a new recording after the stall', `${ended.state.state}, ${again.name}`, 'idle, another file', ended.state.state === 'idle' && again.name !== recording.name);
  });
}

// The open Explorer windows: `HWND path` lines, the path being the folder each one shows.
function explorerWindows() {
  return powershell(
    `$shell = New-Object -ComObject Shell.Application; ` +
      `foreach ($w in $shell.Windows()) { try { [Console]::Out.WriteLine('{0} {1}', $w.HWND, $w.Document.Folder.Self.Path) } catch {} }; ` +
      `[Console]::Out.WriteLine('end')`,
  ).then(parseShellWindows);
}

// Closes the Explorer windows with these HWNDs and no others.
function closeExplorerWindows(hwnds) {
  if (!hwnds.length || !hwnds.every(Number.isInteger)) return Promise.resolve();
  return powershell(
    `$want = @(${hwnds.join(',')}); $shell = New-Object -ComObject Shell.Application; ` +
      `foreach ($w in $shell.Windows()) { try { if ($want -contains [int]$w.HWND) { $w.Quit() } } catch {} }; [Console]::Out.WriteLine('end')`,
  ).catch(() => {});
}

// By name only: it opens a window on the desktop of the person running this. Two requests give ONE new
// Explorer window at our folder, and only that window is closed. Then Bridge is started with a folder
// that does not exist: the command is refused, nothing is made and nothing opens.
async function caseOpenFolder(env) {
  if (!needRecording(env)) return;
  const advertised = env.features.includes('recording_open_folder');
  if (!check('feature recording_open_folder', advertised ? 'advertised' : 'missing', 'advertised on Windows', advertised)) return;
  // The folder must exist: a short recording makes it.
  await withSession(env, 'open-folder', recordingDocument(env), {}, async (client) => {
    const recording = await startRecording(client);
    await sleepUntil(recording.at + 2000);
    await stopRecording(client, recording);
    const before = await explorerWindows();
    await client.request('recording.openFolder', {});
    await client.request('recording.openFolder', {}); // within 2 s: acknowledged, nothing opens
    await sleep(3000);
    const after = await explorerWindows();
    const opened = newWindowsAt(before, after, RECORDING_DIR);
    report(judgeOpened('open folder', opened, 2));
    await closeExplorerWindows(opened.map((window) => window.hwnd));
  });
  // A folder that does not exist yet: refused, not made, nothing opens.
  const missing = path.join(WORK_DIR, 'no-such-folder', 'recordings');
  await restartBridge(env, missing);
  try {
    await withSession(env, 'open-folder-missing', recordingDocument(env), {}, async (client) => {
      const before = await explorerWindows();
      const refused = await client.request('recording.openFolder', {}).then(() => null, (error) => error.message);
      report(judgeRefusal('folder that does not exist: recording.openFolder', refused, 'recording_failed', 'folder_unavailable'));
      check('nothing was made', fs.existsSync(missing) ? 'the folder is there' : 'no folder', 'no folder', !fs.existsSync(missing));
      await sleep(1500);
      const opened = newWindowsAt(before, await explorerWindows(), missing);
      check('no window opened', `${opened.length}`, '0', opened.length === 0);
      await closeExplorerWindows(opened.map((window) => window.hwnd));
    });
  } finally {
    await restartBridge(env);
  }
}

// The recorder's ffmpeg is killed: its state is `error` quickly, the stream does not notice, and the
// file plays. Then a new recording works.
async function caseRecordKilled(env) {
  if (!needRecording(env)) return;
  const fps = env.fps ?? FRAME_RATE;
  const doc = recordingDocument(env);
  await withStream(env, 'record-killed', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    const from = await startCounters(client);
    const recording = await startRecording(client);
    await sleepUntil(recording.at + 8000);
    const pid = await findRecorder(env, recording.file); // searched before the kill is timed
    const killed = client.mark();
    const killedAt = now();
    killOne(pid);
    info('killed', `ffmpeg PID ${pid} of the recording, child of Bridge ${env.bridgePid}`);
    const failed = await client.waitFor(isRecordingState('error'), 10000, 'recording.state error', killed).catch(() => null);
    const errorMs = failed ? failed.at - killedAt : NaN;
    check('recording.state error after the kill', failed ? `${f1(errorMs)} ms` : 'never', `within ${LIMITS.recordKillErrorMs} ms`, errorMs <= LIMITS.recordKillErrorMs);
    const error = failed?.payload.error;
    info('what it says', `code=${error?.code} reason=${error?.details?.reason} exitCode=${error?.details?.exitCode}`);
    check('code', `${error?.code}`, 'recording_failed', error?.code === 'recording_failed');
    await sleep(3000);
    checkGrowth('stream after the kill of the recorder', from, counters(client));
    await checkSurvived('killed file', recording.file, 'record-killed', fps, ((failed?.at ?? now()) - recording.at) / 1000);

    // The state `error` is not a dead end: the next recording starts.
    const again = await startRecording(client);
    await sleepUntil(again.at + 4000);
    const ended = await stopRecording(client, again);
    check('a new recording after the error', `${ended.state.state}, ${again.name}`, 'idle, another file', ended.state.state === 'idle' && again.name !== recording.name);
  });
}

// Bridge itself is killed by its PID, with a recording and a stream: no ffmpeg of ours is left after
// 5 s, and the file plays. Bridge is started again for the cases after this one.
async function caseRecordBridgeKilled(env) {
  if (!needRecording(env)) return;
  const fps = env.fps ?? FRAME_RATE;
  const doc = recordingDocument(env);
  await withStream(env, 'record-bridge-killed', doc, { record: false, sceneId: SYNC_SCENE, checkLive: false }, async (client) => {
    const recording = await startRecording(client);
    await sleepUntil(recording.at + 8000);
    const children = (await bridgeChildLines(env)).map((line) => /^(\d+) (.*)$/.exec(line.trim())).filter(Boolean);
    const pids = children.map((match) => Number(match[1]));
    // The stream's encoder and the recorder at least, or the check below proves nothing.
    check('processes of Bridge before the kill', `${pids.length}: ${children.map((match) => match[2].slice(-40)).join(' | ')}`, 'at least 2 (stream and recording)', pids.length >= 2);
    const killedAt = now();
    const gone = new Promise((resolve) => env.bridge.once('exit', resolve));
    killOne(env.bridgePid);
    info('killed', `Bridge PID ${env.bridgePid}, with ${pids.length} children`);
    await Promise.race([gone, sleep(5000)]);
    await sleep(LIMITS.orphanSeconds * 1000);
    const left = pids.length ? await stillRunning(pids) : [];
    check('our processes left after the kill', left.length ? left.join(', ') : 'none', `none after ${LIMITS.orphanSeconds} s`, left.length === 0);
    for (const pid of left) {
      try {
        process.kill(pid, 'SIGKILL'); // a child of the Bridge of this script; do not leave it running
      } catch {
        // gone already
      }
    }
    await checkSurvived('file of the killed Bridge', recording.file, 'record-bridge-killed', fps, (killedAt - recording.at) / 1000);
    await restartBridge(env);
  });
}

// A change of the output profile in the middle of a recording closes the file and opens another.
// Both have the size and the rate of their profile, and a moving picture.
async function caseRecordProfile(env) {
  if (!needRecording(env)) return;
  const first = { frameRate: 30, size: { width: 320, height: 180 } };
  const second = { frameRate: 25, size: { width: 640, height: 360 } };
  await withSession(env, 'record-profile', recordingDocument(env, first), {}, async (client) => {
    const sessionMark = client.mark();
    const one = await startRecording(client);
    await sleepUntil(one.at + 8000);
    const changed = client.mark();
    const changedAt = now();
    const revision = client.revision + 1;
    await client.request('project.update', { revision, baseRevision: client.revision, project: recordingDocument(env, second) });
    client.revision = revision;
    const opened = await client.waitFor((e) => isRecordingState('recording')(e) && e.payload.file !== one.name, 20000, 'the second file', changed).catch(() => null);
    if (!check('a second file after the change', opened ? opened.payload.file : 'none', 'another file', Boolean(opened))) return;
    info('between the files', `${f1(opened.at - changedAt)} ms from project.update to the second file`);
    const twoFile = recordingPath(opened.payload);
    await sleepUntil(opened.at + 8000);
    const ended = await stopRecording(client, { file: twoFile });
    check('recording ended', ended.state.state, 'idle', ended.state.state === 'idle');
    const states = stateNames(client.events.slice(changed));
    check('recording.state through the change', states.join(', '), 'starting, recording, stopping, idle', /^(starting, )+recording, stopping, idle$/.test(states.join(', ')));
    checkSession(client, sessionMark, 'ready');
    for (const [label, file, profile] of [['file 1', one.file, first], ['file 2', twoFile, second]]) {
      const probe = await probeFile(file);
      checkPicture(label, probe, { ...profile.size, fps: profile.frameRate });
      const luma = await videoLuma(file, `record-profile-${label.at(-1)}`);
      checkSkipped(label, luma, profile.frameRate);
      // The rate of the stamps is the rate of the profile, not only the one the header says.
      const rate = (luma.times.length - 1) / (luma.times.at(-1) - luma.times[0]);
      check(`${label}: frame rate of the stamps`, f1(rate), `${profile.frameRate} +/-${LIMITS.recordFramesPct}%`, Math.abs(rate - profile.frameRate) <= (profile.frameRate * LIMITS.recordFramesPct) / 100);
    }
  });
}

// ---------------------------------------------------------------------------------------------
// The benchmark of the setup wizard (stage 10, step B). Bridge measures the renderer and each working
// encoder with generated frames and reports `benchmark.state`. The measured numbers are printed as INFO so
// that they can be compared with the real use; the checks are about the shape, the order and the manners:
// a benchmark never delays a stream or a recording, and it leaves no process behind.

function needBenchmark(env) {
  const ok = env.features.includes('benchmark');
  return check('feature benchmark', ok ? 'advertised' : 'missing: nothing can be measured', 'advertised', ok);
}

// The `PID command line` lines of the children of OUR Bridge. None is an answer, not a failure.
async function bridgeChildren(env) {
  if (process.platform === 'win32') {
    return bridgeChildLines(env).catch((error) => {
      if (/wrote nothing/.test(error.message)) return [];
      throw error;
    });
  }
  const { stdout } = spawnSync('ps', ['-o', 'pid=,args=', '--ppid', String(env.bridgePid)], { encoding: 'utf8' });
  return stdout.split('\n').map((line) => line.trim()).filter(Boolean);
}

// The children of OUR Bridge that measure: an ffmpeg that throws its output away (`-f null`).
async function benchChildren(env) {
  return (await bridgeChildren(env)).filter((line) => /\s-f\s+null(\s|"|$)/.test(line));
}

const isBench = (...names) => (e) => e.type === 'benchmark.state' && names.includes(e.payload.state);
const benchStates = (client, from = 0) => client.events.slice(from).filter((e) => e.type === 'benchmark.state');
const benchEnd = isBench('completed', 'cancelled', 'failed');

// benchmark.start, and the wait for the first `running`. `ackMs` is the time of the answer.
async function startBenchmark(client) {
  const mark = client.mark();
  const asked = now();
  const ack = await client.request('benchmark.start', {});
  const first = await client.waitFor(isBench('running'), 5000, 'benchmark.state running', mark);
  return { mark, asked, ackMs: ack.at - asked, first };
}

// The first `running` that reports a step of this kind.
const waitForStep = (client, mark, kind) =>
  client.waitFor((e) => isBench('running')(e) && e.payload.progress?.kind === kind, 30000, `a ${kind} step`, mark);

// A benchmark.start that Bridge refuses: the error payload, or null when it was accepted (and is then cancelled).
async function refusedStart(client) {
  try {
    await client.request('benchmark.start', {});
  } catch (error) {
    const at = error.message.indexOf('refused: ');
    if (at < 0) throw error;
    return JSON.parse(error.message.slice(at + 'refused: '.length));
  }
  await client.request('benchmark.cancel', {}).catch(() => {});
  return null;
}

async function checkRefused(env, client, reason) {
  const mark = client.mark();
  const payload = await refusedStart(client);
  const got = payload ? `${payload.code}, ${payload.details?.reason}` : 'accepted';
  check(`benchmark.start is refused (${reason})`, got, `invalid_state, ${reason}`, payload?.code === 'invalid_state' && payload.details?.reason === reason);
  await sleep(LIMITS.benchQuietMs);
  const sent = benchStates(client, mark).map((e) => e.payload.state);
  check(`no benchmark.state after the refusal (${reason})`, sent.length ? sent.join(', ') : 'none', 'none', sent.length === 0);
  const children = await benchChildren(env);
  check(`no benchmark process after the refusal (${reason})`, `${children.length}`, '0', children.length === 0);
}

const speeds = (samples) => samples.map((s) => `${s.width}x${s.height} ${f1(s.fps)} fps`).join(', ');

// The shape of a result: what Studio's `BenchmarkInput` is made from.
function checkBenchResult(label, result, hello) {
  const finite = (samples) => samples.every((s) => Number.isFinite(s.fps) && s.fps > 0 && Number.isInteger(s.width) && Number.isInteger(s.height));
  check(`${label}: adapter`, JSON.stringify(result.adapter), 'a name', typeof result.adapter === 'string' && result.adapter.length > 0);
  const age = Math.abs(Date.parse(result.measuredAt) - Date.now());
  check(`${label}: measuredAt`, `${result.measuredAt}`, 'a time within 2 min of now', age < 120000);
  const sizes = result.render.map((s) => `${s.width}x${s.height}`);
  const sizeOk = result.render.every((sample, i) => ['1920x1080', '2560x1440'].includes(sizes[i]) && (i === 0 || result.render[i - 1].width < sample.width));
  check(`${label}: renderer samples`, sizes.join(', '), '1920x1080, then 2560x1440 (one may be missing)', result.render.length > 0 && finite(result.render) && sizeOk);
  const ids = result.encoders.map((e) => e.id);
  const want = hello.map((e) => e.id);
  check(`${label}: encoders`, ids.join(', '), `${want.join(', ')} (capabilities.encoders, in order)`, JSON.stringify(ids) === JSON.stringify(want));
  for (const encoder of result.encoders) {
    const [first, second] = encoder.samples;
    const secondSize = first && first.fps >= 90 ? '2560x1440' : '1280x720';
    const shape = encoder.samples.length <= 2 && finite(encoder.samples) && (!first || `${first.width}x${first.height}` === '1920x1080') && (!second || `${second.width}x${second.height}` === secondSize);
    check(`${label}: ${encoder.id} samples`, encoder.samples.length ? speeds(encoder.samples) : 'none', `1920x1080, then ${first ? secondSize : 'none'} (2560x1440 from 90 fps up, else 1280x720)`, shape);
    if (encoder.samples.length === 0) check(`${label}: ${encoder.id} says why it has none`, JSON.stringify(encoder.error ?? null), 'an error text', typeof encoder.error === 'string' && encoder.error.length > 0);
    else if (encoder.error) info(`${encoder.id} error`, encoder.error);
  }
  check(`${label}: an encoder has a speed`, `${result.encoders.filter((e) => e.samples.length).length} of ${result.encoders.length}`, 'at least 1', result.encoders.some((e) => e.samples.length > 0));
}

// The steps a run reported: from 1, each once, in order, the same total, the last one is the total.
// Bridge repeats the newest state to every tab when another tab connects (like monitor.state), so the same
// step can arrive twice in a row on a socket that was there before; that is one step, counted once.
function checkBenchProgress(events, total) {
  const all = events.filter(isBench('running')).map((e) => ({ at: e.at, ...e.payload.progress }));
  const steps = all.filter((step, i) => i === 0 || step.index !== all[i - 1].index);
  if (steps.length !== all.length) info('repeated steps', `${all.length - steps.length} (a tab connected during the run)`);
  const indexes = steps.map((s) => s.index);
  check('steps', indexes.join(' '), 'from 1, rising, each once', indexes[0] === 1 && indexes.every((n, i) => i === 0 || n > indexes[i - 1]));
  check('total in every step', [...new Set(steps.map((s) => s.total))].join(', '), `${total} (2 + 2 x encoders)`, steps.every((s) => s.total === total));
  check('last step', `${indexes.at(-1)}`, `${total}`, indexes.at(-1) === total);
  check('renderer first', steps.slice(0, 2).map((s) => `${s.kind} ${s.width}x${s.height}`).join(', '), 'render 1920x1080, render 2560x1440', steps[0]?.kind === 'render' && steps[1]?.kind === 'render' && steps[0].width === 1920 && steps[1].width === 2560);
  return steps;
}

// `bench`: a full run on one socket, a second socket that joins in the middle and a third after the end, the
// refusal of a second start, a cancel, a cancel without a run, and a Studio that goes away.
async function caseBench(env) {
  if (!needBenchmark(env)) return;
  const client = await Client.connect('bench-client');
  const sockets = [client];
  try {
    const hello = client.hello.capabilities.encoders;
    const total = 2 + 2 * hello.length;
    const idle = await client.waitFor(isBench('idle', 'running', 'completed', 'cancelled', 'failed'), 5000, 'the first benchmark.state');
    check('first state of a new socket', idle.payload.state, 'idle, without result or step', idle.payload.state === 'idle' && !idle.payload.result && !idle.payload.progress);

    const quiet = client.mark();
    await client.request('benchmark.cancel', {});
    await sleep(LIMITS.benchQuietMs);
    check('cancel without a run', `${benchStates(client, quiet).length} events`, 'ack and no event', benchStates(client, quiet).length === 0);

    // A whole run.
    const run = await startBenchmark(client);
    info('benchmark.start', `ack after ${f1(run.ackMs)} ms, ${hello.length} encoder(s): ${hello.map((e) => e.id).join(', ')}`);
    await waitForStep(client, run.mark, 'encode');
    const refused = await refusedStart(client);
    check('a second benchmark.start while it runs', refused ? `${refused.code}, ${refused.details?.reason}` : 'accepted', 'invalid_state, benchmark_active', refused?.code === 'invalid_state' && refused.details?.reason === 'benchmark_active');
    const late = await Client.connect('bench-late');
    sockets.push(late);
    const joined = await late.waitFor(isBench('idle', 'running', 'completed', 'cancelled', 'failed'), 5000, 'the first benchmark.state of the late socket');
    check('a socket that joins in the middle', `${joined.payload.state}, step ${joined.payload.progress?.index}`, 'running, with a step', joined.payload.state === 'running' && Boolean(joined.payload.progress));
    const end = await client.waitFor(benchEnd, (LIMITS.benchSeconds + 5) * 1000, 'the end of the benchmark', run.mark);
    const seconds = (end.at - run.asked) / 1000;
    check('the run ended', end.payload.state, 'completed', end.payload.state === 'completed');
    check('time of the run', `${f1(seconds)} s`, `${LIMITS.benchSeconds} s`, seconds <= LIMITS.benchSeconds);
    const steps = checkBenchProgress(client.events.slice(run.mark), total);
    for (const [i, step] of steps.entries()) {
      const next = steps[i + 1]?.at ?? end.at;
      info(`step ${step.index}/${step.total}`, `${step.kind}${step.encoder ? ` ${step.encoder}` : ''} ${step.width}x${step.height}: ${f1(next - step.at)} ms`);
    }
    if (end.payload.state === 'completed') {
      const result = end.payload.result;
      checkBenchResult('result', result, hello);
      info('adapter', result.adapter);
      info('renderer', speeds(result.render));
      for (const encoder of result.encoders) info(`encoder ${encoder.id}`, `${speeds(encoder.samples)}${encoder.error ? ` (error: ${encoder.error})` : ''}`);
      const lateEnd = await late.waitFor(benchEnd, 5000, 'the end for the late socket');
      check('the late socket gets the same result', lateEnd.payload.state, 'the same result as the first', JSON.stringify(lateEnd.payload.result) === JSON.stringify(result));
      const after = await Client.connect('bench-after');
      sockets.push(after);
      const repeated = await after.waitFor(isBench('idle', 'running', 'completed', 'cancelled', 'failed'), 5000, 'the first benchmark.state after the run');
      check('a socket after the end gets the result again', repeated.payload.state, 'completed, the same result', repeated.payload.state === 'completed' && JSON.stringify(repeated.payload.result) === JSON.stringify(result));
    }
    const left = await benchChildren(env);
    check('no benchmark process after the run', `${left.length}`, '0', left.length === 0);

    // A new run forgets the result, and a cancel ends it with the process gone.
    const second = await startBenchmark(client);
    check('a new run clears the result', `${second.first.payload.result ? 'a result' : 'none'}`, 'none', !second.first.payload.result);
    await waitForStep(client, second.mark, 'encode');
    await sleep(500);
    const working = await benchChildren(env);
    check('a measuring process runs while it encodes', `${working.length}`, '1', working.length === 1);
    const cancelMark = client.mark();
    const asked = now();
    const ack = await client.request('benchmark.cancel', {});
    const cancelled = await client.waitFor(isBench('cancelled', 'completed', 'failed'), LIMITS.benchStopMs, 'benchmark.state cancelled', cancelMark).catch(() => null);
    check('benchmark.cancel: ack', `${f1(ack.at - asked)} ms`, `${LIMITS.benchStopMs} ms`, ack.at - asked <= LIMITS.benchStopMs);
    check('benchmark.cancel: state', cancelled ? `${cancelled.payload.state}, ${cancelled.payload.reason}, ${f1(cancelled.at - asked)} ms` : 'never', `cancelled, user, within ${LIMITS.benchStopMs} ms, without result`, cancelled?.payload.state === 'cancelled' && cancelled.payload.reason === 'user' && !cancelled.payload.result && cancelled.at - asked <= LIMITS.benchStopMs);
    const gone = await benchChildren(env);
    check('no measuring process after the cancel', `${gone.length}`, '0', gone.length === 0);

    // The only Studio goes away in the middle of a run.
    const third = await startBenchmark(client);
    await waitForStep(client, third.mark, 'encode');
    for (const socket of sockets) socket.close();
    await sleep(LIMITS.benchGoneSeconds * 1000);
    const orphans = await benchChildren(env);
    check('no measuring process after the last socket left', `${orphans.length}`, '0', orphans.length === 0);
    const back = await Client.connect('bench-back');
    sockets.push(back);
    const ended = await back.waitFor(isBench('idle', 'running', 'completed', 'cancelled', 'failed'), 5000, 'the first benchmark.state of the new socket');
    check('the run ended when the last socket left', `${ended.payload.state}, ${ended.payload.reason}`, 'cancelled, no_clients', ended.payload.state === 'cancelled' && ended.payload.reason === 'no_clients');
  } finally {
    for (const socket of sockets) socket.close();
  }
}

// `bench-preempt`: a stream start and a recording start during a benchmark end it, answer without a delay, and
// work; the benchmark runs again afterwards.
async function caseBenchPreempt(env) {
  if (!needBenchmark(env) || !needRecording(env)) return;
  await withSession(env, 'bench-preempt', recordingDocument(env), { sceneId: SYNC_SCENE }, async (client) => {
    // The stream.
    const run = await startBenchmark(client);
    await waitForStep(client, run.mark, 'encode');
    await sleep(500);
    const working = await benchChildren(env);
    check('a measuring process runs before the stream starts', `${working.length}`, '1', working.length === 1);
    const mark = client.mark();
    const asked = now();
    const ack = await client.request('stream.start', {});
    const ackMs = ack.at - asked;
    info('stream.start', `ack after ${f1(ackMs)} ms during a benchmark`);
    check('stream.start: ack', `${f1(ackMs)} ms`, `${LIMITS.benchStopMs} ms`, ackMs <= LIMITS.benchStopMs);
    const cancelled = await client.waitFor(isBench('cancelled', 'completed', 'failed'), LIMITS.benchStopMs, 'benchmark.state cancelled', run.mark).catch(() => null);
    check('the benchmark ended with the stream', cancelled ? `${cancelled.payload.state}, ${cancelled.payload.reason}` : 'never', 'cancelled, stream_started', cancelled?.payload.state === 'cancelled' && cancelled.payload.reason === 'stream_started');
    const measuring = await benchChildren(env);
    check('no measuring process once the stream is passed on', `${measuring.length}`, '0', measuring.length === 0);
    const live = await client.waitFor((e) => e.type === 'rtmp.state' && ['live', 'error'].includes(e.payload.state), 30000, 'rtmp.state live', mark);
    check('the stream is live', live.payload.state, 'live', live.payload.state === 'live');
    client.liveAt = live.at;
    client.liveMark = mark;
    const encoders = pidsWithOutput(await bridgeChildren(env), STREAM_KEY);
    check('one encoder publishes', `${encoders.length}`, '1', encoders.length === 1);
    const from = await startCounters(client);
    await sleep(2000);
    checkGrowth('stream after the benchmark', from, counters(client));
    const broken = client.broken();
    check('stream stayed live', broken ?? 'no rtmp error', 'no rtmp.state error', broken === null);
    const stopping = client.mark();
    await client.request('stream.stop', {});
    await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 10000, 'ready after stop', stopping);

    // The recording.
    const second = await startBenchmark(client);
    await waitForStep(client, second.mark, 'encode');
    await sleep(500);
    const recMark = client.mark();
    const recAsked = now();
    const recAck = await client.request('recording.start', {});
    info('recording.start', `ack after ${f1(recAck.at - recAsked)} ms during a benchmark`);
    check('recording.start: ack', `${f1(recAck.at - recAsked)} ms`, `${LIMITS.benchStopMs} ms`, recAck.at - recAsked <= LIMITS.benchStopMs);
    const recCancelled = await client.waitFor(isBench('cancelled', 'completed', 'failed'), LIMITS.benchStopMs, 'benchmark.state cancelled', second.mark).catch(() => null);
    check('the benchmark ended with the recording', recCancelled ? `${recCancelled.payload.state}, ${recCancelled.payload.reason}` : 'never', 'cancelled, recording_started', recCancelled?.payload.state === 'cancelled' && recCancelled.payload.reason === 'recording_started');
    const recMeasuring = await benchChildren(env);
    check('no measuring process once the recording is passed on', `${recMeasuring.length}`, '0', recMeasuring.length === 0);
    const recording = await client.waitFor(isRecordingState('recording', 'error'), 20000, 'recording.state recording', recMark);
    check('the recording runs', recording.payload.state, 'recording', recording.payload.state === 'recording');
    const file = recordingPath(recording.payload);
    await sleep(3000);
    const ended = await stopRecording(client, { file });
    check('recording ended', ended.state.state, 'idle', ended.state.state === 'idle');
    const bytes = fs.existsSync(file) ? fs.statSync(file).size : 0;
    check('the file has data', `${bytes} bytes`, 'more than 0', bytes > 0);

    // And the benchmark is there again.
    const third = await startBenchmark(client);
    check('benchmark.start after both', third.first.payload.state, 'running', third.first.payload.state === 'running');
    await client.request('benchmark.cancel', {});
    const last = await client.waitFor(benchEnd, LIMITS.benchStopMs, 'benchmark.state cancelled', third.mark);
    check('and it can be cancelled', `${last.payload.state}, ${last.payload.reason}`, 'cancelled, user', last.payload.state === 'cancelled' && last.payload.reason === 'user');
  });
}

// `bench-refuse`: the benchmark does not start while a recording or a stream holds an encoder, and it disturbs
// neither: no state, no process, no growth in the counters of the stream.
async function caseBenchRefuse(env) {
  if (!needBenchmark(env) || !needRecording(env)) return;
  const doc = recordingDocument(env);
  await withSession(env, 'bench-refuse-rec', doc, { sceneId: SYNC_SCENE }, async (client) => {
    const recording = await startRecording(client);
    await sleep(1000);
    await checkRefused(env, client, 'recording_active');
    const ended = await stopRecording(client, recording);
    check('recording ended', ended.state.state, 'idle', ended.state.state === 'idle');
    const after = await startBenchmark(client);
    check('benchmark.start after the recording', after.first.payload.state, 'running', after.first.payload.state === 'running');
    await client.request('benchmark.cancel', {});
  });
  await withStream(env, 'bench-refuse', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    const from = await startCounters(client);
    const sessionMark = client.mark();
    await checkRefused(env, client, 'stream_active');
    await sleep(2000);
    checkGrowth('stream after the refused benchmark.start', from, counters(client));
    checkSession(client, sessionMark, 'running', 'session while it was refused');
    const encoders = pidsWithOutput(await bridgeChildren(env), STREAM_KEY);
    check('one encoder publishes', `${encoders.length}`, '1', encoders.length === 1);
  });
}

// ---------------------------------------------------------------------------------------------
// Stage 10, step 8: the sound of video layers (`visual_audio`). One clip of 320x180 at 30 fps is
// white and beeps (1 kHz, -6 dBFS) in its first 0.2 s and black and silent after, and a layer plays
// it in a loop. The picture says when the layer is shown: the scene around the layer is white, so
// a hidden layer, or another scene, is a long stretch of white. All judging is in video-sound.mjs,
// which has its own tests; this part only runs the streams and reads the recordings.

const VIDEO_SCENE = uuid(7);
const VIDEO_PART_SECONDS = 8; // `video-sound-hidden`, `-scene`, `-mixer`: one step of the sequence

// The results of the pure judging, as `check` lines. Returns whether all of them passed.
function report(items) {
  return items.map((entry) => check(entry.what, entry.measured, entry.limit, entry.ok)).every(Boolean);
}

function needVisualAudio(env) {
  const ok = env.features.includes('visual_audio');
  return check('feature visual_audio', ok ? 'advertised' : 'missing: no video sound can be tested', 'advertised', ok);
}

// A video of `seconds` with a sound track of `soundSeconds`. It is an asset with an id and a digest.
async function makeVideoClip(name, assetId, { seconds = 2, soundSeconds = seconds, fps = FRAME_RATE, steady = false } = {}) {
  const file = path.join(WORK_DIR, `${name}.mp4`);
  const picture = `color=c=black:s=${FRAME_SIZE.width}x${FRAME_SIZE.height}:r=${fps}:d=${seconds},drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='lt(t,0.2)'`;
  // `steady`: a tone that lasts as long as the sound, for the click test of `media-control`.
  const sound = steady
    ? `sine=frequency=1000:sample_rate=48000:duration=${soundSeconds},volume=2`
    : `sine=frequency=1000:sample_rate=48000:duration=${soundSeconds},volume=4,volume=0:enable='gte(t,0.2)'`;
  await ffmpeg(['-f', 'lavfi', '-i', picture, '-f', 'lavfi', '-i', sound, '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-g', String(Math.round(fps / 2)), '-c:a', 'aac', '-b:a', '128k', '-f', 'mp4', `${name}.mp4`]);
  const data = fs.readFileSync(file);
  return { name, file, bytes: data.length, sha256: createHash('sha256').update(data).digest('hex'), data, durationMs: seconds * 1000, assetId };
}

// The base document with a `Video` scene: a white background and one full-screen layer for each of
// `layers` (`{ source, visible }`), over `sources` (the clip of each source, by index in `clips`).
// `otherColor`: the colour of the other scene (WHITE), when a change to it must differ from a flash of the clip.
// `channels` (`{ sources, faderDb, muted }`) list sources by index. `fadeMs`: the Video scene is
// entered with a fade. `film`: `loop` or `once` makes the sources and layers animations, the kind
// that `media.control` accepts and Studio's "Animation" layer writes.
function buildVideoDocument(env, { clips, sources, layers, channels, fadeMs = null, frameRate = FRAME_RATE, size = FRAME_SIZE, film = null, otherColor = null }) {
  const doc = buildDocument({ rtmpUrl: env.rtmp, fadeMs, frameRate, size });
  const project = doc.project;
  const settings = loadFixture().project.scenes[0].elements.find((element) => element.type === 'video').settings;
  project.assets.push(
    ...clips.map((clip) => ({
      id: clip.assetId,
      name: `${clip.name}.mp4`,
      type: 'video',
      location: { kind: 'storageKey', key: `assets/${clip.name}.mp4` },
      availability: 'available',
      metadata: { mimeType: 'video/mp4', width: FRAME_SIZE.width, height: FRAME_SIZE.height, durationMs: clip.durationMs, byteSize: clip.bytes, sha256: clip.sha256 },
    })),
  );
  const sourceKind = film
    ? { type: 'animation', mediaKind: 'video', format: 'mp4', startFrame: 0, startOffsetMs: 0, startPositionMs: 0, durationMs: null, trigger: 'manual', intervalMs: null, playbackMode: film, repeatCount: film === 'once' ? 1 : null, playbackRate: 1, pauseOnHide: true, resetOnSceneStart: false, endBehavior: 'hold', volume: 1 }
    : { type: 'video', loop: true };
  project.sources = sources.map((clip, i) => ({ id: uuid(100 + i), name: `Video ${i}`, assetId: clips[clip].assetId, ...sourceKind }));
  const scene = colorScene(VIDEO_SCENE, 'Video', '#ffffff');
  scene.elements = layers.map(({ source, visible = true }, k) => ({
    ...fullScreenElement(uuid(120 + k), `Layer ${k}`, size, {
      type: film ? 'animation' : 'video',
      sourceId: uuid(100 + source),
      settings: film ? {} : { ...settings, loop: true, autoplay: true, muted: false, volume: 1 },
    }),
    visibility: visible,
  }));
  project.scenes.push(scene);
  if (otherColor !== null) project.scenes.find((other) => other.id === WHITE).background.color = otherColor;
  if (fadeMs !== null) {
    scene.settings.defaultTransitionId = FADE; // the white scene has it already: both ways fade
  }
  project.audioMixer.channels = channels.map(({ sources: listed, faderDb = 0, muted = false }, j) => ({
    id: uuid(20 + j),
    name: `Video channel ${j}`,
    sourceIds: listed.map((i) => uuid(100 + i)),
    trimDb: 0,
    faderDb,
    pan: 0,
    muted,
    solo: false,
    monitoring: 'off',
    syncOffsetMs: 0,
    global: false, // plays while a visible layer of its sources is on Program
    filters: [],
    effects: [],
  }));
  assertNoDevices(doc);
  return doc;
}

// `project.update` with a new document, as Studio sends an edit while the stream runs.
async function updateProject(client, doc) {
  const revision = client.revision + 1;
  await client.request('project.update', { revision, baseRevision: client.revision, project: doc });
  client.revision = revision;
}

// A stream of `doc` on the Video scene, recorded for `seconds` (or until `body` stops it).
const videoStream = (env, tag, doc, seconds, body) => withStream(env, tag, doc, { recordSeconds: seconds, sceneId: VIDEO_SCENE }, body);

// The flashes, the beeps and what they say about each other. `flashes` are the rising edges of the picture,
// and the start of a white stretch is none. `runHigh`: the brightness above which a stretch counts.
async function measureVideoSound(recording, tag, window = null, { runHigh = 126 } = {}) {
  const luma = await videoLuma(recording, tag, window);
  const sound = await audioWindows(recording, tag, window);
  const runs = whiteRuns(luma, runHigh);
  const flashes = withoutRunStarts(risingEdges(luma, 126, 126), runs);
  const beeps = risingEdges(sound, -40, -20);
  return { luma, sound, runs, flashes, beeps, ...pairOffsets(flashes, beeps) };
}

// No source.error: the picture and its file are fine.
function checkNoSourceError(client, label) {
  const errors = client.events.filter((e) => e.type === 'source.error');
  check(`${label}: no source.error`, errors.length ? errors.map((e) => `${e.payload.code} ${e.payload.sourceId}`).join(', ') : 'none', 'none', errors.length === 0);
}

// A clip that plays in a loop for `seconds`: the limits of section 3.6 and the counters.
async function loopStream(env, tag, clip, seconds) {
  const doc = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }] });
  await videoStream(env, tag, doc, seconds, async (client, recorder) => {
    const from = await startCounters(client);
    await recorder.finished();
    const to = counters(client);
    const measured = await measureVideoSound(recorder.file, tag);
    report(judgeLoops(`${FRAME_RATE} fps`, measured.flashes, measured.beeps, measured.offsets));
    report(judgeRhythm(`${FRAME_RATE} fps`, measured.flashes, FRAME_RATE));
    checkGrowth(tag, from, to);
    checkNoSourceError(client, tag);
    reportStats(client);
  });
}

// The faults of the phase of the pictures show at a Program of 60 fps first: half a period is 8.3 ms there
// and a picture published a timer tick (15.6 ms on Windows) late is a whole frame late. The clip has the
// rate of the Program (`--fps`, 60 without it), and the project is updated once in the middle, which
// restarts the renderer's clock at another phase. The limits are the ones of 30 fps, in milliseconds:
// the mean of 16 ms is one frame at 60 fps and half a frame at 30, and the pair limit of 40 ms is 2.4
// frames at 60 against 1.2 at 30, so a frame of error at 60 fps passes the pair limit and not
// the mean. The picture is checked before and after the update by itself, in each part.
async function caseVideoSoundFps(env) {
  if (!needVisualAudio(env)) return;
  const fps = env.fps ?? 60;
  const clip = await makeVideoClip('video-sound-fps', uuid(210), { fps });
  await uploadAsset(clip);
  const make = () => buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }], frameRate: fps });
  await videoStream(env, 'video-sound-fps', make(), 120, async (client, recorder) => {
    const from = await startCounters(client);
    await sleep(15000);
    await updateProject(client, make());
    await sleep(15000);
    await recorder.stop();
    const to = counters(client);
    const measured = await measureVideoSound(recorder.file, 'video-sound-fps');
    report(judgeLoops(`${fps} fps`, measured.flashes, measured.beeps, measured.offsets));
    report(judgeRhythm(`${fps} fps`, measured.flashes, fps));
    // The update was at about 15 s: the parts before and after it, 3 s away from it on either side.
    const at = measured.flashes[0] + 15;
    judgeParts(measured, [
      ['before the update', 0, at - 3],
      ['after the update', at + 3, Infinity],
    ]);
    checkGrowth('video-sound-fps', from, to);
    checkNoSourceError(client, 'video-sound-fps');
  });
}

// A 2 s clip with sound, in a loop for a minute.
async function caseVideoSound(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound', uuid(200));
  await uploadAsset(clip);
  await loopStream(env, 'video-sound', clip, SYNC_SECONDS);
}

// Sound shorter than the picture, and longer: the loop keeps both together (ffmpeg 8 or later).
async function caseVideoSoundUneven(env) {
  if (!needVisualAudio(env)) return;
  for (const [i, soundSeconds] of [1.5, 2.5].entries()) {
    const clip = await makeVideoClip(`video-sound-${soundSeconds}`, uuid(201 + i), { seconds: 2, soundSeconds });
    await uploadAsset(clip);
    await loopStream(env, `video-sound-${soundSeconds}`, clip, 30);
  }
}

// The layer is hidden for `VIDEO_PART_SECONDS`: the picture is the white background and the sound is silent.
// Then it is shown again and flash and beep are together.
async function caseVideoSoundHidden(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-hidden', uuid(204));
  await uploadAsset(clip);
  const shown = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }] });
  const hidden = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0, visible: false }], channels: [{ sources: [0] }] });
  await videoStream(env, 'video-sound-hidden', shown, 120, async (client, recorder) => {
    await sleep(VIDEO_PART_SECONDS * 1000);
    await updateProject(client, hidden);
    await sleep(VIDEO_PART_SECONDS * 1000);
    await updateProject(client, shown);
    await sleep(VIDEO_PART_SECONDS * 1000);
    checkNoSourceError(client, 'video-sound-hidden');
    await recorder.stop();
    const measured = await measureVideoSound(recorder.file, 'video-sound-hidden');
    if (!check('the hidden layer is a white picture', `${measured.runs.length} white stretches`, '1', measured.runs.length === 1)) return;
    const [run] = measured.runs;
    report(judgeSilence('hidden: silence', measured.sound, run, { withinMs: VIDEO_LIMITS.hiddenMs }));
    judgeParts(measured, [
      ['before', 0, run.start - 0.5],
      ['after', run.end + 0.5, Infinity],
    ]);
  });
}

// The pairs of the parts of a recording that are between the white stretches. `parts`: `[label, from, to]`.
function judgeParts(measured, parts) {
  for (const [label, from, to] of parts) {
    const flashes = within(measured.flashes, from, to);
    const beeps = within(measured.beeps, from, to);
    const { offsets } = pairOffsets(flashes, beeps);
    report(judgeLoops(label, flashes, beeps, offsets, { minPairs: 2, thirds: false }));
  }
}

// Another scene without the layer, by a cut and by a fade (the Video scene is entered with a fade of 500 ms):
// silence while it is away, and together again when it comes back.
async function caseVideoSoundScene(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-scene', uuid(205));
  await uploadAsset(clip);
  for (const how of ['cut', 'fade']) {
    if (how === 'fade' && !check('feature scene_transitions', env.features.includes('scene_transitions') ? 'advertised' : 'missing: no fade can be tested', 'advertised', env.features.includes('scene_transitions'))) continue;
    // A change can land inside a flash, and a white scene looks like one: the grey scene tells them apart (luma 188
    // against 235). A fade holds the flash it starts in, and the held flash dims to the grey.
    const doc = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }], fadeMs: how === 'fade' ? FADE_MS : null, otherColor: '#c8c8c8' });
    const tag = `video-sound-scene-${how}`;
    await videoStream(env, tag, doc, 120, async (client, recorder) => {
      await sleep(VIDEO_PART_SECONDS * 1000);
      await client.request('program.setScene', { sceneId: WHITE });
      await sleep(VIDEO_PART_SECONDS * 1000);
      await client.request('program.setScene', { sceneId: VIDEO_SCENE });
      await sleep(VIDEO_PART_SECONDS * 1000);
      checkNoSourceError(client, tag);
      await recorder.stop();
      // Half way from black (16) to the grey (188): a fade into the grey crosses it half way through, as a fade into
      // white crosses 126.
      const measured = await measureVideoSound(recorder.file, tag, null, { runHigh: 102 });
      if (!check(`${how}: the other scene is a bright picture`, `${measured.runs.length} white stretches`, '1', measured.runs.length === 1)) return;
      const [run] = measured.runs;
      // A fade into the Video scene mixes the white scene out over FADE_MS, and the sound starts with it.
      report(judgeSilence(`${how}: silence in the other scene`, measured.sound, run, { withinMs: VIDEO_LIMITS.sceneMs, tailMs: how === 'fade' ? FADE_MS + 100 : 0, changedAt: how === 'cut' ? changeInRun(measured.luma, run) : fadeStartInRun(measured.luma, run, FADE_MS), returnedAt: how === 'cut' ? returnInRun(measured.luma, run) : run.end }));
      judgeParts(measured, [
        [`${how}: before`, 0, run.start - 0.5],
        [`${how}: after`, run.end + (how === 'fade' ? FADE_MS / 1000 + 0.3 : 0.5), Infinity],
      ]);
    });
  }
}

// One source on two layers is one sound, and two sources with one file in two channels are two (+6 dB).
async function caseVideoSoundTwice(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-twice', uuid(206));
  await uploadAsset(clip);
  const peaksOf = async (tag, doc, label, expectDecoders = null) => {
    let peaks = [];
    await videoStream(env, tag, doc, 24, async (client, recorder) => {
      await sleep(5000);
      if (expectDecoders !== null) {
        const lines = await bridgeChildren(env);
        const n = decoderLines(lines).length;
        check(`${label}: decoders`, `${n}`, `${expectDecoders}`, n === expectDecoders);
      }
      await recorder.finished();
      const measured = await measureVideoSound(recorder.file, tag);
      peaks = beepPeaks(measured.sound, measured.flashes.slice(1, -1));
      check(`${label}: beeps`, `${peaks.length}`, 'at least 6', peaks.length >= 6);
      checkNoSourceError(client, tag);
    });
    return peaks;
  };
  const one = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }] });
  const twoLayers = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }, { source: 0 }], channels: [{ sources: [0] }] });
  const twoSources = buildVideoDocument(env, { clips: [clip], sources: [0, 0], layers: [{ source: 0 }, { source: 1 }], channels: [{ sources: [0] }, { sources: [1] }] });
  const base = videoMedian(await peaksOf('video-sound-twice-one', one, 'one layer'));
  report(judgeLevel('two layers of one source', await peaksOf('video-sound-twice-layers', twoLayers, 'two layers', 1), base));
  report(judgeLevel('two sources with one file', await peaksOf('video-sound-twice-sources', twoSources, 'two sources'), base + VIDEO_LIMITS.twiceDb));
}

// -12 dB, mute and back on the channel, while the stream runs: the level follows and the clip is not
// started again (the rhythm of the flashes holds, and the decoder is the same process).
async function caseVideoSoundMixer(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-mixer', uuid(207));
  await uploadAsset(clip);
  const doc = (channel) => buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0], ...channel }] });
  await videoStream(env, 'video-sound-mixer', doc({}), 120, async (client, recorder) => {
    const decoders = async () => decoderPids(await bridgeChildren(env));
    await sleep(VIDEO_PART_SECONDS * 1000);
    const before = await decoders();
    for (const channel of [{ faderDb: -12 }, { muted: true }, {}]) {
      await updateProject(client, doc(channel));
      await sleep(VIDEO_PART_SECONDS * 1000);
    }
    const after = await decoders();
    check('the decoder is the same process', `${before.join(',')} then ${after.join(',')}`, 'the same, and one', before.length === 1 && before.join() === after.join());
    checkNoSourceError(client, 'video-sound-mixer');
    await recorder.stop();
    const measured = await measureVideoSound(recorder.file, 'video-sound-mixer');
    const peaks = beepPeaks(measured.sound, measured.flashes);
    report(judgeSteps('mixer', peaks));
    report(judgeRhythm('mixer', measured.flashes, FRAME_RATE));
  });
}

// Nothing is streamed, recorded or watched: Program Output sleeps, and the film's channel must still
// play in the meters (and, with `--monitor`, on the monitor output). The film is a LOOP and no
// renderer consumer ever holds it, so only the mix keeps its decoder running. The layer is shown, hidden and shown;
// then the stream starts in the same run and the usual limits hold. The decoder is the mix's own
// share of the film's video session, so this is the case that says whether it runs without a renderer.
async function caseVideoSoundIdle(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-idle', uuid(211));
  await uploadAsset(clip);
  const make = (visible) => buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0, visible }], channels: [{ sources: [0] }] });
  const channel = uuid(20);
  const tag = 'video-sound-idle';
  const client = await Client.connect(`${tag}-client`);
  let streaming = false;
  let recorder = null;
  try {
    const before = client.mark();
    client.revision = Date.now() * 1000 + (env.revision += 1);
    await client.request('session.load', { revision: client.revision, project: make(true) });
    await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 15000, 'session.state ready', before);
    await client.request('program.setScene', { sceneId: VIDEO_SCENE });
    client.levels = [];
    const t0 = now();
    await sleep(12000);
    await updateProject(client, make(false));
    const hiddenAt = now();
    await sleep(8000);
    await updateProject(client, make(true));
    const shownAt = now();
    await sleep(10000);
    const events = client.levels.map((l) => ({ at: l.at, db: l.channels?.find((c) => c.channelId === channel)?.peakDb ?? -Infinity }));
    client.levels = null;
    check('the channel is in audio.levels', `${events.filter((e) => Number.isFinite(e.db)).length} readings`, 'at least 100', events.filter((e) => Number.isFinite(e.db)).length >= 100);
    const decoders = decoderLines(await bridgeChildren(env));
    check('a decoder runs with no renderer consumer', `${decoders.length}`, 'one', decoders.length === 1);
    // The first seconds are for the decoder to start; 10 s hold five beeps of the 2 s loop.
    report(judgeBeepsInLevels('shown', events, t0 + 2000, hiddenAt, 4));
    report(judgeFloorInLevels('hidden', events, hiddenAt + VIDEO_LIMITS.hiddenMs + 300, shownAt - 300));
    report(judgeBeepsInLevels('shown again', events, shownAt + 2000, now(), 3));
    checkNoSourceError(client, tag);

    // Now the stream starts in the same run: the renderer wakes and joins the same decoder.
    const mark = client.mark();
    await client.request('stream.start', {});
    streaming = true;
    const live = await client.waitFor((e) => e.type === 'rtmp.state' && e.payload.state === 'live', 30000, 'rtmp.state live', mark);
    client.liveAt = live.at;
    client.liveMark = mark;
    await sleep(1000);
    recorder = await startRecorder(env, tag, 30);
    const from = await startCounters(client);
    await recorder.finished();
    const to = counters(client);
    const after = await bridgeChildren(env);
    const same = decoderLines(after).length;
    check('still one decoder after the stream started', `${same}`, 'one', same === 1);
    const measured = await measureVideoSound(recorder.file, tag);
    report(judgeLoops('stream', measured.flashes, measured.beeps, measured.offsets));
    report(judgeRhythm('stream', measured.flashes, FRAME_RATE));
    checkGrowth(tag, from, to);
    checkNoSourceError(client, tag);
  } finally {
    if (recorder) await recorder.stop().catch(() => {});
    if (streaming && client.closedAt === null) {
      const stopping = client.mark();
      await client.request('stream.stop', {}).catch(() => {});
      await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 10000, 'ready after stop', stopping).catch(() => {});
    }
    client.close();
    await sleep(2000);
  }
}

// A clip that no channel lists: no sound, and the decoder has `-an`.
async function caseVideoSoundOff(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-off', uuid(208));
  await uploadAsset(clip);
  const doc = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [] });
  await videoStream(env, 'video-sound-off', doc, 20, async (client, recorder) => {
    await sleep(4000);
    report(judgeDecoders('the decoder of a clip without a channel', await bridgeChildren(env), false));
    await recorder.finished();
    checkNoSourceError(client, 'video-sound-off');
    const measured = await measureVideoSound(recorder.file, 'video-sound-off');
    check('the picture plays', `${measured.flashes.length} flashes`, 'at least 5', measured.flashes.length >= 5);
    report(judgeMuted('no sound', measured.sound, 1, (measured.sound.times.at(-1) ?? 0) - 1));
  });
}

// By name only: a clip in a loop for `--minutes`, measured at the start, the middle and the end, with the
// memory and handles of `sync-long`.
async function caseVideoSoundLong(env) {
  if (!needVisualAudio(env)) return;
  const clip = await makeVideoClip('video-sound-long', uuid(209));
  await uploadAsset(clip);
  await soak(env, 'video-sound-long', { record: false, video: clip });
}


// ---------------------------------------------------------------------------------------------
// `media.control` (stage 10): the operator's pause, stop, restart and play of a film. The limits are
// starting values, in video-sound.mjs.

const MEDIA_SOURCE = uuid(100);
const MEDIA_CHANNEL = uuid(20);

function needMediaControl(env) {
  const ok = env.features.includes('media_control');
  return check('feature media_control', ok ? 'advertised' : 'missing: no film can be controlled', 'advertised', ok);
}

// The films that the last media.state lists. Bridge sends one when the list changes, so no event
// since the document loaded means that every film plays.
function lastFilms(client) {
  return client.events.filter((e) => e.type === 'media.state').at(-1)?.payload.films ?? [];
}

// The meters of the film's channel, as `{ at, db, live }`.
function filmLevels(client) {
  return (client.levels ?? []).map((l) => {
    const channel = l.channels?.find((c) => c.channelId === MEDIA_CHANNEL);
    return { at: l.at, db: channel?.peakDb ?? -Infinity, live: channel?.live === true };
  });
}

const control = (client, action) => client.request('media.control', { sourceId: MEDIA_SOURCE, action });

// The recording as raw samples: mono, 48 kHz, 16 bits. The click test needs every sample, not the
// peak of 1 ms.
async function rawSamples(recording, tag) {
  const out = `raw-${tag}.pcm`;
  await ffmpeg(['-i', recording, '-vn', '-ac', '1', '-ar', '48000', '-f', 's16le', out]);
  const data = fs.readFileSync(path.join(WORK_DIR, out));
  return new Int16Array(data.buffer, data.byteOffset, data.length >> 1);
}

// A film that plays 8 s, is paused for 10 s, plays, restarts, is stopped and plays again. The sound
// and picture of the clip must stop, wait and go on together, with the same decoder.
async function caseMediaControl(env) {
  if (!needVisualAudio(env) || !needMediaControl(env)) return;
  const clip = await makeVideoClip('media-control', uuid(212));
  await uploadAsset(clip);
  const doc = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }], film: 'loop' });
  await videoStream(env, 'media-control', doc, 75, async (client, recorder) => {
    client.levels = [];
    await sleep(8000);
    const pids = decoderPids(await bridgeChildren(env));
    await control(client, 'pause');
    const pausedAt = now();
    await sleep(10000);
    report(judgeMediaState('paused', lastFilms(client), MEDIA_SOURCE, 'paused'));
    report(judgeLive('paused', filmLevels(client), pausedAt + VIDEO_LIMITS.hiddenMs + 300, now(), false));
    report(judgePids('while paused', pids, decoderPids(await bridgeChildren(env))));
    await control(client, 'play');
    const playedAt = now();
    await sleep(8000);
    report(judgeMediaState('playing', lastFilms(client), MEDIA_SOURCE, null));
    report(judgeLive('playing', filmLevels(client), playedAt + 1500, now(), true));
    report(judgePids('after play', pids, decoderPids(await bridgeChildren(env))));
    const restartedAt = now();
    await control(client, 'restart');
    await sleep(6000);
    report(judgeLatency('restart', filmLevels(client), restartedAt, VIDEO_LIMITS.restartMs));
    await control(client, 'stop');
    const stoppedAt = now();
    await sleep(4000);
    // A restart and a stop each start a new decoder; the play after the stop must not.
    const stopped = decoderPids(await bridgeChildren(env));
    report(judgeMediaState('stopped', lastFilms(client), MEDIA_SOURCE, 'stopped'));
    report(judgeLive('stopped', filmLevels(client), stoppedAt + VIDEO_LIMITS.hiddenMs + 300, now(), false));
    const startedAt = now();
    await control(client, 'play');
    await sleep(6000);
    report(judgeLatency('stop then play', filmLevels(client), startedAt, VIDEO_LIMITS.stopPlayMs));
    report(judgePids('after stop and play', stopped, decoderPids(await bridgeChildren(env))));
    client.levels = null;
    await recorder.stop();
    checkNoSourceError(client, 'media-control');
    const measured = await measureVideoSound(recorder.file, 'media-control');
    report(judgeHeld('pause', measured.flashes, measured.beeps, 10, { sound: measured.sound }));
    // After the first Play the flashes and the beeps come together again, also after the restart.
    const gap = longestGap(measured.flashes);
    const after = within(measured.flashes, (gap?.end ?? 0) + 2, Infinity);
    const beeps = within(measured.beeps, (gap?.end ?? 0) + 2 - 0.5, Infinity);
    report(judgeLoops('after play and restart', after, beeps, pairOffsets(after, beeps).offsets, { minPairs: 4, thirds: false }));
  });
}

// A steady tone, paused, resumed, restarted and stopped: no step of a sample beyond the tone's own.
async function caseMediaControlClick(env) {
  if (!needVisualAudio(env) || !needMediaControl(env)) return;
  const clip = await makeVideoClip('media-control-click', uuid(213), { seconds: 60, steady: true });
  await uploadAsset(clip);
  const doc = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }], film: 'loop' });
  await videoStream(env, 'media-control-click', doc, 40, async (client, recorder) => {
    await sleep(7000);
    for (const action of ['pause', 'play', 'restart', 'stop', 'play']) {
      await control(client, action);
      await sleep(3000);
    }
    await recorder.stop();
    checkNoSourceError(client, 'media-control-click');
    const samples = await rawSamples(recorder.file, 'media-control-click');
    // The recording starts 1 s after the stream is live; the first command is about 6 s into it.
    report(judgeClick('pause, play, restart, stop', samples, 48000, 1, 4));
  });
}

// A paused film stays paused through a change of the fader, the sound off and on, and 15 s in
// another scene. The recording shows no flash for the whole hold, and media.state still lists it.
async function caseMediaControlHold(env) {
  if (!needVisualAudio(env) || !needMediaControl(env)) return;
  const clip = await makeVideoClip('media-control-hold', uuid(214));
  await uploadAsset(clip);
  const make = ({ faderDb = 0, channels = true } = {}) =>
    buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: channels ? [{ sources: [0], faderDb }] : [], film: 'loop' });
  await videoStream(env, 'media-control-hold', make(), 100, async (client, recorder) => {
    client.levels = [];
    await sleep(6000);
    await control(client, 'pause');
    const pausedAt = now();
    const held = (label) => report(judgeMediaState(label, lastFilms(client), MEDIA_SOURCE, 'paused'));
    await sleep(4000);
    await updateProject(client, make({ faderDb: -6 }));
    await sleep(4000);
    held('after a fader change');
    await updateProject(client, make({ channels: false }));
    await sleep(4000);
    held('with the sound off');
    await updateProject(client, make());
    await sleep(4000);
    held('with the sound on again');
    await client.request('program.setScene', { sceneId: BLACK });
    await sleep(15000);
    await client.request('program.setScene', { sceneId: VIDEO_SCENE });
    await sleep(6000);
    held('after 15 s in another scene');
    report(judgeLive('held', filmLevels(client), pausedAt + VIDEO_LIMITS.hiddenMs + 300, now(), false));
    await control(client, 'play');
    await sleep(8000);
    client.levels = null;
    await recorder.stop();
    checkNoSourceError(client, 'media-control-hold');
    const measured = await measureVideoSound(recorder.file, 'media-control-hold');
    // 4 + 4 + 4 + 4 + 15 + 6 s of hold.
    report(judgeHeld('hold', measured.flashes, measured.beeps, 37, { sound: measured.sound }));
  });
}

// A film that plays, with its sound switched off and on, once after 5 s and once after 15 s of the
// run (past the linger of 10 s of the first switch, so the second finds no session of the film).
// The layer must not go blank and the film must not go back to its start.
async function caseMediaControlSwitch(env) {
  if (!needVisualAudio(env) || !needMediaControl(env)) return;
  const clip = await makeVideoClip('media-control-switch', uuid(216));
  await uploadAsset(clip);
  const make = (channels) =>
    buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: channels ? [{ sources: [0] }] : [], film: 'loop' });
  await videoStream(env, 'media-control-switch', make(true), 40, async (client, recorder) => {
    await sleep(5000);
    await updateProject(client, make(false));
    await sleep(3000);
    await updateProject(client, make(true));
    // 8 s into the run: the next switch is 15 s in.
    await sleep(7000);
    await updateProject(client, make(false));
    await sleep(3000);
    await updateProject(client, make(true));
    await sleep(8000);
    await recorder.stop();
    checkNoSourceError(client, 'media-control-switch');
    const measured = await measureVideoSound(recorder.file, 'media-control-switch');
    // The recording is about 26 s of the film after the stream is live: 10 flashes of a 2 s loop.
    report(judgeSwitch('sound switched', measured.flashes, 2, FRAME_RATE, 8));
  });
}

// `once` is the mode a new Animation layer has. The film plays to its end, is listed as ended, and
// both `play` and `restart` start it again, each with sound.
async function caseMediaControlOnce(env) {
  if (!needVisualAudio(env) || !needMediaControl(env)) return;
  const clip = await makeVideoClip('media-control-once', uuid(215), { seconds: 6 });
  await uploadAsset(clip);
  const doc = buildVideoDocument(env, { clips: [clip], sources: [0], layers: [{ source: 0 }], channels: [{ sources: [0] }], film: 'once' });
  await videoStream(env, 'media-control-once', doc, 45, async (client, recorder) => {
    client.levels = [];
    await sleep(9000);
    for (const action of ['play', 'restart']) {
      report(judgeMediaState(`before ${action}`, lastFilms(client), MEDIA_SOURCE, 'ended'));
      report(judgeLive(`before ${action}`, filmLevels(client), now() - 1500, now(), false));
      const startedAt = now();
      await control(client, action);
      await sleep(4000);
      report(judgeLatency(`${action} an ended film`, filmLevels(client), startedAt, VIDEO_LIMITS.restartMs));
      report(judgeMediaState(`after ${action}`, lastFilms(client), MEDIA_SOURCE, null));
      report(judgeLive(`after ${action}`, filmLevels(client), startedAt + 1500, now(), true));
      await sleep(5000);
    }
    client.levels = null;
    await recorder.stop();
    checkNoSourceError(client, 'media-control-once');
  });
}

// ---------------------------------------------------------------------------------------------
// `browser`: a web page on Program (browser source, step S7). The judging is in browser-check.mjs.

const BROWSER_SCENE = uuid(301);
const EVIDENCE_DIR = path.join(DIR, 'evidence');

// The page server: 127.0.0.1 and a free port only. `/<token>/page.html` is the document (each request
// is counted and numbered, and is never cached), `/<token>/b` takes the page's beacon, and nothing
// else answers. The token is the secret part of the address that must stay out of Bridge's logs.
function startPageServer(token, { opaque }) {
  const state = { docs: [], beacons: [], port: 0, close: null };
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    const [, first, second] = url.pathname.split('/');
    if (first !== token) return void response.writeHead(404).end();
    if (second === 'page.html') {
      state.docs.push({ at: now() });
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      return void response.end(pageHtml({ doc: state.docs.length % 64, opaque }));
    }
    if (second === 'b') {
      const q = url.searchParams;
      state.beacons.push({ at: now(), doc: Number(q.get('doc')), id: q.get('id'), count: Number(q.get('n')), visibility: q.get('v') });
      return void response.writeHead(204).end();
    }
    return void response.writeHead(404).end();
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      state.port = server.address().port;
      state.close = () => new Promise((done) => (server.closeAllConnections(), server.close(done)));
      resolve(state);
    });
  });
}

// The base document plus a scene with one full-size browser layer over a background of a known colour.
function buildBrowserDocument(env, address, { fps, refreshOnActivate }) {
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, size: BROWSER_SIZE });
  const project = doc.project;
  project.sources = [
    {
      id: uuid(300),
      name: 'Page',
      type: 'browser',
      url: address,
      width: BROWSER_SIZE.width,
      height: BROWSER_SIZE.height,
      audio: false,
      refreshSettings: { intervalMs: null, refreshOnActivate, bypassCache: false },
    },
  ];
  const scene = colorScene(BROWSER_SCENE, 'Page', BG_HEX);
  scene.elements = [fullScreenElement(uuid(302), 'Page', BROWSER_SIZE, { type: 'browser', sourceId: uuid(300), settings: {} })];
  project.scenes.push(scene);
  assertNoDevices(doc);
  return doc;
}

// The frames of a recording of the RTMP stream: the two lines of each picture, read as `readFrame` does, with
// the time of each frame in seconds.
async function recordingFrames(file, tag) {
  const times = `times-${tag}.txt`;
  const w = BROWSER_SIZE.width;
  const graph =
    `[0:v]signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=${times},scale=in_color_matrix=bt709:in_range=tv,format=rgb24,split=2[a][b];` +
    `[a]crop=${w}:1:0:${PATCH_ROW}[p];[b]crop=${w}:1:0:${CELL_ROW}[c]`;
  await ffmpeg(['-i', file, '-an', '-filter_complex', graph, '-map', '[p]', '-fps_mode', 'passthrough', '-f', 'rawvideo', `${tag}-p.rgb`, '-map', '[c]', '-fps_mode', 'passthrough', '-f', 'rawvideo', `${tag}-c.rgb`]);
  const at = readPrints(path.join(WORK_DIR, times)).times;
  return rowsToFrames(tag, at);
}

function rowsToFrames(tag, at) {
  const p = fs.readFileSync(path.join(WORK_DIR, `${tag}-p.rgb`));
  const c = fs.readFileSync(path.join(WORK_DIR, `${tag}-c.rgb`));
  const line = BROWSER_SIZE.width * 3;
  const n = Math.min(p.length, c.length) / line;
  const frames = [];
  for (let i = 0; i < n; i++) {
    const frame = readFrame(p.subarray(i * line, (i + 1) * line), c.subarray(i * line, (i + 1) * line));
    frames.push({ ...frame, at: at[i] ?? NaN });
  }
  return frames;
}

// `GET /program.mjpeg` for `seconds`: the JPEGs with the time each arrived (ms on this clock).
async function readMjpeg(seconds, { fps = BROWSER_LIMITS.mjpegMaxFps, width = BROWSER_SIZE.width } = {}) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), seconds * 1000);
  const frames = [];
  let buffer = Buffer.alloc(0);
  try {
    const response = await fetch(`${httpBase}/program.mjpeg?fps=${fps}&width=${width}`, { signal: controller.signal });
    if (response.status !== 200) throw new Error(`GET /program.mjpeg answered ${response.status}`);
    const reader = response.body.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer = Buffer.concat([buffer, value]);
      for (;;) {
        const head = buffer.indexOf('\r\n\r\n');
        if (head < 0) break;
        const length = Number(/Content-Length:\s*(\d+)/i.exec(buffer.subarray(0, head).toString('latin1'))?.[1]);
        if (!(length > 0)) throw new Error('a part of program.mjpeg has no Content-Length');
        if (buffer.length < head + 4 + length) break;
        frames.push({ at: now(), jpeg: Buffer.from(buffer.subarray(head + 4, head + 4 + length)) });
        buffer = buffer.subarray(head + 4 + length);
      }
    }
  } catch (error) {
    if (error.name !== 'AbortError') throw error;
  } finally {
    clearTimeout(timer);
  }
  return frames;
}

// The pictures of `readMjpeg`, read like those of a recording. `at` is in seconds from `origin` (ms).
async function mjpegFrames(jpegs, tag, origin) {
  if (jpegs.length === 0) return [];
  jpegs.forEach((frame, i) => fs.writeFileSync(path.join(WORK_DIR, `${tag}-${String(i).padStart(4, '0')}.jpg`), frame.jpeg));
  const w = BROWSER_SIZE.width;
  const graph = `[0:v]format=rgb24,split=2[a][b];[a]crop=${w}:1:0:${PATCH_ROW}[p];[b]crop=${w}:1:0:${CELL_ROW}[c]`;
  await ffmpeg(['-framerate', '15', '-i', `${tag}-%04d.jpg`, '-filter_complex', graph, '-map', '[p]', '-fps_mode', 'passthrough', '-f', 'rawvideo', `${tag}-p.rgb`, '-map', '[c]', '-fps_mode', 'passthrough', '-f', 'rawvideo', `${tag}-c.rgb`]);
  return rowsToFrames(tag, jpegs.map((frame) => (frame.at - origin) / 1000));
}

// One frame of a recording, as a JPEG, for the log.
async function saveStill(file, name, seconds) {
  fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
  await ffmpeg(['-ss', String(seconds), '-i', file, '-an', '-frames:v', '1', '-q:v', '2', path.join(EVIDENCE_DIR, name)]);
}

async function processRows() {
  return parseProcessLines(
    await powershell(`Get-CimInstance Win32_Process | ForEach-Object { [Console]::Out.WriteLine('{0} {1} {2} {3}', $_.ProcessId, $_.ParentProcessId, $_.Name, $_.CommandLine) }`),
  );
}

// A check that waits for a later step (S8 or S9): it runs and is judged like the others, and its line
// says why a FAIL is expected. Nothing here counts it as passed.
function reportPending(step, why, items) {
  for (const entry of items) check(`${entry.what}${entry.ok ? '' : ` [waits for ${step}: ${why}]`}`, entry.measured, entry.limit, entry.ok);
}

async function waitUntil(test, ms) {
  const end = now() + ms;
  while (now() < end) {
    if (test()) return true;
    await sleep(100);
  }
  return test();
}

function scanLogs() {
  const files = [];
  const walk = (dir) => {
    for (const name of fs.existsSync(dir) ? fs.readdirSync(dir) : []) {
      const file = path.join(dir, name);
      if (fs.statSync(file).isDirectory()) walk(file);
      else files.push({ name, text: fs.readFileSync(file, 'latin1') });
    }
  };
  walk(LOG_DIR);
  return files;
}

// A web page on Program and on RTMP: opaque patches, a half transparent one and an empty place over a
// known background, a counter that says how many different pictures arrive, no reload when the scene is
// left and entered again, and, when the page process is killed, an empty layer and the page again.
// Judged on `/program.mjpeg` (15 pictures a second at most) and on the recording of the stream. The
// 640x360 picture of this case is its own; `--size` does not change it. `--mutation opaque-page` makes the
// page background white: the patch checks must fail.
async function caseBrowser(env) {
  const featured = env.features.includes('browser_source');
  if (!check('feature browser_source', featured ? 'advertised' : 'missing: no page can be tested', 'advertised', featured)) return;
  const fps = env.fps ?? 60;
  const promisedMjpeg = Math.min(fps, BROWSER_LIMITS.mjpegMaxFps);
  const token = randomBytes(12).toString('hex');
  const server = await startPageServer(token, { opaque: env.mutation === 'opaque-page' });
  BROWSER_ORIGIN = `http://127.0.0.1:${server.port}`;
  const address = `${BROWSER_ORIGIN}/${token}/page.html`;
  info('page', `server on 127.0.0.1:${server.port}, Program ${BROWSER_SIZE.width}x${BROWSER_SIZE.height} at ${fps} fps${env.mutation ? `, MUTATION ${env.mutation}` : ''}`);
  try {
    await withStream(env, 'browser', buildBrowserDocument(env, address, { fps, refreshOnActivate: false }), { record: false, sceneId: BROWSER_SCENE, checkLive: false }, async (client) => {
      const started = client.liveAt;
      const seen = await waitUntil(() => server.beacons.length > 0, 30000);
      if (!check('the page loaded and runs', seen ? `first beacon at ${f1((server.beacons[0].at - started) / 1000)} s from the stream going live` : 'no beacon in 30 s', 'a beacon', seen)) return;
      await sleep(2000);

      // The stream: ten seconds of the recording.
      const recorder = await startRecorder(env, 'browser-rtmp', 10);
      await recorder.finished();
      const rtmp = await recordingFrames(recorder.file, 'browser-rtmp');
      report(judgePatches('rtmp', rtmp));
      report(judgeFrames('rtmp', rtmp, fps));
      report(judgeGaps('rtmp', rtmp.map((f) => f.at), fps));
      info('rtmp', `${rtmp.length} frames in the file; the page counted ${f1(pageCountRate(rtmp))} a second`);
      await saveStill(recorder.file, 'browser-rtmp.jpg', 5);

      // Program, as the monitor sees it.
      let origin = now();
      const first = await readMjpeg(6);
      const program = await mjpegFrames(first, 'browser-program', origin);
      report(judgePatches('program', program));
      report(judgeFrames('program', program, promisedMjpeg));
      info('program', `${program.length} pictures in 6 s; the page counted ${f1(pageCountRate(program))} a second; beacons say ${[...new Set(server.beacons.map((b) => b.visibility))].join(', ')}`);
      if (first.length) {
        fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
        fs.writeFileSync(path.join(EVIDENCE_DIR, 'browser-program.jpg'), first[Math.floor(first.length / 2)].jpeg);
      }

      // Away and back, without `refreshOnActivate`: no reload.
      await client.request('program.setScene', { sceneId: BLACK });
      await sleep(BROWSER_LIMITS.awaySeconds * 1000);
      origin = now();
      await client.request('program.setScene', { sceneId: BROWSER_SCENE });
      const back = await mjpegFrames(await readMjpeg(4), 'browser-back', origin);
      report(judgeNoReload('away and back', server.docs.length, program, back));
      report(judgePatches('away and back', back));

      // With `refreshOnActivate`: a new page for the changed source, then away and back reloads it once.
      const reloading = buildBrowserDocument(env, address, { fps, refreshOnActivate: true });
      const served = server.docs.length;
      await updateProject(client, reloading);
      const second = await waitUntil(() => server.docs.length > served && server.beacons.some((b) => b.doc === server.docs.length % 64), 20000);
      check('refreshOnActivate: the changed source opens a new page', second ? `documents ${served} then ${server.docs.length}` : 'no new document in 20 s', 'one new document', second && server.docs.length === served + 1);
      await sleep(2000);
      const oldDoc = server.docs.length % 64;
      await client.request('program.setScene', { sceneId: BLACK });
      await sleep(BROWSER_LIMITS.awaySeconds * 1000);
      const before = server.docs.length;
      origin = now();
      await client.request('program.setScene', { sceneId: BROWSER_SCENE });
      const returned = await mjpegFrames(await readMjpeg(4), 'browser-refresh', origin);
      reportPending('S8', 'reload on return', judgeReload('refreshOnActivate', before, server.docs.length, oldDoc, returned));
      await updateProject(client, buildBrowserDocument(env, address, { fps, refreshOnActivate: false }));
      await waitUntil(() => server.beacons.at(-1) && now() - server.beacons.at(-1).at < 1000, 15000);
      await sleep(2000);

      // The page process is killed.
      const rows = await processRows();
      const pages = pageProcesses(rows, env.bridgePid);
      check('page processes among the children of our Bridge', `${pages.length}`, 'at least 1', pages.length > 0);
      const everyBrowser = descendants(rows, env.bridgePid).filter(isBrowserProcess).map((row) => row.pid);
      info('browser processes', `${everyBrowser.length} below Bridge (PID ${env.bridgePid})`);
      if (pages.length) {
        const errors = client.mark();
        const crashRecorder = await startRecorder(env, 'browser-crash', 20);
        const docsBefore = server.docs.length;
        origin = now();
        let killedAt = null;
        const killing = sleep(3000).then(() => {
          killedAt = now();
          for (const row of pages) spawnSync('taskkill', ['/PID', String(row.pid), '/F'], { stdio: 'ignore' });
        });
        const watched = await readMjpeg(16);
        await killing;
        await crashRecorder.finished();
        const samples = (await mjpegFrames(watched, 'browser-crash', origin)).map((f) => ({ at: f.at, state: classify(f), doc: f.doc, count: f.count }));
        const killAt = (killedAt - origin) / 1000;
        reportPending('S9', 'a lost page comes back', judgeCrash('page killed', samples, killAt));
        const crashed = client.events.slice(errors).filter((e) => e.type === 'source.error').map((e) => e.payload.code);
        reportPending('S9', 'browser_crashed report', [{ what: 'page killed: source.error browser_crashed', measured: crashed.join(', ') || 'none', limit: 'browser_crashed', ok: crashed.includes('browser_crashed') }]);
        reportPending('S9', 'reopening', [{ what: 'page killed: documents served again', measured: `${server.docs.length - docsBefore}`, limit: 'at least 1', ok: server.docs.length > docsBefore }]);
        const stream = await recordingFrames(crashRecorder.file, 'browser-crash-rtmp');
        reportPending('S9', 'a stream without a gap', judgeGaps('page killed, stream', stream.map((f) => f.at), fps));
        await waitUntil(() => server.beacons.at(-1) && now() - server.beacons.at(-1).at < 1000, 10000);
      }

      // Logs, then the end of Bridge: the processes of the browser go with it.
      report(judgeToken('browser', token, scanLogs()));
      const alive = descendants(await processRows(), env.bridgePid).filter(isBrowserProcess).map((row) => row.pid);
      const gone = new Promise((resolve) => env.bridge.once('exit', resolve));
      killOne(env.bridgePid);
      await Promise.race([gone, sleep(5000)]);
      let left = alive;
      for (let i = 0; i < 10 && left.length; i++) {
        await sleep(1000);
        left = await stillRunning(alive);
      }
      report(judgeLeft('Bridge killed', alive, left));
      for (const pid of left) spawnSync('taskkill', ['/PID', String(pid), '/F'], { stdio: 'ignore' }); // ours: it was below our Bridge
      await restartBridge(env);
    });
  } finally {
    BROWSER_ORIGIN = null;
    await server.close();
  }
}

// `default`: runs without being named. `sync`: needs `--av-sync-test`.
const CASES = {
  file: { run: caseFile, default: true },
  'file-missing': { run: caseFileMissing, default: true },
  overlay: { run: caseOverlay, default: true },
  'overlay-policy': { run: caseOverlayPolicy, default: true },
  routing: { run: caseRouting, default: true },
  'ffmpeg-killed': { run: caseFfmpegKilled, default: true },
  sync: { run: caseSync, default: true, sync: true },
  'sync-effects': { run: caseSyncEffects, default: true, sync: true },
  'sync-offset': { run: caseSyncOffset, default: true, sync: true },
  fade: { run: caseFade, default: true },
  'sync-long': { run: caseSyncLong, default: false, sync: true },
  record: { run: caseRecord, default: true, sync: true },
  'record-stream': { run: caseRecordStream, default: true, sync: true },
  'record-rtmp-killed': { run: caseRecordRtmpKilled, default: true, sync: true },
  'record-killed': { run: caseRecordKilled, default: true, sync: true },
  'record-stalled': { run: caseRecordStalled, default: true, sync: true },
  'open-folder': { run: caseOpenFolder, default: false, sync: true },
  'record-bridge-killed': { run: caseRecordBridgeKilled, default: true, sync: true },
  'record-profile': { run: caseRecordProfile, default: true, sync: true },
  'record-long': { run: caseRecordLong, default: false, sync: true },
  'video-sound': { run: caseVideoSound, default: true },
  'video-sound-fps': { run: caseVideoSoundFps, default: true },
  'video-sound-idle': { run: caseVideoSoundIdle, default: true },
  'video-sound-uneven': { run: caseVideoSoundUneven, default: true },
  'video-sound-hidden': { run: caseVideoSoundHidden, default: true },
  'video-sound-scene': { run: caseVideoSoundScene, default: true },
  'video-sound-twice': { run: caseVideoSoundTwice, default: true },
  'video-sound-mixer': { run: caseVideoSoundMixer, default: true },
  'video-sound-off': { run: caseVideoSoundOff, default: true },
  'video-sound-long': { run: caseVideoSoundLong, default: false },
  'media-control': { run: caseMediaControl, default: true },
  'media-control-click': { run: caseMediaControlClick, default: true },
  'media-control-once': { run: caseMediaControlOnce, default: true },
  'media-control-hold': { run: caseMediaControlHold, default: true },
  'media-control-switch': { run: caseMediaControlSwitch, default: true },
  bench: { run: caseBench, default: true },
  'bench-preempt': { run: caseBenchPreempt, default: true, sync: true },
  'bench-refuse': { run: caseBenchRefuse, default: true, sync: true },
  // By name until S8 (reload on return) and S9 (a crashed page) exist: their checks fail until then.
  browser: { run: caseBrowser, default: false },
};

// ---------------------------------------------------------------------------------------------
// Start, prerequisites, Bridge

// `1920x1080`. Even sides, because the encoder takes no others.
function parseSize(text) {
  const [, width, height] = (/^(\d+)x(\d+)$/.exec(text ?? '') ?? []).map(Number);
  if (!(width > 0 && height > 0 && width % 2 === 0 && height % 2 === 0)) throw new Error('--size needs even WIDTHxHEIGHT, for example 1920x1080');
  return { width, height };
}

function parseArgs(argv) {
  const args = { rtmp: null, minutes: null, fps: null, size: FRAME_SIZE, cases: [], allowRunning: false, keep: false, monitor: false, mutation: null };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--rtmp') args.rtmp = argv[++i];
    else if (a === '--minutes') args.minutes = Number(argv[++i]);
    else if (a === '--fps') args.fps = Number(argv[++i]);
    else if (a === '--size') args.size = parseSize(argv[++i]);
    else if (a === '--allow-running') args.allowRunning = true;
    else if (a === '--keep') args.keep = true;
    else if (a === '--monitor') args.monitor = true;
    else if (a === '--mutation') args.mutation = argv[++i];
    else if (a.startsWith('--')) throw new Error(`unknown option ${a}`);
    else args.cases.push(a);
  }
  if (!args.rtmp || !/^rtmps?:\/\/\S+$/.test(args.rtmp)) throw new Error('--rtmp rtmp://HOST:1935/live is required');
  args.rtmp = args.rtmp.replace(/\/+$/, '');
  if (args.mutation !== null && args.mutation !== 'opaque-page') throw new Error('--mutation knows only opaque-page');
  if (args.minutes !== null && !(args.minutes > 0)) throw new Error('--minutes needs a positive number');
  if (args.fps !== null && !(args.fps > 0)) throw new Error('--fps needs a positive number');
  if (args.cases.length === 0) args.cases = Object.keys(CASES).filter((name) => CASES[name].default);
  for (const name of args.cases) if (!CASES[name]) throw new Error(`unknown case ${name}; known: ${Object.keys(CASES).join(', ')}`);
  return args;
}

function portFree(port) {
  return new Promise((resolve) => {
    const server = net.createServer();
    server.once('error', () => resolve(false));
    server.listen(port, '127.0.0.1', () => server.close(() => resolve(true)));
  });
}

// Programs that the operator may be using. A run next to them could disturb a stream.
function runningOperatorPrograms() {
  if (process.platform !== 'win32') return [];
  const listing = spawnSync('tasklist', ['/NH'], { encoding: 'utf8' }).stdout ?? '';
  const names = new Set(listing.split('\n').map((line) => line.split(/\s+/)[0].toLowerCase()));
  return ['moonbase-bridge.exe', 'obs64.exe', 'ffmpeg.exe'].filter((name) => names.has(name));
}

async function preflight(args) {
  const problems = [];
  if (typeof WebSocket === 'undefined') problems.push(`this Node (${process.version}) has no global WebSocket; use Node 22 or later`);
  for (const file of [BRIDGE_EXE, FFMPEG_EXE]) if (!fs.existsSync(file)) problems.push(`missing ${file}`);
  if (!(await portFree(PORT))) problems.push(`port ${PORT} is in use`);
  const running = runningOperatorPrograms();
  if (running.length && !args.allowRunning) problems.push(`these programs run already: ${running.join(', ')} (--allow-running to go on)`);
  if (problems.length) throw new Error(`not starting:\n  ${problems.join('\n  ')}`);
}

async function startBridge(sync, recordingDir = RECORDING_DIR) {
  fs.mkdirSync(LOG_DIR, { recursive: true });
  fs.mkdirSync(ASSET_DIR, { recursive: true });
  const child = track(
    spawn(BRIDGE_EXE, ['--port', String(PORT), '--log-dir', LOG_DIR, '--asset-dir', ASSET_DIR, '--recording-dir', recordingDir, ...(ALLOW_MONITOR ? [] : ['--no-monitor']), ...(sync ? ['--av-sync-test'] : [])], {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      cwd: DIR,
    }),
    'bridge',
  );
  let tail = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', (c) => (tail = (tail + c).slice(-3000)));
  child.once('exit', (code) => {
    if (!shuttingDown && !endedOnPurpose.has(child.pid)) console.error(`Bridge (PID ${child.pid}) exited with ${code}. Last output:\n${tail}`);
  });
  console.log(`Bridge started: PID ${child.pid}, port ${PORT}, logs ${LOG_DIR}, recordings ${recordingDir}${sync ? ', --av-sync-test' : ''}`);
  return child;
}

// Ends the Bridge of this script by its PID, waits until it is gone, and starts it again (with
// another recording folder, if asked) so that the cases after this one find it. `env.bridge` and
// `env.bridgePid` are the new one. A Bridge that is gone already is only started again.
async function restartBridge(env, recordingDir = RECORDING_DIR) {
  const old = env.bridge;
  if (old.exitCode === null && old.signalCode === null) {
    const gone = new Promise((resolve) => old.once('exit', resolve));
    try {
      killOne(old.pid);
    } catch {
      // gone between the check and the kill
    }
    await Promise.race([gone, sleep(10000)]);
  }
  await sleep(500); // the port is free a moment after the exit
  env.bridge = await startBridge(env.sync, recordingDir);
  env.bridgePid = env.bridge.pid;
  const probe = await Client.connect('restart-probe'); // up when it answers
  probe.close();
}

// Stops our Bridge by PID after the last stream has stopped. Windows keeps its files locked until then.
async function stopBridge(child) {
  const exited = new Promise((resolve) => (child.exitCode !== null ? resolve() : child.once('exit', resolve)));
  killOwned();
  await Promise.race([exited, sleep(5000)]);
  await sleep(300);
}

let shuttingDown = false;

async function main() {
  const args = parseArgs(process.argv.slice(2));
  ALLOW_MONITOR = args.monitor;
  if (ALLOW_MONITOR) console.log('--monitor: Bridge plays its monitor on the default output; the film of video-sound-idle can be heard');
  await preflight(args);
  fs.rmSync(WORK_DIR, { recursive: true, force: true });
  fs.mkdirSync(WORK_DIR, { recursive: true });
  const env = { rtmp: args.rtmp, minutes: args.minutes ?? 1, longMinutes: args.minutes ?? 3, fps: args.fps, size: args.size, revision: 0, bridge: null, bridgePid: null, features: [], sync: false, mutation: args.mutation };
  console.log(`av-check: cases ${args.cases.join(', ')}; stream ${env.rtmp}/${STREAM_KEY}; node ${process.version}`);
  env.sync = args.cases.some((name) => CASES[name].sync);
  env.bridge = await startBridge(env.sync);
  env.bridgePid = env.bridge.pid;

  // Capabilities: the features this check needs must be advertised, or nothing else means anything.
  currentCase = 'capabilities';
  const probe = await Client.connect('probe');
  const caps = probe.hello.capabilities;
  info('bridge', `${probe.hello.bridgeVersion} ${probe.hello.os}/${probe.hello.arch}, contract ${JSON.stringify(probe.hello.contract)}`);
  info('features', JSON.stringify(caps.features));
  env.features = caps.features;
  info('encoders', JSON.stringify(caps.encoders));
  for (const feature of ['audio_mix', 'overlay_sounds', 'asset_upload']) {
    check(`feature ${feature}`, caps.features.includes(feature) ? 'advertised' : 'missing', 'advertised', caps.features.includes(feature));
  }
  check('an encoder works', JSON.stringify(caps.encoders), 'not empty', caps.encoders.length > 0);
  probe.close();

  if (results.every((r) => r.ok)) {
    for (const name of args.cases) {
      currentCase = name;
      console.log(`--- ${name}`);
      const before = results.length;
      try {
        await CASES[name].run(env);
      } catch (error) {
        check('ran to the end', `error: ${error.stack ?? error.message}`, 'no error', false);
      }
      if (results.length === before) check('measured anything', 'nothing', 'at least one result', false);
    }
  }

  const failed = results.filter((r) => !r.ok);
  console.log('---');
  console.log(failed.length ? `FAILED ${failed.length} of ${results.length}:\n  ${failed.map((r) => r.name).join('\n  ')}` : `ALL ${results.length} PASSED`);
  shuttingDown = true;
  await stopBridge(env.bridge);
  if (!failed.length && !args.keep) {
    // The recordings and the media made here go; the logs stay.
    fs.rmSync(WORK_DIR, { recursive: true, force: true });
    fs.rmSync(RECORDING_DIR, { recursive: true, force: true });
    for (const file of fs.existsSync(ASSET_DIR) ? fs.readdirSync(ASSET_DIR) : []) if (/^[0-9a-f]{64}$/.test(file)) fs.rmSync(path.join(ASSET_DIR, file), { force: true });
  } else {
    console.log(`kept: ${WORK_DIR}, ${RECORDING_DIR} and ${ASSET_DIR}`);
  }
  return failed.length ? 1 : 0;
}

let code = 1;
try {
  code = await main();
} catch (error) {
  shuttingDown = true;
  console.error(error.message);
  console.error(`kept: ${WORK_DIR}`);
} finally {
  shuttingDown = true;
  killOwned();
}
process.exit(code);
