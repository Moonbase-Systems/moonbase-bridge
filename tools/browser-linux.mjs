// Browser sources of a real Bridge on Linux, from the outside:
//   node tools/browser-linux.mjs [--bridge <binary>] [--modules <dir>] [--install] [--seconds N] [--fps N]
//   1. Bridge without the engine: no `browser_source`, the package `browser` is `missing`, and a page
//      is reported `unsupported` once.
//   2. With --install: `director.modules.install` fetches the engine (340 MB) into that Bridge. The page
//      recovers without a restart and the next connection sees `browser_source`. Without it, a Bridge
//      with the packages of --modules (`just fetch-browser-engine`) is started.
//   3. The page on Program: colours, transparency, a counter that moves. The codecs a page has. CPU and
//      memory of a page of 1920x1080 that changes with every frame.
//   4. The sound of a page: its level in the meters, mute, no audio device held, silence off the air.
//   5. The helper is killed: Bridge runs on, reports `browser_crashed`, and the page comes back.
//   6. Bridge ends (SIGTERM), and in a second run is killed (SIGKILL): no process is left.
//   7. The secret part of the page's address is in no log.
// The page and the judging are those of browser-check.mjs. The stream itself is checked by
// `av-check.mjs browser`. Every folder is a temporary one and the port is a free one, so a Bridge that
// runs on this computer is not touched. No window opens.
import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { CELL_ROW, PATCH_ROW, SIZE, BG_HEX, judgePatches, judgeToken, pageHtml, readFrame, descendants, isBrowserProcess, processType } from './browser-check.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const LARGE = { width: 1920, height: 1080 };
const args = process.argv.slice(2);
const option = (flag, fallback) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : fallback);
const BRIDGE = path.resolve(option('--bridge', path.join(root, 'target/debug/moonbase-bridge')));
const MODULES = path.resolve(option('--modules', path.join(root, 'target/browser-engine')));
const SECONDS = Number(option('--seconds', '10'));
const FPS = Number(option('--fps', '60'));

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const now = () => performance.now();
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
let failed = 0;
function check(ok, what) {
  console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
  if (!ok) failed += 1;
  return ok;
}
const report = (items) => items.forEach((i) => check(i.ok, `${i.what}: ${i.measured} (${i.limit})`));
const info = (text) => console.log(`     ${text}`);

async function until(test, ms) {
  for (const end = now() + ms; now() < end; await sleep(20)) if (test()) return true;
  return Boolean(test());
}

// ---------------------------------------------------------------------------------------------
// Processes of our own Bridge only

const read = (file) => {
  try {
    return fs.readFileSync(file, 'utf8');
  } catch {
    return null;
  }
};

// { pid, parent, state, ticks, command } of every process that runs.
function processes() {
  return fs.readdirSync('/proc').flatMap((pid) => {
    const stat = /^\d+$/.test(pid) && read(`/proc/${pid}/stat`);
    if (!stat) return [];
    const [state, parent, ...rest] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
    if (state === 'Z' || state === 'X') return [];
    // Chromium writes the command lines of its children anew, with spaces between the arguments.
    const command = (read(`/proc/${pid}/cmdline`) ?? '').replaceAll('\0', ' ').trim();
    return [{ pid: Number(pid), parent: Number(parent), name: '', ticks: Number(rest[9]) + Number(rest[10]), command }];
  });
}

const kind = (row) => processType(row).replace(/^browser$/, 'helper');

// The engine's processes below `bridge`, at any depth.
const engineProcesses = (bridge) => descendants(processes(), bridge).filter(isBrowserProcess);

// The memory only this process has, plus its part of what it shares. A sandboxed process hides that,
// so there it is what it holds in RAM without the files, which is a little more.
function memory(pid) {
  const pss = /^Pss:\s+(\d+)/m.exec(read(`/proc/${pid}/smaps_rollup`) ?? '')?.[1];
  if (pss) return Number(pss) / 1024;
  const status = read(`/proc/${pid}/status`) ?? '';
  return ['RssAnon', 'RssShmem'].reduce((sum, f) => sum + Number(new RegExp(`^${f}:\\s+(\\d+)`, 'm').exec(status)?.[1] ?? 0), 0) / 1024;
}

// ---------------------------------------------------------------------------------------------
// The page server: 127.0.0.1 and a free port. `/<token>/page.html` and its beacon, nothing else.

async function pageServer(token) {
  const state = { docs: 0, beacons: [], port: 0 };
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    const [, first, second] = url.pathname.split('/');
    if (first !== token) return void response.writeHead(404).end();
    if (second === 'page.html' || second === 'large.html') {
      state.docs += 1;
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      const html = pageHtml({ doc: state.docs % 64 });
      // The large page also paints every one of its pixels anew with every frame.
      const paint = `<style>html,body{width:1920px;height:1080px}</style><script>
        const c = document.createElement('canvas'); c.width = 1920; c.height = 1080;
        c.style = 'position:absolute;left:0;top:0;z-index:-1'; document.body.append(c);
        const g = c.getContext('2d'); let n = 0;
        const draw = () => { g.fillStyle = 'hsl(' + (n++ % 360) + ' 60% 40%)'; g.fillRect(0, 0, 1920, 1080); requestAnimationFrame(draw); };
        draw();</script>`;
      return void response.end(second === 'large.html' ? html.replace('</body>', `${paint}</body>`) : html);
    }
    if (second === 'sound.html') {
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      // Half of full level on the left and on the right.
      return void response.end(`<script>
        const x = new AudioContext(), o = x.createOscillator(), g = x.createGain();
        g.gain.value = 0.5; o.connect(g); g.connect(x.destination); o.start();</script>`);
    }
    if (second === 'facts.html') {
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      return void response.end(`<script>
        const can = (type) => document.createElement('video').canPlayType(type) !== '';
        const facts = { h264: can('video/mp4; codecs="avc1.42E01E"'), aac: can('audio/mp4; codecs="mp4a.40.2"'), vp8: can('video/webm; codecs="vp8"'),
          vp9: can('video/webm; codecs="vp9"'), av1: can('video/mp4; codecs="av01.0.04M.08"'), opus: can('audio/webm; codecs="opus"'), vorbis: can('audio/ogg; codecs="vorbis"'),
          webgl: document.createElement('canvas').getContext('webgl') !== null };
        new Image().src = 'f?d=' + encodeURIComponent(JSON.stringify(facts));</script>`);
    }
    if (second === 'f') state.facts = JSON.parse(url.searchParams.get('d'));
    if (second === 'b') state.beacons.push({ at: now(), id: url.searchParams.get('id'), count: Number(url.searchParams.get('n')) });
    return void response.writeHead(second === 'b' || second === 'f' ? 204 : 404).end();
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  state.port = server.address().port;
  state.close = () => (server.closeAllConnections(), server.close());
  return state;
}

const freePort = () =>
  new Promise((resolve) => {
    const server = net.createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });

// ---------------------------------------------------------------------------------------------
// Bridge and a client of it

const started = [];
// Not below `target`: the path of a socket has at most 107 characters.
const RUNTIME = fs.mkdtempSync(path.join(os.tmpdir(), 'mb-run-'));
async function startBridge(dir, modules) {
  const port = await freePort();
  const env = {
    PATH: process.env.PATH,
    HOME: path.join(dir, 'home'),
    XDG_DATA_HOME: path.join(dir, 'data'),
    XDG_STATE_HOME: path.join(dir, 'state'),
    XDG_CONFIG_HOME: path.join(dir, 'config'),
    XDG_CACHE_HOME: path.join(dir, 'cache'),
    XDG_RUNTIME_DIR: RUNTIME,
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${dir}/no-bus`,
  };
  for (const folder of Object.values(env).slice(1, 7)) fs.mkdirSync(folder, { recursive: true, mode: 0o700 });
  const begun = now();
  const child = spawn(
    BRIDGE,
    ['--port', `${port}`, '--no-tray', '--no-monitor', '--no-hotkeys', '--simulate-output', '--modules-dir', modules],
    { env, stdio: ['ignore', 'pipe', 'pipe'] },
  );
  const bridge = { child, port, begun, output: '', logs: path.join(dir, 'state') };
  for (const stream of [child.stdout, child.stderr]) stream.on('data', (data) => (bridge.output += data));
  started.push(child);
  return bridge;
}

// A PipeWire of our own without a device: Bridge offers the mix only where one runs, and nothing sounds
// on this computer.
async function startSound(dir) {
  const child = spawn('pipewire', [], { env: { PATH: process.env.PATH, HOME: dir, XDG_RUNTIME_DIR: RUNTIME }, stdio: 'ignore' });
  child.on('error', (error) => check(false, `the program pipewire: ${error.message}`));
  started.push(child);
  check(await until(() => fs.existsSync(path.join(RUNTIME, 'pipewire-0')), 5000), 'a PipeWire of its own runs');
}

async function connect(bridge) {
  const client = { events: [], pending: new Map(), hello: null, count: 0 };
  for (const end = now() + 60_000; ; await sleep(20)) {
    try {
      await new Promise((resolve, reject) => {
        const ws = new WebSocket(`ws://127.0.0.1:${bridge.port}/ws`);
        client.ws = ws;
        ws.onopen = resolve;
        ws.onerror = () => reject(new Error('no socket'));
      });
      break;
    } catch (error) {
      if (now() > end || bridge.child.exitCode !== null) throw new Error(`Bridge does not answer:\n${bridge.output.slice(-3000)}`, { cause: error });
    }
  }
  client.ws.onmessage = ({ data }) => {
    const message = { at: now(), ...JSON.parse(data) };
    if (message.type === 'bridge.hello') client.hello = message.payload;
    if ((message.type === 'ack' || message.type === 'error') && client.pending.has(message.id)) client.pending.get(message.id)(message);
    else client.events.push(message);
  };
  client.request = async (type, payload) => {
    const id = `c-${++client.count}`;
    const answer = await new Promise((resolve, reject) => {
      client.pending.set(id, resolve);
      setTimeout(() => reject(new Error(`${type}: no answer`)), 15_000).unref();
      client.ws.send(JSON.stringify({ type, id, payload }));
    });
    if (answer.type !== 'ack') throw new Error(`${type} refused: ${JSON.stringify(answer.payload)}`);
  };
  client.of = (type) => client.events.filter((e) => e.type === type);
  client.wait = async (what, ms, find) => {
    if (!(await until(find, ms))) throw new Error(`${what}: nothing in ${ms} ms`);
    return find();
  };
  client.engine = () => client.of('director.modules.state').at(-1)?.payload.modules.find((m) => m.id === 'browser');
  await client.wait('bridge.hello', 5000, () => client.hello);
  await client.request('hello', { contract: { major: 1, minor: 22 }, client: { name: 'browser-linux', version: '0' } });
  return client;
}

const hasFeature = (client) => client.hello.capabilities.features.includes('browser_source');

function project(address, size, { sound = false, visible = true } = {}) {
  const doc = JSON.parse(read(path.join(root, 'crates/bridge-project/tests/fixtures/studio/elements-all.json')));
  Object.assign(doc.project.settings.outputProfile, size, { frameRate: FPS });
  doc.project.sources = [
    { id: uuid(300), name: 'Page', type: 'browser', url: address, ...size, audio: false, refreshSettings: { intervalMs: null, refreshOnActivate: false, bypassCache: false } },
  ];
  const element = {
    id: uuid(302),
    name: 'Page',
    parentGroupId: null,
    transform: { x: 0, y: 0, ...size, scaleX: 1, scaleY: 1, rotation: 0, anchorX: 0.5, anchorY: 0.5, flipX: false, flipY: false, keepAspectRatio: false },
    crop: { left: 0, right: 0, top: 0, bottom: 0 },
    appearance: { opacity: 1 },
    effects: [],
    visibility: visible,
    locked: false,
    type: 'browser',
    sourceId: uuid(300),
    settings: {},
  };
  const scene = { id: uuid(301), name: 'Page', settings: { defaultTransitionId: null }, groups: [], background: { kind: 'color', color: BG_HEX }, elements: [element] };
  doc.project.scenes = [scene];
  doc.project.assets = [];
  doc.project.transitions = [];
  const channel = { ...doc.project.audioMixer.channels[0], id: uuid(303), sourceIds: [uuid(300)], faderDb: 0, trimDb: 0, pan: 0, muted: false, solo: false, global: false, effects: [] };
  doc.project.audioMixer = { ...doc.project.audioMixer, channels: sound ? [channel] : [], presets: [], overlay: { ...doc.project.audioMixer.overlay, sounds: [] } };
  return doc;
}

let revision = Date.now() * 1000;
async function show(client, address, size, sound) {
  const from = client.events.length;
  await client.request('session.load', { revision: ++revision, project: project(address, size, sound) });
  await client.wait('session ready', 15_000, () => client.events.slice(from).find((e) => e.type === 'session.state' && e.payload.state === 'ready'));
  await client.request('program.setScene', { sceneId: uuid(301) });
}

// `GET /program.mjpeg` until `enough(frames)`: a viewer also keeps the renderer awake.
function watch(bridge, width) {
  const frames = [];
  const request = http.get(`http://127.0.0.1:${bridge.port}/program.mjpeg?fps=15&width=${width}`, (response) => {
    let buffer = Buffer.alloc(0);
    response.on('data', (data) => {
      buffer = Buffer.concat([buffer, data]);
      for (let head; (head = buffer.indexOf('\r\n\r\n')) >= 0; ) {
        const length = Number(/Content-Length:\s*(\d+)/i.exec(buffer.toString('latin1', 0, head))?.[1]);
        if (buffer.length < head + 4 + length) break;
        frames.push({ at: now(), jpeg: Buffer.from(buffer.subarray(head + 4, head + 4 + length)) });
        buffer = buffer.subarray(head + 4 + length);
      }
    });
    response.on('error', () => {});
  });
  request.on('error', () => {});
  return { frames, stop: () => request.destroy() };
}

// The two lines of each JPEG that browser-check.mjs reads.
function lines(jpegs) {
  if (jpegs.length === 0) return [];
  const crop = (row) => {
    const run = spawnSync(
      'ffmpeg',
      ['-v', 'error', '-f', 'mjpeg', '-i', '-', '-vf', `format=rgb24,crop=${SIZE.width}:1:0:${row}`, '-fps_mode', 'passthrough', '-f', 'rawvideo', '-'],
      { input: Buffer.concat(jpegs.map((f) => f.jpeg)), maxBuffer: 1 << 28 },
    );
    if (run.status !== 0) throw new Error(`ffmpeg: ${run.stderr}`);
    return run.stdout;
  };
  const [patches, cells] = [crop(PATCH_ROW), crop(CELL_ROW)];
  const line = SIZE.width * 3;
  return jpegs.map((f, i) => ({ at: f.at, ...readFrame(patches.subarray(i * line, (i + 1) * line), cells.subarray(i * line, (i + 1) * line)) }));
}

const errors = (client, from = 0) => client.events.slice(from).filter((e) => e.type === 'source.error' && e.payload.sourceId === uuid(300));
const logs = (dir) =>
  fs
    .readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile())
    .map((e) => ({ name: e.name, text: fs.readFileSync(path.join(e.parentPath, e.name), 'latin1') }));

async function end(bridge, signal) {
  const before = engineProcesses(bridge.child.pid);
  const at = now();
  const exited = new Promise((resolve) => bridge.child.once('exit', resolve));
  bridge.child.kill(signal);
  await exited;
  const running = () => new Set(processes().map((row) => row.pid));
  await until(() => before.every((row) => !running().has(row.pid)), 5000);
  const alive = running();
  const left = before.filter((row) => alive.has(row.pid));
  check(before.length > 0 && left.length === 0, `Bridge ended with ${signal}: ${before.length} engine processes before, ${left.length} left after ${Math.round(now() - at)} ms`);
}

// ---------------------------------------------------------------------------------------------

async function main() {
  const dir = fs.mkdtempSync(path.join(root, 'target/browser-linux-'));
  const token = `secret-${crypto.randomUUID()}`;
  const page = await pageServer(token);
  const address = (name) => `http://127.0.0.1:${page.port}/${token}/${name}.html`;
  try {
    await startSound(dir);
    console.log('--- without the engine');
    let bridge = await startBridge(dir, path.join(dir, 'modules'));
    let client = await connect(bridge);
    await client.wait('director.modules.state', 5000, client.engine);
    check(!hasFeature(client) && client.engine().state === 'missing', 'no browser_source, the package is missing');
    let view = watch(bridge, SIZE.width);
    await show(client, address('page'), SIZE);
    await sleep(6000);
    const refused = errors(client).map((e) => e.payload.code);
    check(refused.length === 1 && refused[0] === 'unsupported', `source.error in 6 s: ${refused.join(', ') || 'none'} (one unsupported)`);
    check(page.docs === 0 && engineProcesses(bridge.child.pid).length === 0, 'the page was not asked for and no engine process runs');

    if (args.includes('--install')) {
      console.log('--- the engine arrives while Bridge runs');
      const begun = now();
      await client.request('director.modules.install', { id: 'browser' });
      await client.wait('the package', 900_000, () => ['ready', 'failed'].includes(client.engine().state) && client.engine());
      const states = client.of('director.modules.state').map((e) => ({ at: e.at, ...e.payload.modules.find((m) => m.id === 'browser') }));
      const whole = states.find((s) => s.progress === 1);
      info(`downloaded in ${Math.round((whole?.at - begun) / 1000)} s, installed in ${Math.round((now() - begun) / 1000)} s`);
      check(client.engine().state === 'ready', `the package is ${client.engine().state} ${client.engine().error?.message ?? ''}`);
      check(await until(() => client.of('source.recovered').length > 0, 10_000), 'the source recovers without a restart');
      const later = await connect(bridge);
      check(hasFeature(later) && later.hello.capabilities.features.includes('browser_audio'), 'the next connection sees browser_source and browser_audio');
      later.ws.close();
    } else {
      bridge.child.kill('SIGTERM');
      await until(() => bridge.child.exitCode !== null, 10_000);
      console.log('--- with the engine');
      bridge = await startBridge(dir, MODULES);
      client = await connect(bridge);
      info(`Bridge answered ${Math.round(now() - bridge.begun)} ms after its start`);
      check(hasFeature(client), 'the first connection sees browser_source');
      view = watch(bridge, SIZE.width);
      const at = now();
      await show(client, address('page'), SIZE);
      await until(() => page.beacons.length > 0, 10_000);
      info(`the page ran ${Math.round(now() - at)} ms after the scene was asked for (its first beacon comes after 500 ms)`);
      check((await until(() => client.engine()?.state === 'ready', 5000)) && errors(client).length === 0, 'the package is ready and the page has no error');
    }

    console.log('--- the page on Program');
    await sleep(1500);
    let from = view.frames.length;
    await sleep(3000);
    const seen = lines(view.frames.slice(from));
    report(judgePatches('program.mjpeg', seen));
    const counts = seen.map((f) => f.count).filter((n) => n !== null);
    check(new Set(counts).size > seen.length * 0.9, `${new Set(counts).size} different pictures of the page in ${seen.length} frames`);

    console.log('--- the sound of a page');
    check((await connect(bridge)).hello.capabilities.features.includes('browser_audio'), 'browser_audio is there');
    const level = async (ms = 1500) => {
      const mark = client.events.length;
      await sleep(ms);
      const read = client.events.slice(mark + 5).filter((e) => e.type === 'audio.levels').map((e) => e.payload.channels[0]);
      return { live: read.length > 0 && read.every((c) => c.live), db: Math.max(-99, ...read.map((c) => c.rmsDb)) };
    };
    await show(client, address('sound'), SIZE, { sound: true });
    await sleep(2000);
    let heard = await level();
    check(heard.live && Math.abs(heard.db + 9) < 1, `the channel reads ${heard.db.toFixed(1)} dB RMS (-9 for a sine at half of full level)`);
    const devices = engineProcesses(bridge.child.pid).flatMap((row) => {
      try {
        return fs.readdirSync(`/proc/${row.pid}/fd`).map((fd) => fs.readlinkSync(`/proc/${row.pid}/fd/${fd}`)).filter((file) => /\/dev\/snd|pipewire|pulse/.test(file));
      } catch {
        return []; // Ended, or closed to us by its sandbox.
      }
    });
    check(devices.length === 0, `audio devices the engine holds: ${devices.join(', ') || 'none'}`);
    const dump = spawnSync('pw-dump', [], { env: { PATH: process.env.PATH, XDG_RUNTIME_DIR: RUNTIME }, encoding: 'utf8' });
    const graph = JSON.parse(dump.stdout || '[]');
    const streams = graph.filter((o) => o.info?.props?.['media.class']?.startsWith('Stream/')).length;
    check(graph.length > 0 && streams === 0, `streams in PipeWire: ${streams} of ${graph.length} objects (0)`);
    await client.request('mixer.set', { target: 'channel', channelId: uuid(303), muted: true });
    await sleep(500);
    heard = await level();
    check(heard.db <= -59, `muted: ${heard.db.toFixed(1)} dB`);
    await show(client, address('sound'), SIZE, { sound: true, visible: false });
    await sleep(1000);
    heard = await level();
    check(!heard.live && heard.db <= -59, `the page hidden: ${heard.db.toFixed(1)} dB, live ${heard.live}`);
    await show(client, address('page'), SIZE);
    await sleep(1500);

    console.log('--- the helper is killed');
    const helper = engineProcesses(bridge.child.pid).find((row) => kind(row) === 'helper');
    const mark = client.events.length;
    const docs = page.docs;
    const killed = now();
    process.kill(helper.pid, 'SIGKILL');
    await until(() => errors(client, mark).length > 0, 10_000);
    check(errors(client, mark)[0]?.payload.code === 'browser_crashed', `source.error ${errors(client, mark)[0]?.payload.code} after ${Math.round(errors(client, mark)[0]?.at - killed)} ms`);
    check(await until(() => page.docs > docs, 15_000), `the page is back after ${Math.round(now() - killed)} ms`);
    check(bridge.child.exitCode === null && bridge.child.signalCode === null, 'Bridge runs on');
    await until(() => client.events.slice(mark).some((e) => e.type === 'source.recovered'), 5000);
    check(errors(client, mark).length === 1, 'one report');

    console.log('--- what a page can use (docs/contract.md says it)');
    await show(client, address('facts'), SIZE);
    await until(() => page.facts, 10_000);
    const facts = Object.entries(page.facts ?? {}).filter(([, there]) => there).map(([name]) => name);
    check(facts.join() === 'vp8,vp9,av1,opus,vorbis', `the page has ${facts.join(', ')} (vp8, vp9, av1, opus, vorbis; no h264, aac or webgl)`);

    console.log(`--- a page of 1920x1080, all of it new with every frame, Program at ${FPS} fps`);
    await show(client, address('large'), LARGE);
    await sleep(4000);
    page.beacons.length = 0;
    const cpu = () => ({ at: now(), bridge: processes().find((r) => r.pid === bridge.child.pid).ticks, engine: engineProcesses(bridge.child.pid) });
    const before = cpu();
    await sleep(SECONDS * 1000);
    const after = cpu();
    const cores = (ticks) => ((ticks * 10) / (after.at - before.at)) * 100;
    const [first, last] = [page.beacons[0], page.beacons.at(-1)];
    info(`the page drew ${(((last.count - first.count) & 0xffff) / ((last.at - first.at) / 1000)).toFixed(1)} frames a second`);
    info(`CPU of Bridge: ${cores(after.bridge - before.bridge).toFixed(0)} % of a core, memory ${memory(bridge.child.pid).toFixed(0)} MB`);
    let [sumCpu, sumMemory] = [0, 0];
    for (const row of after.engine) {
      const used = cores(row.ticks - (before.engine.find((r) => r.pid === row.pid)?.ticks ?? 0));
      const held = memory(row.pid);
      sumCpu += used;
      sumMemory += held;
      info(`  ${kind(row).padEnd(12)} ${used.toFixed(0).padStart(4)} % ${held.toFixed(0).padStart(5)} MB`);
    }
    info(`the engine together: ${sumCpu.toFixed(0)} % of a core, ${sumMemory.toFixed(0)} MB in ${after.engine.length} processes`);

    console.log('--- the end of Bridge');
    view.stop();
    await end(bridge, 'SIGTERM');
    if (!args.includes('--install')) {
      bridge = await startBridge(dir, MODULES);
      client = await connect(bridge);
      view = watch(bridge, SIZE.width);
      from = page.docs;
      await show(client, address('page'), SIZE);
      await until(() => page.docs > from, 10_000);
      await end(bridge, 'SIGKILL');
      view.stop();
    }
    report(judgeToken('logs', token, [...logs(path.join(dir, 'state')), { name: 'stderr', text: bridge.output }]));
    const data = logs(path.join(dir, 'data')).filter((f) => f.text.includes(token));
    check(data.every((f) => f.name.endsWith('.json')) && data.length === 0, `files of Bridge's data with the address: ${data.map((f) => f.name).join(', ') || 'none'}`);
  } catch (error) {
    check(false, error.message);
  } finally {
    for (const child of started) if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    page.close();
    for (const folder of [dir, RUNTIME]) fs.rmSync(folder, { recursive: true, force: true });
  }
  console.log(failed ? `${failed} check(s) failed` : 'all checks passed');
  process.exit(failed ? 1 : 0);
}

await main();
