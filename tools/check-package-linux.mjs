// Checks a Linux package: node tools/check-package-linux.mjs <tar.gz> --origins <list>
// Unpacks it and prints every problem. Exit 1 when there is any.
// An empty --origins means a dev package (named -dev, with Studio's dev server compiled in).
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { DEV_ORIGINS, checkOrigins, sha256, sha256File } from './package-common.mjs';
import {
  ALLOWED_LIBS,
  APP_ID,
  ARCHES,
  BINARY,
  ENGINE_LIB,
  EXECUTABLES,
  HELPER,
  ICON_SIZES,
  MAX_GLIBC,
  UNIT,
  compareVersions,
  elfInfo,
  linuxFiles,
  readTarGz,
} from './package-linux-common.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const NAME = /^moonbase-bridge-(\d+\.\d+\.\d+[\w.+-]*?)-linux-(x64|arm64)(-dev)?\.tar\.gz$/;
const HOME_PATH = /\/(?:home|root|Users)\/[\w.-]+/;

// What a program alone must satisfy: Bridge, or with `name` the helper that shows web pages.
export function checkBinary(binary, { arch, origins, name = BINARY }) {
  const found = [];
  const bad = (msg) => found.push(`${name}: ${msg}`);
  let info;
  try {
    info = elfInfo(binary);
  } catch (e) {
    bad(e.message);
    return { found, info };
  }
  if (info.machine !== ARCHES[arch].machine) bad(`is not ${arch} (machine ${info.machine})`);
  if (info.interpreter !== ARCHES[arch].interpreter) bad(`wants the loader "${info.interpreter}"`);
  const helper = name === HELPER;
  if (helper && info.needed[0] !== ENGINE_LIB) bad(`asks for ${info.needed[0]} before ${ENGINE_LIB}`);
  for (const lib of info.needed) {
    if (!ALLOWED_LIBS.has(lib) && !(helper && lib === ENGINE_LIB)) bad(`needs ${lib}, which is not on the list of allowed libraries`);
  }
  if (info.runPaths.length) bad(`has a run path: ${info.runPaths.join(', ')}`);
  if (compareVersions(info.glibc, MAX_GLIBC) > 0) bad(`needs glibc ${info.glibc}, newer than ${MAX_GLIBC}`);
  if (info.symbols) bad('still has its symbol table (not stripped)');
  const text = binary.toString('latin1');
  const wanted = origins === '' ? DEV_ORIGINS : origins;
  if (!helper && !text.includes(wanted)) bad(`does not contain the origins ${wanted}`);
  if (origins !== '' && text.includes('http://localhost:3000')) bad('contains http://localhost:3000 in a real package');
  const home = text.match(HOME_PATH);
  if (home) bad(`contains a home path: ${home[0]}`);
  return { found, info };
}

// Returns the list of problems; empty means the package is good.
export function checkLinuxPackage({
  tar,
  origins,
  repo = {
    'THIRD-PARTY-NOTICES.txt': path.join(root, 'THIRD-PARTY-NOTICES.txt'),
    'LICENSE-MIT.txt': path.join(root, 'LICENSE-MIT'),
    'LICENSE-APACHE.txt': path.join(root, 'LICENSE-APACHE'),
    [UNIT]: path.join(root, 'docs', UNIT),
  },
}) {
  const found = [];
  const bad = (msg) => found.push(msg);
  const base = path.basename(tar);
  const m = base.match(NAME);
  if (!m) return [`${base}: the name is not moonbase-bridge-<version>-linux-{x64,arm64}[-dev].tar.gz`];
  const [, version, arch, dev] = m;
  const wantedFiles = linuxFiles(arch);
  const folder = base.replace(/\.tar\.gz$/, '');
  const real = origins !== '';
  if (real === Boolean(dev)) bad(real ? 'a real package must not be named -dev' : 'a dev package must be named -dev');
  if (real) {
    try {
      checkOrigins(origins);
    } catch (e) {
      bad(`origins: ${e.message}`);
    }
  }

  const sumFile = `${tar}.sha256`;
  if (!existsSync(sumFile)) bad(`${base}.sha256 is missing`);
  else if (readFileSync(sumFile, 'utf8') !== `${sha256File(tar)}  ${base}\n`) bad(`${base}.sha256 does not match the archive`);

  let entries;
  try {
    entries = readTarGz(readFileSync(tar));
  } catch (e) {
    return [...found, `${base}: cannot unpack: ${e.message}`];
  }
  const files = new Map();
  for (const e of entries) {
    const inside = e.name.startsWith(`${folder}/`) && !e.name.split('/').includes('..');
    if (!inside) bad(`not inside the folder ${folder}: ${e.name}`);
    if (e.uid !== 0 || e.gid !== 0) bad(`${e.name} is owned by ${e.uid}:${e.gid}, not 0:0`);
    if (e.mtime !== entries[0].mtime) bad(`${e.name} has its own time`);
    const file = e.name.slice(folder.length + 1);
    if (e.type === '0' && inside) {
      files.set(file, e.data);
      const mode = EXECUTABLES.has(file) ? 0o755 : 0o644;
      if (e.mode !== mode) bad(`${file} has mode ${e.mode.toString(8)}, not ${mode.toString(8)}`);
    } else if (e.type !== '5') bad(`unexpected kind of entry: ${e.name}`);
    else if (e.mode !== 0o755) bad(`${e.name} has mode ${e.mode.toString(8)}, not 755`);
  }
  const names = entries.map((e) => e.name);
  if (names.some((n, i) => i > 0 && !(names[i - 1] < n))) bad('the entries are not sorted');
  for (const f of wantedFiles) if (!files.has(f)) bad(`missing file: ${f}`);
  for (const f of files.keys()) if (!wantedFiles.includes(f)) bad(`unexpected file: ${f}`);
  const text = (f) => files.get(f)?.toString() ?? '';

  if (files.has('SHA256SUMS')) {
    const listed = new Map(
      text('SHA256SUMS')
        .split('\n')
        .filter(Boolean)
        .map((line) => [line.slice(66), line.slice(0, 64)]),
    );
    for (const f of wantedFiles.filter((x) => x !== 'SHA256SUMS')) {
      if (!listed.has(f)) bad(`SHA256SUMS does not cover ${f}`);
      else if (files.has(f) && listed.get(f) !== sha256(files.get(f))) bad(`SHA256SUMS does not match ${f}`);
    }
    for (const f of listed.keys()) if (!wantedFiles.includes(f) || f === 'SHA256SUMS') bad(`SHA256SUMS lists ${f}`);
  }

  let info;
  if (files.has(BINARY)) {
    const result = checkBinary(files.get(BINARY), { arch, origins });
    found.push(...result.found);
    info = result.info;
  }

  if (files.has(HELPER)) found.push(...checkBinary(files.get(HELPER), { arch, origins, name: HELPER }).found);

  if (files.has('install.sh')) {
    const script = text('install.sh');
    if (!script.startsWith('#!/bin/sh\n')) bad('install.sh does not start with #!/bin/sh');
    if (script.includes('\r')) bad('install.sh has CR line endings');
    for (const [key, value] of [['VERSION', version], ['ARCH', arch], ['GLIBC', info?.glibc]]) {
      const set = script.match(new RegExp(`^${key}='([^']*)'$`, 'm'))?.[1];
      if (value !== undefined && set !== value) bad(`install.sh has ${key}='${set}', not '${value}'`);
    }
  }

  const desktop = text(`${APP_ID}.desktop`);
  if (files.has(`${APP_ID}.desktop`)) {
    for (const line of ['[Desktop Entry]', 'Exec=moonbase-bridge', `Icon=${APP_ID}`]) {
      if (!desktop.split('\n').includes(line)) bad(`${APP_ID}.desktop has no line ${line}`);
    }
  }
  for (const n of ICON_SIZES) {
    const png = files.get(`icons/${n}x${n}/${APP_ID}.png`);
    if (png && !(png.toString('latin1', 1, 4) === 'PNG' && png.readUInt32BE(16) === n && png.readUInt32BE(20) === n)) {
      bad(`icons/${n}x${n}/${APP_ID}.png is not a ${n}x${n} PNG`);
    }
  }

  for (const [name, file] of Object.entries(repo)) {
    if (files.has(name) && !files.get(name).equals(readFileSync(file))) bad(`${name} differs from the file in the repository`);
  }
  if (files.has('licenses/Rust-COPYRIGHT-library.html') && files.get('licenses/Rust-COPYRIGHT-library.html').length === 0) {
    bad('licenses/Rust-COPYRIGHT-library.html is empty');
  }
  if (files.has('THIRD-PARTY-NOTICES.txt')) {
    const notices = text('THIRD-PARTY-NOTICES.txt');
    for (const part of ['\n2. Chromium\n', 'The Inter Project Authors', '\n6. Rust crates\n', ' ashpd ', ' ksni ', ' pipewire ', 'v4l2-sys-mit ']) {
      if (!notices.includes(part)) bad(`THIRD-PARTY-NOTICES.txt has no ${JSON.stringify(part.trim())}`);
    }
  }

  if (files.has('README.txt')) {
    const readme = text('README.txt');
    if (!readme.includes(version)) bad(`README.txt does not name the version ${version}`);
    for (const origin of (real ? origins : DEV_ORIGINS).split(',')) {
      if (!readme.includes(origin)) bad(`README.txt does not name the origin ${origin}`);
    }
    if (readme.includes('{{')) bad('README.txt has an unfilled placeholder');
  }
  for (const f of ['install.sh', 'README.txt', `${APP_ID}.desktop`, UNIT]) {
    const home = text(f).match(HOME_PATH);
    if (home) bad(`${f} contains a home path: ${home[0]}`);
  }
  return found;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const at = args.indexOf('--origins');
  const tar = args.find((a) => a !== '--origins' && a !== args[at + 1]);
  if (!tar || at < 0 || args[at + 1] === undefined) {
    console.error('usage: node tools/check-package-linux.mjs <tar.gz> --origins <list>');
    process.exit(2);
  }
  const problems = checkLinuxPackage({ tar, origins: args[at + 1] });
  for (const p of problems) console.error(`check-package-linux: ${p}`);
  if (problems.length) process.exit(1);
  console.log(`${path.basename(tar)}: ok`);
}
