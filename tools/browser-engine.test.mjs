import assert from 'node:assert/strict';
import { generateKeyPairSync } from 'node:crypto';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  LIST,
  addVersion,
  builtInKey,
  checkFollows,
  compare,
  describeChanges,
  newerBuild,
  openSigned,
  signList,
  stableBuilds,
  withdrawVersion,
} from './browser-engine.mjs';

const build = (cef_version, channel = 'stable', type = 'minimal') => ({
  cef_version: `${cef_version}+gabc+chromium-1.2.3.4`,
  chromium_version: '1.2.3.4',
  channel,
  files: [{ type, name: `cef_binary_${cef_version}+gabc+chromium-1.2.3.4_linux64_minimal.tar.xz`, size: 1, sha1: 'a' }],
});
const entry = (version, size = 1) => ({
  version,
  withdrawn: false,
  archive: { url: `https://cef-builds.spotifycdn.com/${version}`, sha256: 'a', size },
  folder: version,
  files: [],
});
const list = (serial, ...versions) => ({ serial, platform: 'linux-x86_64', versions: versions.map((v) => entry(v)) });

test('versions compare by number', () => {
  assert.ok(compare('150.0.26', '158.0.7') < 0);
  assert.ok(compare('158.0.10', '158.0.7') > 0);
  assert.equal(compare('158.0.7', '158.0.7'), 0);
});

test('the newest build is the one with the highest number, whatever was published last', () => {
  const index = {
    linux64: {
      versions: [
        build('150.0.26'),
        build('160.1.0', 'beta'),
        build('159.0.1', 'stable', 'standard'),
        build('156.0.35'),
        build('158.0.7'),
      ],
    },
  };
  assert.deepEqual(
    stableBuilds(index).map((known) => known.version),
    ['158.0.7', '156.0.35', '150.0.26'],
  );
  assert.equal(newerBuild(index, list(1, '156.0.35')).version, '158.0.7');
  assert.equal(newerBuild(index, list(1, '158.0.7')), null);
});

test('an index of another form is an error, and so is a name that leaves its folder', () => {
  assert.throws(() => stableBuilds({ linux64: { versions: [] } }), /no stable build/);
  const strange = build('158.0.7');
  strange.files[0].name = '../cef_binary_158.0.7_linux64_minimal.tar.xz';
  assert.throws(() => stableBuilds({ linux64: { versions: [strange] } }), /unexpected name/);
});

test('the owner of the key sees what is new', () => {
  const before = list(4, '158.0.7');
  const after = withdrawVersion(addVersion(before, entry('159.0.1')), '158.0.7');
  const text = describeChanges(before, after);
  assert.match(text, /serial +4 -> 6/);
  assert.match(text, /new +159\.0\.1\n +https:\/\/cef-builds\.spotifycdn\.com\/159\.0\.1\n.*sha256 a/);
  assert.match(text, /changed +158\.0\.7: withdrawn false -> true/);
  assert.match(describeChanges(null, before), /none -> 4\nnew +158\.0\.7/);
  after.versions[0].archive.url = 'https://github.com/x.tar.xz';
  assert.throws(() => describeChanges(before, after), /is not on/);
});

test('a version is added in its place, once, and the serial grows', () => {
  const after = addVersion(list(4, '158.0.7', '156.0.1'), entry('157.0.2'));
  assert.equal(after.serial, 5);
  assert.deepEqual(
    after.versions.map((known) => known.version),
    ['158.0.7', '157.0.2', '156.0.1'],
  );
  assert.throws(() => addVersion(after, entry('157.0.2')), /already/);
});

test('a version is withdrawn, but not the last one', () => {
  const after = withdrawVersion(list(4, '158.0.7', '156.0.1'), '158.0.7');
  assert.equal(after.serial, 5);
  assert.deepEqual(
    after.versions.map((known) => known.withdrawn),
    [true, false],
  );
  assert.throws(() => withdrawVersion(after, '156.0.1'), /only engine/);
  assert.throws(() => withdrawVersion(after, '1.0.0'), /not in the list/);
});

test('a published list only grows', () => {
  const before = list(4, '158.0.7');
  checkFollows(before, addVersion(before, entry('159.0.0')));
  checkFollows(before, { ...before, serial: 5, versions: [{ ...before.versions[0], withdrawn: true }] });
  assert.throws(() => checkFollows(before, before), /serial/);
  assert.throws(() => checkFollows(before, list(5, '159.0.0')), /gone/);
  assert.throws(() => checkFollows(before, { ...before, serial: 5, versions: [entry('158.0.7', 2)] }), /other files/);
});

test('only the right key signs, and the text is signed as it is', () => {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  const raw = (key) => key.export({ format: 'der', type: 'spki' }).subarray(-32);
  const text = `${JSON.stringify(list(1, '158.0.7'), null, 2)}\n`;
  const signed = signList(text, privateKey);
  assert.equal(JSON.parse(signed).list, text);
  assert.equal(openSigned(signed, raw(publicKey)).serial, 1);
  assert.throws(() => openSigned(signed, raw(generateKeyPairSync('ed25519').publicKey)), /signature/);
  assert.throws(() => openSigned(signed.replace('158.0.7', '158.0.8'), raw(publicKey)), /signature/);
});

test('the key and the list of this repository are readable', () => {
  assert.equal(builtInKey(readFileSync('crates/bridge-modules/src/engines.rs', 'utf8')).length, 32);
  assert.ok(JSON.parse(readFileSync(LIST, 'utf8')).versions.length > 0);
});
