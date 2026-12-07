// Publishes the packages staged by stage.mjs, platform packages first so the main
// package never points at a version that doesn't exist yet. Already-published
// versions are skipped, so a failed release can simply be re-run.
// Usage: node npm/publish.mjs <out-dir> [--dry-run]
import { execFileSync } from 'node:child_process';
import { readdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const args = process.argv.slice(2);
const dryRun = args.includes('--dry-run');
const out = args.find((a) => !a.startsWith('--'));
if (!out) {
  console.error('usage: node npm/publish.mjs <out-dir> [--dry-run]');
  process.exit(2);
}

const isPublished = (name, version) => {
  try {
    const stdout = execFileSync('npm', ['view', `${name}@${version}`, 'version'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
    return stdout.trim() === version;
  } catch {
    return false;
  }
};

const dirs = readdirSync(resolve(out)).sort((a, b) => (a === 'procgraph') - (b === 'procgraph'));
for (const dir of dirs) {
  const path = join(resolve(out), dir);
  const { name, version } = JSON.parse(readFileSync(join(path, 'package.json'), 'utf8'));
  if (isPublished(name, version)) {
    console.log(`${name}@${version} is already published; skipping`);
    continue;
  }
  const tag = version.includes('-') ? 'next' : 'latest';
  const cmd = ['publish', path, '--access', 'public', '--tag', tag];
  if (dryRun) cmd.push('--dry-run');
  execFileSync('npm', cmd, { stdio: 'inherit' });
}
