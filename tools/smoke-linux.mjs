// Installs a Linux package into a temporary HOME, starts Bridge from there and removes it again:
//   node tools/smoke-linux.mjs <tar.gz> [--origins <list>]
//   1. Unpacks with tar and runs install.sh with a HOME that has a space in its name.
//   2. Starts the installed binary (--no-tray, no desktop session) on a free port, with its data in
//      that HOME, and asks /health: the version of the package, the built-in origin is allowed,
//      https://evil.example is not.
//   3. Runs install.sh again while Bridge runs: it upgrades and says to restart; Bridge still answers.
//   4. Stops Bridge and removes it with the installed copy of the script, then with --purge: no file
//      may be left but the recording made up for this check.
// Nothing outside its temporary folder is written. A fake systemctl stands first on PATH, so the
// real user service manager is never asked anything.
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { DEV_ORIGINS } from './package-common.mjs';
import { APP_ID, HELPER, HELPER_ARCH, ICON_SIZES } from './package-linux-common.mjs';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Every file and link below `dir`, as sorted relative paths.
export function filesUnder(dir) {
  if (!fs.existsSync(dir)) return [];
  return fs
    .readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((e) => !e.isDirectory())
    .map((e) => path.relative(dir, path.join(e.parentPath, e.name)))
    .sort();
}

const freePort = () =>
  new Promise((resolve) => {
    const server = net.createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });

function get(port, headers = {}) {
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

async function main(tar, origins) {
  const version = path.basename(tar).match(/^moonbase-bridge-(.+?)-linux-/)?.[1];
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'smoke-linux-'));
  const home = path.join(tmp, 'home with space');
  const [fakes, unpacked, runtime] = ['fakes', 'unpacked', 'runtime'].map((d) => path.join(tmp, d));
  for (const dir of [home, fakes, unpacked, runtime]) fs.mkdirSync(dir, { mode: 0o700 });
  fs.writeFileSync(path.join(fakes, 'systemctl'), `#!/bin/sh\necho "$@" >>"${tmp}/systemctl.log"\nexit 1\n`, { mode: 0o755 });
  // A clean environment: no session bus, no display, no PipeWire, and no folder of this user.
  const env = {
    HOME: home,
    PATH: `${fakes}:${process.env.PATH}`,
    LANG: 'C.UTF-8',
    XDG_RUNTIME_DIR: runtime,
    XDG_CACHE_HOME: path.join(tmp, 'cache'),
    // NVENC makes ~/.nv for the cache of CUDA, whatever XDG_CACHE_HOME says.
    CUDA_CACHE_PATH: path.join(tmp, 'cache', 'nv'),
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${runtime}/no-bus`,
  };

  let failed = 0;
  const check = (ok, what) => {
    console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
    if (!ok) failed += 1;
    return ok;
  };
  let bridge;
  const stop = async () => {
    if (!bridge || bridge.exitCode !== null || bridge.signalCode !== null) return;
    const exited = new Promise((r) => bridge.once('exit', r));
    bridge.kill('SIGTERM');
    if ((await Promise.race([exited, sleep(15_000).then(() => 'timeout')])) === 'timeout') bridge.kill('SIGKILL');
  };
  const run = (script, args = []) => {
    const result = spawnSync('sh', [script, ...args], { env, encoding: 'utf8' });
    const output = `${result.stdout}${result.stderr}`;
    console.log(output.replace(/^/gm, '  | ').trimEnd());
    return { status: result.status, output };
  };

  try {
    const extract = spawnSync('tar', ['-xzf', path.resolve(tar), '-C', unpacked], { encoding: 'utf8' });
    if (extract.status !== 0) throw new Error(`tar failed: ${extract.stderr}`);
    const folder = path.join(unpacked, path.basename(tar).replace(/\.tar\.gz$/, ''));
    const bin = path.join(home, '.local/bin/moonbase-bridge');
    const share = path.join(home, '.local/share');
    const recording = path.join(home, 'Moonbase/show.mkv');
    fs.mkdirSync(path.dirname(recording), { recursive: true });
    fs.writeFileSync(recording, 'a recording');

    check(run(path.join(folder, 'install.sh')).status === 0, 'install.sh installs');
    const installed = [
      '.local/bin/moonbase-bridge',
      ...(tar.includes(`-linux-${HELPER_ARCH}`) ? [`.local/bin/${HELPER}`] : []),
      `.local/share/applications/${APP_ID}.desktop`,
      ...ICON_SIZES.map((n) => `.local/share/icons/hicolor/${n}x${n}/apps/${APP_ID}.png`),
    ];
    check(installed.every((f) => fs.existsSync(path.join(home, f))), 'programs, menu entry and icons are there');
    const desktop = fs.readFileSync(path.join(share, 'applications', `${APP_ID}.desktop`), 'utf8');
    check(desktop.includes(`\nExec="${bin}"\n`), 'the menu entry runs the installed binary by its full path');

    const port = await freePort();
    const start = async () => {
      let tail = '';
      bridge = spawn(bin, ['--port', String(port), '--no-tray', '--no-monitor', '--no-hotkeys'], { env, stdio: ['ignore', 'pipe', 'pipe'] });
      for (const stream of [bridge.stdout, bridge.stderr]) stream.on('data', (c) => (tail = (tail + c).slice(-3000)));
      for (const end = Date.now() + 90_000; Date.now() < end; await sleep(300)) {
        if (bridge.exitCode !== null) throw new Error(`Bridge exited with ${bridge.exitCode}. Last output:\n${tail}`);
        try {
          return await get(port);
        } catch {
          // not listening yet
        }
      }
      throw new Error(`no answer from /health. Last output:\n${tail}`);
    };
    const health = await start();
    check(JSON.parse(health.body).bridgeVersion === version, `/health bridgeVersion is ${version} (got ${health.body})`);
    for (const origin of (origins || DEV_ORIGINS).split(',')) {
      const answer = await get(port, { Origin: origin });
      check(answer.headers['access-control-allow-origin'] === origin, `built-in origin ${origin} is allowed`);
    }
    const evil = await get(port, { Origin: 'https://evil.example' });
    check(evil.headers['access-control-allow-origin'] === undefined, 'https://evil.example is not allowed');

    const upgrade = run(path.join(folder, 'install.sh'));
    check(upgrade.status === 0 && upgrade.output.includes('is upgraded'), 'install.sh upgrades while Bridge runs');
    check(upgrade.output.includes('The old version still runs'), 'it says that a restart is needed');
    check(await get(port).then(() => true, () => false), 'the running Bridge still answers');
    await stop();
    check(JSON.parse((await start()).body).bridgeVersion === version, 'the upgraded binary starts');
    await stop();

    const copy = path.join(share, 'moonbase-bridge/install.sh');
    check(run(copy, ['--uninstall']).status === 0, 'the installed copy of install.sh removes Bridge');
    check(installed.every((f) => !fs.existsSync(path.join(home, f))) && !fs.existsSync(copy), 'program, menu entry and icons are gone');
    check(fs.existsSync(path.join(share, 'moonbase/bridge')), 'the data folder stays');
    check(run(path.join(folder, 'install.sh'), ['--uninstall', '--purge']).status === 0, '--uninstall --purge runs');
    const left = filesUnder(home);
    check(left.length === 1 && left[0] === 'Moonbase/show.mkv', `only the recording is left (found: ${left.join(', ')})`);
    check(!fs.existsSync(path.join(tmp, 'systemctl.log')), 'systemctl was not called (no service was installed)');
  } catch (e) {
    check(false, e.message);
  } finally {
    await stop();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
  console.log(failed ? `${failed} check(s) failed` : 'all checks passed');
  return failed;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const at = args.indexOf('--origins');
  const tar = args.find((a, i) => !a.startsWith('--') && (at < 0 || i !== at + 1));
  if (!tar) {
    console.error('usage: node tools/smoke-linux.mjs <tar.gz> [--origins <list>]');
    process.exit(2);
  }
  process.exit((await main(tar, at >= 0 ? (args[at + 1] ?? '') : '')) ? 1 : 0);
}
