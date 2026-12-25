// Builds a Linux package: node tools/package-linux.mjs --exe <binary> [--helper <binary>] --origins <list> --out <dir>
//   --origins ''         a dev package (named -dev, works only with localhost:3000)
//   --check-origins <l>  only checks a list, for the justfile
//   --helper             the program that shows web pages: needed for x64, refused for arm64
// The architecture and the needed glibc are read from the binary.
// Output: <out>/moonbase-bridge-<version>-linux-{x64,arm64}[-dev].tar.gz and the same name + .sha256.
// Sorted names, fixed owner, the commit date as every time: the same input gives the same archive.
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { checkLinuxPackage } from './check-package-linux.mjs';
import { DEV_ORIGINS, checkOrigins, sha256, sha256File } from './package-common.mjs';
import {
  APP_ID,
  ARCHES,
  BINARY,
  EXECUTABLES,
  HELPER,
  HELPER_ARCH,
  ICON_SIZES,
  UNIT,
  elfInfo,
  icoPng,
  linuxFiles,
  tarGz,
} from './package-linux-common.mjs';
import { fillReadme, readVersion } from './package-win.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export function fillScript(template, { version, arch, glibc }) {
  return template.replace('{{VERSION}}', version).replace('{{ARCH}}', arch).replace('{{GLIBC}}', glibc);
}

export function archOf(machine) {
  const arch = Object.keys(ARCHES).find((a) => ARCHES[a].machine === machine);
  if (!arch) throw new Error(`the binary is for an unknown machine (${machine})`);
  return arch;
}

// The files of a package as a Map from the path inside its folder to the content.
export function packageFiles({ exe, helper, origins, version, sysroot }) {
  const binary = readFileSync(exe);
  const info = elfInfo(binary);
  const arch = archOf(info.machine);
  if ((arch === HELPER_ARCH) !== Boolean(helper)) throw new Error(`a package for ${arch} ${helper ? 'has no' : 'needs'} ${HELPER}`);
  const dev = origins === '';
  const from = (...p) => readFileSync(path.join(root, ...p));
  const ico = from('packaging/icons/moonbase-bridge.ico');
  const readme = fillReadme(from('packaging/linux/README.txt').toString(), {
    version,
    origins: dev ? DEV_ORIGINS : origins,
    dev,
  }).replaceAll('{{GLIBC}}', info.glibc);
  const script = fillScript(from('packaging/linux/install.sh').toString(), { version, arch, glibc: info.glibc });
  const files = new Map([
    [BINARY, binary],
    ...(helper ? [[HELPER, readFileSync(helper)]] : []),
    ['install.sh', Buffer.from(script)],
    [`${APP_ID}.desktop`, from('packaging/linux', `${APP_ID}.desktop`)],
    [UNIT, from('docs', UNIT)],
    ...ICON_SIZES.map((n) => [`icons/${n}x${n}/${APP_ID}.png`, icoPng(ico, n)]),
    ['README.txt', Buffer.from(readme)],
    ['THIRD-PARTY-NOTICES.txt', from('THIRD-PARTY-NOTICES.txt')],
    ['LICENSE-MIT.txt', from('LICENSE-MIT')],
    ['LICENSE-APACHE.txt', from('LICENSE-APACHE')],
    ['licenses/Rust-COPYRIGHT-library.html', readFileSync(path.join(sysroot, 'share/doc/rust/COPYRIGHT-library.html'))],
  ]);
  const sums = [...files.keys()].sort().map((f) => `${sha256(files.get(f))}  ${f}\n`);
  files.set('SHA256SUMS', Buffer.from(sums.join('')));
  return { files, arch };
}

// The archive of one folder `name` with `files`.
export function archive(name, files, mtime) {
  const folders = new Set([`${name}/`]);
  for (const file of files.keys()) {
    const parts = file.split('/').slice(0, -1);
    parts.forEach((_, i) => folders.add(`${name}/${parts.slice(0, i + 1).join('/')}/`));
  }
  const entries = [
    ...[...folders].map((folder) => ({ name: folder, mode: 0o755 })),
    ...[...files].map(([file, data]) => ({ name: `${name}/${file}`, mode: EXECUTABLES.has(file) ? 0o755 : 0o644, data })),
  ];
  entries.sort((a, b) => (a.name < b.name ? -1 : 1));
  return tarGz(entries, mtime);
}

function build({ exe, helper, origins, out }) {
  const dev = origins === '';
  if (!dev) checkOrigins(origins);
  const version = readVersion(readFileSync(path.join(root, 'Cargo.toml'), 'utf8'));
  const mtime = Number(execFileSync('git', ['log', '-1', '--format=%ct'], { cwd: root, encoding: 'utf8' }));
  const sysroot = execFileSync('rustc', ['--print', 'sysroot'], { encoding: 'utf8' }).trim();
  const { files, arch } = packageFiles({ exe, helper, origins, version, sysroot });
  const name = `moonbase-bridge-${version}-linux-${arch}${dev ? '-dev' : ''}`;
  const tar = path.join(out, `${name}.tar.gz`);
  writeFileSync(tar, archive(name, files, mtime));
  writeFileSync(`${tar}.sha256`, `${sha256File(tar)}  ${name}.tar.gz\n`);

  if (linuxFiles(arch).length !== files.size) throw new Error('the list of files does not match what was packed');
  const problems = checkLinuxPackage({ tar, origins });
  for (const p of problems) console.error(`package-linux: ${p}`);
  if (problems.length) process.exit(1);
  console.log(`${tar} (${files.size} files, origins ${dev ? DEV_ORIGINS : origins})`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const opt = (flag) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);
  try {
    if (args.includes('--check-origins')) {
      checkOrigins(opt('--check-origins'));
    } else {
      const [exe, helper, origins, out] = ['--exe', '--helper', '--origins', '--out'].map(opt);
      if (!exe || origins === undefined || !out) throw new Error('usage: --exe <binary> [--helper <binary>] --origins <list> --out <dir>');
      mkdirSync(out, { recursive: true });
      build({ exe, helper, origins, out: path.resolve(out) });
    }
  } catch (e) {
    console.error(`package-linux: ${e.message}`);
    process.exit(1);
  }
}
