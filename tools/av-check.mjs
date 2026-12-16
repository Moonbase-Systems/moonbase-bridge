// Automated check of audio files and overlay sounds on a live stream (stage 9, steps J and K).
//
// It runs on the Windows PC with the Windows Node (22 or later: it has a global `WebSocket`),
// because WSL cannot reach the Windows loopback. `just av-check-win` builds Bridge, copies
// everything into %LOCALAPPDATA%/MoonBase/Bridge/av-check and starts this file there.
//
//   node av-check.mjs --rtmp rtmp://HOST:1935/live [--minutes N] [--fps N] [--size WxH] [case ...]
//
//   Without a name these cases run, in about 11 minutes: file, file-missing, overlay,
//   overlay-policy, routing, ffmpeg-killed, sync, sync-effects, sync-offset, fade. By name only:
//   sync-long. The sync cases start Bridge with `--av-sync-test`, also for the cases before them:
//   its devices open only when a document names them. `--minutes` is the length of `file` (1) and
//   of `sync-long` (3 or more), `--fps` runs one frame rate of the sync cases, `--size` is the
//   picture of `sync-long` (320x180).
//
//   The soak of the milestone: sync-long --minutes 120 --fps 30 --size 1920x1080. It records one
//   minute at the start, in the middle and at the end, and reads the memory, handles and CPU of
//   its own Bridge and ffmpeg once a minute. From 30 minutes on it also checks that they stay flat.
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
// Bridge that publishes to our stream key. It never uses taskkill by image name and never touches
// Windows volume.

import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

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

// The ffmpeg that publishes for OUR Bridge: a child of its PID that writes to our stream key.
async function findEncoder(env) {
  const lines = await powershell(
    `Get-CimInstance Win32_Process -Filter 'ParentProcessId=${env.bridgePid}' | ` +
      `ForEach-Object { [Console]::Out.WriteLine('{0} {1}', $_.ProcessId, $_.CommandLine) }`,
  );
  const pids = pidsWithOutput(lines, STREAM_KEY);
  if (pids.length !== 1) throw new Error(`${pids.length} encoders among the ${lines.length} children of Bridge, expected 1`);
  return pids[0];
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
      this.levels?.push({ at, masterDb: payload.master.peakDb });
      return;
    }
    if (type === 'runtime.stats') {
      this.stats = payload;
      this.statsAt = at;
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
      maxInstances: 16,
      sceneChangePolicy: 'continue',
      sounds: sounds.map((media, i) => ({
        id: uuid(40 + i),
        name: media.name,
        assetId: media.assetId,
        volumeDb: 0,
        muted: false,
        enabled: true,
        loop: false,
        startTimeSec: 0,
        playbackRate: 1,
        maxInstances: 16,
        cooldownMs: 0,
        restartPolicy: 'allow',
      })),
      triggers: [],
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
    if (source.type !== 'audio' || !source.assetId) throw new Error(`source ${source.name} is not an audio file source`);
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

// Peak level of the sound in 1 ms windows.
async function audioWindows(recording, tag) {
  const out = `audio-${tag}.txt`;
  const filter = `asetnsamples=n=48:p=0,astats=metadata=1:reset=1,ametadata=mode=print:key=lavfi.astats.Overall.Peak_level:file=${out}`;
  await ffmpeg(['-i', path.basename(recording), '-vn', '-af', filter, '-f', 'null', '-']);
  return readPrints(path.join(WORK_DIR, out));
}

// Mean luma of each picture.
async function videoLuma(recording, tag) {
  const out = `video-${tag}.txt`;
  const filter = `signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=${out}`;
  await ffmpeg(['-i', path.basename(recording), '-an', '-vf', filter, '-f', 'null', '-']);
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
async function withStream(env, tag, doc, { recordSeconds, record = true, sceneId = BLACK }, body) {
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
    const broken = client.broken();
    check('stream stayed live', broken ?? 'no rtmp error', 'no rtmp.state error', broken === null);
    return result;
  } finally {
    if (recorder) await recorder.stop().catch(() => {});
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
async function measureSync(recording, tag) {
  const luma = await videoLuma(recording, tag);
  const sound = await audioWindows(recording, tag);
  const flashes = risingEdges(luma, 126, 126);
  const beeps = risingEdges(sound, -40, -20);
  const offsets = [];
  for (const flash of flashes) {
    const nearest = beeps.reduce((best, beep) => (Math.abs(beep - flash) < Math.abs(best - flash) ? beep : best), Infinity);
    if (Math.abs(nearest - flash) < 0.5) offsets.push((nearest - flash) * 1000);
  }
  return { flashes: flashes.length, beeps: beeps.length, offsets };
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
function startSampling(env, client) {
  const rows = [];
  let encoder = null;
  const sample = async () => {
    const row = {
      at: now(),
      minute: (now() - client.liveAt) / 60000,
      counters: counters(client),
      speed: client.stats?.speed ?? null,
      driftPpm: (client.stats?.audio?.sources ?? []).map((source) => source.driftPpm),
      bridge: null,
      ffmpeg: null,
    };
    let problem = '';
    try {
      // After a sample without it the encoder is looked for again.
      encoder ??= await findEncoder(env).catch((error) => ((problem = `; ${error.message}`), null));
      const pids = encoder === null ? [env.bridgePid] : [env.bridgePid, encoder];
      row.at = now();
      const found = await readProcesses(pids);
      row.bridge = found.get(env.bridgePid) ?? null;
      row.ffmpeg = found.get(encoder) ?? null;
      if (!row.ffmpeg) encoder = null;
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
  info(`table ${Math.round(to.minute)} min`, `| bridge ${side('bridge')} | ffmpeg ${side('ffmpeg')} | speed ${to.speed ?? '-'} | driftPpm ${drift} |`);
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

// Three recordings of `SYNC_SECONDS`, at the start, in the middle and at the end of `--minutes` (3 or
// more; no middle under 5), and samples of our own processes all the time. They are measured after the
// last counters are taken, so decoding them cannot disturb the stream.
async function caseSyncLong(env) {
  const minutes = env.longMinutes;
  if (!(minutes >= 3)) throw new Error('sync-long needs --minutes 3 or more');
  const fps = env.fps ?? 30;
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, size: env.size, sync: {} });
  info('plan', `${minutes} min at ${env.size.width}x${env.size.height}, ${fps} fps`);
  await withStream(env, 'sync-long', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    const from = await startCounters(client);
    const endAt = client.liveAt + minutes * 60000;
    const parts = [{ label: 'start', at: 0 }];
    if (minutes >= 5) parts.push({ label: 'middle', at: (client.liveAt + endAt) / 2 - (SYNC_SECONDS / 2) * 1000 });
    parts.push({ label: 'end', at: endAt - (SYNC_SECONDS + 2) * 1000 });
    const sampling = startSampling(env, client);
    let to = null;
    try {
      for (const part of parts) {
        await waitWhileLive(client, part.at);
        if (client.broken() !== null) break;
        try {
          const recorder = await startRecorder(env, `sync-long-${part.label}`, SYNC_SECONDS);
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
    const { rows } = sampling;

    for (const part of parts) {
      if (!check(`${part.label}: recording`, part.file ? 'made' : 'none', 'made', Boolean(part.file))) continue;
      const measured = await measureSync(part.file, `sync-long-${part.label}`);
      checkSync(part.label, measured, { fps, seconds: SYNC_SECONDS });
      if (measured.offsets.length) part.mean = summary(measured.offsets).mean;
      if (part.label === 'start' || part.mean === undefined || parts[0].mean === undefined) continue;
      const diff = part.mean - parts[0].mean;
      check(`means at the start and at the ${part.label} of ${minutes} min`, `${f1(diff)} ms`, `under ${LIMITS.syncLongMs} ms`, Math.abs(diff) < LIMITS.syncLongMs);
    }
    checkGrowth('whole run', from, to);
    const warm = rows.find((row) => row.minute >= WARMUP_MINUTES && row.counters);
    if (minutes >= SOAK_MINUTES) {
      checkGrowth('after the warm-up', warm?.counters ?? null, to);
      checkFlat(rows);
    }
    const sampled = rows.filter((row) => row.bridge && row.ffmpeg && row.minute >= (warm?.minute ?? 0));
    info('CPU cores', `bridge ${cores(sampled[0], sampled.at(-1), 'bridge')}, ffmpeg ${cores(sampled[0], sampled.at(-1), 'ffmpeg')}${warm ? ' after the warm-up' : ''}`);
    const speeds = rows.map((row) => row.speed).filter(Number.isFinite);
    if (speeds.length) info('encoder speed', `min=${Math.min(...speeds)} max=${Math.max(...speeds)}`);
    const drifts = rows.flatMap((row) => row.driftPpm).filter(Number.isFinite);
    if (drifts.length) info('driftPpm', `min=${f1(Math.min(...drifts))} max=${f1(Math.max(...drifts))}`);
    reportStats(client);
  });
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
  const args = { rtmp: null, minutes: null, fps: null, size: FRAME_SIZE, cases: [], allowRunning: false, keep: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--rtmp') args.rtmp = argv[++i];
    else if (a === '--minutes') args.minutes = Number(argv[++i]);
    else if (a === '--fps') args.fps = Number(argv[++i]);
    else if (a === '--size') args.size = parseSize(argv[++i]);
    else if (a === '--allow-running') args.allowRunning = true;
    else if (a === '--keep') args.keep = true;
    else if (a.startsWith('--')) throw new Error(`unknown option ${a}`);
    else args.cases.push(a);
  }
  if (!args.rtmp || !/^rtmps?:\/\/\S+$/.test(args.rtmp)) throw new Error('--rtmp rtmp://HOST:1935/live is required');
  args.rtmp = args.rtmp.replace(/\/+$/, '');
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

async function startBridge(sync) {
  fs.mkdirSync(LOG_DIR, { recursive: true });
  fs.mkdirSync(ASSET_DIR, { recursive: true });
  const child = track(
    spawn(BRIDGE_EXE, ['--port', String(PORT), '--log-dir', LOG_DIR, '--asset-dir', ASSET_DIR, '--recording-dir', RECORDING_DIR, '--no-monitor', ...(sync ? ['--av-sync-test'] : [])], {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      cwd: DIR,
    }),
    'bridge',
  );
  let tail = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', (c) => (tail = (tail + c).slice(-3000)));
  child.once('exit', (code) => {
    if (!shuttingDown) console.error(`Bridge (PID ${child.pid}) exited with ${code}. Last output:\n${tail}`);
  });
  console.log(`Bridge started: PID ${child.pid}, port ${PORT}, logs ${LOG_DIR}${sync ? ', --av-sync-test' : ''}`);
  return child;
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
  await preflight(args);
  fs.rmSync(WORK_DIR, { recursive: true, force: true });
  fs.mkdirSync(WORK_DIR, { recursive: true });
  const env = { rtmp: args.rtmp, minutes: args.minutes ?? 1, longMinutes: args.minutes ?? 3, fps: args.fps, size: args.size, revision: 0, bridgePid: null, features: [] };
  console.log(`av-check: cases ${args.cases.join(', ')}; stream ${env.rtmp}/${STREAM_KEY}; node ${process.version}`);
  const bridge = await startBridge(args.cases.some((name) => CASES[name].sync));
  env.bridgePid = bridge.pid;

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
  await stopBridge(bridge);
  if (!failed.length && !args.keep) {
    // The recordings and the media made here go; the logs stay.
    fs.rmSync(WORK_DIR, { recursive: true, force: true });
    for (const file of fs.existsSync(ASSET_DIR) ? fs.readdirSync(ASSET_DIR) : []) if (/^[0-9a-f]{64}$/.test(file)) fs.rmSync(path.join(ASSET_DIR, file), { force: true });
  } else {
    console.log(`kept: ${WORK_DIR} and ${ASSET_DIR}`);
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
