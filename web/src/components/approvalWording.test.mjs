// The inbox and the terminal drawer show the gateway's `binding_note` field
// beside the approval code field, and nothing of their own.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { transformSync } from 'rolldown/utils';

// Node's test runner reads no extensionless imports, no JSX and no CSS.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !/\.[a-z]+$/i.test(specifier) && context.parentURL?.startsWith('file:')) {
      for (const ext of ['ts', 'tsx']) {
        const candidate = new URL(`${specifier}.${ext}`, context.parentURL);
        if (existsSync(fileURLToPath(candidate))) return nextResolve(candidate.href, context);
      }
    }
    return nextResolve(specifier, context);
  },
  load(url, context, nextLoad) {
    if (url.endsWith('.css')) return { format: 'module', source: '', shortCircuit: true };
    if (!url.endsWith('.tsx')) return nextLoad(url, context);
    const file = fileURLToPath(url);
    const { code } = transformSync(file, readFileSync(file, 'utf8'), { jsx: { runtime: 'automatic' } });
    return { format: 'module', source: code, shortCircuit: true };
  },
});

const { InboxApprovalControls } = await import('./NeedsYouInboxPanel.tsx');
const { TerminalApprovalRow } = await import('./CodexTerminalDrawer.tsx');

const source = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');
const nothing = () => {};
const NOTE = 'A note the gateway sent.';

const inbox = (card) =>
  renderToStaticMarkup(createElement(InboxApprovalControls, { card, code: '', onCode: nothing, onDecide: nothing }));
const drawer = (note) =>
  renderToStaticMarkup(
    createElement(TerminalApprovalRow, { entryId: 'e1', note, code: '', onCode: nothing, onApprove: nothing }),
  );

test('the inbox shows the note and ties the code field to it', () => {
  const html = inbox({ id: 'a1', binding_note: NOTE });
  assert.ok(html.includes(`id="binding-note-a1"`) && html.includes(NOTE), html);
  assert.match(html, /<input[^>]*aria-describedby="binding-note-a1"/);
  assert.match(html, /<input[^>]*aria-label="Single-use approval code"/);
});

test('the inbox shows no note without the field, whatever the summary says', () => {
  const html = inbox({ id: 'a1', summary: 'shell_exec (WorkspaceWrite): echo hi @ HEAD 0123456789ab' });
  assert.doesNotMatch(html, /aria-describedby|binding-note|HEAD/);
});

test('the drawer labels the code field and ties it to the note', () => {
  const html = drawer(NOTE);
  assert.match(html, /<label for="term-code-e1">Enter the single-use code/);
  assert.match(html, /<input[^>]*id="term-code-e1"/);
  assert.match(html, /<input[^>]*aria-describedby="term-note-e1"/);
  assert.ok(html.includes(`id="term-note-e1"`) && html.includes(NOTE), html);
});

test('the drawer shows no note without the field', () => {
  assert.doesNotMatch(drawer(undefined), /aria-describedby|term-note/);
});

test('both pages hand the field they received to what is rendered', () => {
  const panel = source('./NeedsYouInboxPanel.tsx');
  assert.match(panel, /<InboxApprovalControls\s+card=\{card\}/);
  const terminal = source('./CodexTerminalDrawer.tsx');
  assert.match(terminal, /bindingNote: typeof data\.approval\?\.binding_note === 'string' \? data\.approval\.binding_note/);
  assert.match(terminal, /note=\{entry\.bindingNote\}/);
});
