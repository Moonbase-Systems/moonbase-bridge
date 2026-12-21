// Builds the Windows package: node tools/package-win.mjs --exe <exe> --ffmpeg-dir <dir> --origins <list> --out <dir>
//   --origins ''         a dev package (named -dev, works only with localhost:3000)
//   --check-origins <l>  only checks a list, for the justfile and the release workflow
// Output: <out>/moonbase-bridge-<version>-windows-x64[-dev].zip and the same name + .sha256.
// The folder is made from scratch, file times are the commit date, so the same input gives the same zip.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, rmSync, utimesSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { checkPackage } from './check-package.mjs';
import { DEV_ORIGINS, checkOrigins, sha256File } from './package-common.mjs';
import { readPinsFile } from './pins.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export function readVersion(cargoToml) {
  const version = cargoToml.match(/^\[workspace\.package\][^[]*?^version = "([^"]+)"/ms)?.[1];
  if (!version) throw new Error('Cargo.toml has no workspace version');
  return version;
}

export const toCrlf = (text) => text.replace(/\r?\n/g, '\r\n');

export function fillReadme(template, { version, origins, dev }) {
  const kind = dev
    ? 'UWAGA: to pakiet deweloperski. Działa tylko ze Studio pod adresem http://localhost:3000.'
    : '';
  const kindEn = dev ? 'NOTE: this is a development package. It works only with Studio at http://localhost:3000.' : '';
  return template
    .replaceAll('{{VERSION}}', version)
    .replaceAll('{{ORIGINS}}', origins.split(',').join(', '))
    .replaceAll('{{KIND_EN}}', kindEn)
    .replaceAll('{{KIND}}', kind)
    .replace(/\n{3,}/g, '\n\n');
}

function build({ exe, ffmpegDir, origins, out }) {
  const dev = origins === '';
  if (!dev) checkOrigins(origins);
  const list = dev ? DEV_ORIGINS : origins;
  const version = readVersion(readFileSync(path.join(root, 'Cargo.toml'), 'utf8'));
  const name = `moonbase-bridge-${version}-windows-x64${dev ? '-dev' : ''}`;
  const pins = readPinsFile(path.join(root, 'justfile'));
  const date = new Date(Number(execFileSync('git', ['log', '-1', '--format=%ct'], { cwd: root, encoding: 'utf8' })) * 1000);
  const sysroot = execFileSync('rustc', ['--print', 'sysroot'], { encoding: 'utf8' }).trim();

  const dir = path.join(out, name);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(path.join(dir, 'licenses'), { recursive: true });
  const put = (to, from) => copyFileSync(from, path.join(dir, to));
  put('moonbase-bridge.exe', exe);
  put('ffmpeg.exe', path.join(ffmpegDir, 'ffmpeg.exe'));
  put('licenses/FFmpeg-LICENSE.txt', path.join(ffmpegDir, 'LICENSE.txt'));
  put('licenses/Rust-COPYRIGHT-library.html', path.join(sysroot, 'share/doc/rust/COPYRIGHT-library.html'));
  put('THIRD-PARTY-NOTICES.txt', path.join(root, 'THIRD-PARTY-NOTICES.txt'));
  put('LICENSE-MIT.txt', path.join(root, 'LICENSE-MIT'));
  put('LICENSE-APACHE.txt', path.join(root, 'LICENSE-APACHE'));
  const text = (file) => readFileSync(path.join(root, 'packaging/windows', file), 'utf8');
  writeFileSync(path.join(dir, 'stop-bridge.cmd'), toCrlf(text('stop-bridge.cmd')));
  writeFileSync(path.join(dir, 'README.txt'), fillReadme(text('README.txt'), { version, origins: list, dev }));

  const files = ['moonbase-bridge.exe', 'ffmpeg.exe', 'stop-bridge.cmd', 'README.txt', 'THIRD-PARTY-NOTICES.txt', 'LICENSE-MIT.txt', 'LICENSE-APACHE.txt', 'licenses/FFmpeg-LICENSE.txt', 'licenses/Rust-COPYRIGHT-library.html'].sort();
  writeFileSync(path.join(dir, 'SHA256SUMS'), files.map((f) => `${sha256File(path.join(dir, f))}  ${f}\n`).join(''));
  const all = [...files, 'SHA256SUMS'].sort();
  for (const f of [...all, 'licenses', '']) utimesSync(path.join(dir, f), date, date);

  const zip = path.join(out, `${name}.zip`);
  rmSync(zip, { force: true });
  execFileSync('zip', ['-X', '-9', '-D', '-q', zip, '-@'], {
    cwd: out,
    input: all.map((f) => `${name}/${f}`).join('\n') + '\n',
    env: { ...process.env, TZ: 'UTC' },
  });
  writeFileSync(`${zip}.sha256`, `${sha256File(zip)}  ${name}.zip\n`);

  const problems = checkPackage({ zip, origins: dev ? '' : origins, pins });
  for (const p of problems) console.error(`package-win: ${p}`);
  if (problems.length) process.exit(1);
  console.log(`${zip} (${all.length} files, origins ${list})`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const opt = (flag) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);
  const fail = (msg) => {
    console.error(`package-win: ${msg}`);
    process.exit(1);
  };
  try {
    if (args.includes('--check-origins')) {
      checkOrigins(opt('--check-origins'));
    } else {
      const [exe, ffmpegDir, origins, out] = ['--exe', '--ffmpeg-dir', '--origins', '--out'].map(opt);
      if (!exe || !ffmpegDir || origins === undefined || !out) fail('usage: --exe <exe> --ffmpeg-dir <dir> --origins <list> --out <dir>');
      mkdirSync(out, { recursive: true });
      build({ exe, ffmpegDir, origins, out: path.resolve(out) });
    }
  } catch (e) {
    fail(e.message);
  }
}
