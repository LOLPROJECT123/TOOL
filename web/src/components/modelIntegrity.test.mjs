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
