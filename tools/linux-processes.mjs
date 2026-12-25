// What `av-check.mjs` asks PowerShell for on Windows, read from /proc on Linux. Only PIDs given by the
// caller are read, suspended or resumed. The tests are in linux-processes.test.mjs.
import fs from 'node:fs';

const TICKS_PER_SECOND = 100; // USER_HZ, the unit of the times in /proc/PID/stat on every Linux

const pids = () => fs.readdirSync('/proc').filter((name) => /^\d+$/.test(name)).map(Number);

// A process can end between two reads. Then it is not there, which is an answer and not an error.
function read(pid, file) {
  try {
    return fs.readFileSync(`/proc/${pid}/${file}`, 'utf8');
  } catch (error) {
    if (['ENOENT', 'ESRCH', 'EACCES', 'EPERM'].includes(error.code)) return null;
    throw error;
  }
}

// `PID (name) state ppid ...`: the name can hold spaces and brackets, so it ends at the last `)`.
export function parseStat(text) {
  const end = text.lastIndexOf(')');
  const rest = text.slice(end + 2).split(' ');
  return {
    name: text.slice(text.indexOf('(') + 1, end),
    state: rest[0],
    parent: Number(rest[1]),
    cpuMs: ((Number(rest[11]) + Number(rest[12])) * 1000) / TICKS_PER_SECOND,
  };
}

// Bytes of the wanted fields of smaps_rollup, added up.
export function rollupBytes(text, fields) {
  return fields.reduce((sum, field) => sum + Number(new RegExp(`^${field}:\\s+(\\d+) kB$`, 'm').exec(text)?.[1] ?? 0) * 1024, 0);
}

const stat = (pid) => {
  const text = read(pid, 'stat');
  return text === null ? null : parseStat(text);
};

// A zombie has ended: only its parent has not asked for the exit code yet.
const runs = (row) => row !== null && row.state !== 'Z' && row.state !== 'X';

const commandLine = (pid) => (read(pid, 'cmdline') ?? '').split('\0').join(' ').trim();

// `PID PPID name command line` of every process that runs.
export function processLines() {
  return pids().flatMap((pid) => {
    const row = stat(pid);
    return runs(row) ? [`${pid} ${row.parent} ${row.name.replaceAll(' ', '_')} ${commandLine(pid)}`] : [];
  });
}

// `PID command line` of the children of one process.
export function childLines(parent) {
  return pids().flatMap((pid) => {
    const row = stat(pid);
    return runs(row) && row.parent === parent ? [`${pid} ${commandLine(pid)}`] : [];
  });
}

export const running = (wanted) => wanted.filter((pid) => runs(stat(pid)));

// `PID workingSet privateBytes handles cpuMs`, the columns of the PowerShell version. An open file is a handle.
export function usageLines(wanted) {
  return wanted.flatMap((pid) => {
    const row = stat(pid);
    const memory = read(pid, 'smaps_rollup');
    if (!runs(row) || memory === null) return [];
    const files = fs.readdirSync(`/proc/${pid}/fd`).length;
    return [[pid, rollupBytes(memory, ['Rss']), rollupBytes(memory, ['Private_Clean', 'Private_Dirty', 'Private_Hugetlb', 'SwapPss']), files, Math.round(row.cpuMs)].join(' ')];
  });
}

// Suspends or resumes ONE process and says whether the system took it. `T` is a stopped process.
export async function suspend(pid, resume = false) {
  if (!Number.isInteger(pid) || pid <= 0) throw new Error(`not a PID: ${pid}`);
  process.kill(pid, resume ? 'SIGCONT' : 'SIGSTOP');
  for (let i = 0; i < 50; i++) {
    const state = stat(pid)?.state;
    if (state === undefined) return false;
    if ((state === 'T') !== resume) return true;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  return false;
}
