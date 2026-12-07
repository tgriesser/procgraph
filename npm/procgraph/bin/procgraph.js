#!/usr/bin/env node
'use strict';

const { spawn } = require('node:child_process');

const platform = `${process.platform}-${process.arch}`;
let bin;
try {
  bin = require.resolve(`@procgraph/${platform}/bin/procgraph`);
} catch {
  console.error(
    `procgraph: no prebuilt binary for ${platform}.\n` +
      'Supported platforms are darwin-arm64, darwin-x64, linux-arm64 and linux-x64.\n' +
      'If yours is one of them, reinstall without --omit=optional / --no-optional.',
  );
  process.exit(1);
}

const args = process.argv.slice(2);

// Replacing this process keeps signals, the TTY and the exit status exactly as if
// procgraph had been run directly. Node >= 22.15 / 23.11 only.
if (typeof process.execve === 'function') {
  process.execve(bin, [bin, ...args]);
}

const child = spawn(bin, args, { stdio: 'inherit' });

// Ctrl-C and Ctrl-\ already reach the child through the terminal's process group;
// passing them on again would look like a second keypress.
for (const sig of ['SIGINT', 'SIGQUIT']) process.on(sig, () => {});
for (const sig of ['SIGTERM', 'SIGHUP']) process.on(sig, () => child.kill(sig));

child.on('error', (err) => {
  console.error(`procgraph: failed to start ${bin}: ${err.message}`);
  process.exit(1);
});
child.on('exit', (code, signal) => {
  if (signal) {
    process.removeAllListeners(signal);
    process.kill(process.pid, signal);
  } else {
    process.exit(code ?? 1);
  }
});
