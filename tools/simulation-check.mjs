// Runs a real Bridge on a simulated studio (docs/simulation.md) with a director plugin, and reports
// what the director did: `just simulation-check <pack> --plugin <plugin folder>`.
//
// It starts its own Bridge with its own data folders on its own port, copies the plugin into a
// temporary directors folder, loads a project made from the pack, turns the automatic on and
// records for --seconds: decisions, announcements, levels, camera pictures and CPU time. Then it
// measures how far the pictures and the sound are apart and whether Program followed the speaker.
// It stops only the processes it started. Linux and Windows. On Windows run it with the Windows
// Node, and give --bridge the .exe (docs/simulation.md).

import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(fileURLToPath(import.meta.url), '../..');
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const now = () => performance.now();

export const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;

// ---------------------------------------------------------------------------------------------
// The project: one scene for each camera of the pack, and a break card the director may not use.

export function buildProject(pack, plugin, { width = 1920, height = 1080, frameRate = 30, set = {} } = {}) {
  const personId = new Map(pack.people.map((person, i) => [person.id, uuid(100 + i)]));
  const sourceId = (file) => {
    const camera = pack.cameras.findIndex((c) => c.file === file);
    return camera >= 0 ? uuid(200 + camera) : uuid(300 + pack.microphones.findIndex((m) => m.file === file));
  };
  const channelId = (i) => uuid(400 + i);
  const element = (id, name, extra) => ({
    id,
    name,
    parentGroupId: null,
    transform: { x: 0, y: 0, width, height, scaleX: 1, scaleY: 1, rotation: 0, anchorX: 0.5, anchorY: 0.5, flipX: false, flipY: false, keepAspectRatio: false },
    crop: { left: 0, right: 0, top: 0, bottom: 0 },
    appearance: { opacity: 1 },
    effects: [],
    visibility: true,
    locked: false,
    ...extra,
  });
  const scene = (id, name, elements, director) => ({
    id,
    name,
    settings: { defaultTransitionId: null, ...(director ? { director: { enabled: true } } : {}) },
    background: { kind: 'none' },
    elements,
    groups: [],
    animations: { onEnter: null, onExit: null },
  });
  const name = (file) => basename(file).replace(/\.[^.]+$/, '');
  const mics = (sceneIndex) => pack.microphones.map((m, i) => element(uuid(1000 + sceneIndex * 20 + i), name(m.file), { type: 'audioVisual', channelId: channelId(i), settings: {} }));
  const scenes = pack.cameras.map((camera, i) =>
    scene(
      uuid(500 + i),
      name(camera.file),
      [
        element(uuid(600 + i), name(camera.file), { type: 'camera', sourceId: sourceId(camera.file), settings: { fitMode: 'contain', cornerRadius: 0, maskSourceId: null, mirror: false, preferredAspectRatio: null } }),
        ...mics(i),
      ],
      true,
    ),
  );
  scenes.push(scene(uuid(599), 'break', mics(pack.cameras.length), false));
  const seat = (i, count) => ({ x: 1 + (4 * i) / Math.max(1, count - 1), z: i % 2 ? 3 : 2 });
  return {
    formatVersion: 6,
    project: {
      id: uuid(1),
      name: 'Simulation',
      type: 'broadcast',
      settings: {
        video: {},
        outputProfile: { id: 'output-profile-1', name: 'Simulation', width, height, frameRate, originPresetId: 'youtube-1080p' },
        capture: { frameRate },
        preview: { frameRate: null },
        audio: { sampleRate: 48000, channels: 2 },
        output: {},
        preferences: {},
        director: { plugin, values: { [plugin]: set } },
      },
      scenes,
      sources: [
        ...pack.cameras.map((c) => ({ id: sourceId(c.file), name: name(c.file), type: 'camera', deviceId: `sim:${c.file}` })),
        ...pack.microphones.map((m) => ({ id: sourceId(m.file), name: name(m.file), type: 'audio', deviceId: `sim:${m.file}` })),
      ],
      assets: [],
      audioMixer: {
        master: { volume: 1, muted: false, effects: [] },
        channels: pack.microphones.map((m, i) => ({ id: channelId(i), name: name(m.file), sourceIds: [sourceId(m.file)], trimDb: 0, faderDb: 0, pan: 0, muted: false, solo: false, monitoring: 'off', syncOffsetMs: 0, global: false, filters: [], effects: [] })),
        presets: [],
        overlay: { faderDb: 0, muted: false, solo: false, monitoring: 'off', effects: [], sceneChangePolicy: 'continue', sounds: [] },
      },
      transitions: [],
      studio: {
        room: { width: 6, depth: 4 },
        cameras: pack.cameras.map((c, i) => ({
          id: uuid(700 + i),
          name: name(c.file),
          sourceId: sourceId(c.file),
          position: { x: 0.5 + i * 0.8, z: 0.3 },
          height: 1.4,
          rotationDeg: 90,
          fovDeg: c.shot === 'wide' ? 70 : 30,
          shot: c.shot,
          priority: 3,
          target: { mode: 'manual', personIds: c.people.map((p) => personId.get(p)) },
        })),
        people: pack.people.map((p, i) => ({ id: personId.get(p.id), name: p.label ?? `Person ${p.id}`, position: seat(i, pack.people.length), rotationDeg: 270 })),
        microphones: pack.microphones.map((m, i) => ({ id: uuid(800 + i), name: name(m.file), channelId: channelId(i), personId: personId.get(m.person) ?? null, position: seat(i, pack.microphones.length) })),
      },
      metadata: { createdAt: '2026-01-01T00:00:00.000Z', updatedAt: '2026-01-01T00:00:00.000Z' },
    },
  };
}

// ---------------------------------------------------------------------------------------------
// Sound of the files

// The samples of a 16 bit WAV file, the first channel only.
export function wavSamples(bytes) {
  let channels = 1;
  for (let at = 12; at + 8 <= bytes.length; ) {
    const id = bytes.toString('ascii', at, at + 4);
    const size = bytes.readUInt32LE(at + 4);
    if (id === 'fmt ') channels = bytes.readUInt16LE(at + 10);
    if (id === 'data') {
      const frames = Math.floor(Math.min(size, bytes.length - at - 8) / (2 * channels));
      const out = new Int16Array(frames);
      for (let i = 0; i < frames; i += 1) out[i] = bytes.readInt16LE(at + 8 + i * 2 * channels);
      return out;
    }
    at += 8 + size + (size % 2);
  }
  throw new Error('a WAV file without samples');
}

// The sum of squares up to each millisecond, so the level of any window is two look-ups.
export function energy(samples, rate = 48000) {
  const step = rate / 1000;
  const sums = new Float64Array(Math.floor(samples.length / step) + 1);
  for (let ms = 1; ms < sums.length; ms += 1) {
    let sum = 0;
    for (let i = (ms - 1) * step; i < ms * step; i += 1) sum += (samples[i] / 32768) ** 2;
    sums[ms] = sums[ms - 1] + sum;
  }
  return sums;
}

// Level in dB of the `window` milliseconds that end at `endMs` of the loop.
export function levelAt(sums, endMs, window) {
  const length = sums.length - 1;
  const end = ((Math.round(endMs) % length) + length) % length;
  const start = end - window;
  const sum = start >= 0 ? sums[end] - sums[start] : sums[end] + sums[length] - sums[length + start];
  return Math.max(-70, 10 * Math.log10(sum / (window * 48) + 1e-12));
}

export function correlation(a, b) {
  const n = a.length;
  const meanA = a.reduce((s, v) => s + v, 0) / n;
  const meanB = b.reduce((s, v) => s + v, 0) / n;
  let ab = 0;
  let aa = 0;
  let bb = 0;
  for (let i = 0; i < n; i += 1) {
    ab += (a[i] - meanA) * (b[i] - meanB);
    aa += (a[i] - meanA) ** 2;
    bb += (b[i] - meanB) ** 2;
  }
  return ab / Math.sqrt(aa * bb || 1);
}

// The start of the loop (in script time) that fits the recorded levels best: `around` +/- 1 s.
export function soundStart(levels, envelopes, around, window = 66) {
  let best = { start: around, score: -Infinity };
  for (let shift = -1000; shift <= 1000; shift += 5) {
    const start = around + shift;
    let score = 0;
    for (const [channel, series] of levels.entries()) {
      score += correlation(series.map((r) => r.db), series.map((r) => levelAt(envelopes[channel], r.at - start, window)));
    }
    score /= levels.length;
    if (score > best.score) best = { start, score };
  }
  return best;
}

// Who speaks in the 40 ms that end at `ms`: the loudest microphone, when it is above `threshold`
// and `lead` dB over every other. `null` otherwise.
export function speakerAt(envelopes, ms, threshold = -40, lead = 6) {
  const levels = envelopes.map((sums) => levelAt(sums, ms, 40));
  const loudest = levels.indexOf(Math.max(...levels));
  const next = Math.max(...levels.filter((_, i) => i !== loudest), -70);
  return levels[loudest] >= threshold && levels[loudest] - next >= lead ? loudest : null;
}

// ---------------------------------------------------------------------------------------------
// Pictures

export function shrink(rgba, width, height, toWidth = 80, toHeight = 60) {
  const out = new Uint8Array(toWidth * toHeight);
  for (let y = 0; y < toHeight; y += 1) {
    for (let x = 0; x < toWidth; x += 1) {
      let sum = 0;
      let count = 0;
      for (let v = Math.floor((y * height) / toHeight); v < Math.floor(((y + 1) * height) / toHeight); v += 1) {
        for (let u = Math.floor((x * width) / toWidth); u < Math.floor(((x + 1) * width) / toWidth); u += 1) {
          const i = (v * width + u) * 4;
          sum += 0.299 * rgba[i] + 0.587 * rgba[i + 1] + 0.114 * rgba[i + 2];
          count += 1;
        }
      }
      out[y * toWidth + x] = sum / count;
    }
  }
  return out;
}

// The picture of `frames` that looks most like `picture`, and how sure that is: the difference of
// the best one against the best one more than a second away. Brightness is taken out first.
export function findFrame(picture, frames, count, fps = 25) {
  const size = picture.length;
  const mean = (data, from) => {
    let sum = 0;
    for (let i = 0; i < size; i += 1) sum += data[from + i];
    return sum / size;
  };
  const own = mean(picture, 0);
  const scores = new Float64Array(count);
  let best = 0;
  for (let frame = 0; frame < count; frame += 1) {
    const offset = mean(frames, frame * size) - own;
    let sum = 0;
    for (let i = 0; i < size; i += 1) sum += (frames[frame * size + i] - picture[i] - offset) ** 2;
    scores[frame] = sum;
    if (sum < scores[best]) best = frame;
  }
  let other = Infinity;
  for (let frame = 0; frame < count; frame += 1) {
    if (Math.abs(frame - best) > fps && scores[frame] < other) other = scores[frame];
  }
  return { frame: best, ratio: scores[best] / (other || 1) };
}

export const median = (values) => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted.length ? sorted[Math.floor(sorted.length / 2)] : NaN;
};

// ---------------------------------------------------------------------------------------------
// Processes

function processes() {
  const found = new Map();
  for (const entry of readdirSync('/proc')) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      const stat = readFileSync(`/proc/${entry}/stat`, 'utf8');
      const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      found.set(Number(entry), { parent: Number(fields[1]), ticks: Number(fields[11]) + Number(fields[12]), name: stat.slice(stat.indexOf('(') + 1, stat.lastIndexOf(')')) });
    } catch {
      // It ended meanwhile.
    }
  }
  return found;
}

// Bridge and its children on Windows, a list a second. One PowerShell for the whole run, so a
// sample never holds up the script. `ticks` are hundredths of a second, as in /proc.
const windowsList = (pid) => `while ($true) {
  Get-CimInstance Win32_Process -Filter 'ProcessId = ${pid} OR ParentProcessId = ${pid}' | ForEach-Object {
    [Console]::Out.WriteLine('{0} {1} {2} {3}', $_.ProcessId, $_.ParentProcessId, [math]::Floor(($_.KernelModeTime + $_.UserModeTime) / 100000), $_.Name)
  }
  [Console]::Out.WriteLine('.')
  [Console]::Out.Flush()
  Start-Sleep -Seconds 1
}`;

export function parseProcessList(lines) {
  const found = new Map();
  for (const line of lines) {
    const [, pid, parent, ticks, name] = /^(\d+) (\d+) (\d+) (.+?)\s*$/.exec(line) ?? [];
    if (pid) found.set(Number(pid), { parent: Number(parent), ticks: Number(ticks), name });
  }
  return found;
}

// Gives `onSample` the processes about once a second. `fresh()` waits for the next sample.
function watchProcesses(pid, onSample) {
  let waiting = [];
  const sample = (all) => {
    onSample(all);
    for (const done of waiting.splice(0)) done();
  };
  const fresh = () => Promise.race([new Promise((done) => waiting.push(done)), sleep(10_000)]);
  if (process.platform !== 'win32') {
    const timer = setInterval(() => sample(processes()), 1000);
    return { fresh, stop: () => clearInterval(timer) };
  }
  const shell = spawn('powershell.exe', ['-NoProfile', '-Command', windowsList(pid)], { stdio: ['ignore', 'pipe', 'inherit'] });
  let lines = [];
  createInterface({ input: shell.stdout }).on('line', (line) => {
    if (line.trim() !== '.') return lines.push(line);
    sample(parseProcessList(lines));
    lines = [];
  });
  return { fresh, stop: () => shell.kill() };
}

// ---------------------------------------------------------------------------------------------
// The run

// Not `cpSync`: on Windows it garbles a path with letters outside ASCII.
export function copyFolder(from, to) {
  mkdirSync(to, { recursive: true });
  for (const entry of readdirSync(from, { withFileTypes: true })) {
    if (entry.isDirectory()) copyFolder(join(from, entry.name), join(to, entry.name));
    else copyFileSync(join(from, entry.name), join(to, entry.name));
  }
}

// Counts the pictures of the Program preview and keeps the newest one, until `signal` aborts.
async function watchProgram(port, program, signal) {
  try {
    const response = await fetch(`http://127.0.0.1:${port}/program.mjpeg`, { signal });
    let buffer = Buffer.alloc(0);
    for await (const chunk of response.body) {
      buffer = Buffer.concat([buffer, chunk]);
      for (;;) {
        const start = buffer.indexOf(Buffer.from([0xff, 0xd8, 0xff]));
        const end = start < 0 ? -1 : buffer.indexOf(Buffer.from([0xff, 0xd9]), start);
        if (end < 0) break;
        program.last = Buffer.from(buffer.subarray(start, end + 2));
        program.frames += 1;
        buffer = buffer.subarray(end + 2);
      }
    }
  } catch (error) {
    if (!signal.aborted) console.log(`the Program preview failed: ${error.message}`);
  }
}

class Client {
  constructor(port, onEvent) {
    this.port = port;
    this.onEvent = onEvent;
    this.pending = new Map();
    this.counter = 0;
  }

  open() {
    return new Promise((done, failed) => {
      const ws = new WebSocket(`ws://127.0.0.1:${this.port}/ws`);
      this.ws = ws;
      ws.onerror = () => failed(new Error('cannot connect'));
      ws.onmessage = ({ data }) => {
        const { type, id, payload } = JSON.parse(data);
        const waiting = id && this.pending.get(id);
        if (waiting && (type === 'ack' || type === 'error')) {
          this.pending.delete(id);
          if (type === 'ack') waiting.done(payload);
          else waiting.failed(new Error(`${waiting.command} refused: ${JSON.stringify(payload)}`));
          return;
        }
        this.onEvent(type, payload);
        if (type === 'bridge.hello') done(payload);
      };
    });
  }

  request(command, payload = {}) {
    const id = `check-${++this.counter}`;
    return new Promise((done, failed) => {
      const timer = setTimeout(() => failed(new Error(`${command}: no answer`)), 15000);
      this.pending.set(id, { command, done: (v) => (clearTimeout(timer), done(v)), failed: (e) => (clearTimeout(timer), failed(e)) });
      this.ws.send(JSON.stringify({ type: command, id, payload }));
    });
  }
}

export function parseArgs(argv) {
  const options = { seconds: 180, port: 9573, out: null, plugin: null, pack: null, bridge: join(ROOT, `target/release/moonbase-bridge${process.platform === 'win32' ? '.exe' : ''}`), ffmpeg: null, width: 1920, height: 1080, set: {} };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = /^--(seconds|port|out|plugin|bridge|ffmpeg|width|height)$/.exec(argv[i])?.[1];
    if (flag) {
      const value = argv[(i += 1)];
      if (value === undefined) throw new Error(`--${flag} needs a value`);
      options[flag] = ['seconds', 'port', 'width', 'height'].includes(flag) ? Number(value) : value;
    } else if (argv[i] === '--set') {
      const [, key, value] = /^([\w.]+)=(.+)$/.exec(argv[(i += 1)] ?? '') ?? [];
      if (!key) throw new Error('--set needs field=value');
      options.set[key] = JSON.parse(value);
    } else if (!options.pack && !argv[i].startsWith('--')) options.pack = argv[i];
    else throw new Error(`unknown argument ${argv[i]}`);
  }
  if (!options.pack || !options.plugin) throw new Error('usage: simulation-check.mjs <pack> --plugin <plugin folder> [--seconds n] [--out dir] [--port n] [--bridge path] [--ffmpeg path] [--width n --height n] [--set field=value]');
  return options;
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const packDir = resolve(options.pack);
  const pack = JSON.parse(readFileSync(join(packDir, 'symulacja.json'), 'utf8'));
  const manifest = JSON.parse(readFileSync(join(options.plugin, 'manifest.json'), 'utf8'));
  if (!existsSync(options.bridge)) throw new Error(`no Bridge at ${options.bridge}`);
  // The ffmpeg beside Bridge, as Bridge looks for it, then PATH.
  const beside = join(dirname(resolve(options.bridge)), process.platform === 'win32' ? 'ffmpeg.exe' : 'ffmpeg');
  const ffmpeg = options.ffmpeg ?? (existsSync(beside) ? beside : 'ffmpeg');
  const plugin = manifest.run?.[`windows-${process.arch === 'x64' ? 'x86_64' : 'aarch64'}`]?.program;
  const work = mkdtempSync(join(tmpdir(), 'moonbase-simulation-'));
  const out = resolve(options.out ?? join(work, 'out'));
  mkdirSync(out, { recursive: true });
  copyFolder(options.plugin, join(work, 'directors', basename(resolve(options.plugin))), { recursive: true });
  const envelopes = pack.microphones.map((m) => energy(wavSamples(readFileSync(join(packDir, m.file)))));
  const durationMs = pack.durationSeconds * 1000;

  const log = join(out, 'bridge.log');
  const logFd = openSync(log, 'w');
  const bridge = spawn(
    options.bridge,
    ['--simulate-studio', packDir, '--simulate-output', '--port', String(options.port), '--directors-dir', join(work, 'directors'), '--log-dir', join(work, 'logs'), '--asset-dir', join(work, 'assets'), '--modules-dir', join(work, 'modules'), '--recording-dir', join(work, 'recordings'), '--hotkeys-file', join(work, 'hotkeys.json'), '--no-monitor', '--no-tray', '--no-update-check', '--no-hotkeys'],
    { stdio: ['ignore', logFd, logFd], env: { ...process.env, XDG_DATA_HOME: join(work, 'data'), XDG_STATE_HOME: join(work, 'state'), XDG_CONFIG_HOME: join(work, 'config') } },
  );

  const events = { decisions: [], nexts: [], levels: [], states: [], signals: [], errors: [] };
  let devices = [];
  let plugins = null;
  let session = null;
  let director = null;
  const signalState = new Map();
  const begin = now();
  let autoAt = null;
  const onEvent = (type, payload) => {
    const at = now();
    if (type === 'devices.changed') devices = payload.devices;
    else if (type === 'director.plugins.state') plugins = payload;
    else if (type === 'session.state') session = payload;
    else if (type === 'source.error') events.errors.push({ at, payload });
    else if (type === 'audio.levels') events.levels.push({ at, channels: payload.channels });
    else if (type === 'director.state') {
      director = payload;
      const decision = payload.decision;
      const last = events.decisions.at(-1);
      if (decision && (!last || last.at_ !== decision.at || last.sceneId !== decision.sceneId || last.reason.code !== decision.reason.code)) {
        events.decisions.push({ at, at_: decision.at, sceneId: decision.sceneId, reason: decision.reason });
      }
      const next = payload.next?.id ?? null;
      if (next !== (events.nexts.at(-1)?.id ?? null)) events.nexts.push({ at, id: next, sceneId: payload.next?.sceneId, reason: payload.next?.reason });
      for (const signal of payload.signals ?? []) {
        if (!['face_visible', 'occluded'].includes(signal.kind)) continue;
        const key = `${signal.kind} ${signal.subject.id}`;
        const on = signal.value >= 0.5;
        if (signalState.get(key) !== on) {
          signalState.set(key, on);
          events.signals.push({ at, kind: signal.kind, subject: signal.subject.id, on });
        }
      }
      if (payload.failed) events.states.push({ at, failed: true });
    }
  };

  const cpu = new Map();
  const sampleCpu = (all) => {
    for (const [pid, p] of all) {
      if (pid !== bridge.pid && p.parent !== bridge.pid) continue;
      // Windows gives a console program a `conhost.exe` child; it is none of the three.
      if (process.platform === 'win32' && pid !== bridge.pid && !p.name.startsWith('ffmpeg') && p.name !== basename(plugin ?? '')) continue;
      const kind = pid === bridge.pid ? 'bridge' : p.name.startsWith('ffmpeg') ? 'ffmpeg (decoders)' : 'plugin';
      const seen = cpu.get(pid) ?? { kind, first: autoAt === null ? p.ticks : 0, last: 0 };
      if (autoAt === null) seen.first = p.ticks;
      seen.last = p.ticks;
      cpu.set(pid, seen);
    }
  };

  const watched = watchProcesses(bridge.pid, sampleCpu);
  try {
    let client;
    for (let attempt = 0; ; attempt += 1) {
      try {
        client = new Client(options.port, onEvent);
        const hello = await client.open();
        events.hello = hello;
        break;
      } catch (error) {
        if (attempt > 100 || bridge.exitCode !== null) throw new Error(`Bridge does not answer, see ${log}: ${error.message}`);
        await sleep(200);
      }
    }
    await client.request('hello', { contract: { major: 1, minor: 27 }, client: { name: 'simulation-check', version: '1' } });
    const features = events.hello.capabilities.features;
    console.log(`features: ${features.join(' ')}`);
    console.log(`renderer: ${JSON.stringify(events.hello.capabilities.renderer && { adapter: events.hello.capabilities.renderer.adapter, software: events.hello.capabilities.renderer.software })}`);
    for (const wanted of ['director', 'director_plugins', 'audio_mix', 'simulated_studio']) {
      if (!features.includes(wanted)) throw new Error(`Bridge does not announce ${wanted}`);
    }
    const doc = buildProject(pack, manifest.id, options);
    writeFileSync(join(out, 'project.json'), JSON.stringify(doc, null, 2));
    await client.request('session.load', { revision: Date.now(), project: doc });
    for (let i = 0; i < 100 && director?.plugin !== manifest.id; i += 1) await sleep(100);
    const listed = plugins?.plugins.find((p) => p.id === manifest.id);
    console.log(`devices with sim: ids: ${devices.filter((d) => d.id.startsWith('sim:')).length}`);
    console.log(`plugin: ${listed?.state} ${listed?.error ? JSON.stringify(listed.error) : ''}; director.state.plugin = ${director?.plugin}`);
    if (director?.plugin !== manifest.id) throw new Error(`the plugin did not start, see ${log}`);
    events.levels.length = 0;
    // What the processes used until now does not count.
    await watched.fresh();
    events.levels.length = 0;
    // The renderer sleeps while nobody watches: watch Program as the preview of Studio does.
    const program = { frames: 0, last: null };
    const watching = new AbortController();
    watchProgram(options.port, program, watching.signal);
    await client.request('director.setMode', { mode: 'auto' });
    autoAt = now();
    console.log(`mode auto at ${((autoAt - begin) / 1000).toFixed(1)} s, recording ${options.seconds} s`);

    const sceneOf = new Map(doc.project.scenes.map((s) => [s.id, s.name]));
    const cameraIds = doc.project.studio.cameras.map((c) => c.id);
    const pictures = [];
    const lastSeq = new Map();
    const saved = [];
    const answers = new Map();
    let turn = 0;
    const end = autoAt + options.seconds * 1000;
    while (now() < end) {
      const index = turn % cameraIds.length;
      const id = cameraIds[index];
      const asked = now();
      const response = await fetch(`http://127.0.0.1:${options.port}/director/cameras/${id}.rgba?width=320`);
      const body = Buffer.from(await response.arrayBuffer());
      const answered = now();
      answers.set(response.status, (answers.get(response.status) ?? 0) + 1);
      if (response.status === 200) {
        const width = Number(response.headers.get('x-moonbase-width'));
        const height = Number(response.headers.get('x-moonbase-height'));
        const seq = Number(response.headers.get('x-moonbase-seq'));
        const age = Number(response.headers.get('x-moonbase-age-ms'));
        pictures.push({ camera: index, captured: (asked + answered) / 2 - age, age, changed: lastSeq.has(id) && lastSeq.get(id) !== seq, small: shrink(body, width, height) });
        lastSeq.set(id, seq);
      }
      // Two pictures of the first close-up and the last wide camera, 20 s apart.
      if (saved.length < 2 && now() - autoAt > 5000 + saved.length * 20000) {
        const files = [];
        // Bridge watches at most 6 cameras, so not the seventh.
        for (const camera of [0, Math.min(5, cameraIds.length - 1)]) {
          const jpg = await fetch(`http://127.0.0.1:${options.port}/director/cameras/${cameraIds[camera]}.jpg?width=640`);
          if (jpg.status === 200) {
            const file = join(out, `frame-${saved.length + 1}-${basename(pack.cameras[camera].file, '.mp4')}.jpg`);
            writeFileSync(file, Buffer.from(await jpg.arrayBuffer()));
            files.push(file);
          }
        }
        if (program.last) {
          const file = join(out, `program-${saved.length + 1}.jpg`);
          writeFileSync(file, program.last);
          files.push(file);
        }
        saved.push(files);
      }
      turn += 1;
      await sleep(130);
    }
    await watched.fresh();
    watched.stop();
    const seconds = (now() - autoAt) / 1000;
    watching.abort();
    const final = director;

    // ------------------------------------------------------------------------ the report
    console.log(`\nsaved pictures: ${saved.flat().join(' ')}`);
    console.log(`camera endpoint: ${[...answers].map(([status, n]) => `${status} x${n}`).join(', ')}; ${pictures.filter((p) => p.changed).length} of ${pictures.length} answers had a new picture; age median ${median(pictures.map((p) => p.age))} ms, max ${Math.max(...pictures.map((p) => p.age))} ms`);

    // Where the loop started, from the pictures.
    const starts = pack.cameras.map(() => []);
    for (const [camera, entry] of pack.cameras.entries()) {
      const decoded = spawnSync(ffmpeg, ['-hide_banner', '-loglevel', 'error', '-i', join(packDir, entry.file), '-vf', 'scale=80:60:flags=area,format=gray', '-f', 'rawvideo', 'pipe:1'], { maxBuffer: 1 << 30 });
      const count = decoded.stdout.length / 4800;
      const mine = pictures.filter((p) => p.camera === camera);
      for (let i = 0; i < mine.length; i += Math.max(1, Math.floor(mine.length / 60))) {
        const found = findFrame(mine[i].small, decoded.stdout, count, pack.fps);
        if (found.ratio < 0.6) starts[camera].push((((mine[i].captured - (found.frame * 1000) / pack.fps) % durationMs) + durationMs) % durationMs);
      }
    }
    // All on the same side of the wrap, to take medians.
    const reference = starts.flat()[0] ?? 0;
    const near = (v) => reference + ((((v - reference + durationMs / 2) % durationMs) + durationMs) % durationMs) - durationMs / 2;
    const all = starts.flat().map(near);
    const pictureStart = median(all);
    console.log('\nalignment (start of the loop as each device shows it, against the median of all pictures):');
    for (const [camera, entry] of pack.cameras.entries()) {
      const values = starts[camera].map(near);
      if (!values.length) {
        console.log(`  ${entry.file}: not measured (no picture of it was served, or none could be placed)`);
        continue;
      }
      console.log(`  ${entry.file}: ${(median(values) - pictureStart).toFixed(0)} ms (${values.length} sure matches, spread ${(Math.max(...values) - Math.min(...values)).toFixed(0)} ms)`);
    }
    const channels = pack.microphones.map((_, i) => events.levels.map((r) => ({ at: r.at, db: Math.max(-70, r.channels.find((c) => c.channelId === uuid(400 + i))?.rmsDb ?? -70) })));
    const sound = soundStart(channels, envelopes, pictureStart);
    console.log(`  sound (audio.levels against the WAV files, correlation ${sound.score.toFixed(2)}): ${(sound.start - pictureStart).toFixed(0)} ms (positive: the sound is later than the pictures)`);
    console.log(`audio.levels: ${events.levels.length} readings, ${(events.levels.length / seconds).toFixed(1)} a second`);

    // Times of the report are seconds after `auto`; "pack" is the place in the recording.
    const place = (at) => ((((at - sound.start) % durationMs) + durationMs) % durationMs) / 1000;
    const stamp = (at) => `${((at - autoAt) / 1000).toFixed(1).padStart(6)} s  pack ${place(at).toFixed(1).padStart(6)} s`;
    const cuts = events.decisions.filter((d) => d.at >= autoAt - 100);
    console.log(`\ncuts: ${cuts.length}`);
    for (const cut of cuts) {
      const heard = envelopes.map((sums) => levelAt(sums, cut.at - sound.start, 2000));
      const person = cut.reason.personId ? doc.project.studio.people.find((p) => p.id === cut.reason.personId)?.name : '';
      console.log(`  ${stamp(cut.at)}  ${String(sceneOf.get(cut.sceneId)).padEnd(12)} ${cut.reason.code.padEnd(16)} ${(person ?? '').padEnd(8)} levels of the last 2 s: ${heard.map((db) => db.toFixed(0)).join(' ')} dB`);
    }
    console.log(`announcements (next): ${events.nexts.filter((n) => n.id).length}`);

    // Does Program follow the speaker?
    const people = pack.microphones.map((m) => m.person);
    const shown = (sceneId) => pack.cameras[doc.project.scenes.findIndex((s) => s.id === sceneId)];
    const follow = (delayMs) => {
      const sum = { speech: 0, seen: 0, close: 0, wide: 0, per: people.map(() => ({ speech: 0, seen: 0 })) };
      for (let at = autoAt + 2000; at < autoAt + seconds * 1000; at += 40) {
        const speaker = speakerAt(envelopes, at - delayMs - sound.start);
        const cut = cuts.findLast((c) => c.at <= at);
        const camera = cut && shown(cut.sceneId);
        if (speaker === null || !camera) continue;
        sum.speech += 1;
        sum.per[speaker].speech += 1;
        if (camera.people.includes(people[speaker])) {
          sum.seen += 1;
          sum.per[speaker].seen += 1;
          if (camera.shot === 'close') sum.close += 1;
          else sum.wide += 1;
        }
      }
      return sum;
    };
    const percent = (a, b) => (b ? `${((100 * a) / b).toFixed(0)} %` : '-');
    for (const delay of [0, 2000]) {
      const sum = follow(delay);
      console.log(`\nwhile one microphone clearly dominates (${((sum.speech * 40) / 1000).toFixed(0)} s, speech heard ${delay / 1000} s before): Program shows that person ${percent(sum.seen, sum.speech)} (close-up ${percent(sum.close, sum.speech)}, wide ${percent(sum.wide, sum.speech)})`);
      console.log(`  per microphone: ${sum.per.map((p, i) => `${i + 1}: ${percent(p.seen, p.speech)} of ${((p.speech * 40) / 1000).toFixed(0)} s`).join(', ')}`);
    }
    const onAir = new Map();
    for (const [i, cut] of cuts.entries()) {
      const until = cuts[i + 1]?.at ?? autoAt + seconds * 1000;
      onAir.set(sceneOf.get(cut.sceneId), (onAir.get(sceneOf.get(cut.sceneId)) ?? 0) + (until - Math.max(cut.at, autoAt)) / 1000);
    }
    console.log(`time on Program: ${[...onAir].map(([name, s]) => `${name} ${s.toFixed(0)} s`).join(', ')}`);
    const own = cuts.filter((c) => c.reason.code !== 'operator');
    const shots = own.slice(1).map((c, i) => (c.at - own[i].at) / 1000);
    console.log(`shot length: median ${median(shots).toFixed(1)} s, shortest ${Math.min(...shots).toFixed(1)} s`);

    const cameraName = (id) => doc.project.studio.cameras.find((c) => c.id === id)?.name ?? id;
    const missing = cuts.filter((c) => ['face_missing', 'camera_occluded'].includes(c.reason.code));
    console.log(`\nface_missing and camera_occluded cuts: ${missing.length}`);
    for (const cut of missing) console.log(`  ${stamp(cut.at)}  ${cut.reason.code} about ${cameraName(cut.reason.cameraId)}`);
    for (const kind of ['face_visible', 'occluded']) {
      console.log(`${kind} was reported for ${new Set(events.signals.filter((s) => s.kind === kind).map((s) => s.subject)).size} cameras`);
    }
    console.log('changes of the face_visible and occluded signals (after the first reading):');
    const seenSubjects = new Set();
    for (const s of events.signals) {
      const key = `${s.kind} ${s.subject}`;
      const first = !seenSubjects.has(key);
      seenSubjects.add(key);
      if (first && (s.kind === 'face_visible') === s.on) continue;
      console.log(`  ${stamp(s.at)}  ${s.kind} ${s.on ? 'on' : 'off'} ${cameraName(s.subject)}`);
    }

    console.log(`\nCPU over ${seconds.toFixed(0)} s (100 % is one core of ${(await import('node:os')).cpus().length}):`);
    const ticks = new Map();
    for (const p of cpu.values()) ticks.set(p.kind, (ticks.get(p.kind) ?? 0) + p.last - p.first);
    for (const [kind, total] of ticks) console.log(`  ${kind}: ${((total / 100 / seconds) * 100).toFixed(0)} %`);
    console.log(`Program preview (/program.mjpeg): ${program.frames} pictures, ${(program.frames / seconds).toFixed(1)} a second`);
    console.log(`source errors: ${events.errors.length}${events.errors.length ? ` ${JSON.stringify(events.errors[0].payload)}` : ''}`);
    console.log(`director failed: ${Boolean(final?.failed)}; session ${session?.state}`);
    writeFileSync(join(out, 'events.json'), JSON.stringify({ cuts, nexts: events.nexts, signals: events.signals, levels: events.levels }));
    client.ws.close();
  } finally {
    const exited = new Promise((done) => (bridge.exitCode === null ? bridge.once('exit', done) : done()));
    watched.stop();
    // On Windows this ends Bridge at once; its plugin dies with it (a job object).
    bridge.kill('SIGINT');
    await Promise.race([exited, sleep(8000)]);
    if (bridge.exitCode === null && bridge.signalCode === null) bridge.kill('SIGKILL');
    console.log(`\nBridge log: ${log}`);
    for (const name of ['directors', 'data', 'state', 'config', 'assets', 'modules', 'director-data', 'logs', 'recordings']) rmSync(join(work, name), { recursive: true, force: true, maxRetries: 5 });
    // Nothing of it is left to read when the report went elsewhere.
    if (!out.startsWith(work)) rmSync(work, { recursive: true, force: true, maxRetries: 5 });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  await main().catch((error) => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
