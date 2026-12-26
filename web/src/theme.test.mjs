import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { LAYOUT_KEY } from './mobile/shell/layout.ts';
import { savedTheme, THEME_KEY } from './theme.ts';

const holding = (value) => () => ({ getItem: (key) => (key === THEME_KEY ? value : null) });
const source = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');

test('the chosen look is read back', () => {
  assert.equal(savedTheme(holding('dark')), 'dark');
  assert.equal(savedTheme(holding('light')), 'light');
});

test('nothing chosen, or anything else stored, is light', () => {
  assert.equal(savedTheme(holding(null)), 'light');
  assert.equal(savedTheme(holding('blue')), 'light');
});

test('storage that refuses is light', () => {
  const refused = () => { throw new Error('refused'); };
  assert.equal(savedTheme(refused), 'light');
  assert.equal(savedTheme(() => ({ getItem: refused })), 'light');
});

test('the page starts from the saved look, before it writes one', () => {
  const page = source('./App.tsx');
  assert.match(page, /const \[theme, setTheme\] = useState<Theme>\(\(\) => savedTheme\(\)\);/);
  // Reading it later would be after the default had been stored over it.
  assert.doesNotMatch(page, /getItem\((THEME_KEY|'harness-theme')\)/);
  assert.match(page, /useLayoutEffect\(\(\) => \{\s*document\.documentElement\.setAttribute\('data-theme', theme\);/);
});

/** The page's own script, run as it stands against stand-ins. */
function start(storage) {
  const head = source('../index.html').split('</head>')[0];
  // Cut out by position: our own file, in which the tag is written one way.
  const opens = head.indexOf('<script>');
  const closes = head.indexOf('</script>', opens);
  assert.ok(opens >= 0 && closes > opens, 'the head has its script');
  const code = head.slice(opens + '<script>'.length, closes);
  const set = [];
  const document = { documentElement: { setAttribute: (...attribute) => set.push(attribute) } };
  new Function('localStorage', 'document', code)(storage, document);
  return set;
}

test('a dark look is set in the head, before anything is painted', () => {
  assert.deepEqual(start(holding('dark')()), [['data-theme', 'dark']]);
  for (const value of ['light', null, 'blue']) assert.deepEqual(start(holding(value)()), [], String(value));
  assert.deepEqual(start({ getItem: () => { throw new Error('refused'); } }), []);
});

test('the phone layout is left to its own look', () => {
  const stored = (layout) => ({ getItem: (key) => ({ [THEME_KEY]: 'dark', [LAYOUT_KEY]: layout })[key] ?? null });
  assert.deepEqual(start(stored('mobile')), []);
  assert.deepEqual(start(stored('full')), [['data-theme', 'dark']]);
});
