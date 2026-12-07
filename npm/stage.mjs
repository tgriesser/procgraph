// Builds the publishable npm packages from the release tarballs.
// Usage: node npm/stage.mjs <dist-dir> <out-dir>
import { execFileSync } from 'node:child_process';
import { chmodSync, copyFileSync, cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PLATFORMS = [
  { target: 'aarch64-apple-darwin', os: 'darwin', cpu: 'arm64' },
  { target: 'x86_64-apple-darwin', os: 'darwin', cpu: 'x64' },
  { target: 'aarch64-unknown-linux-musl', os: 'linux', cpu: 'arm64' },
  { target: 'x86_64-unknown-linux-musl', os: 'linux', cpu: 'x64' },
];
const LICENSES = ['LICENSE-MIT', 'LICENSE-APACHE'];

const [dist, out] = process.argv.slice(2).map((p) => resolve(p));
if (!dist || !out) {
  console.error('usage: node npm/stage.mjs <dist-dir> <out-dir>');
  process.exit(2);
}

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const version = readFileSync(join(root, 'Cargo.toml'), 'utf8').match(/^version = "(.+)"$/m)[1];
const main = JSON.parse(readFileSync(join(root, 'npm/procgraph/package.json'), 'utf8'));
const shared = {
  version,
  license: main.license,
  repository: main.repository,
  homepage: main.homepage,
  bugs: main.bugs,
};

const writeJson = (file, value) => writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`);
const copyLicenses = (dir) => LICENSES.forEach((f) => copyFileSync(join(root, f), join(dir, f)));

rmSync(out, { recursive: true, force: true });
const optionalDependencies = {};

for (const { target, os, cpu } of PLATFORMS) {
  const name = `@procgraph/${os}-${cpu}`;
  const dir = join(out, `${os}-${cpu}`);
  mkdirSync(join(dir, 'bin'), { recursive: true });
  execFileSync('tar', ['-xzf', join(dist, `procgraph-${target}.tar.gz`), '-C', join(dir, 'bin'), 'procgraph']);
  chmodSync(join(dir, 'bin/procgraph'), 0o755);
  writeJson(join(dir, 'package.json'), {
    name,
    description: `The ${os}-${cpu} binary for procgraph`,
    ...shared,
    os: [os],
    cpu: [cpu],
    files: ['bin', ...LICENSES],
    preferUnplugged: true,
  });
  writeFileSync(
    join(dir, 'README.md'),
    `# ${name}\n\nThe ${os}-${cpu} binary for [procgraph](https://www.npmjs.com/package/procgraph). ` +
      'Install `procgraph` rather than this package.\n',
  );
  copyLicenses(dir);
  optionalDependencies[name] = version;
}

const mainDir = join(out, 'procgraph');
cpSync(join(root, 'npm/procgraph'), mainDir, { recursive: true });
writeJson(join(mainDir, 'package.json'), { ...main, version, optionalDependencies });
copyFileSync(join(root, 'README.md'), join(mainDir, 'README.md'));
copyLicenses(mainDir);

console.log(`staged procgraph@${version} and ${PLATFORMS.length} platform packages in ${out}`);
