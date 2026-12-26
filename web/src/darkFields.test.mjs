// Fields in the dark look: read from the style sheet itself. Node draws nothing,
// so what a browser makes of these rules is measured by hand (see the change
// that added them).

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const css = readFileSync(new URL('./index.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, selector, body]) => ({ selector: selector.trim(), body }));
const rule = (match) => {
  const found = rules.filter(match);
  assert.equal(found.length, 1, String(match));
  return found[0];
};
const dark = rule((r) => r.selector === "[data-theme='dark']").body;
const value = (name) => dark.match(new RegExp(`${name}:\\s*(#[0-9a-f]{6})`, 'i'))[1];

const rgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
const lum = (c) =>
  c.map((v) => v / 255).map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4))
    .reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
const ratio = (a, b) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

const fields = rule((r) => r.selector.startsWith(':where(') && r.body.includes('background-color'));
const hints = rule((r) => r.selector === '::placeholder');

test('the dark look tells the browser it is dark', () => {
  assert.match(dark, /color-scheme:\s*dark;/);
});

test('fields, lists and their entries take the theme background, in dark only', () => {
  assert.match(fields.body, /background-color:\s*var\(--bg-surface\)/);
  // The whole selector sits in one `:where`, so it has no weight of its own.
  assert.match(fields.selector, /^:where\([\s\S]*\)$/);
  for (const element of ['input', 'select', 'textarea', 'option']) {
    assert.match(fields.selector, new RegExp(`\\[data-theme='dark'\\] ${element}\\b`), element);
  }
  // Boxes, sliders, colour and file fields and buttons are drawn by the browser.
  const left = fields.selector.match(/input:not\(([^)]*)\)/)[1];
  for (const type of ['checkbox', 'radio', 'range', 'color', 'file', 'button', 'submit', 'reset']) {
    assert.ok(left.includes(`[type='${type}']`), type);
  }
  // No line around every entry of a list.
  assert.match(rule((r) => r.selector === ":where([data-theme='dark'] option)").body, /border:\s*0;/);
});

test('the edge of such a field can be seen', () => {
  assert.match(fields.body, /border:\s*1px solid var\(--text-muted\)/);
  assert.ok(ratio(rgb(value('--text-muted')), rgb(value('--bg-surface'))) >= 3);
});

test('the hint in an empty field can be read on light, grey and dark fields', () => {
  assert.equal(hints.selector, '::placeholder');
  assert.match(hints.body, /opacity:\s*1;/);
  const share = Number(hints.body.match(/color-mix\(in srgb, currentColor (\d+)%, transparent\)/)[1]) / 100;
  const light = rule((r) => r.selector === ':root').body;
  const lightValue = (name) => light.match(new RegExp(`${name}:\\s*(#[0-9a-f]{6})`, 'i'))[1];
  // Text on field: the two themes' surfaces, and the terminal's own dark field.
  const pairs = [
    [lightValue('--text-primary'), lightValue('--bg-surface')],
    [lightValue('--text-primary'), lightValue('--bg-surface-subtle')],
    [lightValue('--text-primary'), lightValue('--bg-hover')],
    [value('--text-primary'), value('--bg-surface')],
    [value('--text-primary'), value('--bg-surface-subtle')],
    ['#f8fafc', '#16191c'],
    // The phone layout's light fields on its Device & OS page.
    ['#3d3d3d', '#f2f2f2'],
  ];
  for (const [text, field] of pairs) {
    const under = rgb(field);
    const shown = rgb(text).map((v, i) => v * share + under[i] * (1 - share));
    assert.ok(ratio(shown, under) >= 4.5, `${text} on ${field}`);
  }
});

test('error and warning text takes the theme colours', () => {
  const light = rule((r) => r.selector === ':root').body;
  assert.match(light, /--danger:\s*var\(--danger-text\);/);
  assert.match(light, /--warning:\s*var\(--warn-text\);/);
  for (const [body, surface] of [[light, '--bg-surface'], [dark, '--bg-surface']]) {
    const of = (name) => rgb(body.match(new RegExp(`${name}:\\s*(#[0-9a-f]{6})`, 'i'))[1]);
    for (const ink of ['--danger-text', '--warn-text']) assert.ok(ratio(of(ink), of(surface)) >= 4.5, ink);
  }
});

test('the dark colour scheme is set in dark only', () => {
  for (const r of rules) {
    if (/color-scheme/.test(r.body)) assert.equal(r.selector, "[data-theme='dark']");
  }
  assert.doesNotMatch(rule((r) => r.selector === ':root').body, /color-scheme/);
});
