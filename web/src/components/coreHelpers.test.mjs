import assert from 'node:assert/strict';
import test from 'node:test';
import {
  formatBtwCost,
  formatTuckBytes,
  isValidModelPickerNeeds,
  parseOptionalPositiveInt,
  reorderWaitingItems,
  splitMarkdownFences,
  bringIntoView,
  isModelList,
  isQueueList,
  isSideAnswer,
  listFailureText,
  pressCounter,
  sendGate,
  withControlHeld,
} from './coreHelpers.ts';

test('reorderWaitingItems swaps only waiting items and skips sending items', () => {
  const items = [
    { id: 's1', state: 'sending' },
    { id: 'a', state: 'queued' },
    { id: 's2', state: 'sending' },
    { id: 'b', state: 'queued' },
    { id: 'c', state: 'unsure' },
  ];

  // Moving waiting[0] ('a') down swaps with waiting[1] ('b'), leaving sending items in place.
  assert.deepEqual(reorderWaitingItems(items, 0, 1), ['s1', 'b', 's2', 'a', 'c']);
  // Moving waiting[1] ('b') up swaps with waiting[0] ('a').
  assert.deepEqual(reorderWaitingItems(items, 1, -1), ['s1', 'b', 's2', 'a', 'c']);
  // Moving waiting[2] ('c') up swaps with waiting[1] ('b').
  assert.deepEqual(reorderWaitingItems(items, 2, -1), ['s1', 'a', 's2', 'c', 'b']);
});

test('reorderWaitingItems returns null when out of bounds or invalid', () => {
  const items = [
    { id: 's1', state: 'sending' },
    { id: 'a', state: 'queued' },
    { id: 'b', state: 'queued' },
  ];

  assert.equal(reorderWaitingItems(items, 0, -1), null);
  assert.equal(reorderWaitingItems(items, 1, 1), null);
  assert.equal(reorderWaitingItems(items, -1, 1), null);
  assert.equal(reorderWaitingItems(items, 5, -1), null);
  assert.equal(reorderWaitingItems([{ id: 's1', state: 'sending' }], 0, 1), null);
  assert.equal(reorderWaitingItems([], 0, 1), null);
});

test('splitMarkdownFences handles LF, CRLF, trailing spaces, and unclosed fences', () => {
  assert.deepEqual(splitMarkdownFences(''), []);
  assert.deepEqual(splitMarkdownFences('hello world'), [{ type: 'text', body: 'hello world' }]);

  const lf = 'Intro\n```ts\nconst x = 1;\n```\nOutro';
  assert.deepEqual(splitMarkdownFences(lf), [
    { type: 'text', body: 'Intro\n' },
    { type: 'code', lang: 'ts', body: 'const x = 1;' },
    { type: 'text', body: 'Outro' },
  ]);

  const crlf = 'Before\r\n```python   \r\nprint(1)\r\n```  \r\nAfter';
  assert.deepEqual(splitMarkdownFences(crlf), [
    { type: 'text', body: 'Before\r\n' },
    { type: 'code', lang: 'python', body: 'print(1)' },
    { type: 'text', body: 'After' },
  ]);

  const streaming = 'Working:\n```rust\nfn main() {';
  assert.deepEqual(splitMarkdownFences(streaming), [
    { type: 'text', body: 'Working:\n' },
    { type: 'code', lang: 'rust', body: 'fn main() {', unclosed: true },
  ]);

  const noLang = '```\necho hi\n```';
  assert.deepEqual(splitMarkdownFences(noLang), [
    { type: 'code', lang: 'code', body: 'echo hi' },
  ]);

  const emptyBlock = '```ts\n```\nAfter';
  assert.deepEqual(splitMarkdownFences(emptyBlock), [
    { type: 'code', lang: 'ts', body: '' },
    { type: 'text', body: 'After' },
  ]);

  const trailingBlank = '```ts\na\n\n```';
  assert.deepEqual(splitMarkdownFences(trailingBlank), [
    { type: 'code', lang: 'ts', body: 'a\n' },
  ]);

  const indented = '  ```ts\nx\n  ```';
  assert.deepEqual(splitMarkdownFences(indented), [
    { type: 'code', lang: 'ts', body: 'x' },
  ]);

  const midLine = 'Use ```inline``` here\n```js\nconst y = 2;\n```';
  assert.deepEqual(splitMarkdownFences(midLine), [
    { type: 'text', body: 'Use ```inline``` here\n' },
    { type: 'code', lang: 'js', body: 'const y = 2;' },
  ]);
});

const t = (body) => ({ type: 'text', body });
const c = (lang, body) => ({ type: 'code', lang, body });

test('a fence that shares its line with text opens a block', () => {
  for (const [opener, before, lang] of [
    ['1. ```bash', '1. ', 'bash'],
    ['- ```js', '- ', 'js'],
    ['* ```', '* ', 'code'],
    ['2) ```sh', '2) ', 'sh'],
    ['Run this: ```bash', 'Run this: ', 'bash'],
    ['Run `ls`, then: ```bash', 'Run `ls`, then: ', 'bash'],
    ['> ```py', '> ', 'py'],
    ['Then: ```js title="a"', 'Then: ', 'js'],
  ]) {
    assert.deepEqual(
      splitMarkdownFences(`${opener}\necho hi\n\`\`\`\nAfter`),
      [t(before), c(lang, 'echo hi'), t('After')],
      opener,
    );
  }
});

test('c# and info strings after the language are read', () => {
  for (const [info, lang] of [
    ['c#', 'c#'],
    ['c++', 'c++'],
    ['js title="a"', 'js'],
    ['js {1,3}', 'js'],
    ['bash filename.sh', 'bash'],
    [' python', 'python'],
    ['{.python}', 'code'],
  ]) {
    assert.deepEqual(splitMarkdownFences(`\`\`\`${info}\nx\n\`\`\``), [c(lang, 'x')], info);
  }
  // Anything else written there is kept as code, not dropped.
  assert.deepEqual(splitMarkdownFences('```bash ls -la\ncd /\n```'), [c('bash', 'ls -la\ncd /')]);
});

test('a closing fence that shares its line keeps code and text apart', () => {
  for (const [name, source, expected] of [
    ['after code', '```sh\necho hi```\nAfter', [c('sh', 'echo hi'), t('After')]],
    ['after code and a space', '```sh\necho hi ```\nAfter', [c('sh', 'echo hi '), t('After')]],
    ['after a quoted string', '```sh\necho "hi"```\nAfter', [c('sh', 'echo "hi"'), t('After')]],
    ['between code and text', '```sh\nls``` Then look.\nAfter', [c('sh', 'ls'), t(' Then look.\nAfter')]],
    ['stuck to the next sentence', '```sh\nls```Then look.\nAfter', [c('sh', 'ls'), t('Then look.\nAfter')]],
    ['before a full stop', '```sh\nls```.\nAfter', [c('sh', 'ls'), t('.\nAfter')]],
    ['before text','```sh\nls\n``` Then look.\nAfter', [c('sh', 'ls'), t(' Then look.\nAfter')]],
    ['before glued text', '```sh\nls\n```Then look.\nAfter', [c('sh', 'ls'), t('Then look.\nAfter')]],
    [
      'before another opening',
      '```sh\nls\n``` Or: ```js\n1\n```',
      [c('sh', 'ls'), t(' Or: '), c('js', '1')],
    ],
    ['CRLF', '```sh\r\nls``` Done.\r\n', [c('sh', 'ls'), t(' Done.\r\n')]],
  ]) {
    assert.deepEqual(splitMarkdownFences(source), expected, name);
  }
});

test('backticks that belong to the code or a sentence are not fences', () => {
  for (const body of [
    's = "```"',
    "s.split('```')",
    'start = "```python"',
    'print("use ``` here")',
    '// use ``` to fence',
    'x = "\\```"',
    '```bash',
    'const fence = /```(\\w+)/g;',
  ]) {
    assert.deepEqual(splitMarkdownFences(`\`\`\`js\n${body}\n\`\`\`\nAfter`).at(0), c('js', body), body);
  }
  // A longer fence holds a shorter one.
  assert.deepEqual(splitMarkdownFences('````md\n```\ninner\n```\n````'), [c('md', '```\ninner\n```')]);
  for (const sentence of [
    'Use ```inline``` here\n',
    'Write ```inline```\n',
    '``` is how a block starts\n',
    'Type ``` to start\n',
  ]) {
    assert.deepEqual(splitMarkdownFences(sentence), [t(sentence)], sentence);
  }
  // The language may still be arriving.
  assert.deepEqual(splitMarkdownFences('Run: ```ba'), [t('Run: ```ba')]);
});

test('splitting a huge text takes one pass', () => {
  const huge = [
    `\`\`\`${'a'.repeat(200_000)} !`,
    `\`\`\`js ${' '.repeat(200_000)}x`,
    '```a``` '.repeat(30_000),
    'x\n```js\ny\n```\n'.repeat(20_000),
    `${'``` '.repeat(30_000)}\n`,
    `\`\`\`js\n${'"``` '.repeat(30_000)}\n`,
    `${' '.repeat(200_000)}x\n`,
  ];
  const started = performance.now();
  for (const text of huge) splitMarkdownFences(`${text}\n`);
  assert.ok(performance.now() - started < 3000, `${performance.now() - started} ms`);
});

const later = () => {
  let answer;
  const promise = new Promise((resolve) => (answer = resolve));
  return { promise, answer };
};

test('the newest press of Use wins, whichever answer comes back first', async () => {
  for (const order of [[0, 1], [1, 0]]) {
    const press = pressCounter();
    const chosen = [];
    const answers = [later(), later()];
    const presses = ['paid', 'local'].map(async (model, i) => {
      const newest = press();
      await answers[i].promise;
      if (newest()) chosen.push(model);
    });
    for (const i of order) answers[i].answer();
    await Promise.all(presses);
    assert.deepEqual(chosen, ['local'], `answers in order ${order}`);
  }
});

test('Cancel and Unload are always sent; only the same load is held back', () => {
  const gate = sendGate();
  const load = '/api/model-picker/load';
  const done = gate(load, { model_id: 'a' });
  assert.ok(done);
  assert.equal(gate(load, { model_id: 'a' }), null);
  assert.ok(gate(load, { model_id: 'b' }));
  assert.ok(gate(load, { model_id: 'a', confirm_too_large: true }));
  for (const url of ['/api/model-picker/cancel', '/api/model-picker/unload', '/api/model-picker/predictive']) {
    assert.ok(gate(url, { engine: 'ollama' }), url);
    assert.ok(gate(url, { engine: 'ollama' }), url);
  }
  done();
  assert.ok(gate(load, { model_id: 'a' }));
});

test('a held control is free again before the list reloads, also after a failure', async () => {
  const seen = [];
  const reload = later();
  const change = withControlHeld(
    (held) => seen.push(held ? 'held' : 'free'),
    async () => (seen.push('change'), true),
    () => (seen.push('reload'), reload.promise),
  );
  await new Promise((resolve) => setImmediate(resolve));
  // The reload has not answered, and the control is already free.
  assert.deepEqual(seen, ['held', 'change', 'free', 'reload']);
  reload.answer();
  await change;

  const failures = [async () => false, async () => Promise.reject(new Error('lost'))];
  for (const failure of failures) {
    const after = [];
    await withControlHeld((held) => after.push(held), failure, async () => after.push('reload')).catch(() => {});
    assert.deepEqual(after, [true, false]);
  }
});

test('bringing an error into view returns nothing, though scrollIntoView may return a Promise', () => {
  const asked = [];
  const element = { scrollIntoView: (options) => (asked.push(options), Promise.resolve()) };
  assert.equal(bringIntoView(element), undefined);
  assert.equal(bringIntoView(null), undefined);
  assert.deepEqual(asked, [{ block: 'nearest' }]);
});

test('a model list without the expected fields is not an empty list', () => {
  const field = { value: null, source: 'unknown' };
  const names = 'disk_gb memory_gb quant declared_ctx loaded_ctx loaded licence tok_per_sec capabilities'.split(' ');
  const entry = { provider: 'ollama', model_id: 'a', name: 'a', fit: {}, ...Object.fromEntries(names.map((n) => [n, field])) };
  const list = { entries: [entry], notes: [], choice: { reasons: [], runners_up: [] } };
  assert.equal(isModelList(list), true);
  assert.equal(isModelList({ ...list, entries: [] }), true);
  for (const bad of [
    null,
    {},
    [],
    { ...list, entries: undefined },
    { ...list, notes: undefined },
    { ...list, choice: undefined },
    { ...list, choice: { reasons: [] } },
    { ...list, entries: [null] },
    { ...list, entries: [{ ...entry, fit: undefined }] },
    { ...list, entries: [{ ...entry, licence: undefined }] },
  ]) {
    assert.equal(isModelList(bad), false, JSON.stringify(bad));
  }
});

test('a queue list or side answer without the expected fields is refused', () => {
  const item = { id: 'i', state: 'queued', text: 't' };
  assert.equal(isQueueList({ items: [], running: false }), true);
  assert.equal(isQueueList({ items: [item], running: true }), true);
  for (const bad of [null, {}, { running: false }, { items: [] }, { items: [{}], running: false }]) {
    assert.equal(isQueueList(bad), false, JSON.stringify(bad));
  }
  const answer = { id: 'i', question: 'q', answer: 'a', backed: false };
  assert.equal(isSideAnswer(answer), true);
  for (const bad of [null, {}, { ...answer, answer: undefined }, { ...answer, id: 1 }, { ...answer, backed: undefined }]) {
    assert.equal(isSideAnswer(bad), false, JSON.stringify(bad));
  }
});

test('a list that hit its time limit says it took too long', async () => {
  const signal = AbortSignal.timeout(1);
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.match(listFailureText(signal), /took too long/);
  assert.equal(listFailureText(new AbortController().signal), 'The gateway could not be reached.');
  assert.equal(listFailureText(undefined), 'The gateway could not be reached.');
});

test('parseOptionalPositiveInt handles whitespace, invalid values, and valid numbers', () => {
  assert.equal(parseOptionalPositiveInt(''), null);
  assert.equal(parseOptionalPositiveInt('   '), null);
  assert.equal(parseOptionalPositiveInt('\t\n'), null);
  assert.equal(parseOptionalPositiveInt('-1'), null);
  assert.equal(parseOptionalPositiveInt('abc'), null);
  assert.equal(parseOptionalPositiveInt('NaN'), null);
  assert.equal(parseOptionalPositiveInt('Infinity'), null);
  assert.equal(parseOptionalPositiveInt('0'), 0);
  assert.equal(parseOptionalPositiveInt(' 4096 '), 4096);
  assert.equal(parseOptionalPositiveInt('4.5'), 4.5);
});

test('isValidModelPickerNeeds accepts only known confirmation kinds', () => {
  assert.equal(isValidModelPickerNeeds('confirm_too_large'), true);
  assert.equal(isValidModelPickerNeeds('replace'), true);
  assert.equal(isValidModelPickerNeeds('confirm_in_use'), true);
  assert.equal(isValidModelPickerNeeds('program'), true);

  assert.equal(isValidModelPickerNeeds('unknown_kind'), false);
  assert.equal(isValidModelPickerNeeds('toString'), false);
  assert.equal(isValidModelPickerNeeds('constructor'), false);
  assert.equal(isValidModelPickerNeeds(''), false);
  assert.equal(isValidModelPickerNeeds(null), false);
  assert.equal(isValidModelPickerNeeds(42), false);
});

test('formatTuckBytes formats valid byte counts and rejects invalid inputs', () => {
  assert.equal(formatTuckBytes(0), '0 B');
  assert.equal(formatTuckBytes(512), '512 B');
  assert.equal(formatTuckBytes(1024), '1.0 KB');
  assert.equal(formatTuckBytes(1536), '1.5 KB');
  assert.equal(formatTuckBytes(1024 * 1024), '1.0 MB');
  assert.equal(formatTuckBytes(2.5 * 1024 * 1024), '2.5 MB');
  assert.equal(formatTuckBytes(2 * 1024 * 1024 * 1024), '2.0 GB');

  assert.equal(formatTuckBytes(Number.NaN), 'Unknown size');
  assert.equal(formatTuckBytes(-10), 'Unknown size');
  assert.equal(formatTuckBytes(Number.POSITIVE_INFINITY), 'Unknown size');
  assert.equal(formatTuckBytes('1024'), 'Unknown size');
  assert.equal(formatTuckBytes(null), 'Unknown size');
  assert.equal(formatTuckBytes(undefined), 'Unknown size');
});

test('formatBtwCost formats finite numbers to 5 decimals and returns null otherwise', () => {
  assert.equal(formatBtwCost(0), '0.00000');
  assert.equal(formatBtwCost(0.0123456), '0.01235');
  assert.equal(formatBtwCost(1.5), '1.50000');

  assert.equal(formatBtwCost(Number.NaN), null);
  assert.equal(formatBtwCost(-0.001), null);
  assert.equal(formatBtwCost(Number.POSITIVE_INFINITY), null);
  assert.equal(formatBtwCost('0.01'), null);
  assert.equal(formatBtwCost(null), null);
  assert.equal(formatBtwCost(undefined), null);
});
