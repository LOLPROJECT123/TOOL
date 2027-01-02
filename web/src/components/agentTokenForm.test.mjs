import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  AGENT_CAPABILITIES,
  AGENT_DEFAULT_TTL_MINUTES,
  AGENT_MAX_TTL_MINUTES,
  MAX_DELEGATION_DEPTH,
  SANDBOX_MODES,
  buildIssueAgentPayload,
  needsDelegateCapWarning,
} from './agentTokenForm.ts';

const EXPECTED_CAPS = [
  'tools.call',
  'sandbox.exec',
  'inbox.cards',
  'memory.propose',
  'devices',
  'egress.proxy',
  'agents.delegate',
  'pr.requests',
  'agents.team',
];

const ALLOWED_KEYS = new Set([
  'agent_id',
  'session_id',
  'caps',
  'max_sandbox_mode',
  'ttl_minutes',
  'max_calls',
  'max_depth',
]);

describe('agentTokenForm', () => {
  it('exposes all 9 gateway capabilities with labels and descriptions', () => {
    assert.deepEqual(
      AGENT_CAPABILITIES.map((c) => c.id),
      EXPECTED_CAPS,
    );
    for (const cap of AGENT_CAPABILITIES) {
      assert.ok(cap.label.trim().length > 0, cap.id);
      assert.ok(cap.description.trim().length > 0, cap.id);
    }
  });

  it('exposes sandbox modes and gateway bounds', () => {
    assert.deepEqual(
      SANDBOX_MODES.map((m) => m.id),
      ['read_only', 'workspace_write', 'container'],
    );
    assert.equal(AGENT_DEFAULT_TTL_MINUTES, 60);
    assert.equal(AGENT_MAX_TTL_MINUTES, 10080);
    assert.equal(MAX_DELEGATION_DEPTH, 3);
  });

  it('builds a valid strict IssueAgent payload with no unknown keys', () => {
    const res = buildIssueAgentPayload({
      agent_id: '  reviewer_1  ',
      session_id: '  sess-abc.123:x  ',
      caps: ['tools.call', 'tools.call', 'sandbox.exec'],
      max_sandbox_mode: 'workspace_write',
      ttl_minutes: '120',
      max_calls: '25',
      max_depth: '2',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      agent_id: 'reviewer_1',
      session_id: 'sess-abc.123:x',
      caps: ['tools.call', 'sandbox.exec'],
      max_sandbox_mode: 'workspace_write',
      ttl_minutes: 120,
      max_calls: 25,
      max_depth: 2,
    });
    for (const key of Object.keys(res.payload)) {
      assert.ok(ALLOWED_KEYS.has(key), `unexpected key ${key}`);
    }
  });

  it('omits max_calls when blank and defaults ttl_minutes and max_depth', () => {
    const res = buildIssueAgentPayload({
      agent_id: 'helper',
      session_id: 'sess-1',
      caps: [],
      ttl_minutes: '   ',
      max_calls: '',
      max_depth: '',
    });
    assert.equal(res.ok, true);
    assert.equal('max_calls' in res.payload, false);
    assert.equal(res.payload.ttl_minutes, AGENT_DEFAULT_TTL_MINUTES);
    assert.equal(res.payload.max_depth, 0);
    assert.equal(res.payload.max_sandbox_mode, 'read_only');
  });

  it('rejects the reserved sub: prefix case-insensitively', () => {
    for (const bad of ['sub:abc', 'SUB:abc', 'Sub:helper-1', '  sUb:x  ']) {
      const res = buildIssueAgentPayload({
        agent_id: bad,
        session_id: 'sess-1',
        caps: ['tools.call'],
      });
      assert.equal(res.ok, false, bad);
      assert.match(res.error, /sub:/i);
    }
  });

  it('rejects empty, overlong, or invalid characters in agent_id and session_id', () => {
    for (const badAgent of ['', '   ', 'bad name', 'a/b', 'x'.repeat(65)]) {
      const res = buildIssueAgentPayload({ agent_id: badAgent, session_id: 'sess-1', caps: [] });
      assert.equal(res.ok, false, badAgent);
    }
    for (const badSession of ['', '   ', 'bad session', 's?1', 'y'.repeat(129)]) {
      const res = buildIssueAgentPayload({ agent_id: 'ok', session_id: badSession, caps: [] });
      assert.equal(res.ok, false, badSession);
    }
  });

  it('rejects invalid ttl_minutes, max_calls, max_depth, caps, and mode', () => {
    const base = { agent_id: 'ok', session_id: 'sess-1', caps: ['tools.call'] };
    for (const bad of ['0', '-1', '10081', '1.5', 'abc']) {
      assert.equal(buildIssueAgentPayload({ ...base, ttl_minutes: bad }).ok, false, `ttl=${bad}`);
    }
    for (const bad of ['0', '-5', '2.5', 'ten']) {
      assert.equal(buildIssueAgentPayload({ ...base, max_calls: bad }).ok, false, `max_calls=${bad}`);
    }
    for (const bad of ['-1', '4', '1.2', 'two']) {
      assert.equal(buildIssueAgentPayload({ ...base, max_depth: bad }).ok, false, `max_depth=${bad}`);
    }
    assert.equal(buildIssueAgentPayload({ ...base, caps: ['unknown.cap'] }).ok, false);
    assert.equal(buildIssueAgentPayload({ ...base, max_sandbox_mode: 'root' }).ok, false);
  });

  it('warns when max_depth > 0 without agents.delegate and never silently adds caps', () => {
    assert.equal(needsDelegateCapWarning(['tools.call'], '1'), true);
    assert.equal(needsDelegateCapWarning(['tools.call', 'agents.delegate'], '1'), false);
    assert.equal(needsDelegateCapWarning(['tools.call'], '0'), false);

    const res = buildIssueAgentPayload({
      agent_id: 'ok',
      session_id: 'sess-1',
      caps: ['tools.call'],
      max_depth: '1',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload.caps, ['tools.call']);
  });
});
