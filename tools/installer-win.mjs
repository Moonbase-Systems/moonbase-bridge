// Builds the Windows installer with NSIS (makensis, on Linux):
//   node tools/installer-win.mjs --origins <list> --out <dir> [--zip <zip>] [--check-identity]
//   --origins ''        the dev installer (named -dev, works only with localhost:3000)
//   --zip <zip>         the package to install; default <out>/moonbase-bridge-<version>-windows-x64[-dev].zip
//   --check-identity    the test variant (own uninstall key, folders and port); written to <out>/installer-check
// Output: moonbase-bridge-<version>-windows-x64[-dev]-setup.exe and the same name + .sha256 (not for the test variant).
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { checkInstaller } from './check-installer.mjs';
import { checkPackage } from './check-package.mjs';
import { LEGACY_FILES, NSIS_PIN, filesNsh, installerName, makensisDefines } from './installer-common.mjs';
import { PACKAGE_FILES, checkOrigins, sha256File } from './package-common.mjs';
import { readVersion } from './package-win.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const NSI = path.join(root, 'packaging/windows/installer/installer.nsi');

// Throws unless makensis, the nsis package and the stub are the pinned ones.
export function verifyNsis(pin = NSIS_PIN) {
  const makensis = execFileSync('makensis', ['-VERSION'], { encoding: 'utf8' }).trim();
  if (makensis !== pin.version) throw new Error(`makensis is ${makensis}, expected ${pin.version}`);
  const deb = execFileSync('dpkg-query', ['-W', '-f=${Version}', 'nsis'], { encoding: 'utf8' }).trim();
  if (deb !== pin.deb) throw new Error(`the nsis package is ${deb}, expected ${pin.deb} (sudo apt-get install nsis=${pin.deb})`);
  if (!/^[0-9a-f]{64}$/.test(pin.stubSha256)) throw new Error('NSIS_PIN.stubSha256 is not set');
  const stub = sha256File(pin.stubPath);
  if (stub !== pin.stubSha256) throw new Error(`${pin.stubPath} has SHA-256 ${stub}, expected ${pin.stubSha256}`);
}

// Builds <outDir>/<name>-setup.exe from an unpacked package folder and returns its path.
// Does not check the package (the CLI does) and writes no .sha256.
export function buildInstaller({ packageDir, version, dev = false, check = false, origins, outDir, compressor, checkPin = true }) {
  if (checkPin) verifyNsis();
  for (const f of PACKAGE_FILES) if (!existsSync(path.join(packageDir, f))) throw new Error(`${packageDir} has no ${f}`);
  mkdirSync(outDir, { recursive: true });
  const setup = path.join(outDir, installerName({ version, dev }));
  rmSync(setup, { force: true });
  const tmp = mkdtempSync(path.join(os.tmpdir(), 'installer-win-'));
  try {
    const filesNshPath = path.join(tmp, 'files.nsh');
    writeFileSync(filesNshPath, filesNsh(PACKAGE_FILES, LEGACY_FILES));
    const defines = makensisDefines({ version, dev, check, origins, packageDir: path.resolve(packageDir), outFile: path.resolve(setup), filesNshPath, compressor });
    try {
      execFileSync('makensis', ['-INPUTCHARSET', 'UTF8', '-WX', '-V2', ...defines, NSI], { cwd: root, encoding: 'utf8', stdio: 'pipe' });
    } catch (e) {
      throw new Error(`makensis failed:\n${e.stdout ?? ''}${e.stderr ?? ''}`.trimEnd());
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
  return setup;
}

const ZIP_NAME = /^moonbase-bridge-(\d+\.\d+\.\d+[\w.+-]*?)-windows-x64(-dev)?\.zip$/;

function buildFromCli({ origins, out, zip, check }) {
  const dev = origins === '';
  if (!dev) checkOrigins(origins);
  const version = readVersion(readFileSync(path.join(root, 'Cargo.toml'), 'utf8'));
  zip = path.resolve(zip ?? path.join(out, `moonbase-bridge-${version}-windows-x64${dev ? '-dev' : ''}.zip`));
  const m = path.basename(zip).match(ZIP_NAME);
  if (!m) throw new Error(`${path.basename(zip)}: the name is not moonbase-bridge-<version>-windows-x64[-dev].zip`);
  if (Boolean(m[2]) !== dev) throw new Error(`${path.basename(zip)} does not fit --origins '${origins}'`);

  const problems = checkPackage({ zip, origins });
  if (problems.length) throw new Error(`the package is bad:\n${problems.map((p) => `  ${p}`).join('\n')}`);

  const tmp = mkdtempSync(path.join(os.tmpdir(), 'installer-win-zip-'));
  try {
    execFileSync('unzip', ['-q', zip, '-d', tmp]);
    const outDir = check ? path.join(out, 'installer-check') : out;
    const setup = buildInstaller({ packageDir: path.join(tmp, path.basename(zip, '.zip')), version: m[1], dev, check, origins, outDir });
    if (!check) writeFileSync(`${setup}.sha256`, `${sha256File(setup)}  ${path.basename(setup)}\n`);
    const found = checkInstaller({ setup, zip, origins, check });
    if (found.length) throw new Error(`the installer is bad:\n${found.map((p) => `  ${p}`).join('\n')}`);
    return setup;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const opt = (flag) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);
  try {
    const [origins, out] = [opt('--origins'), opt('--out')];
    if (origins === undefined || !out) throw new Error("usage: --origins <list> --out <dir> [--zip <zip>] [--check-identity]");
    const setup = buildFromCli({ origins, out: path.resolve(out), zip: opt('--zip'), check: args.includes('--check-identity') });
    console.log(setup);
  } catch (e) {
    console.error(`installer-win: ${e.message}`);
    process.exit(1);
  }
}
