import assert from 'node:assert/strict';
import test from 'node:test';

import { MARKER, buildHead, compose, compressorHeader, normalise, problems, treeCrates } from './notices.mjs';

const pins = {
  ffmpeg_win_name: 'ffmpeg-n8.1.4-win64-gpl-8.1',
  ffmpeg_win_tag: 'tag',
  ffmpeg_win_sha256: 'a',
  ffmpeg_win_exe_sha256: 'b',
  ffmpeg_win_license_sha256: 'c',
  ffmpeg_win_build_commit: 'd',
  ffmpeg_win_source_commit: 'e',
};
const sources = {
  pins,
  intro: 'intro',
  ffmpeg: 'ffmpeg {{FFMPEG_VERSION}} {{FFMPEG_ZIP}} {{FFMPEG_TAG}} {{FFMPEG_ZIP_SHA256}} {{FFMPEG_EXE_SHA256}}\n{{FFMPEG_SOURCE_COMMIT}} {{FFMPEG_BUILD_COMMIT}}',
  chromium: 'chromium\n{{COMPRESSOR_HEADER}}',
  compressor: '// Copyright 2011 Google\n//\n// Redistribution\n\n//! docs\n',
  fonts: 'fonts',
  ofl: { Inter: 'OFL Inter', Roboto: 'OFL Roboto', Arimo: 'OFL Arimo' },
  rust: 'rust',
  noLicence: 'harfrust 0.5.2, MIT\nlicense text',
  marker: 'crates',
};
const SEP = '-'.repeat(80);
const block = (crates, text) =>
  `${SEP}\nMIT License (MIT)\nUsed by:\n${crates.map((c) => `  - ${c} https://x.example`).join('\n')}\n\n${text}\n\n`;
const generated = block(['alpha 1.0.0', 'beta 2.1.0'], 'Copyright (c) 2020 A') + block(['harfrust 0.5.2'], 'Copyright (c) <year> <copyright holders>');
const head = buildHead(sources);
const input = (over = {}) => ({
  head,
  file: compose(head, generated),
  tree: treeCrates('alpha v1.0.0\nbeta v2.1.0 (*)\nharfrust v0.5.2\nbridge-audio v0.1.0 (/home/x/crates/bridge-audio)\n'),
  lock: new Set(['alpha 1.0.0', 'beta 2.1.0', 'harfrust 0.5.2', 'bridge-audio 0.1.0']),
  noLicence: sources.noLicence,
  ...over,
});

test('current notices have no problems', () => {
  assert.deepEqual(problems(input()), []);
});

test('workspace crates are not expected in the list', () => {
  assert.deepEqual(treeCrates('bridge-audio v0.1.0 (/home/x/crates/bridge-audio)\nalpha v1.0.0 (*)\n'), [{ name: 'alpha', version: '1.0.0' }]);
});

test('a crate that cargo tree has and the file lacks fails', () => {
  const tree = treeCrates('alpha v1.0.0\ngamma v3.0.0\n');
  const bad = problems(input({ tree }));
  assert.equal(bad.length, 1);
  assert.match(bad[0], /gamma 3\.0\.0 is in cargo tree but not in the notices; run just notices/);
});

test('an old version that Cargo.lock no longer has fails', () => {
  const bad = problems(input({ lock: new Set(['alpha 1.0.1', 'beta 2.1.0', 'harfrust 0.5.2']) }));
  assert.equal(bad.length, 1);
  assert.match(bad[0], /alpha 1\.0\.0 is in the notices but not in Cargo\.lock/);
});

test('a changed compressor header fails', () => {
  const changed = buildHead({ ...sources, compressor: sources.compressor.replace('2011', '2012') });
  const bad = problems(input({ head: changed }));
  assert.match(bad.join('\n'), /hand-written part is stale; run just notices/);
});

test('a changed pin fails', () => {
  const changed = buildHead({ ...sources, pins: { ...pins, ffmpeg_win_tag: 'other' } });
  assert.match(problems(input({ head: changed })).join('\n'), /stale/);
});

test('a placeholder text for a crate without its own text fails', () => {
  const file = compose(head, generated + block(['delta 0.1.0'], 'Copyright (c) <year> <copyright holders>'));
  const bad = problems(input({ file, tree: [], lock: null }));
  assert.equal(bad.length, 1);
  assert.match(bad[0], /delta 0\.1\.0 has a license text with a placeholder/);
});

test('a placeholder text for a crate in the hand-written file passes', () => {
  assert.deepEqual(problems(input({ tree: [], lock: null })), []);
});

test('a missing marker fails', () => {
  assert.match(problems(input({ file: 'nothing' }))[0], /marker/);
});

test('CRLF and trailing spaces give LF output', () => {
  assert.equal(normalise('a  \r\nb\r\n\r\n\r\n'), 'a\nb\n');
});

test('the compressor header stops at the first line that is not a plain comment', () => {
  assert.equal(compressorHeader('// one\n//\n// two\n//! doc\n// three\n'), 'one\n\ntwo');
  assert.throws(() => compressorHeader('fn main() {}\n'));
});

test('the head ends with the marker', () => {
  assert.ok(head.endsWith(`${MARKER}\n`));
});
