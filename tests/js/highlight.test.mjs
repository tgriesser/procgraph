import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { yamlTokens } from '../../src/ui/web/assets/highlight.js';

const classes = (src) => yamlTokens(src).filter(([cls]) => cls).map(([cls, text]) => `${cls}:${text}`);

test('tags keys, values, comments and indicators', () => {
  assert.deepEqual(classes('version: 1 # pinned\nenv: { NODE_ENV: test, "Q": \'x\' }\n'), [
    'key:version', 'punct::', 'const:1', 'comment:# pinned',
    'key:env', 'punct::', 'punct:{', 'key:NODE_ENV', 'punct::', 'string:test', 'punct:,',
    'key:"Q"', 'punct::', "string:'x'", 'punct:}',
  ]);
});

test('block scalars are one string, even with # inside', () => {
  assert.deepEqual(classes('cmd: |\n  echo hi # not a comment\nnext: true\n'), [
    'key:cmd', 'punct::', 'punct:|', 'string:  echo hi # not a comment\n', 'key:next', 'punct::', 'const:true',
  ]);
});

test('anchors, aliases, tags and sequences', () => {
  assert.deepEqual(classes('a: &x !!str 10s\nb: *x\nc:\n  - [d, 2]\n'), [
    'key:a', 'punct::', 'anchor:&x', 'tag:!!str', 'string:10s', 'key:b', 'punct::', 'anchor:*x',
    'key:c', 'punct::', 'punct:-', 'punct:[', 'string:d', 'punct:,', 'const:2', 'punct:]',
  ]);
});

test('runs always concatenate back to the source', () => {
  const srcs = [
    readFileSync(new URL('../../examples/webapp.yaml', import.meta.url), 'utf8'),
    '"unterminated\n  x: 1',
    '{ a: [',
    'a: |\nb: 1',
    'url: http://a:b/c#frag\n\t- x\n',
    '',
  ];
  for (const src of srcs) assert.equal(yamlTokens(src).map(([, t]) => t).join(''), src);
});
