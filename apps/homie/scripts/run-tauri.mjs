#!/usr/bin/env node
// run-tauri.mjs — Launches @tauri-apps/cli from apps/homie/desktop (custom host folder replacing src-tauri).
// Zero dependencies; Node >= 18.
import { spawn } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const homieRoot = path.resolve(scriptDir, '..');
const desktopDir = path.join(homieRoot, 'desktop');
const binName = process.platform === 'win32' ? 'tauri.cmd' : 'tauri';
const tauriBin = path.join(homieRoot, 'web', 'node_modules', '.bin', binName);

const child = spawn(tauriBin, process.argv.slice(2), {
  cwd: desktopDir,
  stdio: 'inherit',
  shell: process.platform === 'win32',
});

child.on('error', (err) => {
  console.error(`run-tauri: failed to launch ${tauriBin}: ${err.message}`);
  process.exit(1);
});

child.on('exit', (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code ?? 1);
});
