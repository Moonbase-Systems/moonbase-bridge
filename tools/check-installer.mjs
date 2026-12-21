// Checks a Windows installer: node tools/check-installer.mjs <setup.exe> --origins <list> [--zip <zip>] [--check-identity]
// Needs 7z. Prints every problem; exit 1 when there is any. An empty --origins means a dev installer.
// The zip it compares with is --zip, or the package zip beside the setup.exe (or in the folder above it).
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { SETUP_NAME, identity, parse7zListing, studioUrl } from './installer-common.mjs';
import { checkOrigins, sha256File } from './package-common.mjs';

const utf16 = (s) => Buffer.from(s, 'utf16le');

// The value of a version resource entry ("FileVersion" ...): the key, padding, then the value, all UTF-16LE.
function hasVersionValue(buf, key, value) {
  for (let at = buf.indexOf(utf16(`${key}\0`)); at >= 0; at = buf.indexOf(utf16(`${key}\0`), at + 1)) {
    let p = at + (key.length + 1) * 2;
    while (buf[p] === 0 && p < at + (key.length + 1) * 2 + 4) p++;
    if (buf.subarray(p, p + (value.length + 1) * 2).equals(utf16(`${value}\0`))) return true;
  }
  return false;
}

// Problems seen in the bytes of a setup.exe alone.
export function checkExeImage(buf, { version }) {
  const found = [];
  if (buf.toString('latin1', 0, 2) !== 'MZ') found.push('not a Windows program (no MZ header)');
  const text = buf.toString('latin1');
  if (!text.includes('asInvoker')) found.push('the manifest does not ask for asInvoker');
  for (const level of ['requireAdministrator', 'highestAvailable']) {
    if (text.includes(level)) found.push(`the manifest asks for ${level}; the installer must run as the user`);
  }
  for (const key of ['FileVersion', 'ProductVersion']) {
    if (!hasVersionValue(buf, key, version)) found.push(`the version resource has no ${key} ${version}`);
  }
  return found;
}

// Problems in the script 7z restores from the installer ([NSIS].nsi).
export function checkNsiScript(text, { appId, studioUrl: url }) {
  const found = [];
  if (/HKLM|HKEY_LOCAL_MACHINE/.test(text)) found.push('the installer writes to HKLM');
  if (!text.includes(`Uninstall\\${appId}`)) found.push(`the installer has no uninstall key ${appId}`);
  if (!text.includes(url)) found.push(`the installer does not know the Studio address ${url}`);
  return found;
}

// expected and actual: Map of relative path -> Buffer.
export function comparePayload(expected, actual) {
  const found = [];
  for (const [f, data] of expected) {
    if (!actual.has(f)) found.push(`missing from the installer: ${f}`);
    else if (!actual.get(f).equals(data)) found.push(`differs from the zip: ${f}`);
  }
  for (const f of actual.keys()) if (!expected.has(f)) found.push(`not in the zip: ${f}`);
  return found;
}

// Files of an unpacked folder: Map of relative path (with /) -> Buffer.
function readTree(dir, keep = () => true) {
  const out = new Map();
  const walk = (d) => {
    for (const name of readdirSync(d)) {
      const full = path.join(d, name);
      const rel = path.relative(dir, full).split(path.sep).join('/');
      if (statSync(full).isDirectory()) walk(full);
      else if (keep(rel)) out.set(rel, readFileSync(full));
    }
  };
  walk(dir);
  return out;
}

// What the installer copies: not NSIS's own files and not the uninstaller.
export const isPayload = (p) => !p.startsWith('$') && p !== '[NSIS].nsi' && path.posix.basename(p).toLowerCase() !== 'uninstall.exe';

function findZip(setup, version, dev) {
  const name = `moonbase-bridge-${version}-windows-x64${dev ? '-dev' : ''}.zip`;
  return [path.dirname(setup), path.dirname(path.dirname(setup))].map((d) => path.join(d, name)).find((f) => existsSync(f));
}

// Returns the list of problems; empty means the installer is good.
export function checkInstaller({ setup, zip, origins, check = false, sevenZip = '7z' }) {
  const found = [];
  const bad = (msg) => found.push(msg);
  const base = path.basename(setup);
  const m = base.match(SETUP_NAME);
  if (!m) return [`${base}: the name is not moonbase-bridge-<version>-windows-x64[-dev]-setup.exe`];
  const [, version, dev] = m;
  const real = origins !== '';
  if (real === Boolean(dev)) bad(real ? 'a real installer must not be named -dev' : 'a dev installer must be named -dev');
  if (real) {
    try {
      checkOrigins(origins);
    } catch (e) {
      bad(`origins: ${e.message}`);
    }
  }

  const sumFile = `${setup}.sha256`;
  if (!check) {
    if (!existsSync(sumFile)) bad(`${base}.sha256 is missing`);
    else if (readFileSync(sumFile, 'utf8') !== `${sha256File(setup)}  ${base}\n`) bad(`${base}.sha256 does not match the installer`);
  }

  found.push(...checkExeImage(readFileSync(setup), { version }));

  const reference = zip ?? findZip(setup, version, Boolean(dev));
  if (!reference || !existsSync(reference)) {
    bad('the package zip to compare with is missing (pass --zip)');
    return found;
  }
  const tmp = mkdtempSync(path.join(os.tmpdir(), 'check-installer-'));
  try {
    const zipDir = path.join(tmp, 'zip');
    const setupDir = path.join(tmp, 'setup');
    execFileSync('unzip', ['-q', reference, '-d', zipDir]);
    const folders = readdirSync(zipDir);
    const expected = folders.length === 1 ? readTree(path.join(zipDir, folders[0])) : new Map();
    if (!expected.size) bad(`${path.basename(reference)} does not hold one folder of files`);

    const listing = parse7zListing(execFileSync(sevenZip, ['l', '-slt', setup], { encoding: 'utf8', maxBuffer: 1 << 26 }));
    execFileSync(sevenZip, ['x', '-y', '-bd', `-o${setupDir}`, setup], { stdio: 'pipe' });
    const names = new Set(listing.filter((e) => !e.folder && isPayload(e.path)).map((e) => e.path));
    const actual = readTree(setupDir, (rel) => names.has(rel));
    for (const n of names) if (!actual.has(n)) bad(`7z listed ${n} but did not extract it`);
    found.push(...comparePayload(expected, actual));

    const script = path.join(setupDir, '[NSIS].nsi');
    if (existsSync(script)) {
      const raw = readFileSync(script);
      const text = raw.includes(0) ? raw.toString('utf16le') : raw.toString('utf8');
      found.push(...checkNsiScript(text, { appId: identity({ dev: Boolean(dev), check }).APP_ID, studioUrl: studioUrl({ dev: Boolean(dev), origins: real ? origins : '' }) }));
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
  return found;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const opt = (flag) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);
  const origins = opt('--origins');
  const setup = args.find((a, i) => !a.startsWith('--') && !['--origins', '--zip'].includes(args[i - 1]));
  if (!setup || origins === undefined) {
    console.error('usage: node tools/check-installer.mjs <setup.exe> --origins <list> [--zip <zip>] [--check-identity]');
    process.exit(2);
  }
  const problems = checkInstaller({ setup, zip: opt('--zip'), origins, check: args.includes('--check-identity') });
  for (const p of problems) console.error(`check-installer: ${p}`);
  if (problems.length) process.exit(1);
  console.log(`${path.basename(setup)}: ok`);
}
