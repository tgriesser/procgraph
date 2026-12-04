// YAML syntax highlighting from the yaml package's lossless lexer.
import { CST, Lexer } from './vendor/yaml.mjs';

const PUNCT = new Set([
  'seq-item-ind',
  'explicit-key-ind',
  'map-value-ind',
  'flow-map-start',
  'flow-map-end',
  'flow-seq-start',
  'flow-seq-end',
  'comma',
  'block-scalar-header',
]);
const CLASS = {
  comment: 'comment',
  anchor: 'anchor',
  alias: 'anchor',
  tag: 'tag',
  'directive-line': 'meta',
  'doc-start': 'meta',
  'doc-end': 'meta',
  'single-quoted-scalar': 'string',
  'double-quoted-scalar': 'string',
};
const CONSTANT =
  /^(?:true|false|null|~|[-+]?(?:\d[\d_]*(?:\.[\d_]*)?|\.\d[\d_]*)(?:e[-+]?\d+)?|0x[\da-f_]+|0o[0-7_]+|[-+]?\.inf|\.nan)$/i;

/**
 * Splits YAML source into `[class, text]` runs whose texts concatenate back to `src`. `class` is
 * null for plain text (whitespace, newlines).
 */
export function yamlTokens(src) {
  const runs = [];
  let scalarNext = false;
  let blockNext = false;
  /** The last scalar run, while only spaces follow it — a `:` next makes it a key. */
  let keyCandidate = null;
  const push = (cls, text) => {
    const last = runs[runs.length - 1];
    if (last && last[0] === cls) last[1] += text;
    else runs.push([cls, text]);
    return runs[runs.length - 1];
  };
  for (const tok of new Lexer().lex(src)) {
    const type = CST.tokenType(tok);
    // Zero-width markers the lexer emits that aren't part of the source.
    if (type === 'doc-mode' || type === 'flow-error-end') continue;
    if (type === 'scalar') {
      scalarNext = true;
      continue;
    }
    if (!tok) {
      if (scalarNext) scalarNext = blockNext = false;
      continue;
    }
    if (scalarNext) {
      scalarNext = false;
      if (blockNext) {
        blockNext = false;
        push('string', tok);
        keyCandidate = null;
      } else {
        // A fresh run so a later `:` can retag just this scalar.
        runs.push([CONSTANT.test(tok) ? 'const' : 'string', tok]);
        keyCandidate = runs[runs.length - 1];
      }
      continue;
    }
    if (type === 'space') {
      push(null, tok);
      continue;
    }
    if (type === 'map-value-ind' && keyCandidate) keyCandidate[0] = 'key';
    if (type === 'block-scalar-header') blockNext = true;
    if (CLASS[type] === 'string') {
      runs.push(['string', tok]);
      keyCandidate = runs[runs.length - 1];
      continue;
    }
    keyCandidate = null;
    push(PUNCT.has(type) ? 'punct' : (CLASS[type] ?? null), tok);
  }
  if (runs.map((r) => r[1]).join('') !== src) return [[null, src]];
  return runs;
}
