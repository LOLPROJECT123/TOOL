// Text on accent fills, the sidebar, switched-off fields, small marks and the
// context bars: the ratios are worked out from the colours in the sources.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
const sheet = (path) =>
  [...read(path).replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(([, selector, body]) => ({ selector: selector.trim(), body }));

const css = sheet('./index.css');
const theme = (selector) =>
  Object.fromEntries(
    [...css.find((r) => r.selector === selector).body.matchAll(/(--[\w-]+):\s*(#[0-9a-f]{6})/gi)].map((m) => [m[1], m[2]]),
  );
const light = theme(':root');
const dark = { ...light, ...theme("[data-theme='dark']") };

const rgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
const lum = (c) =>
  c.map((v) => v / 255).map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4))
    .reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
const ratio = (a, b) => {
  const [x, y] = [a, b].map((c) => lum(typeof c === 'string' ? rgb(c) : c));
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
};
const enough = (ink, fill, what) => assert.ok(ratio(ink, fill) >= 4.5, `${what}: ${ratio(ink, fill).toFixed(2)}`);

test('text on an accent fill can be read, also under the pointer', () => {
  for (const [name, t] of [['light', light], ['dark', dark]]) {
    for (const fill of ['--accent', '--accent-hover']) enough(t['--on-accent'], t[fill], `${name} ${fill}`);
  }
  assert.equal(light['--on-accent'], '#ffffff', 'light stays white');
  assert.match(css.find((r) => r.selector === ':root').body, /--m-on-accent:\s*var\(--on-accent\);/);
});

test('every rule that writes on an accent fill takes the theme colour for it', () => {
  const sheets = [
    './components/onboarding/onboarding.css',
    './i18n/a11y.css',
    './components/autocompact/autocompact.css',
    './components/usage-meter/usage-meter.css',
    './components/quote-side/quote-side.css',
    './components/desktop-parity/parity.css',
  ].map(sheet);
  const rules = [css, ...sheets].flat();
  // --m-on-accent is the theme colour under the name the phone layout gave it.
  const onAccent = /(^|[;\s])color:\s*var\((--on-accent|--m-on-accent)[,)]/;
  const writes = (r) => /background:\s*var\(--accent(-hover)?[,)]/.test(r.body) && /(^|[;\s])color:/.test(r.body);
  for (const [i, one] of [css, ...sheets].entries()) assert.ok(one.some(writes), `sheet ${i} writes on an accent fill`);
  for (const r of rules.filter(writes)) assert.match(r.body, onAccent, r.selector);
  // Where a sheet gives the name a colour of its own, that one can be read too.
  for (const r of rules) {
    const own = r.body.match(/--m-on-accent:\s*(#[0-9a-f]{6})/i)?.[1];
    if (!own) continue;
    const t = r.selector.includes("data-theme='dark'") ? dark : light;
    for (const fill of ['--accent', '--accent-hover']) enough(own, t[fill], `${r.selector} ${fill}`);
  }
  // None of them sets another ink for dark.
  for (const r of rules) {
    if (/new-chat-btn:hover|onb-btn-primary|skip-link/.test(r.selector)) assert.doesNotMatch(r.body, /color:\s*#/, r.selector);
  }
});

test('muted text can be read on a tinted ground and on a row under the pointer', () => {
  for (const [selector, t, classes] of [
    [":where(:root:not([data-theme='dark']):not([data-shell='mobile'])) :is(.sidebar,.um-strip-muted,.muted-sm)", light, ['.sidebar', '.um-strip-muted', '.muted-sm']],
    [":where([data-theme='dark']:not([data-shell='mobile'])) :is(.sidebar,.um-strip-muted)", dark, ['.sidebar', '.um-strip-muted']],
  ]) {
    const found = css.find((x) => x.selector === selector);
    assert.ok(found, classes.join(' '));
    const ink = found.body.match(/--text-muted:\s*(#[0-9a-f]{6})/i)[1];
    for (const fill of ['--bg-sidebar', '--bg-surface-subtle', '--bg-hover', '--bg-surface', '--bg-app']) {
      enough(ink, t[fill], `${selector} ${fill}`);
    }
  }
  // The phone layout has its own muted colour, which those rules leave alone.
  const phone = sheet('./mobile/theme.css');
  for (const selector of [":root[data-shell='mobile']", ":root[data-shell='mobile'][data-theme='dark']"]) {
    const { body } = phone.find((r) => r.selector === selector);
    const colour = (name) => body.match(new RegExp(`${name}:\\s*(#[0-9a-f]{6})`, 'i'))?.[1];
    for (const fill of ['--bg-app', '--bg-surface', '--bg-surface-subtle', '--bg-hover', '--bg-sidebar']) {
      if (colour(fill)) enough(colour('--text-muted'), colour(fill), `${selector} ${fill}`);
    }
  }
});

test('a switched-off field without a style of its own looks switched off, in dark', () => {
  const r = css.find((x) => x.selector.startsWith("input:where([data-theme='dark'] :disabled"));
  // One element name of weight: a page's class rule wins.
  for (const part of r.selector.split(/,\s*\n/)) assert.match(part, /^(input|select|textarea):where\([\s\S]*\)$/);
  assert.match(r.body, /color:\s*var\(--text-muted\)/);
  assert.match(r.body, /border-style:\s*dashed/);
  enough(dark['--text-muted'], dark['--bg-surface'], 'switched off');
  assert.ok(ratio(dark['--text-primary'], dark['--text-muted']) >= 2, 'differs from a field that is on');
  // Its hint keeps all of the muted ink.
  const hint = css.find((x) => x.selector === ":where([data-theme='dark'] :disabled)::placeholder");
  assert.match(hint.body, /color:\s*currentColor;/);
  assert.ok(css.indexOf(hint) > css.findIndex((x) => x.selector === '::placeholder'), 'comes after the paler shade');
  const after = css.findIndex((x) => x.selector === 'button,\ninput,\nselect,\ntextarea' || /^button,\s*input/.test(x.selector));
  assert.ok(after >= 0 && css.indexOf(r) > after, 'comes after the inherited ink');
});

test('the green mark and the blue badge of the bot page can be read', () => {
  const colour = (selector) => css.find((r) => r.selector === selector).body.match(/(?:^|[;\s])color:\s*(#[0-9a-f]{6})/i)[1];
  enough(colour('.agent-state.online'), light['--bg-surface'], 'light online');
  enough(colour("[data-theme='dark'] .agent-state.online"), dark['--bg-surface'], 'dark online');
  const badge = read('./components/AgentHubView.tsx').match(/background: 'rgba\(26,115,232,0\.12\)', color: '([^']+)'/);
  assert.equal(badge[1], 'var(--accent-text)');
  for (const [name, t] of [['light', light], ['dark', dark]]) {
    const fill = rgb(t['--bg-surface']).map((v, i) => v * 0.88 + [26, 115, 232][i] * 0.12);
    enough(t['--accent-text'], fill, `${name} badge`);
  }
});

test('the letters on the context bars can be read', () => {
  const parts = [...read('./components/ContextPanel.tsx').matchAll(/\['([A-K])', '[^']+', '(#[0-9a-f]{6})'\]/g)];
  assert.equal(parts.length, 11);
  for (const [, letter, fill] of parts) enough('#ffffff', fill, `part ${letter}`);
});
