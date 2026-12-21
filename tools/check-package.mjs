// Checks a Windows package: node tools/check-package.mjs <zip> --origins <list>
// Unpacks it into a fresh temporary folder and prints every problem. Exit 1 when there is any.
// An empty --origins means a dev package (named -dev, with Studio's dev server compiled in).
// The hashes of ffmpeg.exe and its license come from the justfile.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { DEV_ORIGINS, PACKAGE_FILES, checkOrigins, peInfo, sha256, sha256File } from './package-common.mjs';
import { readPinsFile } from './pins.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const NAME = /^moonbase-bridge-(\d+\.\d+\.\d+[\w.+-]*?)-windows-x64(-dev)?\.zip$/;
const CRT = [/^vcruntime/, /^msvcp/, /^api-ms-win-crt-/];

// Returns the list of problems; empty means the package is good.
export function checkPackage({ zip, origins, pins = readPinsFile(path.join(root, 'justfile')), noticesFile = path.join(root, 'THIRD-PARTY-NOTICES.txt'), licenseFiles = { 'LICENSE-MIT.txt': path.join(root, 'LICENSE-MIT'), 'LICENSE-APACHE.txt': path.join(root, 'LICENSE-APACHE') } }) {
  const found = [];
  const bad = (msg) => found.push(msg);
  const base = path.basename(zip);
  const m = base.match(NAME);
  if (!m) return [`${base}: the name is not moonbase-bridge-<version>-windows-x64[-dev].zip`];
  const [, version, dev] = m;
  const folder = base.replace(/\.zip$/, '');
  const real = origins !== '';
  if (real === Boolean(dev)) bad(real ? 'a real package must not be named -dev' : 'a dev package must be named -dev');
  if (real) {
    try {
      checkOrigins(origins);
    } catch (e) {
      bad(`origins: ${e.message}`);
    }
  }
  const wanted = real ? origins : DEV_ORIGINS;

  const listing = execFileSync('unzip', ['-Z1', zip], { encoding: 'utf8' }).split('\n').filter((f) => f && !f.endsWith('/'));
  const expected = PACKAGE_FILES.map((f) => `${folder}/${f}`);
  for (const f of expected) if (!listing.includes(f)) bad(`missing file: ${f}`);
  for (const f of listing) if (!expected.includes(f)) bad(`unexpected entry: ${f}`);
  if (listing.some((f) => f.split('/')[0] !== folder)) bad(`not everything is inside the folder ${folder}`);

  const sumFile = `${zip}.sha256`;
  if (!existsSync(sumFile)) bad(`${base}.sha256 is missing`);
  else if (readFileSync(sumFile, 'utf8') !== `${sha256File(zip)}  ${base}\n`) bad(`${base}.sha256 does not match the zip`);

  const tmp = mkdtempSync(path.join(os.tmpdir(), 'check-package-'));
  try {
    execFileSync('unzip', ['-q', zip, '-d', tmp]);
    const file = (f) => path.join(tmp, folder, f);
    const has = (f) => existsSync(file(f));
    const read = (f) => readFileSync(file(f));

    if (has('SHA256SUMS')) {
      const listed = new Map();
      for (const line of read('SHA256SUMS').toString().split('\n').filter(Boolean)) {
        const sum = line.match(/^([0-9a-f]{64})  (.+)$/);
        if (sum) listed.set(sum[2], sum[1]);
        else bad(`SHA256SUMS: bad line "${line}"`);
      }
      for (const f of PACKAGE_FILES.filter((x) => x !== 'SHA256SUMS')) {
        if (!listed.has(f)) bad(`SHA256SUMS does not cover ${f}`);
        else if (has(f) && listed.get(f) !== sha256(read(f))) bad(`SHA256SUMS does not match ${f}`);
      }
      for (const f of listed.keys()) if (!PACKAGE_FILES.includes(f) || f === 'SHA256SUMS') bad(`SHA256SUMS lists ${f}`);
    }

    if (has('moonbase-bridge.exe')) {
      const exe = read('moonbase-bridge.exe');
      try {
        const info = peInfo(exe);
        if (info.machine !== 0x8664) bad(`moonbase-bridge.exe is not x64 (machine 0x${info.machine.toString(16)})`);
        if (info.subsystem !== 2) bad(`moonbase-bridge.exe has subsystem ${info.subsystem}, not 2 (no console)`);
        for (const dll of info.imports) {
          if (CRT.some((re) => re.test(dll))) bad(`moonbase-bridge.exe imports ${dll}: link the CRT statically (+crt-static)`);
        }
      } catch (e) {
        bad(`moonbase-bridge.exe: ${e.message}`);
      }
      const text = exe.toString('latin1');
      if (!text.includes(wanted)) bad(`moonbase-bridge.exe does not contain the origins ${wanted}`);
      if (real && text.includes('http://localhost:3000')) bad('moonbase-bridge.exe contains http://localhost:3000 in a real package');
      if (text.includes('/home/')) bad(`moonbase-bridge.exe contains a home path: ${text.match(/[ -~]{0,30}\/home\/[ -~]{0,60}/)?.[0]}`);
    }

    if (has('ffmpeg.exe') && sha256(read('ffmpeg.exe')) !== pins.ffmpeg_win_exe_sha256) bad('ffmpeg.exe is not the pinned build (SHA-256)');
    if (has('licenses/FFmpeg-LICENSE.txt') && sha256(read('licenses/FFmpeg-LICENSE.txt')) !== pins.ffmpeg_win_license_sha256) {
      bad('licenses/FFmpeg-LICENSE.txt is not the pinned license (SHA-256)');
    }
    if (has('licenses/Rust-COPYRIGHT-library.html') && read('licenses/Rust-COPYRIGHT-library.html').length === 0) bad('licenses/Rust-COPYRIGHT-library.html is empty');

    if (has('THIRD-PARTY-NOTICES.txt')) {
      const notices = read('THIRD-PARTY-NOTICES.txt');
      if (!notices.equals(readFileSync(noticesFile))) bad('THIRD-PARTY-NOTICES.txt differs from the file in the repository');
      const text = notices.toString();
      for (const part of ['\n1. FFmpeg\n', '\n2. Chromium\n', 'The Inter Project Authors', 'The Roboto Project Authors', 'The Arimo Project Authors', '\n5. Crates whose package has no license file\n', '\n6. Rust crates\n']) {
        if (!text.includes(part)) bad(`THIRD-PARTY-NOTICES.txt has no ${JSON.stringify(part.trim())}`);
      }
    }

    for (const [name, repoFile] of Object.entries(licenseFiles)) {
      if (has(name) && !read(name).equals(readFileSync(repoFile))) bad(`${name} differs from the file in the repository`);
    }

    if (has('README.txt')) {
      const readme = read('README.txt').toString();
      if (!readme.includes(version)) bad(`README.txt does not name the version ${version}`);
      for (const origin of wanted.split(',')) {
        if (!readme.includes(origin)) bad(`README.txt does not name the origin ${origin}`);
      }
      if (readme.includes('{{')) bad(`README.txt has an unfilled placeholder: ${readme.match(/\{\{[^}]*\}\}/)?.[0] ?? '{{'}`);
    }

    if (has('stop-bridge.cmd')) {
      const cmd = read('stop-bridge.cmd').toString('latin1');
      if (!cmd.includes('\r\n') || /(^|[^\r])\n/.test(cmd)) bad('stop-bridge.cmd must have CRLF line endings');
      if (!cmd.includes('%~dp0')) bad('stop-bridge.cmd does not use %~dp0 (the folder of the script)');
      if (!cmd.includes('ExecutablePath')) bad('stop-bridge.cmd does not compare ExecutablePath');
      if (/\/IM/i.test(cmd)) bad('stop-bridge.cmd uses /IM (it would stop Bridge from every folder)');
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
  return found;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const at = args.indexOf('--origins');
  const zip = args.find((a) => a !== '--origins' && a !== args[at + 1]);
  if (!zip || at < 0 || args[at + 1] === undefined) {
    console.error('usage: node tools/check-package.mjs <zip> --origins <list>');
    process.exit(2);
  }
  const problems = checkPackage({ zip, origins: args[at + 1] });
  for (const p of problems) console.error(`check-package: ${p}`);
  if (problems.length) process.exit(1);
  console.log(`${path.basename(zip)}: ok`);
}
