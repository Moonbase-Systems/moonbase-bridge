import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';

import { checkExeImage, checkInstaller, checkNsiScript, comparePayload, isPayload } from './check-installer.mjs';
import { buildInstaller } from './installer-win.mjs';
import { PACKAGE_FILES, sha256File } from './package-common.mjs';

const tmp = mkdtempSync(path.join(os.tmpdir(), 'installer-test-'));
after(() => rmSync(tmp, { recursive: true, force: true }));

const has = (cmd, arg) => spawnSync(cmd, [arg], { stdio: 'ignore' }).status === 0;
const noMakensis = has('makensis', '-VERSION') ? false : 'makensis is not installed';
const noTools = has('makensis', '-VERSION') && has('7z', '--help') ? false : 'makensis or 7z is not installed';

const NAME = 'moonbase-bridge-0.1.0-windows-x64';
const ORIGIN = 'https://studio.example';

// A package folder with small files (the installer only needs the right names).
function fakePackage(root) {
  const dir = path.join(root, NAME);
  for (const f of PACKAGE_FILES) {
    mkdirSync(path.dirname(path.join(dir, f)), { recursive: true });
    writeFileSync(path.join(dir, f), `content of ${f}\n`.repeat(20));
  }
  return dir;
}

const zipOf = (root, dir) => {
  const zip = path.join(root, `${NAME}.zip`);
  rmSync(zip, { force: true });
  execFileSync('zip', ['-X', '-q', '-r', zip, NAME], { cwd: path.dirname(dir) });
  return zip;
};

// Writes the .sha256 the way the build does.
const writeSum = (setup) => writeFileSync(`${setup}.sha256`, `${sha256File(setup)}  ${path.basename(setup)}\n`);

test('the exe image: MZ, asInvoker, version', () => {
  const u = (s) => Buffer.from(s, 'utf16le');
  const good = Buffer.concat([Buffer.from('MZ....<requestedExecutionLevel level="asInvoker"/>'), Buffer.alloc(2), u('FileVersion\0'), Buffer.alloc(2), u('0.1.1\0'), u('ProductVersion\0'), u('0.1.1\0')]);
  assert.deepEqual(checkExeImage(good, { version: '0.1.1' }), []);
  assert.match(checkExeImage(good, { version: '0.1.2' }).join(), /FileVersion 0\.1\.2/);
  assert.match(checkExeImage(Buffer.from('ZZ'), { version: '0.1.1' }).join(), /MZ/);
  const admin = Buffer.concat([good, Buffer.from('requireAdministrator')]);
  assert.match(checkExeImage(admin, { version: '0.1.1' }).join(), /requireAdministrator/);
  const highest = Buffer.concat([good, Buffer.from('highestAvailable')]);
  assert.match(checkExeImage(highest, { version: '0.1.1' }).join(), /highestAvailable/);
  assert.match(checkExeImage(Buffer.from('MZ'), { version: '0.1.1' }).join(), /asInvoker/);
});

test('the installer script: no HKLM, the uninstall key, the Studio address', () => {
  const ok = 'WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\MoonBaseBridge" x\nExecShell open https://a.example';
  const args = { appId: 'MoonBaseBridge', studioUrl: 'https://a.example' };
  assert.deepEqual(checkNsiScript(ok, args), []);
  assert.match(checkNsiScript(`${ok}\nWriteRegStr HKLM a b c`, args).join(), /HKLM/);
  assert.match(checkNsiScript(ok, { ...args, appId: 'Other' }).join(), /Other/);
  assert.match(checkNsiScript(ok, { ...args, studioUrl: 'https://b.example' }).join(), /b\.example/);
});

test('payload comparison and which entries are NSIS own', () => {
  const a = new Map([['x', Buffer.from('1')], ['y', Buffer.from('2')]]);
  assert.deepEqual(comparePayload(a, new Map(a)), []);
  assert.deepEqual(comparePayload(a, new Map([['x', Buffer.from('1')]])), ['missing from the installer: y']);
  assert.deepEqual(comparePayload(a, new Map([...a, ['z', Buffer.from('3')]])), ['not in the zip: z']);
  assert.deepEqual(comparePayload(a, new Map([['x', Buffer.from('1')], ['y', Buffer.from('3')]])), ['differs from the zip: y']);
  assert.ok(!isPayload('$PLUGINSDIR/System.dll') && !isPayload('[NSIS].nsi') && !isPayload('uninstall.exe'));
  assert.ok(isPayload('licenses/FFmpeg-LICENSE.txt'));
});

test('a wrong setup name is the only problem reported', () => {
  assert.match(checkInstaller({ setup: path.join(tmp, 'setup.exe'), origins: ORIGIN })[0], /the name is not/);
});

test('buildInstaller makes a Windows program with the right version and manifest', { skip: noMakensis }, () => {
  const root = path.join(tmp, 'build');
  const setup = buildInstaller({ packageDir: fakePackage(root), version: '0.1.0', origins: ORIGIN, outDir: path.join(root, 'out'), compressor: 'zlib', checkPin: false });
  assert.equal(path.basename(setup), `${NAME}-setup.exe`);
  assert.deepEqual(checkExeImage(readFileSync(setup), { version: '0.1.0' }), []);
});

test('buildInstaller refuses a package with a file missing', { skip: noMakensis }, () => {
  const root = path.join(tmp, 'incomplete');
  const dir = fakePackage(root);
  rmSync(path.join(dir, 'README.txt'));
  assert.throws(() => buildInstaller({ packageDir: dir, version: '0.1.0', origins: ORIGIN, outDir: path.join(root, 'out'), checkPin: false }), /no README\.txt/);
});

test('checkInstaller on a real installer', { skip: noTools }, () => {
  const root = path.join(tmp, 'real');
  const dir = fakePackage(root);
  const setup = buildInstaller({ packageDir: dir, version: '0.1.0', origins: ORIGIN, outDir: path.join(root, 'out'), compressor: 'zlib', checkPin: false });
  writeSum(setup);
  const zip = zipOf(root, dir);
  assert.deepEqual(checkInstaller({ setup, zip, origins: ORIGIN }), []);
  assert.match(checkInstaller({ setup, zip, origins: '' }).join(), /dev installer must be named -dev/);

  // The zip has a file the installer lacks.
  const extra = path.join(root, 'extra');
  cpSync(path.join(root, NAME), path.join(extra, NAME), { recursive: true });
  writeFileSync(path.join(extra, NAME, 'new.txt'), 'new');
  assert.deepEqual(checkInstaller({ setup, zip: zipOf(extra, path.join(extra, NAME)), origins: ORIGIN }), ['missing from the installer: new.txt']);

  // The zip lacks a file the installer has.
  const less = path.join(root, 'less');
  cpSync(path.join(root, NAME), path.join(less, NAME), { recursive: true });
  rmSync(path.join(less, NAME, 'LICENSE-MIT.txt'));
  assert.deepEqual(checkInstaller({ setup, zip: zipOf(less, path.join(less, NAME)), origins: ORIGIN }), ['not in the zip: LICENSE-MIT.txt']);

  // One byte differs.
  const changed = path.join(root, 'changed');
  cpSync(path.join(root, NAME), path.join(changed, NAME), { recursive: true });
  const target = path.join(changed, NAME, 'licenses/FFmpeg-LICENSE.txt');
  writeFileSync(target, Buffer.concat([readFileSync(target).subarray(0, -2), Buffer.from('X\n')]));
  assert.deepEqual(checkInstaller({ setup, zip: zipOf(changed, path.join(changed, NAME)), origins: ORIGIN }), ['differs from the zip: licenses/FFmpeg-LICENSE.txt']);

  // The .sha256 is wrong, then missing.
  writeFileSync(`${setup}.sha256`, `${'0'.repeat(64)}  ${path.basename(setup)}\n`);
  assert.match(checkInstaller({ setup, zip, origins: ORIGIN }).join(), /sha256 does not match/);
  rmSync(`${setup}.sha256`);
  assert.match(checkInstaller({ setup, zip, origins: ORIGIN }).join(), /sha256 is missing/);
  assert.deepEqual(checkInstaller({ setup, zip, origins: ORIGIN, check: true }), []);
});

test('checkInstaller on a dev installer', { skip: noTools }, () => {
  const root = path.join(tmp, 'dev');
  const dir = path.join(root, `${NAME}-dev`);
  cpSync(fakePackage(path.join(root, 'src')), dir, { recursive: true });
  const setup = buildInstaller({ packageDir: dir, version: '0.1.0', dev: true, origins: '', outDir: path.join(root, 'out'), compressor: 'zlib', checkPin: false });
  writeSum(setup);
  const zip = path.join(root, `${NAME}-dev.zip`);
  execFileSync('zip', ['-X', '-q', '-r', zip, `${NAME}-dev`], { cwd: root });
  assert.deepEqual(checkInstaller({ setup, zip, origins: '' }), []);
  assert.match(checkInstaller({ setup, zip, origins: ORIGIN }).join(), /real installer must not be named -dev/);
});
