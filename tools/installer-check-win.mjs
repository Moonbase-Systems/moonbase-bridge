// Installs, upgrades and removes the Windows installer for real:
//   node installer-check-win.mjs <setup.exe> --origins <list> [--identity check|release] [--purge]
//
// Run it with the Windows Node, from a folder under %LOCALAPPDATA%\Moonbase\Bridge\installer-check\run.
// `just installer-check-win` copies this file, package-common.mjs and the setup there.
//   --identity check    (default) installs the "installer check" variant into
//                       %LOCALAPPDATA%\Moonbase\Bridge\installer-check\app, Bridge on port 9773.
//   --identity release  installs the real per-user release (CI only: CI=true is required).
//   --purge             pass /PURGE to the release uninstaller (the check identity always purges).
//   --skip-defender     skip the optional Microsoft Defender scan of the setup.
//   --failure-path      also run step 5c: a locked ffmpeg.exe makes the installer fail (exit 3) and /LAUNCH=1 brings the old Bridge back.
// Ports used: 9773 (installed Bridge, check identity), 9873 (decoy), 9473 (release identity only).
// It never stops a moonbase-bridge.exe it did not start: the PIDs found at the start are the owner's,
// and they must still be alive at the end. Everything it stops is stopped by PID.
// This file has its own table of expected names on purpose (it does not import installer-common).
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import { PACKAGE_FILES, checkOrigins, sha256File } from './package-common.mjs';

export const DECOY_PORT = 9873;
export const UNINSTALL_ROOT = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall';
export const RUN_KEY = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run';
export const APPROVED_KEY = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run';
// The stop shortcut in English or Polish, named after the app.
export const stopLinkNames = (appName) => [`Stop ${appName}`, `Zatrzymaj ${appName}`];
export const STUDIO_LINK_NAME = 'Moonbase Studio.url';
export const PUBLISHER = 'Moonbase Systems';

const win = path.win32;

// What the installer must create for each variant (plan section 2). `base` is %LOCALAPPDATA%.
export function identityFor(name, base) {
  const data = win.join(base, 'Moonbase', 'Bridge');
  const root = win.join(data, 'installer-check');
  if (name === 'check') {
    return {
      name,
      appId: 'MoonbaseBridgeInstallerCheck',
      appName: 'Moonbase Bridge installer check',
      installDir: win.join(root, 'app'),
      extraArgs: ' --port 9773 --no-monitor',
      dataDir: win.join(root, 'data'),
      port: 9773,
      root,
    };
  }
  if (name === 'release') {
    return {
      name,
      appId: 'MoonBaseBridge',
      appName: 'Moonbase Bridge',
      installDir: win.join(base, 'Programs', 'Moonbase Bridge'),
      extraArgs: '',
      dataDir: data,
      port: 9473,
      root,
    };
  }
  throw new Error(`unknown identity "${name}" (check or release)`);
}

export const IDENTITY_NAMES = ['check', 'release'];

export function assertIdentityAllowed(identity, env) {
  if (identity === 'release' && env.CI !== 'true') {
    throw new Error('--identity release installs the real per-user release; it is only allowed when CI=true');
  }
}

export function parseArgs(argv) {
  const out = { setup: '', origins: '', identity: 'check', purge: false, skipDefender: false, failurePath: false, help: false };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--help' || a === '-h') out.help = true;
    else if (a === '--purge') out.purge = true;
    else if (a === '--skip-defender') out.skipDefender = true;
    else if (a === '--failure-path') out.failurePath = true;
    else if (a === '--origins' || a === '--identity') {
      const v = argv[i + 1];
      if (v === undefined || v.startsWith('--')) throw new Error(`${a} needs a value`);
      out[a.slice(2)] = v;
      i += 1;
    } else if (a.startsWith('--')) throw new Error(`unknown option ${a}`);
    else if (out.setup) throw new Error(`unexpected argument ${a}`);
    else out.setup = a;
  }
  if (out.help) return out;
  if (!out.setup) throw new Error('no setup.exe given');
  if (!out.origins) throw new Error('--origins is required');
  if (!IDENTITY_NAMES.includes(out.identity)) throw new Error(`unknown identity "${out.identity}" (check or release)`);
  return out;
}

// `reg query <key>` output -> { "<key>": { "<value name>": { type, data } } }. Sub key lines are keys too.
export function parseRegQuery(text) {
  const keys = {};
  let current = null;
  for (const raw of text.split(/\r?\n/)) {
    if (raw.trim() === '') continue;
    if (/^HKEY_/i.test(raw)) {
      current = raw.trim();
      keys[current] ??= {};
      continue;
    }
    const m = /^\s+(.*?)\s+(REG_[A-Z_]+)(?:\s+(.*))?$/.exec(raw);
    if (m && current) keys[current][m[1]] = { type: m[2], data: m[3] ?? '' };
  }
  return keys;
}

// One value of a `regValues` set by its name. The registry compares value names without regard
// to case, and it can hand a name back in the case an earlier program wrote it in.
export function regValue(set, name) {
  if (!set) return undefined;
  const wanted = name.toLowerCase();
  const key = Object.keys(set).find((k) => k.toLowerCase() === wanted);
  return key === undefined ? undefined : set[key];
}

// The values of the first key in a `reg query` answer, or null when there is none.
export function regValues(text) {
  const first = Object.values(parseRegQuery(text))[0];
  return first ?? null;
}

// "C:\x\uninstall.exe" /S  ->  { file, rest }
export function splitCommand(cmd) {
  const s = cmd.trim();
  if (s.startsWith('"')) {
    const end = s.indexOf('"', 1);
    if (end < 0) throw new Error(`unbalanced quote in ${cmd}`);
    return { file: s.slice(1, end), rest: s.slice(end + 1).trim() };
  }
  const m = /^(\S+)\s*(.*)$/.exec(s);
  return { file: m[1], rest: m[2] };
}

// Silent installer arguments. /D= has to be last and must not be quoted, even when the path has spaces.
export function installerArgs({ desktop, autostart, launch, waitPid, dir }) {
  const args = ['/S'];
  if (launch) args.push('/LAUNCH=1');
  if (waitPid !== undefined) args.push(`/WAITPID=${Number(waitPid)}`);
  if (desktop !== undefined) args.push(`/DESKTOP=${desktop ? 1 : 0}`);
  if (autostart !== undefined) args.push(`/AUTOSTART=${autostart ? 1 : 0}`);
  if (dir) args.push(`/D=${dir}`);
  return args;
}

// Spawn options that keep that command line as it is. argv[0] is quoted by hand.
export function verbatimOptions(file, extra = {}) {
  return { windowsVerbatimArguments: true, argv0: `"${file}"`, windowsHide: true, ...extra };
}

export const expectedFiles = () => [...PACKAGE_FILES, 'uninstall.exe'];

// SHA256SUMS: "<hash>  <name>" per line (a "*" before the name is accepted).
export function parseSha256Sums(text) {
  const sums = new Map();
  for (const line of text.split(/\r?\n/)) {
    if (line.trim() === '') continue;
    const m = /^([0-9a-fA-F]{64}) [ *](.+)$/.exec(line);
    if (!m) throw new Error(`bad SHA256SUMS line: ${line}`);
    sums.set(m[2], m[1].toLowerCase());
  }
  return sums;
}

// Win32_Process rows as JSON (one object, an array or nothing) -> [{ pid, path }]
export function parseProcessList(json) {
  const t = json.trim();
  if (!t) return [];
  const v = JSON.parse(t);
  return (Array.isArray(v) ? v : [v]).map((p) => ({ pid: Number(p.pid), path: p.path ?? '' }));
}

export const folderOf = (file) => win.dirname(file).toLowerCase();
export const sameFolder = (file, dir) => file !== '' && folderOf(file) === win.normalize(dir).replace(/[\\/]+$/, '').toLowerCase();
export const samePath = (a, b) =>
  win.normalize(a.replace(/"/g, '')).toLowerCase() === win.normalize(b.replace(/"/g, '')).toLowerCase();

// "InternetShortcut" file -> its URL, or ''.
export const parseUrlFile = (text) => /^URL=(.*)$/m.exec(text)?.[1].trim() ?? '';

// Version in moonbase-bridge-<v>-windows-x64[-dev]-setup.exe, or undefined.
export const versionOfSetup = (file) => path.win32.basename(file).match(/^moonbase-bridge-(.+?)-windows-x64(?:-dev)?-setup\.exe$/)?.[1];

// ---------------------------------------------------------------------------------------------
// Everything below touches Windows and only runs when this file is the main script.
// ---------------------------------------------------------------------------------------------

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const POWERSHELL = () => win.join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
let failed = 0;
function check(ok, what) {
  console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
  if (!ok) failed += 1;
  return ok;
}
const skip = (what) => console.log(`SKIP ${what}`);

function ps(script, env = {}) {
  return execFileSync(POWERSHELL(), ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8',
    env: { ...process.env, ...env },
    windowsHide: true,
    timeout: 30_000,
  });
}

function bridgeProcesses() {
  return parseProcessList(
    ps(`ConvertTo-Json -Compress -InputObject @(Get-CimInstance Win32_Process -Filter "Name='moonbase-bridge.exe'" | ForEach-Object { @{ pid = [int]$_.ProcessId; path = [string]$_.ExecutablePath } })`),
  );
}

const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === 'EPERM';
  }
};

const stopPid = (pid) => {
  try {
    ps(`Stop-Process -Id ${Number(pid)} -Force -ErrorAction SilentlyContinue`);
  } catch {
    // already gone
  }
};

function regQuery(key) {
  try {
    return execFileSync('reg.exe', ['query', key], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true });
  } catch {
    return null;
  }
}
const regValueSet = (key) => {
  const t = regQuery(key);
  return t === null ? null : (regValues(t) ?? {});
};
const regDelete = (key, name) => {
  try {
    execFileSync('reg.exe', ['delete', key, '/v', name, '/f'], { stdio: 'ignore', windowsHide: true });
  } catch {
    // not there
  }
};

function readShortcut(file) {
  const out = ps(
    '$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:MBC_LNK); ConvertTo-Json -Compress @{ target = $s.TargetPath; args = $s.Arguments; dir = $s.WorkingDirectory }',
    { MBC_LNK: file },
  );
  return JSON.parse(out);
}

function folders() {
  return JSON.parse(
    ps("ConvertTo-Json -Compress @{ desktop = [Environment]::GetFolderPath('DesktopDirectory'); programs = [Environment]::GetFolderPath('Programs') }"),
  );
}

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
const answers = (port) => get(port).then(() => true, () => false);

async function waitFor(fn, seconds, step = 500) {
  for (const end = Date.now() + seconds * 1000; ; await sleep(step)) {
    const v = await fn();
    if (v) return v;
    if (Date.now() >= end) return null;
  }
}

async function waitForHealth(port, seconds) {
  return waitFor(() => get(port).catch(() => null), seconds);
}

// Runs a program with a hand-made command line; resolves { code, ms }.
function runVerbatim(file, args, timeoutMs, env = process.env) {
  return new Promise((resolve) => {
    const t0 = Date.now();
    const child = spawn(file, args, verbatimOptions(file, { stdio: 'ignore', env }));
    const timer = setTimeout(() => {
      stopPid(child.pid); // ours: a hung installer
      resolve({ code: 'timeout', ms: Date.now() - t0 });
    }, timeoutMs);
    child.on('error', (e) => {
      clearTimeout(timer);
      resolve({ code: `error: ${e.message}`, ms: Date.now() - t0 });
    });
    child.on('exit', (code) => {
      clearTimeout(timer);
      resolve({ code, ms: Date.now() - t0 });
    });
  });
}

function listFiles(dir, prefix = '') {
  const out = [];
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const rel = prefix + e.name;
    if (e.isDirectory()) out.push(...listFiles(path.join(dir, e.name), `${rel}/`));
    else out.push(rel);
  }
  return out;
}

function readLogs(dir) {
  return fs.existsSync(dir) ? fs.readdirSync(dir).map((f) => fs.readFileSync(path.join(dir, f), 'utf8')).join('\n') : '';
}

function checkFiles(id, label) {
  const dir = id.installDir;
  const want = [...expectedFiles()].sort();
  const have = fs.existsSync(dir) ? listFiles(dir).sort() : [];
  const missing = want.filter((f) => !have.includes(f));
  const extra = have.filter((f) => !want.includes(f));
  check(missing.length === 0 && extra.length === 0, `${label}: the installed files are exactly the package plus uninstall.exe (missing: ${missing.join(', ') || 'none'}; extra: ${extra.join(', ') || 'none'})`);
  const sumsFile = path.join(dir, 'SHA256SUMS');
  if (!fs.existsSync(sumsFile)) return;
  let sums;
  try {
    sums = parseSha256Sums(fs.readFileSync(sumsFile, 'utf8'));
  } catch (e) {
    check(false, `${label}: SHA256SUMS parses (${e.message})`);
    return;
  }
  const listed = [...sums.keys()].sort();
  const should = PACKAGE_FILES.filter((f) => f !== 'SHA256SUMS').sort();
  check(JSON.stringify(listed) === JSON.stringify(should), `${label}: SHA256SUMS lists every package file but itself`);
  const bad = [];
  for (const [name, hash] of sums) {
    const f = path.join(dir, ...name.split('/'));
    if (!fs.existsSync(f) || sha256File(f) !== hash) bad.push(name);
  }
  check(bad.length === 0, `${label}: every file matches SHA256SUMS (bad: ${bad.join(', ') || 'none'})`);
}

function checkUninstallEntry(id, version, label) {
  const key = `${UNINSTALL_ROOT}\\${id.appId}`;
  const v = regValueSet(key);
  if (!check(v !== null, `${label}: uninstall key ${key} exists`)) return;
  const str = (n) => v[n]?.data ?? '';
  const exe = win.join(id.installDir, 'moonbase-bridge.exe');
  const uninstall = win.join(id.installDir, 'uninstall.exe');
  check(str('DisplayName') === id.appName, `${label}: DisplayName is "${id.appName}" (got "${str('DisplayName')}")`);
  if (version) check(str('DisplayVersion') === version, `${label}: DisplayVersion is ${version} (got "${str('DisplayVersion')}")`);
  else check(str('DisplayVersion') !== '', `${label}: DisplayVersion is set`);
  check(str('Publisher') === PUBLISHER, `${label}: Publisher is "${PUBLISHER}"`);
  check(samePath(str('DisplayIcon'), exe), `${label}: DisplayIcon is ${exe} (got ${str('DisplayIcon')})`);
  check(samePath(str('InstallLocation'), id.installDir), `${label}: InstallLocation is ${id.installDir} (got ${str('InstallLocation')})`);
  check(samePath(str('UninstallString'), uninstall), `${label}: UninstallString runs ${uninstall} (got ${str('UninstallString')})`);
  check(/\s\/S$/.test(str('QuietUninstallString')) && samePath(splitCommand(str('QuietUninstallString')).file, uninstall), `${label}: QuietUninstallString is the uninstaller with /S`);
  check(Number(str('NoModify')) === 1 && Number(str('NoRepair')) === 1, `${label}: NoModify and NoRepair are 1`);
  const run = `"${exe}"${id.extraArgs}`;
  check(samePath(splitCommand(str('BridgeRunCommand')).file, exe) && str('BridgeRunCommand').endsWith(id.extraArgs) && str('BridgeRunCommand').startsWith('"'), `${label}: BridgeRunCommand is ${run} (got ${str('BridgeRunCommand')})`);
  check(Number(str('EstimatedSize')) > 0, `${label}: EstimatedSize is set`);
  check(/^https?:\/\//.test(str('URLInfoAbout')), `${label}: URLInfoAbout is a URL`);
}

function checkShortcuts(id, f, origin, { desktop, autostart }, label) {
  const exe = win.join(id.installDir, 'moonbase-bridge.exe');
  const menu = win.join(f.programs, id.appName);
  check(fs.existsSync(menu), `${label}: Start menu folder ${menu} exists`);
  const lnk = win.join(menu, `${id.appName}.lnk`);
  if (check(fs.existsSync(lnk), `${label}: Start menu shortcut ${id.appName}.lnk exists`)) {
    const s = readShortcut(lnk);
    check(samePath(s.target, exe), `${label}: shortcut target is ${exe} (got ${s.target})`);
    check(s.args === id.extraArgs.trim(), `${label}: shortcut arguments are "${id.extraArgs.trim()}" (got "${s.args}")`);
    check(samePath(s.dir, id.installDir), `${label}: shortcut working folder is ${id.installDir} (got ${s.dir})`);
  }
  const stopNames = stopLinkNames(id.appName);
  const stopName = stopNames.find((n) => fs.existsSync(win.join(menu, `${n}.lnk`)));
  if (check(stopName !== undefined, `${label}: stop shortcut exists (${stopNames.join(' or ')})`)) {
    const s = readShortcut(win.join(menu, `${stopName}.lnk`));
    check(samePath(s.target, win.join(id.installDir, 'stop-bridge.cmd')), `${label}: "${stopName}" runs stop-bridge.cmd in the install folder (got ${s.target})`);
  }
  const url = win.join(menu, STUDIO_LINK_NAME);
  if (check(fs.existsSync(url), `${label}: ${STUDIO_LINK_NAME} exists`)) {
    check(parseUrlFile(fs.readFileSync(url, 'utf8')) === origin, `${label}: ${STUDIO_LINK_NAME} points to ${origin}`);
  }
  const desk = win.join(f.desktop, `${id.appName}.lnk`);
  if (desktop) {
    if (check(fs.existsSync(desk), `${label}: desktop shortcut exists`)) {
      const s = readShortcut(desk);
      check(samePath(s.target, exe) && s.args === id.extraArgs.trim(), `${label}: desktop shortcut runs ${exe} ${id.extraArgs.trim()} (got ${s.target} ${s.args})`);
    }
  } else check(!fs.existsSync(desk), `${label}: no desktop shortcut`);
  const run = regValue(regValueSet(RUN_KEY), id.appName);
  if (autostart) {
    if (check(run !== undefined, `${label}: Run value "${id.appName}" exists`)) {
      check(run.data === `"${exe}"${id.extraArgs}`, `${label}: Run value is ${`"${exe}"${id.extraArgs}`} (got ${run.data})`);
    }
  } else check(run === undefined, `${label}: no Run value`);
  return run?.data;
}

async function main(opts) {
  const t0 = Date.now();
  const base = process.env.LOCALAPPDATA;
  if (!base) throw new Error('LOCALAPPDATA is not set; run this with the Windows Node');
  const id = identityFor(opts.identity, base);
  const origin = checkOrigins(opts.origins)[0];
  const setup = path.resolve(opts.setup);
  const version = versionOfSetup(setup);
  const purge = opts.purge || id.name === 'check';
  const exe = win.join(id.installDir, 'moonbase-bridge.exe');
  const decoyDir = win.join(id.root, 'decoy');
  const decoyExe = win.join(decoyDir, 'moonbase-bridge.exe');
  const logDir = win.join(id.dataDir, 'logs');
  const uninstallKey = `${UNINSTALL_ROOT}\\${id.appId}`;
  const ours = (p) => sameFolder(p, id.installDir) || sameFolder(p, decoyDir);
  const bridgeEnv = {
    ...process.env,
    MOONBASE_BRIDGE_LOG_DIR: logDir,
    MOONBASE_BRIDGE_ASSET_DIR: win.join(id.dataDir, 'assets'),
    MOONBASE_BRIDGE_RECORDING_DIR: win.join(id.dataDir, 'recordings'),
    MOONBASE_BRIDGE_NO_TRAY: '1',
    MOONBASE_BRIDGE_NO_UPDATE_CHECK: '1',
  };

  let owners = [];
  let decoy = null;
  let installed = false;
  let waiter = null;
  let lockHolder = null;
  const runDesktop = { desktop: true, autostart: true };

  async function uninstallLeftover(withPurge) {
    const q = regValueSet(uninstallKey);
    if (!q) return;
    const cmd = q.QuietUninstallString?.data ?? `"${win.join(id.installDir, 'uninstall.exe')}" /S`;
    const { file, rest } = splitCommand(cmd);
    if (!fs.existsSync(file)) return;
    const args = [rest || '/S', ...(withPurge ? ['/PURGE'] : [])].filter(Boolean);
    await runVerbatim(file, [args.join(' ')], 30_000);
    await waitFor(() => regQuery(uninstallKey) === null && !fs.existsSync(id.installDir), 30);
  }

  function stopOurs() {
    for (const p of bridgeProcesses()) if (ours(p.path)) stopPid(p.pid);
  }

  async function startBridge(how) {
    // returns the PID of the Bridge that now runs from the install folder
    if (how.lnk) {
      spawn('cmd.exe', ['/d', '/s', '/c', `"start "" "${how.lnk}""`], {
        windowsVerbatimArguments: true,
        windowsHide: true,
        stdio: 'ignore',
        env: bridgeEnv,
      }).on('error', () => {});
    } else {
      const { file, rest } = splitCommand(how.command);
      const child = spawn(file, rest ? [rest] : [], verbatimOptions(file, { stdio: 'ignore', env: bridgeEnv, detached: true }));
      child.on('error', () => {});
      child.unref();
    }
    const p = await waitFor(() => bridgeProcesses().find((x) => sameFolder(x.path, id.installDir)), 20);
    return p?.pid;
  }

  try {
    // 1. Before
    console.log(`identity ${id.name}: ${id.appId}, folder ${id.installDir}, port ${id.port}`);
    await uninstallLeftover(true);
    stopOurs();
    if (id.name === 'check') fs.rmSync(id.dataDir, { recursive: true, force: true });
    fs.rmSync(decoyDir, { recursive: true, force: true });
    owners = bridgeProcesses().filter((p) => !ours(p.path)).map((p) => p.pid);
    console.log(`owner's Bridge PIDs (never touched): ${owners.join(', ') || 'none'}`);
    for (const port of [id.port, DECOY_PORT]) {
      if (!check(!(await answers(port)), `nothing answers on port ${port} before the test`)) return;
    }
    fs.mkdirSync(logDir, { recursive: true });
    fs.writeFileSync(win.join(logDir, 'marker.txt'), 'installer-check marker\n');
    const f = folders();

    // 2. Install
    const first = await runVerbatim(setup, installerArgs({ ...runDesktop, dir: id.installDir }), 120_000, bridgeEnv);
    installed = true;
    check(first.code === 0, `setup /S exits 0 (got ${first.code}, ${(first.ms / 1000).toFixed(1)} s)`);
    checkFiles(id, 'install');
    checkUninstallEntry(id, version, 'install');
    const runCommand = checkShortcuts(id, f, origin, runDesktop, 'install');

    // 3. Decoy: a copy of the exe in another folder, port 9873
    fs.mkdirSync(decoyDir, { recursive: true });
    fs.copyFileSync(exe, decoyExe);
    const decoyData = win.join(id.dataDir, 'decoy');
    decoy = spawn(
      decoyExe,
      ['--port', String(DECOY_PORT), '--no-monitor', '--ffmpeg', win.join(id.installDir, 'ffmpeg.exe'), '--log-dir', win.join(decoyData, 'logs'), '--asset-dir', win.join(decoyData, 'assets'), '--recording-dir', win.join(decoyData, 'recordings')],
      { cwd: decoyDir, stdio: 'ignore', windowsHide: true, env: bridgeEnv },
    );
    decoy.on('error', () => {});
    console.log(`started decoy: PID ${decoy.pid}`);

    // 4. Start from the Start menu shortcut
    const lnk = win.join(f.programs, id.appName, `${id.appName}.lnk`);
    const pid1 = await startBridge({ lnk });
    if (!check(pid1 !== undefined, `the shortcut starts a Bridge from ${id.installDir}`)) return;
    console.log(`installed Bridge: PID ${pid1}`);
    const [health, decoyHealth] = await Promise.all([waitForHealth(id.port, 60), waitForHealth(DECOY_PORT, 60)]);
    check(decoyHealth !== null, `the decoy answers /health on ${DECOY_PORT}`);
    if (check(health !== null, `/health answers on ${id.port}`)) {
      const got = JSON.parse(health.body).bridgeVersion;
      if (version) check(got === version, `/health bridgeVersion is ${version} (got ${got})`);
      else console.log(`bridgeVersion ${got} (version not in the setup name)`);
      const allowed = await get(id.port, { Origin: origin });
      check(allowed.headers['access-control-allow-origin'] === origin, `built-in origin ${origin} is allowed`);
      const evil = await get(id.port, { Origin: 'https://evil.example' });
      check(evil.headers['access-control-allow-origin'] === undefined, 'https://evil.example is not allowed');
      const log = readLogs(logDir);
      const line = log.split('\n').find((l) => l.includes('ffmpeg found')) ?? '';
      const ffmpeg = win.join(id.installDir, 'ffmpeg.exe').toLowerCase();
      check(line !== '' && line.toLowerCase().replaceAll('\\\\', '\\').includes(ffmpeg), `log says "ffmpeg found" with ${ffmpeg}`);
      if (!line) console.log(log.slice(-1500));
    }

    // 5. Upgrade while Bridge runs: it must be stopped, nothing else
    const up = await runVerbatim(setup, installerArgs({ dir: id.installDir }), 120_000, bridgeEnv);
    check(up.code === 0, `upgrade /S with Bridge running exits 0 (got ${up.code}, ${(up.ms / 1000).toFixed(1)} s)`);
    check(await waitFor(() => !alive(pid1), 10), `the installed Bridge (PID ${pid1}) was stopped by the upgrade`);
    check(!bridgeProcesses().some((p) => sameFolder(p.path, id.installDir)), 'no Bridge runs from the install folder after the upgrade');
    check(decoy.exitCode === null && alive(decoy.pid) && (await answers(DECOY_PORT)), 'the decoy (other folder) survived the upgrade');
    check(owners.every(alive), "the owner's Bridge survived the upgrade");
    checkFiles(id, 'upgrade');
    checkUninstallEntry(id, version, 'upgrade');
    checkShortcuts(id, f, origin, runDesktop, 'upgrade (options kept)');

    // 5b. Update as the tray does it: /LAUNCH=1 /WAITPID=<pid>. The installer waits for the process, installs,
    // and starts the new Bridge itself (it inherits bridgeEnv). The waiter is a process of ours that exits after 4 s.
    waiter = spawn(process.execPath, ['-e', 'setTimeout(()=>{},4000)'], { stdio: 'ignore', windowsHide: true });
    let waiterCode = null;
    waiter.on('exit', (code) => {
      waiterCode = code;
    });
    const waiterPid = waiter.pid;
    const wait = await runVerbatim(setup, installerArgs({ launch: true, waitPid: waiterPid, dir: id.installDir }), 120_000, bridgeEnv);
    check(wait.code === 0, `/S /LAUNCH=1 /WAITPID=${waiterPid} exits 0 (got ${wait.code}, ${(wait.ms / 1000).toFixed(1)} s)`);
    check(wait.ms >= 3000, `the installer waited for the waiter (took ${(wait.ms / 1000).toFixed(1)} s, at least 3 s)`);
    check(waiterCode === 0 && !alive(waiterPid), 'the waiter exited by itself with 0 (it was not killed)');
    const pid5b = (await waitFor(() => bridgeProcesses().find((x) => sameFolder(x.path, id.installDir)), 30))?.pid;
    if (check(pid5b !== undefined, 'the installer started a new Bridge from the install folder (/LAUNCH=1)')) {
      check((await waitForHealth(id.port, 60)) !== null, `the new Bridge answers /health on ${id.port} within 60 s`);
    }
    check(decoy.exitCode === null && alive(decoy.pid) && (await answers(DECOY_PORT)), 'the decoy survived the /LAUNCH=1 install');
    check(owners.every(alive), "the owner's Bridge survived the /LAUNCH=1 install");
    checkFiles(id, 'launch install');
    checkUninstallEntry(id, version, 'launch install');

    // 5c. Failure path (only with --failure-path): ffmpeg.exe is held open without sharing, so the installer
    // cannot replace it and exits 3; .onInstFailed starts the old Bridge again because of /LAUNCH=1.
    if (opts.failurePath) {
      const ffmpegFile = win.join(id.installDir, 'ffmpeg.exe');
      lockHolder = spawn(
        POWERSHELL(),
        ['-NoProfile', '-NonInteractive', '-Command', "$f=[IO.File]::Open($env:MBC_LOCK,'Open','Read','None'); [Console]::Out.WriteLine('locked'); [Console]::Out.Flush(); Start-Sleep -Seconds 300"],
        { stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true, env: { ...process.env, MBC_LOCK: ffmpegFile } },
      );
      lockHolder.on('error', () => {});
      const locked = await new Promise((resolve) => {
        const timer = setTimeout(() => resolve(false), 20_000);
        lockHolder.stdout.on('data', (d) => {
          if (String(d).includes('locked')) {
            clearTimeout(timer);
            resolve(true);
          }
        });
      });
      if (check(locked, `a PowerShell (PID ${lockHolder.pid}) holds ffmpeg.exe open without sharing`)) {
        const fail = await runVerbatim(setup, installerArgs({ launch: true, dir: id.installDir }), 120_000, bridgeEnv);
        check(fail.code === 3, `/S /LAUNCH=1 with ffmpeg.exe locked exits 3 (got ${fail.code}, ${(fail.ms / 1000).toFixed(1)} s)`);
        check(pid5b === undefined || (await waitFor(() => !alive(pid5b), 10)), `the Bridge of step 5b (PID ${pid5b}) was stopped by the failed install`);
        const back = await waitFor(() => bridgeProcesses().find((x) => sameFolder(x.path, id.installDir) && x.pid !== pid5b), 30);
        check(back !== undefined && back !== null, '.onInstFailed started the old Bridge again from the install folder');
        check((await waitForHealth(id.port, 60)) !== null, `the old Bridge answers /health on ${id.port} again`);
        check(decoy.exitCode === null && alive(decoy.pid) && (await answers(DECOY_PORT)), 'the decoy survived the failed install');
        check(owners.every(alive), "the owner's Bridge survived the failed install");
      }
      stopPid(lockHolder.pid); // ours: the lock holder, by PID
      await waitFor(() => !alive(lockHolder.pid), 10);
      lockHolder = null;
      if (locked) {
        // the files can only be hashed once the lock is gone
        checkFiles(id, 'failed install');
        checkUninstallEntry(id, version, 'failed install');
      }
    } else skip('step 5c (failed install with a locked ffmpeg.exe): pass --failure-path');

    // 6. Upgrade with the options off; it also has to stop the Bridge the installer started
    const off = await runVerbatim(setup, installerArgs({ desktop: false, autostart: false, dir: id.installDir }), 120_000, bridgeEnv);
    check(!bridgeProcesses().some((p) => sameFolder(p.path, id.installDir)), 'no Bridge runs from the install folder after the options-off upgrade (the one the installer started was stopped)');
    check(off.code === 0, `upgrade /DESKTOP=0 /AUTOSTART=0 exits 0 (got ${off.code})`);
    checkShortcuts(id, f, origin, { desktop: false, autostart: false }, 'options off');

    // 7. Start again, from the command line the Run value had
    const pid2 = runCommand ? await startBridge({ command: runCommand }) : await startBridge({ lnk });
    check(pid2 !== undefined, `Bridge starts again from ${runCommand ? 'the Run command line' : 'the shortcut'}`);
    check((await waitForHealth(id.port, 60)) !== null, `/health answers on ${id.port} again`);
    // Windows keeps its own "disabled" mark for Run entries; the uninstaller has to remove it.
    execFileSync('reg.exe', ['add', APPROVED_KEY, '/v', id.appName, '/t', 'REG_BINARY', '/d', '020000000000000000000000', '/f'], { stdio: 'ignore', windowsHide: true });

    // 8. Uninstall. The uninstaller copies itself to %TEMP% and returns at once.
    const un = await runVerbatim(win.join(id.installDir, 'uninstall.exe'), purge ? ['/S', '/PURGE'] : ['/S'], 30_000);
    check(un.code === 0 && un.ms < 15_000, `uninstall.exe /S${purge ? ' /PURGE' : ''} returns at once with 0 (got ${un.code} after ${(un.ms / 1000).toFixed(1)} s)`);
    const gone = await waitFor(() => regQuery(uninstallKey) === null && !fs.existsSync(id.installDir), 30);
    installed = !gone;
    check(gone !== null, 'within 30 s the uninstall key and the install folder are gone');
    check(pid2 === undefined || !alive(pid2), 'the installed Bridge was stopped by the uninstaller');
    check(!bridgeProcesses().some((p) => sameFolder(p.path, id.installDir)), 'no process runs from the install folder');
    check(!fs.existsSync(win.join(f.programs, id.appName)), 'Start menu folder is gone');
    check(!fs.existsSync(win.join(f.desktop, `${id.appName}.lnk`)), 'desktop shortcut is gone');
    check(regValue(regValueSet(RUN_KEY), id.appName) === undefined, 'Run value is gone');
    check(regValue(regValueSet(APPROVED_KEY), id.appName) === undefined, 'StartupApproved value is gone');
    if (purge) check(!fs.existsSync(id.dataDir), `data folder ${id.dataDir} is gone (/PURGE)`);
    else check(fs.existsSync(win.join(logDir, 'marker.txt')), 'data folder is kept without /PURGE (marker still there)');
    check(decoy.exitCode === null && alive(decoy.pid) && (await answers(DECOY_PORT)), 'the decoy survived the uninstall');
    check(owners.every(alive), "the owner's Bridge survived the uninstall");

    // 9. Optional Defender scan of the setup
    const mp = win.join(process.env.ProgramFiles ?? 'C:\\Program Files', 'Windows Defender', 'MpCmdRun.exe');
    if (opts.skipDefender || !fs.existsSync(mp)) skip('Defender scan (switched off or MpCmdRun.exe not found)');
    else {
      const r = spawnSync(mp, ['-Scan', '-ScanType', '3', '-File', setup, '-DisableRemediation'], { encoding: 'utf8', timeout: 40_000, windowsHide: true });
      const text = `${r.stdout ?? ''}${r.stderr ?? ''}`;
      if (r.status === 2) check(false, 'Defender finds no threat in the setup (exit 2)');
      else if (r.status === 0) check(true, 'Defender finds no threat in the setup');
      else skip(`Defender scan unavailable (${r.error ? r.error.code : `exit ${r.status}`}${/denied|0x80070005/i.test(text) ? ', access denied' : ''})`);
    }
  } finally {
    // 10. Cleanup: only what this run started, by PID
    try {
      if (lockHolder) stopPid(lockHolder.pid);
      if (waiter && alive(waiter.pid)) stopPid(waiter.pid);
      stopOurs(); // the decoy and any test Bridge: found by PID and folder, never by name
      if (installed || regQuery(uninstallKey) !== null) await uninstallLeftover(purge);
      stopOurs();
      regDelete(APPROVED_KEY, id.appName);
      if (id.name === 'check') fs.rmSync(id.dataDir, { recursive: true, force: true });
      fs.rmSync(decoyDir, { recursive: true, force: true });
      check(owners.every(alive), `the owner's Bridge PIDs (${owners.join(', ') || 'none'}) are still alive at the end`);
    } catch (e) {
      check(false, `cleanup failed: ${e.message}`);
    }
    console.log(`took ${((Date.now() - t0) / 1000).toFixed(0)} s`);
  }
}

const USAGE = `usage: node installer-check-win.mjs <setup.exe> --origins <list> [--identity check|release] [--purge] [--skip-defender] [--failure-path]`;

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
    if (opts.help) {
      console.log(USAGE);
      process.exit(0);
    }
    assertIdentityAllowed(opts.identity, process.env);
    if (!fs.existsSync(opts.setup)) throw new Error(`${opts.setup} does not exist`);
  } catch (e) {
    console.error(`${e.message}\n${USAGE}`);
    process.exit(2);
  }
  try {
    await main(opts);
  } catch (e) {
    check(false, e.message);
  }
  console.log(failed ? `${failed} check(s) failed` : 'all checks passed');
  process.exit(failed ? 1 : 0);
}
