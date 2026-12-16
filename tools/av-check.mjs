// Automated check of audio files and overlay sounds on a live stream (stage 9, steps J and K).
//
// It runs on the Windows PC with the Windows Node (22 or later: it has a global `WebSocket`),
// because WSL cannot reach the Windows loopback. `just av-check-win` builds Bridge, copies
// everything into %LOCALAPPDATA%/MoonBase/Bridge/av-check and starts this file there.
//
//   node av-check.mjs --rtmp rtmp://HOST:1935/live [--minutes N] [--fps N] [--overlay-k] [case ...]
//
//   Cases of step J (the default): file, file-missing, overlay, overlay-policy. `--minutes` (1) is the
//   length of `file`. Cases of step K (by name): sync, sync-effects, sync-offset, sync-long. They
//   start Bridge with `--av-sync-test`. `--minutes` (3 or more) is the length of `sync-long`,
//   `--fps` runs one frame rate. `--overlay-k` tightens `overlay` to the K limit of 50 ms.
//
// What it does, in plain words:
//   1. Starts its OWN Bridge on port 9573 with its own log and asset folders, keeps that PID.
//   2. Makes short WAV files with ffmpeg (a beep, a tone burst, a one-second tone loop).
//   3. Loads a document that has only colour scenes, audio FILE sources and overlay sounds.
//      No device, no microphone, no camera, no system audio, no screen: nothing sounds anywhere.
//   4. Starts a stream to RTMP, records it back with `ffmpeg -c copy`, finds the flashes in the
//      picture and the beeps in the sound with the same filters as crates/bridge-encoder/tests/e2e.rs,
//      and compares the times with the limits of the plan.
//   5. Prints one line per measurement, PASS or FAIL, and exits non-zero when anything failed.
//
// Safety: only processes started here are stopped, by PID, in every exit path (done, failed,
// exception, Ctrl+C). It never uses taskkill by image name and never touches Windows volume.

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
const WORK_DIR = path.join(DIR, 'work');
const EXE = process.platform === 'win32' ? '.exe' : '';
const BRIDGE_EXE = path.join(DIR, `moonbase-bridge${EXE}`);
const FFMPEG_EXE = path.join(DIR, `ffmpeg${EXE}`);
const STREAM_KEY = `av-check-${process.pid}`;

const FRAME_W = 320;
const FRAME_H = 180;
const FRAME_RATE = 30;

// Ids in the document. They look like the ids of the Studio fixtures.
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const BLACK = uuid(2);
const WHITE = uuid(3);

// The id of the synthetic camera and microphone of `moonbase-bridge --av-sync-test`.
const SYNC_DEVICE = 'moonbase:sync-test';
const SYNC_SCENE = uuid(4);
const SYNC_SECONDS = 60; // length of one recording of the `sync` cases

// Limits. Step J uses the loose ones; step K tightens `overlayStartMs` to `OVERLAY_START_K_MS`.
// That value is used only with `--overlay-k` for now; after the merge of step K it becomes the default.
const OVERLAY_START_K_MS = 50;
const LIMITS = {
  beepSpacingMs: 5, // `file`: every beep is 5.000 s after the one before, +/- this
  firstLastMs: 10, // `file`: first and last beep of the recording are consistent within this
  recoverSeconds: 5, // `file-missing`: source.recovered arrives within this after the upload
  overlayStartMs: 120, // `overlay`: sound within this of the picture
  silenceMs: 1000, // `overlay-policy`: silence within this after the socket closes
  syncMeanMs: 8, // `sync*`: mean of sound minus picture within this (of the wanted offset)
  syncOffsetMs: 10, // `sync-offset`: the mean follows `syncOffsetMs` within this
  syncLongMs: 5, // `sync-long`: the means at the start and at the end differ by less than this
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
// WebSocket client. Keeps every event except audio.levels (15 a second) in a list.

class Client {
  constructor(name) {
    this.name = name;
    this.events = [];
    this.waiters = [];
    this.pending = new Map();
    this.counter = 0;
    this.stats = null;
    this.statsHistory = [];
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
    if (type === 'audio.levels') return;
    if (type === 'runtime.stats') {
      this.stats = payload;
      if (payload?.audio) this.statsHistory.push({ at, audio: payload.audio });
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

  close() {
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

// `files`: audio assets used as FILE sources of one channel. `sounds`: overlay sounds.
// Both are media objects from makeWav with an `assetId`.
function buildDocument({ rtmpUrl, files = [], sounds = [], frameRate = FRAME_RATE, sync = null }) {
  const doc = loadFixture();
  const project = doc.project;
  project.settings.outputProfile = { ...project.settings.outputProfile, width: FRAME_W, height: FRAME_H, frameRate };
  // No monitorDeviceId: nothing may sound on the operator's speakers.
  project.settings.audio = { sampleRate: 48000, channels: 2 };
  project.settings.output = {
    destination: { service: 'custom', url: rtmpUrl, streamKey: STREAM_KEY },
    video: { bitrateKbps: 1500, encoder: 'auto', keyframeIntervalSec: 1 },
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
      global: true, // plays in every scene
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
  if (sync) addSyncDevices(project, sync);
  assertNoDevices(doc);
  return doc;
}

const effect = (n, name, type, parameters) => ({ id: uuid(50 + n), name, enabled: true, type, parameters });
const limiter = (n) => effect(n, 'Limiter', 'limiter', { ceilingDb: -1, releaseMs: 80, lookaheadMs: 5 });
const compressor = (n) =>
  effect(n, 'Compressor', 'compressor', { thresholdDb: -18, kneeDb: 12, ratio: 3, attackMs: 10, releaseMs: 120, makeupDb: 0 });

// The synthetic camera is a full-screen element of the Program scene, the synthetic microphone is
// the only channel. `effects`: a compressor and a limiter on the channel and a limiter on the master.
function addSyncDevices(project, { effects = false, syncOffsetMs = 0 }) {
  const cameraSource = uuid(10);
  const micSource = uuid(11);
  const elementTransform = {
    x: 0, y: 0, width: FRAME_W, height: FRAME_H, scaleX: 1, scaleY: 1, rotation: 0,
    anchorX: 0.5, anchorY: 0.5, flipX: false, flipY: false, keepAspectRatio: false,
  };
  project.scenes = [
    {
      ...colorScene(SYNC_SCENE, 'Sync', '#000000'),
      elements: [
        {
          id: uuid(12),
          name: 'Sync camera',
          parentGroupId: null,
          transform: elementTransform,
          crop: { left: 0, right: 0, top: 0, bottom: 0 },
          appearance: { opacity: 1 },
          effects: [],
          visibility: true,
          locked: false,
          type: 'camera',
          sourceId: cameraSource,
          settings: { fitMode: 'cover', cornerRadius: 0, maskSourceId: null, mirror: false, preferredAspectRatio: null },
        },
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

// Records the stream with `-c copy` until `stop()` (or `seconds`, when given).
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
    const exited = new Promise((resolve) => child.once('exit', (code) => resolve(code)));
    let early = null;
    exited.then((code) => (early = code));
    // The recording has started when the file has bytes in it.
    for (let i = 0; i < 100 && early === null; i++) {
      if (fs.existsSync(file) && fs.statSync(file).size > 0) break;
      await sleep(100);
    }
    if (early === null) {
      return {
        file,
        exited,
        // Asks ffmpeg to finish the file ('q'), and kills it by PID if it does not.
        async stop() {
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
    await client.waitFor((e) => e.type === 'rtmp.state' && e.payload.state === 'live', 30000, 'rtmp.state live', mark);
    if (record) {
      await sleep(1000); // the server needs a moment before it serves a new stream
      recorder = await startRecorder(env, tag, recordSeconds);
    }
    const result = await body(client, recorder);
    // A publication that broke (for example the RTMP server restarted) shows as an rtmp.state error.
    const broken = client.events.slice(mark).filter((e) => e.type === 'rtmp.state' && e.payload.state === 'error');
    check('stream stayed live', broken.length ? `rtmp.state error: ${broken[0].payload.error ?? ''}` : 'no rtmp error', 'no rtmp.state error', broken.length === 0);
    return result;
  } finally {
    if (recorder) await recorder.stop().catch(() => {});
    if (streaming && client.closedAt === null) {
      await client.request('stream.stop', {}).catch(() => {});
      await client.waitFor((e) => e.type === 'session.state' && e.payload.state === 'ready', 10000, 'ready after stop').catch(() => {});
    }
    client.close();
    // Let MediaMTX forget the path before the next case publishes to it again.
    await sleep(2000);
  }
}

function reportStats(client, from = null) {
  const audio = client.stats?.audio;
  if (!audio) return info('runtime.stats audio', 'none received');
  const parts = `filledMs=${audio.filledMs} droppedMs=${audio.droppedMs} programDelayMs=${audio.programDelayMs}`;
  info('runtime.stats audio', from ? `${parts} (after the first minute: filledMs=${from.filledMs} droppedMs=${from.droppedMs})` : parts);
}

// ---------------------------------------------------------------------------------------------
// Cases. Each one is `async (env) => void` and calls check() for every measurement.
// Step K adds `sync`, `sync-effects`, `sync-offset` and `sync-long` to the table at the end.

// A 5.000 s file with a beep at 1 s, played as a looping file source.
async function caseFile(env) {
  const media = await makeWav('beep5', beepGraph(1000, 1, 5), 240000);
  media.assetId = uuid(30);
  await uploadAsset(media);
  const doc = buildDocument({ rtmpUrl: env.rtmp, files: [media] });
  const seconds = Math.round(env.minutes * 60);
  await withStream(env, 'file', doc, { recordSeconds: seconds }, async (client, recorder) => {
    const startedAt = now();
    let firstMinute = null;
    // Sample the stats while the recording runs.
    const sampler = setInterval(() => {
      if (!firstMinute && now() - startedAt > 60000 && client.stats?.audio) firstMinute = { ...client.stats.audio };
    }, 1000);
    await recorder.exited;
    clearInterval(sampler);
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
    reportStats(client, firstMinute);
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
  const tone = await makeWav('tone1s', 'sine=frequency=1000:sample_rate=48000:duration=1,aformat=channel_layouts=stereo,volume=4', 48000);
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

// ---------------------------------------------------------------------------------------------
// Step K: picture and sound of the synthetic camera and microphone (`--av-sync-test`). Both flash
// and beep from the same schedule, so the recording shows how far the sound lags the picture
// (positive: the sound is later). The document uses the camera as a full-screen element and the
// microphone as the only channel, so the path is the real one: managers, renderer, mixer, encoder.

// The first sample of `stats` now, or null before the first runtime.stats.
const audioStats = (client) => (client.stats?.audio ? { ...client.stats.audio } : null);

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

// `filledMs` and `droppedMs` of the program audio between two snapshots.
function reportGrowth(label, from, to) {
  if (!from || !to) return info(`${label} filledMs/droppedMs growth`, 'no runtime.stats');
  info(`${label} filledMs/droppedMs growth`, `filledMs +${to.filledMs - from.filledMs} droppedMs +${to.droppedMs - from.droppedMs}`);
}

// One stream at `fps`: `SYNC_SECONDS` of recording.
async function syncStream(env, tag, { fps, effects = false }) {
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, sync: { effects } });
  await withStream(env, tag, doc, { recordSeconds: SYNC_SECONDS, sceneId: SYNC_SCENE }, async (client, recorder) => {
    const from = audioStats(client);
    await recorder.exited;
    const to = audioStats(client);
    checkSync(`${fps} fps`, await measureSync(recorder.file, tag), { fps, seconds: SYNC_SECONDS });
    reportGrowth(`${fps} fps`, from, to);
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
    await sleep(1000);
    const first = audioStats(client);
    let recorder = await startRecorder(env, 'sync-offset-a', 30);
    await recorder.exited;
    checkSync('at 200 ms', await measureSync(recorder.file, 'sync-offset-a'), { fps, seconds: 30, wanted: 200, meanMs: LIMITS.syncOffsetMs });
    const back = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, sync: { syncOffsetMs: 0 } });
    const revision = client.revision + 1;
    await client.request('project.update', { revision, baseRevision: client.revision, project: back });
    client.revision = revision;
    await sleep(3000); // the picture and the sound settle
    recorder = await startRecorder(env, 'sync-offset-b', 30);
    await recorder.exited;
    checkSync('back at 0 ms', await measureSync(recorder.file, 'sync-offset-b'), { fps, seconds: 30 });
    reportGrowth('whole run', first, audioStats(client));
    reportStats(client);
  });
}

// A recording of `SYNC_SECONDS` at the start and one at the end of `--minutes` (3 or more).
async function caseSyncLong(env) {
  const minutes = env.longMinutes;
  if (!(minutes >= 3)) throw new Error('sync-long needs --minutes 3 or more');
  const fps = env.fps ?? 30;
  const doc = buildDocument({ rtmpUrl: env.rtmp, frameRate: fps, sync: {} });
  await withStream(env, 'sync-long', doc, { record: false, sceneId: SYNC_SCENE }, async (client) => {
    const started = now();
    await sleep(1000);
    let recorder = await startRecorder(env, 'sync-long-a', SYNC_SECONDS);
    await recorder.exited;
    const afterFirstMinute = audioStats(client);
    const startFile = recorder.file;
    // The second recording ends with the run.
    await sleep(Math.max(0, started + (minutes * 60 - SYNC_SECONDS - 2) * 1000 - now()));
    recorder = await startRecorder(env, 'sync-long-b', SYNC_SECONDS);
    await recorder.exited;
    const end = audioStats(client);
    const first = await measureSync(startFile, 'sync-long-a');
    const last = await measureSync(recorder.file, 'sync-long-b');
    checkSync('start', first, { fps, seconds: SYNC_SECONDS });
    checkSync('end', last, { fps, seconds: SYNC_SECONDS });
    if (first.offsets.length && last.offsets.length) {
      const diff = summary(last.offsets).mean - summary(first.offsets).mean;
      check(`means at the start and at the end of ${minutes} min`, `${f1(diff)} ms`, `under ${LIMITS.syncLongMs} ms`, Math.abs(diff) < LIMITS.syncLongMs);
    }
    reportGrowth('after the first minute', afterFirstMinute, end);
    if (afterFirstMinute && end) {
      check('filledMs after the first minute', `+${end.filledMs - afterFirstMinute.filledMs}`, 'no growth', end.filledMs <= afterFirstMinute.filledMs);
      check('droppedMs after the first minute', `+${end.droppedMs - afterFirstMinute.droppedMs}`, 'no growth', end.droppedMs <= afterFirstMinute.droppedMs);
    }
    reportStats(client);
  });
}

// `group`: the cases run without names are those of group 'J'. The 'K' cases need the picture
// alignment (K3) to pass; add them to the default set when it is merged. `sync`: needs `--av-sync-test`.
const CASES = {
  file: { run: caseFile, group: 'J' },
  'file-missing': { run: caseFileMissing, group: 'J' },
  overlay: { run: caseOverlay, group: 'J' },
  'overlay-policy': { run: caseOverlayPolicy, group: 'J' },
  sync: { run: caseSync, group: 'K', sync: true },
  'sync-effects': { run: caseSyncEffects, group: 'K', sync: true },
  'sync-offset': { run: caseSyncOffset, group: 'K', sync: true },
  'sync-long': { run: caseSyncLong, group: 'K', sync: true },
};

// ---------------------------------------------------------------------------------------------
// Start, prerequisites, Bridge

function parseArgs(argv) {
  const args = { rtmp: null, minutes: null, fps: null, cases: [], allowRunning: false, keep: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--rtmp') args.rtmp = argv[++i];
    else if (a === '--minutes') args.minutes = Number(argv[++i]);
    else if (a === '--fps') args.fps = Number(argv[++i]);
    else if (a === '--overlay-k') LIMITS.overlayStartMs = OVERLAY_START_K_MS;
    else if (a === '--allow-running') args.allowRunning = true;
    else if (a === '--keep') args.keep = true;
    else if (a.startsWith('--')) throw new Error(`unknown option ${a}`);
    else args.cases.push(a);
  }
  if (!args.rtmp || !/^rtmps?:\/\/\S+$/.test(args.rtmp)) throw new Error('--rtmp rtmp://HOST:1935/live is required');
  args.rtmp = args.rtmp.replace(/\/+$/, '');
  if (args.minutes !== null && !(args.minutes > 0)) throw new Error('--minutes needs a positive number');
  if (args.fps !== null && !(args.fps > 0)) throw new Error('--fps needs a positive number');
  if (args.cases.length === 0) args.cases = Object.keys(CASES).filter((name) => CASES[name].group === 'J');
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
    spawn(BRIDGE_EXE, ['--port', String(PORT), '--log-dir', LOG_DIR, '--asset-dir', ASSET_DIR, '--no-monitor', ...(sync ? ['--av-sync-test'] : [])], {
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
  const env = { rtmp: args.rtmp, minutes: args.minutes ?? 1, longMinutes: args.minutes ?? 3, fps: args.fps, revision: 0 };
  console.log(`av-check: cases ${args.cases.join(', ')}; stream ${env.rtmp}/${STREAM_KEY}; node ${process.version}`);
  const bridge = await startBridge(args.cases.some((name) => CASES[name].sync));

  // Capabilities: the features this check needs must be advertised, or nothing else means anything.
  currentCase = 'capabilities';
  const probe = await Client.connect('probe');
  const caps = probe.hello.capabilities;
  info('bridge', `${probe.hello.bridgeVersion} ${probe.hello.os}/${probe.hello.arch}, contract ${JSON.stringify(probe.hello.contract)}`);
  info('features', JSON.stringify(caps.features));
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
