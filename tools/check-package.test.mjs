import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';

import { checkPackage } from './check-package.mjs';
import { PACKAGE_FILES, checkOrigins, peInfo, sha256 } from './package-common.mjs';
import { fillReadme, readVersion, toCrlf } from './package-win.mjs';

const tmp = mkdtempSync(path.join(os.tmpdir(), 'package-test-'));
after(() => rmSync(tmp, { recursive: true, force: true }));

const GOOD_CMD = '@echo off\nset "MBB_DIR=%~dp0"\npowershell Get-CimInstance Win32_Process ExecutablePath\n';

// A PE32+ file that imports the given DLLs: one section, the import table at its start.
function fakeExe({ imports = ['kernel32.dll'], subsystem = 2, machine = 0x8664, extra = '' }) {
  const b = Buffer.alloc(0x600);
  b.writeUInt32LE(0x40, 0x3c);
  b.write('PE\0\0', 0x40, 'latin1');
  b.writeUInt16LE(machine, 0x44);
  b.writeUInt16LE(1, 0x46);
  b.writeUInt16LE(240, 0x54);
  const opt = 0x58;
  b.writeUInt16LE(0x20b, opt);
  b.writeUInt16LE(subsystem, opt + 68);
  b.writeUInt32LE(0x1000, opt + 112 + 8);
  const sec = opt + 240;
  b.writeUInt32LE(0x1000, sec + 8);
  b.writeUInt32LE(0x1000, sec + 12);
  b.writeUInt32LE(0x200, sec + 16);
  b.writeUInt32LE(0x400, sec + 20);
  let name = 0x400 + 20 * (imports.length + 1);
  imports.forEach((dll, i) => {
    b.writeUInt32LE(0x1000 + name - 0x400, 0x400 + 20 * i + 12);
    name += b.write(dll + '\0', name, 'latin1');
  });
  return Buffer.concat([b, Buffer.from(extra, 'latin1')]);
}

const GOOD_NOTICES =
  '\n1. FFmpeg\n\n2. Chromium\nThe Inter Project Authors The Roboto Project Authors The Arimo Project Authors\n' +
  '\n5. Crates whose package has no license file\n\n6. Rust crates\n';
const ORIGIN = 'https://studio.example';
let counter = 0;

// Builds a package and returns what checkPackage needs. `afterSums` changes files once SHA256SUMS is written.
function makePackage({ origins = ORIGIN, exeOptions = {}, drop = [], add = {}, files = {}, afterSums = {}, notices = GOOD_NOTICES, zipSum = true } = {}) {
  const dev = origins === '';
  const dir = path.join(tmp, String(counter++));
  const name = `moonbase-bridge-0.1.0-windows-x64${dev ? '-dev' : ''}`;
  const shown = dev ? 'http://localhost:3000,http://127.0.0.1:3000' : origins;
  const noticesFile = path.join(dir, 'notices-in-repo.txt');
  mkdirSync(dir, { recursive: true });
  writeFileSync(noticesFile, GOOD_NOTICES);
  const licenseFiles = { 'LICENSE-MIT.txt': path.join(dir, 'license-mit-in-repo'), 'LICENSE-APACHE.txt': path.join(dir, 'license-apache-in-repo') };
  writeFileSync(licenseFiles['LICENSE-MIT.txt'], 'MIT text');
  writeFileSync(licenseFiles['LICENSE-APACHE.txt'], 'Apache text');
  const content = {
    'moonbase-bridge.exe': fakeExe({ extra: shown, ...exeOptions }),
    'ffmpeg.exe': Buffer.from('ffmpeg'),
    'stop-bridge.cmd': Buffer.from(toCrlf(GOOD_CMD)),
    'README.txt': Buffer.from(fillReadme('Bridge {{VERSION}} at {{ORIGINS}}\n{{KIND}}\n', { version: '0.1.0', origins: shown, dev })),
    'THIRD-PARTY-NOTICES.txt': Buffer.from(notices),
    'LICENSE-MIT.txt': Buffer.from('MIT text'),
    'LICENSE-APACHE.txt': Buffer.from('Apache text'),
    'licenses/FFmpeg-LICENSE.txt': Buffer.from('GPL'),
    'licenses/Rust-COPYRIGHT-library.html': Buffer.from('<html>'),
  };
  for (const [f, v] of Object.entries(files)) content[f] = Buffer.from(v);
  for (const f of drop) delete content[f];
  const sums = Object.keys(content).sort().map((f) => `${sha256(content[f])}  ${f}\n`).join('');
  content.SHA256SUMS = Buffer.from(sums);
  for (const [f, v] of Object.entries({ ...add, ...afterSums })) content[f] = Buffer.from(v);
  for (const [f, v] of Object.entries(content)) {
    mkdirSync(path.dirname(path.join(dir, name, f)), { recursive: true });
    writeFileSync(path.join(dir, name, f), v);
  }
  const zip = path.join(dir, `${name}.zip`);
  execFileSync('zip', ['-X', '-q', '-r', zip, name], { cwd: dir });
  writeFileSync(`${zip}.sha256`, `${zipSum ? sha256(execFileSync('cat', [zip])) : '0'.repeat(64)}  ${name}.zip\n`);
  const pins = { ffmpeg_win_exe_sha256: sha256('ffmpeg'), ffmpeg_win_license_sha256: sha256('GPL') };
  return { zip, origins, pins, noticesFile, licenseFiles };
}

const problems = (options, changes = {}) => checkPackage({ ...makePackage(options), ...changes });

test('the PE parser reads the imports of a hand-made file', () => {
  const info = peInfo(fakeExe({ imports: ['KERNEL32.dll', 'user32.dll'] }));
  assert.deepEqual(info, { machine: 0x8664, subsystem: 2, imports: ['kernel32.dll', 'user32.dll'] });
});

test('a good package passes', () => assert.deepEqual(problems(), []));
test('a good dev package passes', () => assert.deepEqual(problems({ origins: '' }), []));

const broken = {
  'a missing ffmpeg.exe': [{ drop: ['ffmpeg.exe'] }, /missing file: .*ffmpeg\.exe/],
  'an extra file': [{ add: { 'extra.txt': 'x' } }, /unexpected entry: .*extra\.txt/],
  'a byte changed after SHA256SUMS': [{ afterSums: { 'README.txt': 'changed' } }, /SHA256SUMS does not match README\.txt/],
  'a changed zip': [{ zipSum: false }, /\.sha256 does not match the zip/],
  'an import of vcruntime140.dll': [{ exeOptions: { imports: ['kernel32.dll', 'VCRUNTIME140.dll'] } }, /imports vcruntime140\.dll/],
  'an import of api-ms-win-crt-runtime': [{ exeOptions: { imports: ['api-ms-win-crt-runtime-l1-1-0.dll'] } }, /imports api-ms-win-crt-runtime/],
  'the console subsystem': [{ exeOptions: { subsystem: 3 } }, /subsystem 3, not 2/],
  'a dev origin in a real package': [{ exeOptions: { extra: `${ORIGIN} http://localhost:3000` } }, /contains http:\/\/localhost:3000/],
  'a wrong origin': [{ exeOptions: { extra: 'https://other.example' } }, /does not contain the origins https:\/\/studio\.example/],
  'a home path': [{ exeOptions: { extra: `${ORIGIN} /home/someone/.cargo/x.rs` } }, /contains a home path/],
  'a wrong machine': [{ exeOptions: { machine: 0xaa64 } }, /is not x64/],
  'stale notices': [{ notices: GOOD_NOTICES + 'old' }, /differs from the file in the repository/],
  'a missing LICENSE-MIT.txt': [{ drop: ['LICENSE-MIT.txt'] }, /missing file: .*LICENSE-MIT\.txt/],
  'a missing LICENSE-APACHE.txt': [{ drop: ['LICENSE-APACHE.txt'] }, /missing file: .*LICENSE-APACHE\.txt/],
  'a changed LICENSE-MIT.txt': [{ files: { 'LICENSE-MIT.txt': 'MIT edited' } }, /LICENSE-MIT\.txt differs from the file in the repository/],
  'a changed LICENSE-APACHE.txt': [{ files: { 'LICENSE-APACHE.txt': 'Apache edited' } }, /LICENSE-APACHE\.txt differs from the file in the repository/],
  'a notices file without the font texts': [{ notices: '\n1. FFmpeg\n' }, /has no/],
  'an unfilled placeholder': [{ files: { 'README.txt': 'Bridge 0.1.0 at https://studio.example {{ORIGINS}}' } }, /unfilled placeholder: \{\{ORIGINS\}\}/],
  'a README without the version': [{ files: { 'README.txt': 'at https://studio.example' } }, /does not name the version/],
  'LF in the .cmd': [{ files: { 'stop-bridge.cmd': GOOD_CMD } }, /CRLF/],
  'a .cmd without %~dp0': [{ files: { 'stop-bridge.cmd': toCrlf('@echo off\nExecutablePath\n') } }, /does not use %~dp0/],
  'a .cmd without ExecutablePath': [{ files: { 'stop-bridge.cmd': toCrlf('@echo off\nset d=%~dp0\n') } }, /does not compare ExecutablePath/],
  'a .cmd with /IM': [{ files: { 'stop-bridge.cmd': toCrlf(`${GOOD_CMD}taskkill /F /IM moonbase-bridge.exe\n`) } }, /uses \/IM/],
};
for (const [what, [options, expected]] of Object.entries(broken)) {
  test(`${what} fails`, () => {
    const found = problems(options);
    assert.ok(found.some((p) => expected.test(p)), `expected ${expected}, got ${JSON.stringify(found)}`);
  });
}

test('a pinned hash that does not match fails', () => {
  const pkg = makePackage();
  const found = checkPackage({ ...pkg, pins: { ...pkg.pins, ffmpeg_win_exe_sha256: '0'.repeat(64) } });
  assert.ok(found.some((p) => /ffmpeg\.exe is not the pinned build/.test(p)));
});

test('a package named -dev with real origins fails', () => {
  const pkg = makePackage({ origins: '' });
  assert.ok(checkPackage({ ...pkg, origins: ORIGIN }).some((p) => /must not be named -dev/.test(p)));
});

test('every file of a package is expected by the checker', () => {
  assert.equal(PACKAGE_FILES.length, 10);
});

test('origins that Bridge would compare wrongly are refused', () => {
  for (const origin of ['https://x.example/', 'http://x.example', 'https://x.example/app', 'https://a.example,', '', 'https://a.example,,https://b.example']) {
    assert.throws(() => checkOrigins(origin), undefined, `"${origin}"`);
  }
  assert.deepEqual(checkOrigins('https://a.example,http://localhost:3000'), ['https://a.example', 'http://localhost:3000']);
});

test('the version comes from the workspace table', () => {
  assert.equal(readVersion('[workspace]\nmembers = []\n\n[workspace.package]\nedition = "2024"\nversion = "1.2.3"\n'), '1.2.3');
  assert.throws(() => readVersion('[package]\nversion = "1.2.3"\n'));
});
