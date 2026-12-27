import assert from 'node:assert/strict';
import test from 'node:test';

import {
  APPROVED_KEY,
  assertIdentityAllowed,
  expectedFiles,
  folderOf,
  identityFor,
  installerArgs,
  parseArgs,
  parseProcessList,
  parseRegQuery,
  parseSha256Sums,
  parseUrlFile,
  regValue,
  regValues,
  sameFolder,
  samePath,
  splitCommand,
  verbatimOptions,
  versionOfSetup,
} from './installer-check-win.mjs';
import { PACKAGE_FILES } from './package-common.mjs';

const REG = `
HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\MoonbaseBridgeInstallerCheck
    DisplayName    REG_SZ    Moonbase Bridge installer check
    NoModify    REG_DWORD    0x1
    EstimatedSize    REG_DWORD    0x1f4a
    QuietUninstallString    REG_SZ    "C:\\Users\\a b\\app\\uninstall.exe" /S
    Empty    REG_SZ
    (Default)    REG_SZ    x

`;

test('parseRegQuery reads names, types and data', () => {
  const keys = parseRegQuery(REG);
  assert.equal(Object.keys(keys).length, 1);
  const v = regValues(REG);
  assert.deepEqual(v.DisplayName, { type: 'REG_SZ', data: 'Moonbase Bridge installer check' });
  assert.deepEqual(v.NoModify, { type: 'REG_DWORD', data: '0x1' });
  assert.equal(v.QuietUninstallString.data, '"C:\\Users\\a b\\app\\uninstall.exe" /S');
  assert.equal(v.Empty.data, '');
  assert.equal(v['(Default)'].data, 'x');
});

test('parseRegQuery handles CRLF, sub keys and no key', () => {
  const t = 'HKEY_CURRENT_USER\\A\r\n    V    REG_SZ    1\r\n\r\nHKEY_CURRENT_USER\\A\\Sub\r\n';
  const keys = parseRegQuery(t);
  assert.deepEqual(Object.keys(keys), ['HKEY_CURRENT_USER\\A', 'HKEY_CURRENT_USER\\A\\Sub']);
  assert.equal(keys['HKEY_CURRENT_USER\\A'].V.data, '1');
  assert.equal(regValues(''), null);
});

test('splitCommand splits a quoted program from its arguments', () => {
  assert.deepEqual(splitCommand('"C:\\a b\\u.exe" /S'), { file: 'C:\\a b\\u.exe', rest: '/S' });
  assert.deepEqual(splitCommand('"C:\\a\\m.exe" --port 9773 --no-monitor'), { file: 'C:\\a\\m.exe', rest: '--port 9773 --no-monitor' });
  assert.deepEqual(splitCommand('C:\\a\\u.exe'), { file: 'C:\\a\\u.exe', rest: '' });
  assert.throws(() => splitCommand('"C:\\a'));
});

test('installerArgs puts /D= last and never quotes it', () => {
  const dir = 'C:\\Users\\a b\\app';
  assert.deepEqual(installerArgs({ desktop: true, autostart: true, dir }), ['/S', '/DESKTOP=1', '/AUTOSTART=1', `/D=${dir}`]);
  assert.deepEqual(installerArgs({ desktop: false, autostart: false, dir }), ['/S', '/DESKTOP=0', '/AUTOSTART=0', `/D=${dir}`]);
  assert.deepEqual(installerArgs({ dir }), ['/S', `/D=${dir}`]);
  assert.equal(installerArgs({ desktop: true, dir }).at(-1), `/D=${dir}`);
  assert.ok(!installerArgs({ dir }).join(' ').includes('"'));
  assert.deepEqual(installerArgs({ launch: true, waitPid: 4242, dir }), ['/S', '/LAUNCH=1', '/WAITPID=4242', `/D=${dir}`]);
  assert.deepEqual(installerArgs({ launch: true, dir }), ['/S', '/LAUNCH=1', `/D=${dir}`]);
  assert.equal(installerArgs({ launch: true, waitPid: 7, dir }).at(-1), `/D=${dir}`);
});

test('verbatimOptions keeps the command line as built', () => {
  const o = verbatimOptions('C:\\a b\\setup.exe');
  assert.equal(o.windowsVerbatimArguments, true);
  assert.equal(o.argv0, '"C:\\a b\\setup.exe"');
});

test('expectedFiles is the package plus the uninstaller', () => {
  const files = expectedFiles();
  assert.deepEqual(files, [...PACKAGE_FILES, 'uninstall.exe']);
  assert.ok(files.includes('moonbase-bridge.exe') && files.includes('SHA256SUMS'));
});

test('parseSha256Sums reads both separators and rejects junk', () => {
  const a = 'a'.repeat(64), b = 'B'.repeat(64);
  const sums = parseSha256Sums(`${a}  ffmpeg.exe\n${b} *licenses/x.txt\r\n\n`);
  assert.equal(sums.get('ffmpeg.exe'), a);
  assert.equal(sums.get('licenses/x.txt'), 'b'.repeat(64));
  assert.equal(sums.size, 2);
  assert.throws(() => parseSha256Sums('nothex  file'));
  assert.throws(() => parseSha256Sums(`${a} file`));
});

test('identity table', () => {
  const base = 'C:\\Users\\u\\AppData\\Local';
  const c = identityFor('check', base);
  assert.equal(c.appId, 'MoonbaseBridgeInstallerCheck');
  assert.equal(c.appName, 'Moonbase Bridge installer check');
  assert.equal(c.installDir, `${base}\\Moonbase\\Bridge\\installer-check\\app`);
  assert.equal(c.dataDir, `${base}\\Moonbase\\Bridge\\installer-check\\data`);
  assert.equal(c.extraArgs, ' --port 9773 --no-monitor');
  assert.equal(c.port, 9773);
  const r = identityFor('release', base);
  assert.equal(r.appId, 'MoonBaseBridge');
  assert.equal(r.appName, 'Moonbase Bridge');
  assert.equal(r.installDir, `${base}\\Programs\\Moonbase Bridge`);
  assert.equal(r.dataDir, `${base}\\Moonbase\\Bridge`);
  assert.equal(r.extraArgs, '');
  assert.throws(() => identityFor('dev', base));
  assert.ok(APPROVED_KEY.endsWith('StartupApproved\\Run'));
});

test('release identity needs CI=true', () => {
  assert.throws(() => assertIdentityAllowed('release', {}), /CI=true/);
  assert.throws(() => assertIdentityAllowed('release', { CI: '1' }));
  assertIdentityAllowed('release', { CI: 'true' });
  assertIdentityAllowed('check', {});
});

test('parseArgs', () => {
  const a = parseArgs(['setup.exe', '--origins', 'https://app.example']);
  assert.deepEqual(a, { setup: 'setup.exe', origins: 'https://app.example', identity: 'check', purge: false, skipDefender: false, failurePath: false, help: false });
  const b = parseArgs(['--identity', 'release', '--purge', 's.exe', '--origins', 'https://a,https://b', '--skip-defender']);
  assert.equal(b.identity, 'release');
  assert.ok(b.purge && b.skipDefender);
  assert.equal(b.origins, 'https://a,https://b');
  assert.ok(parseArgs(['--help']).help);
  assert.equal(parseArgs(['s.exe', '--origins', 'x', '--failure-path']).failurePath, true);
  assert.throws(() => parseArgs(['--origins', 'x']), /setup/);
  assert.throws(() => parseArgs(['s.exe']), /origins/);
  assert.throws(() => parseArgs(['s.exe', '--origins']), /value/);
  assert.throws(() => parseArgs(['s.exe', '--origins', 'x', '--identity', 'dev']), /identity/);
  assert.throws(() => parseArgs(['s.exe', 't.exe', '--origins', 'x']), /unexpected/);
  assert.throws(() => parseArgs(['s.exe', '--origins', 'x', '--bogus']), /unknown/);
});

test('process list and folder helpers', () => {
  assert.deepEqual(parseProcessList(''), []);
  assert.deepEqual(parseProcessList('[]'), []);
  assert.deepEqual(parseProcessList('{"pid":4,"path":"C:\\\\a\\\\m.exe"}'), [{ pid: 4, path: 'C:\\a\\m.exe' }]);
  assert.deepEqual(parseProcessList('[{"pid":1,"path":null},{"pid":2,"path":"x"}]').map((p) => p.pid), [1, 2]);
  assert.equal(folderOf('C:\\A\\App\\m.exe'), 'c:\\a\\app');
  assert.ok(sameFolder('C:\\A\\App\\m.exe', 'c:\\a\\app\\'));
  assert.ok(!sameFolder('C:\\A\\App2\\m.exe', 'C:\\A\\App'));
  assert.ok(!sameFolder('C:\\A\\App\\sub\\m.exe', 'C:\\A\\App'));
  assert.ok(!sameFolder('', 'C:\\A'));
  assert.ok(samePath('"C:\\A\\x.exe"', 'c:\\a\\x.exe'));
});

test('setup name and .url helpers', () => {
  assert.equal(versionOfSetup('C:\\x\\moonbase-bridge-0.1.1-windows-x64-setup.exe'), '0.1.1');
  assert.equal(versionOfSetup('moonbase-bridge-0.1.1-windows-x64-dev-setup.exe'), '0.1.1');
  assert.equal(versionOfSetup('setup.exe'), undefined);
  assert.equal(parseUrlFile('[InternetShortcut]\r\nURL=https://app.moonbasestudio.pl\r\n'), 'https://app.moonbasestudio.pl');
  assert.equal(parseUrlFile(''), '');
});

test('a registry value is found whatever the case of its name', () => {
  const set = { 'MoonBase Bridge installer check': { type: 'REG_SZ', data: 'x' } };
  assert.equal(regValue(set, 'Moonbase Bridge installer check').data, 'x');
  assert.equal(regValue(set, 'Moonbase Bridge'), undefined);
  assert.equal(regValue(null, 'Moonbase Bridge'), undefined);
});
