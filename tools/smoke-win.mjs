// Starts the unpacked Windows package and checks it answers: node smoke-win.mjs <folder> [--origins <list>]
//
// Run it with the Windows Node. `just smoke-win` unpacks the newest zip and starts this file there.
//   1. Starts <folder>/moonbase-bridge.exe on port 9673 (not 9473, not 9573), without --origin, with
//      its logs and assets in <folder>/smoke.
//   2. Waits up to 90 s for /health and compares bridgeVersion with the version in the folder name.
//   3. Sends the built-in origin (the first of --origins; default Studio's dev server) and expects
//      access-control-allow-origin. Sends https://evil.example and expects none.
//   4. Reads the log: "ffmpeg found" with the ffmpeg.exe of this folder.
//   5. Starts a second Bridge on the same port. It must exit by itself, write why to its log, and the
//      first still answers.
// It loads no document, so no device is opened. It stops only the PIDs it started.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const PORT = 9673;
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

function start(name) {
  const dir = path.join(work, name);
  fs.mkdirSync(path.join(dir, 'assets'), { recursive: true });
  const child = spawn(exe, ['--port', String(PORT), '--no-monitor', '--log-dir', path.join(dir, 'logs'), '--asset-dir', path.join(dir, 'assets'), '--recording-dir', path.join(dir, 'recordings')], {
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

function get(headers = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port: PORT, path: '/health', headers, timeout: 3000 }, (res) => {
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
  const first = start('first');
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
}

try {
  await main();
} catch (e) {
  check(false, e.message);
}
stopAll();
console.log(failed ? `${failed} check(s) failed` : 'all checks passed');
process.exit(failed ? 1 : 0);
