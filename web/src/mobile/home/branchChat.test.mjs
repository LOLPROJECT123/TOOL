import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { requestBranchChat } from './branchChat.ts';

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('requestBranchChat', () => {
  it('sends a named branch request with trimmed label and returns session and branchId', async () => {
    const calls = [];
    const session = { id: 'branch-1', title: 'Side exploration' };
    const fetchMock = async (url, init) => {
      calls.push({ url, init });
      return jsonResponse({ session, branch_id: 'branch-1' }, 200);
    };

    const result = await requestBranchChat('sess/with spaces', '  Side exploration  ', fetchMock);

    assert.deepEqual(calls, [
      {
        url: '/api/sessions/sess%2Fwith%20spaces/branch',
        init: {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ label: 'Side exploration' }),
        },
      },
    ]);
    assert.deepEqual(result, { ok: true, session, branchId: 'branch-1', notes: [] });
  });

  it('forwards non-empty string notes from the gateway response', async () => {
    const session = { id: 'branch-notes', title: 'With notes' };
    const fetchMock = async () =>
      jsonResponse(
        {
          session,
          branch_id: 'branch-notes',
          notes: ['Skills are off in the copy.', '   ', 42, null, 'A reply in progress was not copied.'],
        },
        200,
      );

    const result = await requestBranchChat('sess-1', 'With notes', fetchMock);
    assert.deepEqual(result, {
      ok: true,
      session,
      branchId: 'branch-notes',
      notes: ['Skills are off in the copy.', 'A reply in progress was not copied.'],
    });
  });

  it('sends an empty JSON body when name is empty or whitespace', async () => {
    const calls = [];
    const session = { id: 'branch-2', title: 'Branch of Chat' };
    const fetchMock = async (url, init) => {
      calls.push({ url, init });
      return jsonResponse({ session, branch_id: 'branch-2' }, 200);
    };

    const result = await requestBranchChat('sess-1', '   ', fetchMock);

    assert.deepEqual(calls, [
      {
        url: '/api/sessions/sess-1/branch',
        init: {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: '{}',
        },
      },
    ]);
    assert.deepEqual(result, { ok: true, session, branchId: 'branch-2', notes: [] });
  });

  it('returns an error without calling fetch when there is no open chat', async () => {
    let called = false;
    const fetchMock = async () => {
      called = true;
      return jsonResponse({});
    };

    for (const id of [null, undefined, '', '   ']) {
      const result = await requestBranchChat(id, 'Copy', fetchMock);
      assert.deepEqual(result, { ok: false, problem: 'Open or start a chat first.' });
    }
    assert.equal(called, false);
  });

  it('surfaces server JSON error messages for non-2xx responses', async () => {
    const fetchMock = async () => jsonResponse({ error: 'Name is too long.' }, 400);
    const result = await requestBranchChat('sess-1', 'x', fetchMock);
    assert.deepEqual(result, { ok: false, problem: 'Name is too long.' });
  });

  it('falls back to status code message for non-JSON error responses', async () => {
    const fetchMock = async () => new Response('Internal Server Error', { status: 500 });
    const result = await requestBranchChat('sess-1', 'Copy', fetchMock);
    assert.deepEqual(result, { ok: false, problem: 'The chat could not be copied (500).' });
  });

  it('rejects malformed 200 payloads missing session or branch_id', async () => {
    const missingSession = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ branch_id: 'branch-1' }, 200),
    );
    assert.deepEqual(missingSession, { ok: false, problem: 'The chat could not be copied (200).' });

    const badSessionId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 123 }, branch_id: 'branch-1' }, 200),
    );
    assert.deepEqual(badSessionId, { ok: false, problem: 'The chat could not be copied (200).' });

    const missingBranchId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' } }, 200),
    );
    assert.deepEqual(missingBranchId, { ok: false, problem: 'The chat could not be copied (200).' });

    const emptyBranchId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' }, branch_id: '' }, 200),
    );
    assert.deepEqual(emptyBranchId, { ok: false, problem: 'The chat could not be copied (200).' });

    const whitespaceIds = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: '   ' }, branch_id: '   ' }, 200),
    );
    assert.deepEqual(whitespaceIds, { ok: false, problem: 'The chat could not be copied (200).' });

    const whitespaceSessionId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: '   ' }, branch_id: 'branch-1' }, 200),
    );
    assert.deepEqual(whitespaceSessionId, { ok: false, problem: 'The chat could not be copied (200).' });

    const whitespaceBranchId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' }, branch_id: '   ' }, 200),
    );
    assert.deepEqual(whitespaceBranchId, { ok: false, problem: 'The chat could not be copied (200).' });

    const mismatchedIds = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' }, branch_id: 'branch-2' }, 200),
    );
    assert.deepEqual(mismatchedIds, { ok: false, problem: 'The chat could not be copied (200).' });
  });

  it('catches network rejections cleanly', async () => {
    const fetchMock = async () => {
      throw new TypeError('Failed to fetch');
    };
    const result = await requestBranchChat('sess-1', 'Copy', fetchMock);
    assert.equal(result.ok, false);
    assert.match(result.problem, /Could not reach the gateway/);
  });
});
