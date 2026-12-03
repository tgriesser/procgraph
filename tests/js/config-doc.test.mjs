import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { ConfigDoc, mergeText, envValue } from '../../src/ui/web/assets/config-doc.js';

const SRC = `# Top comment.
version: 1
env: { NODE_ENV: development }

tasks:
  # Install first.
  install:
    cmd: yarn install

  compile:
    matrix:
      pkg: [api, web]
    depends_on: install   # wait for deps
    cmd: tsc -p \${pkg}

  api:
    kind: service
    depends_on: [compile:api, install]
    retry: { attempts: 2, before: install }
    cmd: node api.js

targets:
  default: [api]
  ci:
    tasks: [compile, install]
    profile: test

profiles:
  test:
    env: { NODE_ENV: test }
`;

/** Lines that differ between two texts, as a compact list. */
function changed(a, b) {
  const x = a.split('\n');
  const y = b.split('\n');
  return y.filter((l) => !x.includes(l));
}

test('setting a field only touches that line', () => {
  const d = new ConfigDoc(SRC);
  d.set(['tasks', 'install', 'cmd'], 'pnpm install');
  assert.equal(d.text, SRC.replace('yarn install', 'pnpm install'));
});

test('untouched lines keep their exact formatting', () => {
  const d = new ConfigDoc(SRC);
  d.set(['tasks', 'api', 'kind'], 'oneshot');
  // Flow-map padding and aligned comments elsewhere are not normalized.
  assert.ok(d.text.includes('env: { NODE_ENV: development }'));
  assert.ok(d.text.includes('depends_on: install   # wait for deps'));
  assert.deepEqual(changed(SRC, d.text), ['    kind: oneshot']);
});

test('adding, removing and multi-line values', () => {
  const d = new ConfigDoc(SRC);
  d.set(['tasks', 'install', 'description'], 'Install deps');
  d.set(['tasks', 'install', 'cmd'], 'yarn install\nyarn build');
  assert.match(d.text, /install:\n {4}cmd: \|-?\n {6}yarn install\n {6}yarn build\n {4}description: Install deps/);
  d.set(['tasks', 'install', 'description'], '');
  assert.ok(!d.text.includes('description'));
  assert.ok(d.text.startsWith('# Top comment.\n'));
  assert.ok(d.text.includes('# Install first.'));
});

test('one-or-many fields keep their shape', () => {
  const d = new ConfigDoc(SRC);
  d.set(['tasks', 'compile', 'depends_on'], ['install'], { oneOrMany: true });
  assert.equal(d.text, SRC);
  d.set(['tasks', 'compile', 'depends_on'], ['install', 'api'], { oneOrMany: true });
  assert.ok(d.text.includes('depends_on: [install, api]'), d.text);
  d.set(['tasks', 'api', 'depends_on'], ['install'], { oneOrMany: true });
  assert.ok(d.text.includes('    depends_on: [install]\n'), d.text);
});

test('env maps: add, rename and remove keys', () => {
  const d = new ConfigDoc(SRC);
  d.set(['tasks', 'api', 'env', 'PORT'], envValue('3000'));
  assert.ok(d.text.includes('PORT: 3000'), d.text);
  d.renameKey(['tasks', 'api', 'env'], 'PORT', 'API_PORT');
  assert.ok(d.text.includes('API_PORT: 3000'));
  d.delete(['tasks', 'api', 'env', 'API_PORT']);
  assert.equal(d.get(['tasks', 'api', 'env']), undefined, 'empty env map is removed');
  assert.equal(envValue('007'), '007');
  assert.equal(envValue('true'), true);
});

test('rename a task updates every reference, including matrix instances', () => {
  const d = new ConfigDoc(SRC);
  d.renameTask('compile', 'build');
  const data = d.data();
  assert.deepEqual(Object.keys(data.tasks), ['install', 'build', 'api']);
  assert.deepEqual(data.tasks.api.depends_on, ['build:api', 'install']);
  assert.deepEqual(data.targets.ci.tasks, ['build', 'install']);
  assert.ok(d.text.includes('depends_on: install   # wait for deps'));

  d.renameTask('install', 'deps');
  const t = d.data();
  assert.equal(t.tasks.build.depends_on, 'deps');
  assert.equal(t.tasks.api.retry.before, 'deps');
  assert.deepEqual(t.tasks.api.depends_on, ['build:api', 'deps']);
  assert.ok(d.text.includes('# Install first.\n  deps:\n'), d.text);
  assert.throws(() => d.renameTask('deps', 'api'), /already exists/);
});

test('delete a task removes references and reports them', () => {
  const d = new ConfigDoc(SRC);
  assert.deepEqual(
    d.taskRefs('install').map((r) => r.label),
    ['compile → depends_on', 'api → depends_on', 'api → retry.before', 'target ci'],
  );
  const removed = d.deleteTask('install');
  assert.equal(removed.length, 4);
  const data = d.data();
  assert.equal(data.tasks.install, undefined);
  assert.equal(data.tasks.compile.depends_on, undefined);
  assert.deepEqual(data.tasks.api.depends_on, ['compile:api']);
  assert.equal(data.tasks.api.retry.before, undefined);
  assert.deepEqual(data.targets.ci.tasks, ['compile']);
});

test('targets and profiles rename and delete', () => {
  const d = new ConfigDoc(SRC);
  d.renameProfile('test', 'ci');
  assert.equal(d.data().targets.ci.profile, 'ci');
  d.add(['targets'], 'all', ['ci', 'default']);
  d.renameTarget('ci', 'check');
  assert.deepEqual(d.data().targets.all, ['check', 'default']);
  d.deleteTarget('default');
  assert.deepEqual(d.data().targets.all, ['check']);
  d.deleteProfile('ci');
  assert.equal(d.data().profiles, undefined);
  assert.equal(d.data().targets.check.profile, undefined);
});

test('add and duplicate tasks follow the file style', () => {
  const d = new ConfigDoc(SRC);
  d.add(['tasks'], 'lint', { cmd: 'eslint .', depends_on: ['install'] });
  assert.ok(d.text.includes('\n\n  lint:\n    cmd: eslint .\n    depends_on: [install]\n'), d.text);
  const key = d.uniqueKey(['tasks'], 'lint');
  assert.equal(key, 'lint-2');
  d.duplicate(['tasks'], 'install', d.uniqueKey(['tasks'], 'install-copy'));
  assert.deepEqual(Object.keys(d.data().tasks).slice(0, 2), ['install', 'install-copy']);
  assert.throws(() => d.add(['tasks'], 'lint', { cmd: 'x' }), /already exists/);
});

test('a new, empty document can be filled in', () => {
  const d = new ConfigDoc('');
  d.add(['tasks'], 'hello', { cmd: 'echo hi' });
  assert.deepEqual(d.data(), { tasks: { hello: { cmd: 'echo hi' } } });
});

test('positions map to paths and back', () => {
  const d = new ConfigDoc(SRC);
  const line = SRC.split('\n').findIndex((l) => l.includes('retry:')) + 1;
  assert.deepEqual(d.pathAt(line, 15).slice(0, 4), ['tasks', 'api', 'retry', 'attempts']);
  assert.equal(d.lineOf(['tasks', 'api']), SRC.split('\n').indexOf('  api:') + 1);
  assert.equal(d.lineOf(['tasks', 'api', 'nope']), d.lineOf(['tasks', 'api']));
});

test('syntax errors block form edits', () => {
  const d = new ConfigDoc('tasks:\n  a: [\n');
  assert.equal(d.editable, false);
  assert.ok(d.syntaxErrors[0].line >= 2);
  assert.throws(() => d.set(['tasks', 'a'], 1), /syntax/);
});

test('mergeText applies changes to differently formatted text', () => {
  const orig = 'a: { x: 1 }\nb: 2   # note\nc: 3\n';
  const base = 'a: {x: 1}\nb: 2 # note\nc: 3\n';
  const next = 'a: {x: 1}\nb: 2 # note\nc: 4\n';
  assert.equal(mergeText(orig, base, next), 'a: { x: 1 }\nb: 2   # note\nc: 4\n');
  // A change inside a reformatted region takes the library's formatting for that region.
  const next2 = 'a: {x: 9}\nb: 2 # note\nc: 3\n';
  assert.equal(mergeText(orig, base, next2), 'a: {x: 9}\nb: 2   # note\nc: 3\n');
});

test('real example configs survive no-op and small edits', () => {
  for (const f of ['examples/webapp.yaml', 'examples/demo/procgraph.yaml']) {
    const src = readFileSync(new URL(`../../${f}`, import.meta.url), 'utf8');
    const d = new ConfigDoc(src);
    const first = d.keys(['tasks'])[0];
    const cmd = d.get(['tasks', first, 'cmd']);
    d.set(['tasks', first, 'description'], 'changed');
    d.set(['tasks', first, 'cmd'], cmd);
    assert.equal(changed(src, d.text).length, 1, `${f}: ${changed(src, d.text)}`);
  }
});

test('renaming a matrix task with a `<task>:` name template updates the template too', () => {
  const d = new ConfigDoc(`tasks:
  compile:
    matrix: { pkg: [core, web] }
    name: compile:\${pkg}
    cmd: tsc
  web:
    depends_on: compile:web
    cmd: serve
`);
  d.renameTask('compile', 'build');
  assert.equal(d.data().tasks.build.name, 'build:${pkg}');
  assert.equal(d.data().tasks.web.depends_on, 'build:web');
});

test('tasks and targets cannot be renamed onto each other', () => {
  const d = new ConfigDoc('tasks:\n  a: { cmd: x }\ntargets:\n  b: [a]\n');
  assert.throws(() => d.renameTask('a', 'b'), /already a target/);
  assert.throws(() => d.renameTarget('b', 'a'), /already a task/);
});

test('quotes needed only mid-typing are dropped; deliberate ones stay', () => {
  const d = new ConfigDoc('tasks:\n  a:\n    cmd: x\n    description: old\n    env: { DEBUG: "knex" }\n');
  for (const v of ['T', 'The', 'The ', 'The A']) d.set(['tasks', 'a', 'description'], v);
  assert.ok(d.text.includes('description: The A\n'), d.text);
  d.set(['tasks', 'a', 'env', 'DEBUG'], 'knex*');
  assert.ok(d.text.includes('DEBUG: "knex*"'), d.text);
});
