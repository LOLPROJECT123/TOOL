import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { buildDecidePayload, parsePhoneApprovals } from './approvalCards.ts';

function validCard(overrides = {}) {
  return {
    id: 'apr_1',
    summary: 'ls -la',
    risk: 'medium',
    expires_at: '2026-12-27T08:00:00Z',
    payload_hash: 'sha256:abc123',
    session: { id: 'sess_1', title: 'Build check' },
    workspace: 'workspace',
    requested_by: 'owner',
    can_approve_here: true,
    note: null,
    ...overrides,
  };
}

describe('parsePhoneApprovals', () => {
  it('parses valid approval cards with optional fields present or null/omitted', () => {
    const withAll = validCard({ binding_note: 'Bound to HEAD only; uncommitted changes are not pinned.' });
    const minimal = validCard({
      id: 'apr_2',
      session: { id: 'agents_inbox', title: null },
      workspace: null,
      requested_by: null,
      can_approve_here: false,
      note: 'Approve on this computer.',
    });
    const parsed = parsePhoneApprovals({ approvals: [withAll, minimal] });
    assert.deepEqual(parsed, [withAll, minimal]);
  });

  it('returns empty array for valid empty list', () => {
    assert.deepEqual(parsePhoneApprovals({ approvals: [] }), []);
  });

  it('returns null for malformed root or missing approvals array', () => {
    for (const bad of [null, undefined, [], 'ok', 42, {}, { approvals: null }, { approvals: {} }, { approvals: '[]' }]) {
      assert.equal(parsePhoneApprovals(bad), null, `expected null for ${JSON.stringify(bad)}`);
    }
  });

  it('returns null when any card is missing required fields', () => {
    const cases = [
      null,
      [],
      'card',
      validCard({ id: '' }),
      validCard({ id: '   ' }),
      validCard({ id: 123 }),
      validCard({ summary: null }),
      validCard({ risk: '' }),
      validCard({ expires_at: '' }),
      validCard({ payload_hash: undefined }),
      validCard({ payload_hash: '' }),
      validCard({ payload_hash: '   ' }),
      validCard({ session: null }),
      validCard({ session: { id: '', title: 'x' } }),
      validCard({ session: { id: 's1', title: 42 } }),
      validCard({ can_approve_here: undefined }),
      validCard({ can_approve_here: 'true' }),
      validCard({ workspace: 123 }),
      validCard({ requested_by: {} }),
      validCard({ note: 99 }),
      validCard({ binding_note: false }),
    ];
    for (const badCard of cases) {
      assert.equal(
        parsePhoneApprovals({ approvals: [validCard(), badCard] }),
        null,
        `expected null for bad card ${JSON.stringify(badCard)}`,
      );
    }
  });
});

describe('buildDecidePayload', () => {
  it('builds approve payload when can_approve_here is true and trims code', () => {
    const card = validCard({ can_approve_here: true, payload_hash: 'hash-1' });
    assert.deepEqual(buildDecidePayload(card, '  123456  ', 'approved'), {
      ok: true,
      payload: { payload_hash: 'hash-1', code: '123456', decision: 'approved' },
    });
  });

  it('builds deny payload even when can_approve_here is false', () => {
    const card = validCard({
      can_approve_here: false,
      note: 'Approve on this computer.',
      payload_hash: 'hash-2',
    });
    assert.deepEqual(buildDecidePayload(card, ' 654321\n', 'denied'), {
      ok: true,
      payload: { payload_hash: 'hash-2', code: '654321', decision: 'denied' },
    });
  });

  it('refuses approve when can_approve_here is false, using card.note or fallback', () => {
    const withNote = validCard({ can_approve_here: false, note: 'Exact text not shown on phone.' });
    assert.deepEqual(buildDecidePayload(withNote, '123456', 'approved'), {
      ok: false,
      error: 'Exact text not shown on phone.',
    });

    const withoutNote = validCard({ can_approve_here: false, note: null });
    assert.deepEqual(buildDecidePayload(withoutNote, '123456', 'approved'), {
      ok: false,
      error: 'Approve this request on the computer.',
    });
  });

  it('refuses blank or whitespace-only codes for both approve and deny', () => {
    const card = validCard();
    for (const blank of ['', '   ', '\t\n']) {
      const a = buildDecidePayload(card, blank, 'approved');
      assert.equal(a.ok, false);
      const d = buildDecidePayload(card, blank, 'denied');
      assert.equal(d.ok, false);
    }
  });

  it('refuses invalid decision strings', () => {
    const card = validCard();
    for (const bad of ['approve', 'deny', '', 'maybe']) {
      const res = buildDecidePayload(card, '123456', bad);
      assert.equal(res.ok, false);
    }
  });
});
