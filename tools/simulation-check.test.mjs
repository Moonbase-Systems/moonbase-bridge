import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildProject, energy, findFrame, levelAt, parseArgs, parseProcessList, soundStart, speakerAt, wavSamples } from './simulation-check.mjs';

const pack = {
  people: [{ id: 1, label: 'A' }, { id: 2, label: 'B' }],
  cameras: [
    { file: 'kamery/a.mp4', shot: 'close', people: [1] },
    { file: 'kamery/both.mp4', shot: 'wide', people: [1, 2] },
  ],
  microphones: [
    { file: 'mikrofony/1.wav', person: 1 },
    { file: 'mikrofony/2.wav', person: 2 },
  ],
};

test('the project names the devices of the pack and one scene that the director may not use', () => {
  const { project } = buildProject(pack, 'moonbase.podcast');
  assert.deepEqual(project.sources.map((s) => s.deviceId), ['sim:kamery/a.mp4', 'sim:kamery/both.mp4', 'sim:mikrofony/1.wav', 'sim:mikrofony/2.wav']);
  assert.equal(project.settings.director.plugin, 'moonbase.podcast');
  assert.equal(project.scenes.length, 3);
  assert.deepEqual(project.scenes.map((s) => Boolean(s.settings.director)), [true, true, false]);
  assert.equal(project.studio.cameras[1].target.personIds.length, 2);
  assert.equal(project.studio.microphones[1].personId, project.studio.people[1].id);
  assert.equal(project.studio.microphones[0].channelId, project.audioMixer.channels[0].id);
});

test('samples of a WAV file and the level of a window that wraps', () => {
  const data = Buffer.alloc(44 + 96 * 2);
  data.write('RIFF....WAVEfmt ');
  data.writeUInt32LE(16, 16);
  data.writeUInt16LE(1, 22);
  data.write('data', 36);
  data.writeUInt32LE(192, 40);
  for (let i = 0; i < 48; i += 1) data.writeInt16LE(16384, 44 + i * 2);
  const sums = energy(wavSamples(data));
  assert.equal(sums.length, 3);
  assert.ok(Math.abs(levelAt(sums, 1, 1) + 6.02) < 0.01);
  assert.equal(levelAt(sums, 2, 1), -70);
  // The millisecond before the start is the last one of the loop.
  assert.ok(Math.abs(levelAt(sums, 1, 2) + 9.03) < 0.01);
});

test('the start of the sound is found and the speaker is the one that leads', () => {
  // Noise in bursts of different lengths, 4 s at 48 samples a millisecond.
  const samples = new Int16Array(4000 * 48);
  for (let i = 0; i < samples.length; i += 1) {
    const ms = Math.floor(i / 48);
    if ([[100, 400], [900, 1000], [1700, 2500], [3100, 3200]].some(([a, b]) => ms >= a && ms < b)) samples[i] = i % 2 ? 8000 : -8000;
  }
  const sums = energy(samples);
  const levels = [Array.from({ length: 100 }, (_, i) => ({ at: 5000 + i * 66, db: levelAt(sums, 5000 + i * 66 - 1230, 66) }))];
  assert.equal(soundStart(levels, [sums], 1000).start, 1230);
  const quiet = energy(new Int16Array(samples.length));
  assert.equal(speakerAt([quiet, sums], 200), 1);
  assert.equal(speakerAt([sums, sums], 200), null);
  assert.equal(speakerAt([quiet, sums], 600), null);
});

test('a picture is found among the frames', () => {
  const size = 4800;
  const frames = new Uint8Array(size * 100);
  for (let f = 0; f < 100; f += 1) frames[f * size + f * 7] = 255;
  assert.equal(findFrame(frames.slice(60 * size, 61 * size), frames, 100).frame, 60);
});

test('the pack and the plugin are asked for', () => {
  assert.throws(() => parseArgs(['pack']), /usage/);
  const options = parseArgs(['pack', '--plugin', 'p', '--seconds', '5']);
  assert.equal(options.seconds, 5);
  assert.equal(options.pack, 'pack');
});

test('the Windows process list is read line by line', () => {
  const found = parseProcessList(['120 4 250 moonbase-bridge.exe', '130 120 7 ffmpeg.exe\r', '']);
  assert.deepEqual([...found], [
    [120, { parent: 4, ticks: 250, name: 'moonbase-bridge.exe' }],
    [130, { parent: 120, ticks: 7, name: 'ffmpeg.exe' }],
  ]);
});
