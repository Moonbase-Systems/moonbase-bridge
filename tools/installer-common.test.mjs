import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  IDENTITIES,
  LEGACY_FILES,
  NSIS_PIN,
  filesNsh,
  fourPartVersion,
  identity,
  installerName,
  langKeys,
  makensisDefines,
  SETUP_ICON,
  parse7zListing,
  studioUrl,
  usedLangKeys,
} from './installer-common.mjs';
import { PACKAGE_FILES } from './package-common.mjs';

const dir = path.dirname(fileURLToPath(import.meta.url));
const installerDir = path.join(dir, '../packaging/windows/installer');
const read = (f) => readFileSync(path.join(installerDir, f));

test('fourPartVersion', () => {
  assert.equal(fourPartVersion('0.1.0'), '0.1.0.0');
  assert.equal(fourPartVersion('1.22.3-rc.1'), '1.22.3.0');
  assert.throws(() => fourPartVersion('1.2'), /not a version/);
});

test('installerName', () => {
  assert.equal(installerName({ version: '0.1.1' }), 'moonbase-bridge-0.1.1-windows-x64-setup.exe');
  assert.equal(installerName({ version: '0.1.1', dev: true }), 'moonbase-bridge-0.1.1-windows-x64-dev-setup.exe');
});

test('identities', () => {
  assert.equal(identity().APP_ID, 'MoonBaseBridge');
  assert.equal(identity({ dev: true }).APP_ID, 'MoonBaseBridgeDev');
  assert.equal(identity({ check: true }).APP_ID, 'MoonBaseBridgeInstallerCheck');
  assert.equal(identity({ check: true, dev: true }), IDENTITIES.check);
  assert.equal(identity({ check: true }).EXTRA_ARGS, ' --port 9773 --no-monitor');
  assert.equal(identity().DATA_DIR, identity({ dev: true }).DATA_DIR);
  assert.equal(new Set(Object.values(IDENTITIES).map((i) => i.APP_ID)).size, 3);
});

test('studioUrl', () => {
  assert.equal(studioUrl({ dev: false, origins: 'https://a.example,https://b.example' }), 'https://a.example');
  assert.equal(studioUrl({ dev: true, origins: '' }), 'http://localhost:3000');
});

test('pin is complete', () => {
  assert.match(NSIS_PIN.stubSha256, /^[0-9a-f]{64}$/);
  assert.match(NSIS_PIN.version, /^v3\.09/);
  assert.deepEqual(LEGACY_FILES, []);
});

test('filesNsh installs and deletes the package files', () => {
  const out = filesNsh(PACKAGE_FILES, ['old/dir/gone.txt']);
  assert.match(out, /!macro MBB_INSTALL_FILES[\s\S]*!macroend[\s\S]*!macro MBB_DELETE_FILES[\s\S]*!macroend/);
  for (const f of PACKAGE_FILES) {
    assert.ok(out.includes(`File "\${PACKAGE_DIR}/${f}"`), f);
    assert.ok(out.includes(`Delete "$INSTDIR\\${f.replaceAll('/', '\\')}"`), f);
  }
  assert.ok(out.includes('SetOutPath "$INSTDIR\\licenses"'));
  assert.ok(out.includes('Delete "$INSTDIR\\old\\dir\\gone.txt"'));
  const del = out.slice(out.indexOf('MBB_DELETE_FILES'));
  assert.ok(del.indexOf('RMDir "$INSTDIR\\old\\dir"') < del.indexOf('RMDir "$INSTDIR\\old"'), 'deepest first');
  assert.ok(!/RMDir \/r/.test(out));
  assert.ok(!/RMDir "\$INSTDIR"/.test(out));
});

test('filesNsh refuses names that need escaping', () => {
  for (const bad of ['a b.txt', 'a$b', '../x', '/abs', 'a\\b', 'a"b']) assert.throws(() => filesNsh([bad]), /unsafe/);
});

test('makensisDefines', () => {
  const base = { version: '0.1.1', origins: 'https://app.example', packageDir: '/p', outFile: '/o/x.exe', filesNshPath: '/t/files.nsh' };
  const d = makensisDefines(base);
  assert.ok(d.includes('-DAPP_ID=MoonBaseBridge'));
  assert.ok(d.includes('-DVERSION4=0.1.1.0'));
  assert.ok(d.includes('-DSTUDIO_URL=https://app.example'));
  assert.ok(d.includes('-DEXTRA_ARGS='));
  assert.ok(!d.some((x) => x.startsWith('-DCOMPRESSOR')));
  assert.ok(makensisDefines({ ...base, compressor: 'zlib' }).includes('-DCOMPRESSOR=zlib'));
  const dev = makensisDefines({ ...base, dev: true, origins: '' });
  assert.ok(dev.includes('-DAPP_ID=MoonBaseBridgeDev') && dev.includes('-DSTUDIO_URL=http://localhost:3000'));
  assert.ok(makensisDefines({ ...base, check: true }).includes('-DEXTRA_ARGS= --port 9773 --no-monitor'));
  assert.ok(makensisDefines({ ...base, check: true }).includes('-DLNK_ARGS=--port 9773 --no-monitor'));
  assert.ok(d.includes('-DLNK_ARGS='));
});

test('makensisDefines passes the setup icon for every identity', () => {
  const base = { version: '0.1.1', origins: 'https://app.example', packageDir: '/p', outFile: '/o/x.exe', filesNshPath: '/t/files.nsh' };
  assert.ok(path.isAbsolute(SETUP_ICON) && !/^[A-Za-z]:|\\/.test(SETUP_ICON) && SETUP_ICON.endsWith('/packaging/icons/moonbase-bridge-setup.ico'));
  assert.ok(existsSync(SETUP_ICON));
  for (const extra of [{}, { dev: true }, { check: true }]) assert.ok(makensisDefines({ ...base, ...extra }).includes(`-DICON=${SETUP_ICON}`));
  const nsi = read('installer.nsi').toString();
  const at = (re) => nsi.search(re);
  assert.ok(nsi.includes('!define MUI_ICON "${ICON}"') && nsi.includes('!define MUI_UNICON "${ICON}"'));
  assert.ok(at(/MUI_ICON/) < at(/!include "MUI2\.nsh"/));
});

test('installer.nsi needs every define it uses', () => {
  const nsi = read('installer.nsi').toString();
  const given = new Set(makensisDefines({ version: '1.2.3', origins: 'https://a.example', packageDir: '/p', outFile: '/o', filesNshPath: '/f' }).map((x) => x.slice(2).split('=')[0]));
  const required = [...nsi.matchAll(/^!insertmacro MBB_REQUIRE (\w+)$/gm)].map((m) => m[1]);
  given.delete('ICON'); // optional: the script uses it under !ifdef
  assert.deepEqual(new Set(required), given);
});

test('parse7zListing reads a real 7-Zip 23 listing', () => {
  const list = parse7zListing(readFileSync(path.join(dir, 'fixtures/7z-l-slt-nsis.txt'), 'utf8'));
  const names = list.map((e) => e.path);
  assert.ok(!names.some((n) => n.endsWith('.exe') && n.includes('-setup')), 'the archive itself is not an entry');
  assert.ok(names.includes('moonbase-bridge.exe'));
  assert.ok(names.includes('licenses/FFmpeg-LICENSE.txt'));
  assert.ok(names.includes('uninstall.exe'));
  assert.ok(names.some((n) => n.startsWith('$PLUGINSDIR/')));
  assert.equal(list.find((e) => e.path === 'ffmpeg.exe').size, 167926272);
  assert.ok(list.every((e) => e.folder === false));
  assert.deepEqual(parse7zListing('nothing here'), []);
});

test('parse7zListing sees folders and backslashes', () => {
  const text = '--\nPath = a.exe\n\n----------\nPath = dir\nFolder = +\n\nPath = dir\\f.txt\nSize = 3\nFolder = -\n';
  assert.deepEqual(parse7zListing(text), [
    { path: 'dir', size: 0, folder: true },
    { path: 'dir/f.txt', size: 3, folder: false },
  ]);
});

test('language files', () => {
  const en = read('lang-en.nsh');
  const pl = read('lang-pl.nsh');
  for (const file of [en, pl, read('installer.nsi')]) {
    assert.notDeepEqual([...file.subarray(0, 3)], [0xef, 0xbb, 0xbf], 'no BOM');
    assert.doesNotThrow(() => new TextDecoder('utf-8', { fatal: true }).decode(file));
  }
  const keysEn = langKeys(en.toString());
  const keysPl = langKeys(pl.toString());
  assert.ok(keysEn.length > 10);
  assert.deepEqual([...keysEn].sort(), [...keysPl].sort());
  assert.equal(new Set(keysEn).size, keysEn.length, 'no key twice');
  assert.ok(/LANG_ENGLISH/.test(en.toString()) && !/LANG_POLISH/.test(en.toString()));
  assert.ok(/LANG_POLISH/.test(pl.toString()) && !/LANG_ENGLISH/.test(pl.toString()));
  for (const key of usedLangKeys(read('installer.nsi').toString())) assert.ok(keysEn.includes(key), `${key} is missing`);
  assert.match(pl.toString(), /ą|ę|ł/, 'Polish letters survive');
});
