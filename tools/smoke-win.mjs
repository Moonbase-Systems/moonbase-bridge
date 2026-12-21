// Starts the unpacked Windows package and checks it answers: node smoke-win.mjs <folder> [--origins <list>]
//
// Run it with the Windows Node. `just smoke-win` unpacks the newest zip and starts this file there.
//   1. Starts <folder>/moonbase-bridge.exe on port 9673 (not 9473, not 9573), without --origin, with
//      its logs and assets in <folder>/smoke.
//   2. Waits up to 90 s for /health and compares bridgeVersion with the version in the folder name.
//   3. Sends the built-in origin (the first of --origins; default Studio's dev server) and expects
//      access-control-allow-origin. Sends https://evil.example and expects none.
//   4. Reads the log: "ffmpeg found" with the ffmpeg.exe of this folder.
//   5. Starts a second Bridge (--no-tray) on the same port. It must exit by itself, write why to its
//      log, and the first still answers.
//   5b. Starts a third Bridge with a hidden tray on the same port. It must find the first one's tray
//      window, exit 0 within 10 s and write "already running" to its own log; the first still answers.
//   6. Copies the exe to <folder>/smoke/decoy, starts it on port 9674 (--no-tray), runs the package's
//      stop-bridge.cmd /y: the first Bridge (9673) must exit within 15 s, the decoy must still answer.
// Every tray is hidden (--tray-hidden) or off (--no-tray): no icon, balloon or browser appears.
// It loads no document, so no device is opened. It stops only the PIDs it started.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const PORT = 9673;
const DECOY_PORT = 9674;
const DEV_ORIGIN = 'http://localhost:3000';

const args = process.argv.slice(2);
const originsAt = args.indexOf('--origins');
const origins = originsAt >= 0 ? (args[originsAt + 1] ?? '') : '';
const folder = path.resolve(args.find((a, i) => !a.startsWith('--') && i !== originsAt + 1) ?? '.');
const origin = origins.split(',')[0] || DEV_ORIGIN;
const version = path.basename(folder).match(/^moonbase-bridge-(.+?)-windows-x64/)?.[1];
const exe = path.join(folder, 'moonbase-bridge.exe');
const work = path.join(folder, 'smoke');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const started = [];
let failed = 0;
const check = (ok, what) => {
  console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
  if (!ok) failed += 1;
  return ok;
};

function stopAll() {
  for (const child of started) if (child.exitCode === null) child.kill();
}
process.on('exit', stopAll);
process.on('SIGINT', () => process.exit(130));

function start(name, extra = ['--no-tray']) {
  const dir = path.join(work, name);
  fs.mkdirSync(path.join(dir, 'assets'), { recursive: true });
  const child = spawn(exe, ['--port', String(PORT), '--no-monitor', ...extra, '--log-dir', path.join(dir, 'logs'), '--asset-dir', path.join(dir, 'assets'), '--recording-dir', path.join(dir, 'recordings')], {
    cwd: folder,
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  });
  child.tail = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', (c) => (child.tail = (child.tail + c).slice(-3000)));
  started.push(child);
  console.log(`started ${name}: PID ${child.pid}`);
  return child;
}

function get(headers = {}, port = PORT) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, path: '/health', headers, timeout: 3000 }, (res) => {
      let body = '';
      res.on('data', (c) => (body += c));
      res.on('end', () => resolve({ headers: res.headers, body }));
    });
    req.on('error', reject);
    req.on('timeout', () => req.destroy(new Error('timeout')));
    req.end();
  });
}

async function waitForHealth(child, seconds) {
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await sleep(500)) {
    if (child.exitCode !== null) throw new Error(`Bridge exited with ${child.exitCode}. Last output:\n${child.tail}`);
    try {
      return await get();
    } catch {
      // not listening yet
    }
  }
  throw new Error(`no answer from /health within ${seconds} s. Last output:\n${child.tail}`);
}

function readLog(name) {
  const dir = path.join(work, name, 'logs');
  return fs.existsSync(dir) ? fs.readdirSync(dir).map((f) => fs.readFileSync(path.join(dir, f), 'utf8')).join('\n') : '';
}

async function main() {
  if (!fs.existsSync(exe)) throw new Error(`${exe} does not exist`);
  fs.rmSync(work, { recursive: true, force: true });
  const first = start('first', ['--tray-hidden', '--no-update-check']);
  const health = await waitForHealth(first, 90);
  check(JSON.parse(health.body).bridgeVersion === version, `/health bridgeVersion is ${version} (got ${health.body})`);

  const allowed = await get({ Origin: origin });
  check(allowed.headers['access-control-allow-origin'] === origin, `built-in origin ${origin} is allowed`);
  const evil = await get({ Origin: 'https://evil.example' });
  check(evil.headers['access-control-allow-origin'] === undefined, 'https://evil.example is not allowed');

  const log = readLog('first');
  const line = log.split('\n').find((l) => l.includes('ffmpeg found')) ?? '';
  const ffmpeg = path.join(folder, 'ffmpeg.exe').toLowerCase();
  check(line !== '' && line.toLowerCase().replaceAll('\\\\', '\\').includes(ffmpeg), `log says "ffmpeg found" with ${ffmpeg}`);
  if (!line) console.log(log.slice(-1500));

  const second = start('second');
  const exited = await Promise.race([new Promise((r) => second.once('exit', () => r(true))), sleep(30_000).then(() => false)]);
  check(exited, 'the second Bridge on the same port exits by itself');
  if (!exited) console.log(`second Bridge output:\n${second.tail}`);
  check(readLog('second').includes('bridge cannot run and exits'), 'the second Bridge writes the reason to its log');
  check(await get().then(() => true, () => false), 'the first Bridge still answers');

  // A second start with a tray finds the first one and leaves quietly.
  const poke = start('poke', ['--tray-hidden', '--no-update-check']);
  const pokeExit = await Promise.race([new Promise((r) => poke.once('exit', r)), sleep(10_000).then(() => 'timeout')]);
  check(pokeExit === 0, `a second start with a tray exits 0 within 10 s (got ${pokeExit})`);
  if (pokeExit === 'timeout') console.log(`poke Bridge output:\n${poke.tail}`);
  check(readLog('poke').includes('already running'), 'the second start logs "already running"');
  check(await get().then(() => true, () => false), 'the first Bridge still answers after the second start');

  // stop-bridge.cmd must stop only the Bridge of its own folder, not a copy elsewhere.
  const decoyDir = path.join(work, 'decoy');
  fs.mkdirSync(path.join(decoyDir, 'assets'), { recursive: true });
  fs.copyFileSync(exe, path.join(decoyDir, 'moonbase-bridge.exe'));
  fs.copyFileSync(path.join(folder, 'ffmpeg.exe'), path.join(decoyDir, 'ffmpeg.exe'));
  const decoy = spawn(path.join(decoyDir, 'moonbase-bridge.exe'), ['--port', String(DECOY_PORT), '--no-monitor', '--no-tray', '--log-dir', path.join(decoyDir, 'logs'), '--asset-dir', path.join(decoyDir, 'assets'), '--recording-dir', path.join(decoyDir, 'recordings')], { cwd: decoyDir, stdio: 'ignore', windowsHide: true });
  started.push(decoy);
  console.log(`started decoy: PID ${decoy.pid}`);
  let decoyUp = false;
  for (const end = Date.now() + 90_000; Date.now() < end && decoy.exitCode === null; await sleep(500)) {
    if (await get({}, DECOY_PORT).then(() => true, () => false)) {
      decoyUp = true;
      break;
    }
  }
  check(decoyUp, `the decoy Bridge answers on port ${DECOY_PORT}`);
  const firstExit = new Promise((r) => first.once('exit', () => r(true)));
  const stopper = spawn(process.env.ComSpec ?? 'cmd.exe', ['/d', '/c', path.join(folder, 'stop-bridge.cmd'), '/y'], { cwd: folder, stdio: 'ignore', windowsHide: true });
  const stopped = await Promise.race([firstExit, sleep(15_000).then(() => false)]);
  check(stopped, 'stop-bridge.cmd /y stops the first Bridge within 15 s');
  const cmdExit = await Promise.race([new Promise((r) => stopper.once('exit', r)), sleep(30_000).then(() => 'timeout')]);
  check(cmdExit === 0, `stop-bridge.cmd /y exits with 0 (got ${cmdExit})`);
  check(await get().then(() => false, () => true), 'the first Bridge no longer answers');
  check(decoy.exitCode === null && (await get({}, DECOY_PORT).then(() => true, () => false)), 'the decoy Bridge in another folder still answers');
  if (decoy.exitCode === null) process.kill(decoy.pid);
}

try {
  await main();
} catch (e) {
  check(false, e.message);
}
stopAll();
console.log(failed ? `${failed} check(s) failed` : 'all checks passed');
process.exit(failed ? 1 : 0);
