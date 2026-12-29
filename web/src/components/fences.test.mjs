// What must hold for any reply: a warning never lands in a Copy block, no text
// is lost, and splitting takes linear time.
import assert from 'node:assert/strict';
import test from 'node:test';
import { canCopy, splitMarkdownFences } from './coreHelpers.ts';

const F = '```';
const codeOf = (source) => splitMarkdownFences(source).filter((s) => s.type === 'code');
const inCode = (source) => codeOf(source).map((s) => `${s.lang}\n${s.body}`).join('\n');
const inText = (source) => splitMarkdownFences(source).filter((s) => s.type === 'text').map((s) => s.body).join('');
const WARNING = 'WARNING: this deletes your files.';
const lines = (...all) => all.join('\n');

/** As `main` splits: what it shows outside a code block. */
function mainText(content) {
  return content.replace(/```([a-zA-Z0-9_+-]*)\n([\s\S]*?)```/g, '\n');
}

test('a block inside a markdown answer does not turn the warning into code', () => {
  const inner = [F + 'bash', 'rm -rf build', F];
  for (const source of [
    lines(F + 'markdown', '# Title', ...inner, 'Enjoy.', F, WARNING, ''),
    lines(F + 'md', ...inner, 'and', ...inner, 'Enjoy.', F, WARNING, ''),
    lines(F + 'python', 's = """', F + 'json', '{}', F, '"""', F, WARNING, ''),
  ]) {
    assert.ok(inText(source).includes(WARNING), source);
    assert.equal(codeOf(source).length, 1, source);
    assert.ok(codeOf(source)[0].body.includes(F), source);
  }
});

test('an outer block that never closes ends where the inner one did', () => {
  for (const source of [
    lines(F + 'sh', 'ls', F + 'bash', 'pwd', F, WARNING, ''),
    lines(F + 'markdown', F + 'bash', 'pwd', F, WARNING, F + 'js', '1', F, ''),
  ]) {
    assert.ok(inText(source).includes(WARNING), source);
    assert.ok(!inCode(source).includes(WARNING), source);
  }
});

const CLOSINGS = [
  [`rm -rf x ${F} `, WARNING],
  [`rm -rf x ${F}`, WARNING],
  [`npm start${F}`, '(Note: WARNING)'],
  [`npm start ${F} `, '(Note: WARNING)'],
  [F, '**WARNING**'],
  [`${F} `, '**WARNING**'],
  [F, '⚠️ WARNING'],
  [`${F} `, '⚠️ WARNING'],
  [F, 'then WARNING'],
  [`${F} `, 'then WARNING'],
  [`echo "hi"${F} `, "don't run WARNING"],
  [`# it's ${F} `, "WARNING, don't"],
  [`// use ${F} `, 'WARNING'],
];

test('text after a closing fence on its line is shown as text', () => {
  for (const [closing, rest] of CLOSINGS) {
    const source = lines(F + 'sh', 'ls', closing + rest, '');
    assert.ok(inText(source).includes(rest), source);
    assert.ok(!inCode(source).includes('WARNING'), source);
  }
});

test('quoted backticks stay in the code, an unmatched quote does not', () => {
  for (const body of [`s = "${F}"`, `s.split('${F}')`, `a = 'x' + "${F}y"`, `b = rb'${F}'`, `x = "\\${F}"`]) {
    const source = lines(F + 'py', body, 'more', F, 'After', '');
    assert.equal(codeOf(source)[0].body, `${body}\nmore`, body);
    assert.equal(inText(source), 'After\n', body);
  }
  // The quote is closed before the fence, or never closed at all.
  for (const last of [`echo "a" ${F} ${WARNING}`, `echo "a ${F} ${WARNING}`, `it's${F} ${WARNING}`]) {
    assert.ok(inText(lines(F + 'sh', last, '')).includes(WARNING), last);
  }
});

/** A seeded generator, so that a failure can be repeated. */
function random(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

test('in a random mix of whole blocks no prose ever lands in a block', () => {
  const next = random(20261224);
  const pick = (all) => all[Math.floor(next() * all.length)];
  let n = 0;
  const code = () => `code${n++}`;
  const prose = [];
  const say = () => {
    const word = `PROSE${n++}`;
    prose.push(word);
    return word;
  };
  const inner = () => [F + pick(['bash', 'js', 'json', 'tsx:src/a.tsx']), code(), F];
  const units = [
    () => [say()],
    () => [F + pick(['', 'sh', 'js title="a"']), code(), F],
    () => [F + 'sh', code(), F + pick(['', ' ']) + pick(['', '**', '⚠️ ', 'then ']) + say()],
    () => [F + 'sh', code() + pick(['', ' ']) + F + pick(['', ' ']) + `(${say()}`],
    () => [F + pick(['md', 'markdown']), code(), ...inner(), ...(next() < 0.5 ? inner() : []), F],
    () => [F + 'python', 's = """', F + 'json', code(), F, '"""', F],
    () => [`1. ${F}bash`, code(), F],
    () => [`Run ${say()}: ${F}sh`, code(), F],
    () => [F + 'py', `s = "${F}"`, F],
  ];
  for (let round = 0; round < 3000; round++) {
    prose.length = 0;
    const source = Array.from({ length: 1 + Math.floor(next() * 7) }, () => pick(units)()).flat().join(pick(['\n', '\r\n'])) + '\n';
    const text = inText(source);
    for (const word of prose) assert.ok(text.includes(word), `${word} in ${JSON.stringify(source)}`);
  }
});

test('where main shows text after a block, so do we', () => {
  for (const [closing, rest] of CLOSINGS) {
    const source = lines(F + 'sh', 'ls', closing + rest, '');
    assert.ok(mainText(source).includes(rest), `main: ${source}`);
  }
});

test('a shorter fence does not end a longer block that never closes', () => {
  for (const inner of [[F], [`${F}bash`, 'x', F], [`ls ${F}`]]) {
    const source = lines(`${F}\`md`, ...inner, 'After', '');
    assert.deepEqual(splitMarkdownFences(source), [
      { type: 'code', lang: 'md', body: [...inner, 'After'].join('\n'), unclosed: true },
    ]);
  }
});

test('only a whole block with something in it can be copied', () => {
  const [stray] = codeOf(lines('rm -rf build', F, WARNING, ''));
  assert.ok(stray.body.includes(WARNING));
  assert.equal(canCopy(stray), false);
  const [empty] = codeOf(lines('Then:', `${F}sh`, ''));
  assert.equal(canCopy(empty), false);
  const [whole] = codeOf(lines(`${F}sh`, 'ls', F, ''));
  assert.equal(canCopy(whole), true);
});

test('no text is ever lost', () => {
  for (const info of ['bash ./install.sh', 'bash PORT=3000', 'json {"a":1}', 'src/App.tsx', 'title="src/a.js"', 'PORT=3000', 'tsx:src/App.tsx', 'js {1,3}', 'bash ls -la']) {
    const [block] = codeOf(lines(F + info, 'x', F));
    assert.deepEqual([block?.lang, block?.body], [info, 'x'], info);
  }
  const next = random(7);
  const pick = (all) => all[Math.floor(next() * all.length)];
  const parts = [F, F, F + '`', ' ', ' ', '\n', '\n', '\r\n', 'a', 'B', 'bash', 'md', './i.sh', '{1}', 'x=1', '"', "'", '\\', '.', ':', '- ', '1. ', '**', '#', '⚠️'];
  const ink = (s) => s.replace(/`{3,}/g, ' ').replace(/\s/g, '');
  for (let round = 0; round < 6000; round++) {
    const source = Array.from({ length: 1 + Math.floor(next() * 30) }, () => pick(parts)).join('');
    const output = ink(splitMarkdownFences(source).map((s) => (s.type === 'code' ? `${s.lang} ${s.body}` : s.body)).join(' '));
    let at = 0;
    for (const ch of ink(source)) {
      at = output.indexOf(ch, at) + 1;
      assert.ok(at > 0, `${JSON.stringify(ch)} lost from ${JSON.stringify(source)}`);
    }
  }
});

/**
 * Fails, rather than hangs, when splitting takes a second or more, and returns
 * the time. A busy machine can pause at any moment, so the fastest of up to
 * three tries counts: a slow scan is slow every time. A try of over ten
 * seconds is not repeated.
 */
function atOnce(name, text) {
  let best = Infinity;
  for (let tries = 0; tries < 3 && best >= 1000; tries++) {
    const started = performance.now();
    splitMarkdownFences(text);
    const took = performance.now() - started;
    best = Math.min(best, took);
    if (took > 10_000) break;
  }
  assert.ok(best < 1000, `${name}: ${best.toFixed(0)} ms`);
  return best;
}

// The places where an expression reads the text: after a fence that opens a
// line, one that follows words, inside a block, and after a fence in a block.
const PLACES = {
  'at the start': (s) => `${F}${s}\n`,
  'after a language': (s) => `${F}js${s}\n`,
  'after words': (s) => `Run: ${F}js${s}\n`,
  'in a block': (s) => `${F}js\n${s}\n`,
  'on an inner fence': (s) => `${F}md\n${F}js${s}\n`,
};

test('a label with braces in its values is read at once', () => {
  // The string CodeQL names for exponential backtracking. A broken expression
  // never ends on thousands of them; with about 30 it ends, and fails.
  for (const piece of ['!{}\t-=', '!{{}}\t-=', ' a={}', ' a=b{}', '{}']) {
    for (const [place, put] of Object.entries(PLACES)) {
      atOnce(`${piece} ${place}`, put(`\t-=${piece.repeat(20_000)}"`));
    }
  }
});

test('rows and mixes of the characters the expressions use are split at once', () => {
  const size = 200_000;
  const chars = [' ', '\t', '1', 'a', 'r', '{', '}', '=', '"', "'", '`', '-', '.', ')', '!', ':', ',', '#', '+', '\\', '\r'];
  for (const [place, put] of Object.entries(PLACES)) {
    for (const ch of chars) atOnce(`${JSON.stringify(ch)} ${place}`, put(`${ch.repeat(size)}x`));
  }
  const next = random(99);
  const parts = [...chars, ' ', ' ', '=', '{', '}', F, ' a=', '{}', '\n'];
  for (let round = 0; round < 8; round++) {
    // Every second mix is one long line.
    const from = round % 2 ? parts : parts.filter((part) => part !== '\n');
    const mix = Array.from({ length: size / 2 }, () => from[Math.floor(next() * from.length)]).join('');
    for (const [place, put] of Object.entries(PLACES)) atOnce(`mix ${round} ${place}`, put(mix));
  }
});

test('a 200 KB reply of any awkward shape is split at once', () => {
  const size = 200_000;
  const fill = (piece) => piece.repeat(Math.ceil(size / piece.length));
  const shapes = {
    'long language': `${F}${fill('a')} !`,
    'long space': `${F}js ${fill(' ')}x`,
    'long word with dots': `${F}bash ${fill('./')} x.`,
    'long attributes': `${F}js ${fill('a=1 ')}!`,
    'pairs on a line': fill(`${F}a${F} `),
    'many blocks': fill(`x\n${F}js\ny\n${F}\n`),
    'many runs on an opening line': fill(`${F} `),
    'quoted fences on one line': `${F}js\n${fill(`"${F}" `)}`,
    'quoted fences, unquoted end': `${F}js\n${fill(`"${F}" `)}${F}`,
    'quotes only': `${F}js\n${fill(`" ' `)}`,
    'indent': `${fill(' ')}x`,
    'indented fence in a block': `${F}js\n${fill(' ')}${F}a`,
    'inner blocks, never closed': `${F}md\n${fill(`${F}a\n${F}\n`)}${F}a`,
    'alternating inner blocks': fill(`${F}x\n${F}a\n${F}\n`),
    'ticks': fill('`'),
    'closes mid-line': fill(`${F}a\nb ${F} `),
  };
  for (const [name, text] of Object.entries(shapes)) {
    // The target is under 200 ms; the room up to atOnce's limit is for a busy
    // machine, and the quadratic scans this guards against took about a minute.
    const took = atOnce(name, `${text}\n`);
    if (process.env.SHOW_TIMES) console.log(name, took.toFixed(0));
  }
});
