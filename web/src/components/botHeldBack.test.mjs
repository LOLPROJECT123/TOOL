import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

/**
 * Load the pure exported helper functions directly from a .tsx component file
 * (the section before the React component declaration) using Node's built-in
 * TypeScript type stripping so the tests run against the real production code.
 */
async function loadComponentHelpers(filename, componentMarker) {
  const fullPath = join(here, filename);
  const source = readFileSync(fullPath, 'utf8');
  const start = source.indexOf('export interface ');
  const end = source.indexOf(componentMarker);
  assert.ok(start >= 0 && end > start, `Could not locate helper section in ${filename}`);
  const tsSlice = source.slice(start, end);
  const jsCode = stripTypeScriptTypes(tsSlice);
  const dataUrl = `data:text/javascript;base64,${Buffer.from(jsCode, 'utf8').toString('base64')}`;
  const exports = await import(dataUrl);
  return { exports, source };
}

const agentHub = await loadComponentHelpers('AgentHubView.tsx', 'export const AgentHubView:');
const teamPanel = await loadComponentHelpers('TeamWorkspacePanel.tsx', 'export const TeamWorkspacePanel:');

const { isHeldBackReply, restoreHeldBackText } = agentHub.exports;
const { isHeldBackChannelReply, clearAcceptedInput } = teamPanel.exports;

test('AgentHubView: isHeldBackReply handles held_back with notice, blank notice, and accepted answers', () => {
  assert.deepEqual(
    isHeldBackReply({ held_back: true, notice: 'Looks like a secret key. Not sent.' }),
    { heldBack: true, notice: 'Looks like a secret key. Not sent.' },
  );
  assert.deepEqual(
    isHeldBackReply({ held_back: true, notice: '   ' }),
    { heldBack: true, notice: 'Message was held back and not sent.' },
  );
  assert.deepEqual(
    isHeldBackReply({ held_back: true }),
    { heldBack: true, notice: 'Message was held back and not sent.' },
  );
  for (const accepted of [
    null,
    undefined,
    {},
    { id: 'm1', content: 'ok' },
    { held_back: false, notice: 'ignored' },
    { held_back: 'true', notice: 'ignored' },
  ]) {
    assert.deepEqual(isHeldBackReply(accepted), { heldBack: false, notice: '' });
  }
});

test('AgentHubView: restoreHeldBackText puts words back and keeps newly typed words', () => {
  assert.equal(restoreHeldBackText('', 'secret draft'), 'secret draft');
  assert.equal(restoreHeldBackText('   ', 'secret draft'), 'secret draft');
  assert.equal(restoreHeldBackText('follow up', 'secret draft'), 'secret draft follow up');
  assert.equal(restoreHeldBackText('only new', ''), 'only new');
});

test('TeamWorkspacePanel: isHeldBackChannelReply handles held_back and accepted answers', () => {
  assert.deepEqual(
    isHeldBackChannelReply({ held_back: true, notice: 'Message held back by safety check.' }),
    { heldBack: true, notice: 'Message held back by safety check.' },
  );
  assert.deepEqual(
    isHeldBackChannelReply({ held_back: true }),
    { heldBack: true, notice: 'Message was held back and not sent.' },
  );
  for (const accepted of [null, undefined, {}, { id: 'c1' }, { held_back: false }]) {
    assert.deepEqual(isHeldBackChannelReply(accepted), { heldBack: false, notice: '' });
  }
});

test('TeamWorkspacePanel: clearAcceptedInput clears unchanged text and keeps edits typed while waiting', () => {
  assert.equal(clearAcceptedInput('hi @developer', 'hi @developer'), '');
  assert.equal(clearAcceptedInput('hi @developer and more', 'hi @developer'), 'hi @developer and more');
});

test('AgentHubView async send flow: held back, accepted, and typed on while waiting', async () => {
  const simulateAgentHubSend = async (initial, typedWhileWaiting, reply) => {
    let composer = initial;
    let notice = '';
    const text = composer.trim();
    composer = '';
    notice = '';
    if (typedWhileWaiting !== null) {
      composer = typedWhileWaiting;
    }
    const parsed = isHeldBackReply(reply);
    if (parsed.heldBack) {
      composer = restoreHeldBackText(composer, text);
      notice = parsed.notice;
    }
    return { composer, notice };
  };

  // Held back, nothing typed while waiting -> words restored and notice shown.
  assert.deepEqual(
    await simulateAgentHubSend('my draft', null, { held_back: true, notice: 'Held back.' }),
    { composer: 'my draft', notice: 'Held back.' },
  );

  // Held back, owner typed something new while waiting -> both kept and notice shown.
  assert.deepEqual(
    await simulateAgentHubSend('first draft', 'second thought', { held_back: true, notice: 'Held back.' }),
    { composer: 'first draft second thought', notice: 'Held back.' },
  );

  // Accepted response -> box stays empty, no notice.
  assert.deepEqual(
    await simulateAgentHubSend('hello bot', null, { id: 'm1' }),
    { composer: '', notice: '' },
  );
});

test('TeamWorkspacePanel async send flow: held back, accepted, and typed on while waiting', async () => {
  const simulateChannelSend = async (initial, typedWhileWaiting, reply) => {
    let msgInput = initial;
    let notice = '';
    const sentText = msgInput;
    notice = '';
    if (typedWhileWaiting !== null) {
      msgInput = typedWhileWaiting;
    }
    const parsed = isHeldBackChannelReply(reply);
    if (parsed.heldBack) {
      notice = parsed.notice;
      return { msgInput, notice };
    }
    msgInput = clearAcceptedInput(msgInput, sentText);
    return { msgInput, notice };
  };

  // Held back -> words stay in box and notice shown.
  assert.deepEqual(
    await simulateChannelSend('hey @developer', null, { held_back: true, notice: 'Held back.' }),
    { msgInput: 'hey @developer', notice: 'Held back.' },
  );

  // Accepted -> box cleared and no notice.
  assert.deepEqual(
    await simulateChannelSend('hey @developer', null, { id: 'c1' }),
    { msgInput: '', notice: '' },
  );

  // Typed on while waiting + accepted -> newly edited text is kept.
  assert.deepEqual(
    await simulateChannelSend('hey @developer', 'hey @developer also check CI', { id: 'c1' }),
    { msgInput: 'hey @developer also check CI', notice: '' },
  );
});

test('held-back message words are never persisted to storage, URL, or console logs', () => {
  for (const [name, { source }] of [
    ['AgentHubView.tsx', agentHub],
    ['TeamWorkspacePanel.tsx', teamPanel],
  ]) {
    assert.doesNotMatch(source, /\b(localStorage|sessionStorage|indexedDB)\b/, name);
    assert.doesNotMatch(source, /\b(window\.location|history\.(push|replace)State)\b/, name);
    assert.doesNotMatch(source, /\bconsole\.(log|warn|error|info|debug)\b/, name);
    assert.match(source, /role="alert"/, name);
  }
});
