// The real preview renderer: what a document holds is drawn as text.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { transformSync } from 'rolldown/utils';

registerHooks({
  resolve(specifier, context, next) {
    try {
      return next(specifier, context);
    } catch (e) {
      if (!specifier.startsWith('.')) throw e;
      return next(`${specifier}.ts`, context);
    }
  },
  load(address, context, next) {
    if (!address.endsWith('.tsx')) return next(address, context);
    const file = fileURLToPath(address);
    const { code, errors } = transformSync(file, readFileSync(file, 'utf8'), { jsx: { runtime: 'automatic' } });
    if (errors.length) throw new Error(errors[0].message);
    return { format: 'module', source: code, shortCircuit: true };
  },
});

const { MarkdownRenderer } = await import('../../components/MarkdownRenderer.tsx');

describe('the preview of a document', () => {
  it('shows markup in a document as text', () => {
    const tag = '<img src=x onerror=alert(1)>';
    const content = [tag, `# ${tag}`, `- **${tag}**`, `\`${tag}\``, '```html', tag, '```', '[link](javascript:alert(1))'].join(
      '\n\n',
    );
    const drawn = renderToStaticMarkup(createElement(MarkdownRenderer, { content }));
    assert.doesNotMatch(drawn, /<img|<a[ >]|href=/);
    assert.equal(drawn.split('&lt;img src=x onerror=alert(1)&gt;').length - 1, 5);
  });
});
