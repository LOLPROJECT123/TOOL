import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildIntegrityActionPayload,
  canAcceptFile,
  isBlockingStatus,
  parseIntegrityList,
  parseIntegrityRecord,
  shortHash,
  statusBadgeClass,
  statusDescription,
  statusLabel,
} from './modelIntegrity.ts';

const VALID_SHA = '0123456789abcdef'.repeat(4);

function makeRecord(overrides = {}) {
  return {
    path: '/models/tiny-q4.gguf',
    file_name: 'tiny-q4.gguf',
    size: 1024,
    mtime_unix: 1700000000,
    sha256: VALID_SHA,
    gguf_version: 3,
    status: 'unverified',
    expected_sha256: null,
    first_seen: '2026-12-27T00:00:00Z',
    last_checked: '2026-12-27T00:00:00Z',
    detail: 'Unverified: first seen and hashed by the gateway.',
    ...overrides,
  };
}

describe('parseIntegrityRecord', () => {
  it('parses a valid single ModelFileRecord and rejects malformed ones', () => {
    const rec = makeRecord({ status: 'quarantined', detail: 'Quarantined by scanner.' });
    assert.deepEqual(parseIntegrityRecord(rec), rec);
    assert.equal(parseIntegrityRecord(null), null);
    assert.equal(parseIntegrityRecord([]), null);
    assert.equal(parseIntegrityRecord(makeRecord({ path: '' })), null);
    assert.equal(parseIntegrityRecord(makeRecord({ status: 'invalid' })), null);
    assert.equal(parseIntegrityRecord(makeRecord({ sha256: '' })), null);
  });
});

describe('parseIntegrityList', () => {
  it('parses a valid empty file list', () => {
    const res = parseIntegrityList({ files: [], note: 'Honest gateway note.' });
    assert.deepEqual(res, { files: [], note: 'Honest gateway note.' });
  });

  it('parses valid records including nullable gguf_version and expected_sha256', () => {
    const verified = makeRecord({ status: 'verified', expected_sha256: VALID_SHA });
    const notGguf = makeRecord({
      path: '/models/fake.gguf',
      file_name: 'fake.gguf',
      gguf_version: null,
      status: 'not_gguf',
    });
    const res = parseIntegrityList({ files: [verified, notGguf] });
    assert.ok(res);
    assert.equal(res.files.length, 2);
    assert.equal(res.note, null);
    assert.equal(res.files[0].status, 'verified');
    assert.equal(res.files[0].expected_sha256, VALID_SHA);
    assert.equal(res.files[1].gguf_version, null);
    assert.equal(res.files[1].status, 'not_gguf');
  });

  it('returns null for malformed payloads instead of treating them as 0 files', () => {
    for (const bad of [
      null,
      undefined,
      'not json',
      [],
      {},
      { files: 'nope' },
      { files: null },
      { files: [null] },
      { files: [makeRecord({ path: '   ' })] },
      { files: [makeRecord({ size: '1024' })] },
      { files: [makeRecord({ mtime_unix: Number.NaN })] },
      { files: [makeRecord({ sha256: '' })] },
      { files: [makeRecord({ status: 'unknown_status' })] },
      { files: [makeRecord({ gguf_version: '3' })] },
      { files: [makeRecord({ expected_sha256: 123 })] },
      { files: [makeRecord({ detail: null })] },
    ]) {
      assert.equal(parseIntegrityList(bad), null, `expected null for ${JSON.stringify(bad)}`);
    }
  });
});

describe('buildIntegrityActionPayload', () => {
  it('builds strict verify and accept payloads with zero unknown keys', () => {
    const verify = buildIntegrityActionPayload('  /models/a.gguf  ', 'verify');
    assert.equal(verify.ok, true);
    assert.deepEqual(verify.payload, { path: '/models/a.gguf', action: 'verify' });
    assert.deepEqual(Object.keys(verify.payload).sort(), ['action', 'path']);

    const accept = buildIntegrityActionPayload('/models/a.gguf', 'accept');
    assert.equal(accept.ok, true);
    assert.deepEqual(accept.payload, { path: '/models/a.gguf', action: 'accept' });
    assert.deepEqual(Object.keys(accept.payload).sort(), ['action', 'path']);
  });

  it('builds strict expect payload using backend field name sha256 normalized to lowercase', () => {
    const upper = `  ${VALID_SHA.toUpperCase()}  `;
    const res = buildIntegrityActionPayload(' /models/a.gguf ', 'expect', upper);
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      path: '/models/a.gguf',
      action: 'expect',
      sha256: VALID_SHA,
    });
    assert.deepEqual(Object.keys(res.payload).sort(), ['action', 'path', 'sha256']);
    assert.equal('expected_sha256' in res.payload, false);
  });

  it('rejects empty path, invalid action, and invalid SHA-256 values', () => {
    assert.equal(buildIntegrityActionPayload('', 'verify').ok, false);
    assert.equal(buildIntegrityActionPayload('   ', 'verify').ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'delete').ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'expect').ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'expect', '').ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'expect', 'abc123').ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'expect', 'g'.repeat(64)).ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'expect', 'a'.repeat(63)).ok, false);
    assert.equal(buildIntegrityActionPayload('/models/a.gguf', 'expect', 'a'.repeat(65)).ok, false);
  });
});

describe('status helpers', () => {
  it('identifies blocking statuses accurately', () => {
    for (const s of ['changed', 'mismatch', 'not_gguf', 'quarantined']) {
      assert.equal(isBlockingStatus(s), true, `expected blocking: ${s}`);
      assert.equal(statusBadgeClass(s), 'warn');
    }
    for (const s of ['verified', 'unverified', 'other']) {
      assert.equal(isBlockingStatus(s), false, `expected non-blocking: ${s}`);
    }
    assert.equal(statusBadgeClass('verified'), 'local');
    assert.equal(statusBadgeClass('unverified'), '');
  });

  it('shows Accept updated file only for changed and quarantined (not mismatch)', () => {
    assert.equal(canAcceptFile('changed'), true);
    assert.equal(canAcceptFile('quarantined'), true);
    assert.equal(canAcceptFile('mismatch'), false);
    assert.equal(canAcceptFile('verified'), false);
    assert.equal(canAcceptFile('unverified'), false);
    assert.equal(canAcceptFile('not_gguf'), false);
  });

  it('formats plain-language labels, descriptions, and hash prefixes', () => {
    assert.equal(statusLabel('verified'), 'Verified');
    assert.match(statusLabel('unverified'), /Unverified/);
    assert.match(statusDescription('quarantined'), /blocked/i);
    assert.equal(statusLabel('custom_state'), 'custom_state');
    assert.equal(shortHash(VALID_SHA), '0123456789ab');
    assert.equal(shortHash(VALID_SHA, 8), '01234567');
    assert.equal(shortHash(null), '—');
    assert.equal(shortHash(''), '—');
  });
});

// The panel itself (#353).

const { button, elements, find, gateway, answer, mount, words } = await import('../mobile/shell/testing/screenStand.mjs');
const { ModelIntegrityPanel } = await import('./ModelIntegrityPanel.tsx');

const NEW_SHA = 'fedcba9876543210'.repeat(4);
const LIST = 'GET /api/models/integrity';
const ACT = 'POST /api/models/integrity';
const changed = () =>
  makeRecord({ status: 'changed', detail: `Contents changed since the gateway recorded this file (SHA-256 was ${VALID_SHA.slice(0, 12)}, now ${NEW_SHA.slice(0, 12)}). Requests that name it are refused.` });

async function panel(record, more = {}, note = 'Honest gateway note.') {
  gateway({ [LIST]: () => ({ files: [record], note }), ...more });
  const view = mount(ModelIntegrityPanel);
  await view.settle();
  return view;
}
const press = async (view, label) => {
  button(view.tree, label).props.onClick();
  await view.settle();
};
const has = (view, label) => elements(view.tree).some((e) => e.type === 'button' && words(e).trim() === label);
const said = (view) => words(view.tree);

describe('ModelIntegrityPanel', () => {
  it('calls the stored hash recorded, with its dates, and never current', async () => {
    const view = await panel(makeRecord({ first_seen: '2026-11-01T10:00:00Z' }));
    assert.ok(said(view).includes(`Recorded SHA-256: ${VALID_SHA.slice(0, 12)}`));
    assert.ok(said(view).includes(`First recorded: ${new Date('2026-11-01T10:00:00Z').toLocaleString()}`));
    assert.ok(!/current sha/i.test(said(view)));
  });

  it('puts both hashes of a changed file side by side, or says the new one is not known', async () => {
    let view = await panel(changed());
    assert.ok(said(view).includes(`Recorded SHA-256: ${VALID_SHA.slice(0, 12)}`));
    assert.ok(said(view).includes(`On disk at the last check: ${NEW_SHA.slice(0, 12)}`));
    view = await panel(makeRecord({ status: 'changed', detail: 'File size or modified time changed.' }));
    assert.ok(said(view).includes('On disk at the last check: not known'));
  });

  it('says when a verified file was checked, or that the time is not known', async () => {
    const at = '2026-12-20T08:30:00Z';
    let view = await panel(makeRecord({ status: 'verified', expected_sha256: VALID_SHA, last_checked: at }));
    assert.ok(said(view).includes(`Checked: ${new Date(at).toLocaleString()}`));
    view = await panel(makeRecord({ status: 'verified', last_checked: '' }));
    assert.ok(said(view).includes('Checked: not known'));
  });

  it('claims what the gateway does and shows its note', async () => {
    const view = await panel(makeRecord(), {}, 'The gateway says this itself.');
    assert.ok(said(view).includes('The gateway says this itself.'));
    assert.ok(said(view).includes('compares only the size and modified time'));
    assert.ok(!said(view).includes('TOOL hashes local GGUF files on disk and blocks'));
  });

  it('does not say "you pinned" for an expected hash it cannot tell the source of', async () => {
    const detail = 'SHA-256 matches the expected hash you recorded (GGUF v3).';
    const view = await panel(makeRecord({ status: 'verified', expected_sha256: VALID_SHA, detail }));
    assert.ok(!/you (pinned|recorded)/.test(said(view)));
    assert.ok(said(view).includes('Matches the expected SHA-256 on record.'));
  });

  it('says the real new state after hashing and after pinning', async () => {
    let view = await panel(makeRecord(), { [ACT]: () => changed() });
    await press(view, 'Verify now');
    assert.ok(said(view).includes('Hashed tiny-q4.gguf again. It is now: Changed — blocked.'));
    view = await panel(makeRecord(), { [ACT]: () => makeRecord({ status: 'mismatch', expected_sha256: NEW_SHA }) });
    await press(view, 'Pin SHA-256');
    find(view.tree, (e) => e.type === 'input').props.onChange({ target: { value: NEW_SHA } });
    await view.settle();
    await press(view, 'Save pin');
    assert.ok(said(view).includes('You pinned a SHA-256 for tiny-q4.gguf. It is now: Hash mismatch — blocked.'));
  });

  it('asks before accepting, with both hashes, and sends nothing until then', async () => {
    let sent = 0;
    const view = await panel(changed(), { [ACT]: () => ((sent += 1), makeRecord({ sha256: NEW_SHA })) });
    await press(view, 'Accept updated file');
    assert.equal(sent, 0);
    const ask = find(view.tree, (e) => e.props.role === 'group');
    assert.ok(words(ask).includes(VALID_SHA.slice(0, 12)) && words(ask).includes(NEW_SHA.slice(0, 12)));
    await press(view, 'Cancel');
    assert.equal(sent, 0);
    assert.ok(!has(view, 'Accept this file'));
    await press(view, 'Accept updated file');
    await press(view, 'Accept this file');
    assert.equal(sent, 1);
    assert.ok(said(view).includes('Accepted tiny-q4.gguf. It is now: Unverified (first sight).'));
  });

  it('says a lost answer is unconfirmed', async () => {
    for (const reply of [() => Promise.reject(new TypeError('lost')), () => answer(500, { error: 'join' }), () => answer(200, 'what?')]) {
      const view = await panel(changed(), { [ACT]: reply });
      await press(view, 'Accept updated file');
      await press(view, 'Accept this file');
      assert.ok(said(view).includes('Could not confirm whether tiny-q4.gguf was accepted.'), said(view));
      assert.ok(!said(view).includes('Accepted tiny-q4.gguf.'));
    }
  });
});
