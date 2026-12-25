import assert from 'node:assert/strict';
import fs from 'node:fs';
import { describe, it } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { ContextNote } from './contextNote.ts';
import { contextUnknownText, parseUsageMeterResponse } from './format.ts';

const source = (name) => fs.readFileSync(new URL(name, import.meta.url), 'utf8');
const value = (percent) => ({ kind: 'exact', value: percent, unit: 'percent' });
const answer = (context) => parseUsageMeterResponse({ session_id: 's', context, money: {} });
const draw = (text) => renderToStaticMarkup(createElement(ContextNote, { text }));

describe('the unknown context line', () => {
  const last = { provider: 'ollama', model: 'first', model_is_last_request: true, percent: value(15) };

  it('follows the answer: nothing before it, and nothing beside a known percentage', () => {
    assert.equal(contextUnknownText(null), null);
    assert.equal(contextUnknownText(answer(last), { selectedModel: 'first', selectedProvider: 'ollama' }), null);
  });

  it('is said for an answer without a percentage, and for another model', () => {
    assert.equal(contextUnknownText(answer({})), 'Context: not known yet');
    assert.equal(contextUnknownText(answer({ used: { kind: 'exact', value: 9, unit: 'tokens' } })), 'Context: not known yet');
    assert.equal(contextUnknownText(answer(last), { selectedModel: 'second' }), 'Context: not known yet for this model');
  });

  it('is drawn', () => {
    assert.match(draw('Context: not known yet'), />Context: not known yet</);
    assert.equal(draw(null), '');
  });

  it('is in the strip, and the full layout asks for it', () => {
    assert.match(source('./UsageMeterStrip.tsx'), /<ContextNote text=\{note\} \/>/);
    assert.match(source('../DesktopMeter.tsx'), /<UsageMeterStrip \{\.\.\.props\} sayUnknownContext \/>/);
  });
});
