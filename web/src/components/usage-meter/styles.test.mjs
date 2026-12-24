// Layout itself is checked in a browser. This holds the two rules that give the
// notice about a failed save its room on every page, not only on a short one.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const css = readFileSync(new URL('./usage-meter.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((m) => [m[1].trim(), m[2].trim()]);
const body = (selector) => rules.find(([all]) => all.split(',').some((one) => one.trim() === selector))?.[1];

test('while a failed save is shown, the strip and the chat give it room on any page', () => {
  assert.equal(body('.m-root .m-home-dock .um-anchor:has(> .um-warn-note) > .um-strip'), 'display: none;');
  assert.equal(
    body('.m-root .m-main.m-main:has(.m-home-dock .um-anchor > .um-warn-note) > .m-scroll'),
    'min-height: 0;',
  );
});
