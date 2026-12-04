import { test } from 'node:test';
import assert from 'node:assert/strict';
import { formatDashboard, formatEditor, parseDashboard, parseEditor } from '../../src/ui/web/assets/router.js';

const url = (s) => new URL(s, 'http://localhost');

test('dashboard URLs round-trip', () => {
  const cases = [
    ['/', { task: null, tab: 'logs' }],
    ['/graph', { task: null, tab: 'graph' }],
    ['/tasks/api', { task: 'api', tab: 'logs' }],
    ['/tasks/api/resources', { task: 'api', tab: 'resources' }],
    ['/tasks/test%3Anode%2F18%20x/details', { task: 'test:node/18 x', tab: 'details' }],
  ];
  for (const [path, route] of cases) {
    assert.deepEqual(parseDashboard(url(path)), route, path);
    assert.equal(formatDashboard(route), path);
  }
});

test('dashboard: legacy hashes, unknown tabs and bad escapes fall back', () => {
  assert.deepEqual(parseDashboard(url('/#web%20app')), { task: 'web app', tab: 'logs' });
  assert.deepEqual(parseDashboard(url('/tasks/api/bogus')), { task: 'api', tab: 'logs' });
  assert.deepEqual(parseDashboard(url('/tasks/api/logs')), { task: 'api', tab: 'logs' });
  assert.deepEqual(parseDashboard(url('/tasks')), { task: null, tab: 'logs' });
  assert.deepEqual(parseDashboard(url('/tasks/%E0%A4%A')), { task: null, tab: 'logs' });
  assert.equal(formatDashboard({ task: 'api', tab: 'logs' }), '/tasks/api');
});

test('editor URLs round-trip', () => {
  const cases = [
    ['/edit/settings', { section: 'settings', key: null, view: 'form' }],
    ['/edit/tasks', { section: 'tasks', key: null, view: 'form' }],
    ['/edit/tasks/web', { section: 'tasks', key: 'web', view: 'form' }],
    ['/edit/profiles/ci%2Fslow?view=yaml', { section: 'profiles', key: 'ci/slow', view: 'yaml' }],
  ];
  for (const [path, route] of cases) {
    assert.deepEqual(parseEditor(url(path)), route, path);
    assert.equal(formatEditor(route), path);
  }
});

test('editor: default, legacy hashes and unknown sections', () => {
  assert.deepEqual(parseEditor(url('/edit')), { section: null, key: null, view: 'form' });
  assert.deepEqual(parseEditor(url('/edit?view=yaml')), { section: null, key: null, view: 'yaml' });
  assert.deepEqual(parseEditor(url('/edit#targets/default')), { section: 'targets', key: 'default', view: 'form' });
  assert.deepEqual(parseEditor(url('/edit/bogus/x')), { section: null, key: null, view: 'form' });
  assert.deepEqual(parseEditor(url('/edit/settings/x')), { section: 'settings', key: null, view: 'form' });
  assert.deepEqual(parseEditor(url('/edit/tasks/web?view=nope')), { section: 'tasks', key: 'web', view: 'form' });
});
