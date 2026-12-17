// The FFmpeg pins live in the justfile. Tools read them from there, so there is one copy.
import { readFileSync } from 'node:fs';

export function readPins(justfile) {
  const pins = {};
  for (const m of justfile.matchAll(/^(ffmpeg_win_\w+) := "([^"]*)"$/gm)) pins[m[1]] = m[2];
  for (const key of [
    'ffmpeg_win_tag',
    'ffmpeg_win_name',
    'ffmpeg_win_sha256',
    'ffmpeg_win_exe_sha256',
    'ffmpeg_win_license_sha256',
    'ffmpeg_win_build_commit',
    'ffmpeg_win_source_commit',
  ]) {
    if (!pins[key]) throw new Error(`justfile has no ${key}`);
  }
  return pins;
}

export function readPinsFile(path) {
  return readPins(readFileSync(path, 'utf8'));
}
