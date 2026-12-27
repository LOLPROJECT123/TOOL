import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildFetchPayload,
  buildIngestPayload,
  isCommitSha,
  isValidBranch,
  isValidRepo,
  parseSnapshotJson,
} from './prFeedbackActions.ts';

const VALID_SHA_40 = 'a'.repeat(40);
const VALID_SHA_64 = '0123456789abcdef'.repeat(4);

const SNAPSHOT_KEYS = new Set([
  'repo',
  'pr_number',
  'head_sha',
  'branch',
  'mergeable',
  'check_runs',
  'comments',
  'local_git',
]);
const CHECK_KEYS = new Set(['name', 'conclusion']);
const COMMENT_KEYS = new Set(['kind', 'author_login', 'author_association', 'body']);
const LOCAL_GIT_KEYS = new Set(['repo_path', 'base_sha']);
const FETCH_KEYS = new Set(['repo', 'pr_number', 'session_id', 'manifest_id']);

describe('prFeedbackActions validators', () => {
  it('validates owner/name repos accurately', () => {
    assert.equal(isValidRepo('org/repo'), true);
    assert.equal(isValidRepo('my-org_1/my.repo-2'), true);
    assert.equal(isValidRepo('  org/repo  '), true);
    for (const bad of ['', 'repo', 'a/b/c', '/repo', 'org/', '../repo', 'org/..', 'org/bad repo']) {
      assert.equal(isValidRepo(bad), false, `expected invalid repo: ${bad}`);
    }
  });

  it('validates 40 and 64 char lowercase hex commit SHAs', () => {
    assert.equal(isCommitSha(VALID_SHA_40), true);
    assert.equal(isCommitSha(VALID_SHA_64), true);
    for (const bad of ['', 'abc123', 'A'.repeat(40), 'g'.repeat(40), 'a'.repeat(41), 'a'.repeat(63)]) {
      assert.equal(isCommitSha(bad), false, `expected invalid sha: ${bad}`);
    }
  });

  it('validates branch names accurately', () => {
    assert.equal(isValidBranch('main'), true);
    assert.equal(isValidBranch('feature/fix-38'), true);
    for (const bad of ['', '-lead', '/lead', 'trail/', 'a.lock', 'a..b', 'a//b', 'has space']) {
      assert.equal(isValidBranch(bad), false, `expected invalid branch: ${bad}`);
    }
  });
});

describe('buildIngestPayload', () => {
  it('builds a valid payload with check run and comment and zero unknown keys', () => {
    const res = buildIngestPayload({
      repo: '  acme/tool  ',
      pr_number: '42',
      head_sha: `  ${VALID_SHA_40}  `,
      branch: '  feat/pr-feedback  ',
      mergeable: 'conflicting',
      check_name: '  CI / tests  ',
      check_conclusion: 'failure',
      comment_kind: 'review',
      author_login: '  reviewer  ',
      author_association: '  MEMBER  ',
      comment_body: '  Please add a unit test.  ',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      repo: 'acme/tool',
      pr_number: 42,
      head_sha: VALID_SHA_40,
      branch: 'feat/pr-feedback',
      mergeable: 'conflicting',
      check_runs: [{ name: 'CI / tests', conclusion: 'failure' }],
      comments: [
        {
          kind: 'review',
          author_login: 'reviewer',
          author_association: 'MEMBER',
          body: 'Please add a unit test.',
        },
      ],
    });
    for (const k of Object.keys(res.payload)) {
      assert.ok(SNAPSHOT_KEYS.has(k), `unexpected key: ${k}`);
    }
    for (const c of res.payload.check_runs ?? []) {
      for (const k of Object.keys(c)) assert.ok(CHECK_KEYS.has(k), `unexpected check key: ${k}`);
    }
    for (const c of res.payload.comments ?? []) {
      for (const k of Object.keys(c)) assert.ok(COMMENT_KEYS.has(k), `unexpected comment key: ${k}`);
    }
  });

  it('omits optional fields when blank', () => {
    const res = buildIngestPayload({
      repo: 'acme/tool',
      pr_number: 7,
      head_sha: VALID_SHA_64,
      branch: '   ',
      mergeable: '',
      check_name: '',
      check_conclusion: '',
      author_login: '',
      comment_body: '',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      repo: 'acme/tool',
      pr_number: 7,
      head_sha: VALID_SHA_64,
    });
    assert.equal('branch' in res.payload, false);
    assert.equal('mergeable' in res.payload, false);
    assert.equal('check_runs' in res.payload, false);
    assert.equal('comments' in res.payload, false);
  });

  it('rejects bad repo, bad PR number, bad SHA, bad branch, and bad merge state', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40 };
    assert.equal(buildIngestPayload({ ...base, repo: 'bad' }).ok, false);
    for (const badPr of ['', '0', '-1', '1.5', 'abc', '1000000001']) {
      assert.equal(buildIngestPayload({ ...base, pr_number: badPr }).ok, false, `pr=${badPr}`);
    }
    assert.equal(buildIngestPayload({ ...base, head_sha: 'deadbeef' }).ok, false);
    assert.equal(buildIngestPayload({ ...base, branch: '../oops' }).ok, false);
    assert.equal(buildIngestPayload({ ...base, mergeable: 'broken' }).ok, false);
  });

  it('allows comment-only, merge-only, and branch-only payloads when check fields are blank', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40, check_name: '', check_conclusion: '' };

    const commentOnly = buildIngestPayload({ ...base, comment_body: 'Looks good, small nit.' });
    assert.equal(commentOnly.ok, true);
    assert.equal('check_runs' in commentOnly.payload, false);
    assert.equal(commentOnly.payload.comments?.length, 1);

    const mergeOnly = buildIngestPayload({ ...base, mergeable: 'conflicting' });
    assert.equal(mergeOnly.ok, true);
    assert.equal('check_runs' in mergeOnly.payload, false);
    assert.equal(mergeOnly.payload.mergeable, 'conflicting');

    const branchOnly = buildIngestPayload({ ...base, branch: 'feat/only-branch' });
    assert.equal(branchOnly.ok, true);
    assert.equal('check_runs' in branchOnly.payload, false);
    assert.equal(branchOnly.payload.branch, 'feat/only-branch');
  });

  it('rejects check conclusion without check name', () => {
    const res = buildIngestPayload({
      repo: 'acme/tool',
      pr_number: '1',
      head_sha: VALID_SHA_40,
      check_name: '   ',
      check_conclusion: 'failure',
    });
    assert.equal(res.ok, false);
    assert.match(res.error, /needs a name/i);
  });

  it('enforces multibyte UTF-8 byte-length caps matching backend', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40 };
    // 'é' is 2 bytes in UTF-8: 501 chars = 1002 bytes (> 1000), 21 chars = 42 bytes (> 40), 51 chars = 102 bytes (> 100)
    const nameTooLong = buildIngestPayload({ ...base, check_name: 'é'.repeat(501), check_conclusion: 'failure' });
    assert.equal(nameTooLong.ok, false);
    assert.match(nameTooLong.error, /bytes/i);

    const conclTooLong = buildIngestPayload({ ...base, check_name: 'ci', check_conclusion: 'é'.repeat(21) });
    assert.equal(conclTooLong.ok, false);
    assert.match(conclTooLong.error, /bytes/i);

    const loginTooLong = buildIngestPayload({ ...base, author_login: 'é'.repeat(51), comment_body: 'hi' });
    assert.equal(loginTooLong.ok, false);
    assert.match(loginTooLong.error, /bytes/i);

    const assocTooLong = buildIngestPayload({ ...base, author_association: 'é'.repeat(21), comment_body: 'hi' });
    assert.equal(assocTooLong.ok, false);
    assert.match(assocTooLong.error, /bytes/i);
  });

  it('rejects empty feedback text when comment fields are supplied or requested', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40 };
    const withAuthor = buildIngestPayload({ ...base, author_login: 'alice', comment_body: '   ' });
    assert.equal(withAuthor.ok, false);
    assert.match(withAuthor.error, /empty/i);

    const withFlag = buildIngestPayload({ ...base, include_comment: true, comment_body: '' });
    assert.equal(withFlag.ok, false);
    assert.match(withFlag.error, /empty/i);
  });
});

describe('parseSnapshotJson', () => {
  it('parses a full valid snapshot JSON with local_git and zero unknown keys', () => {
    const res = parseSnapshotJson(
      JSON.stringify({
        repo: 'acme/tool',
        pr_number: 12,
        head_sha: VALID_SHA_40,
        branch: 'fix/one',
        mergeable: 'clean',
        check_runs: [{ name: 'build', conclusion: 'failure' }],
        comments: [{ kind: 'issue', author_login: 'bob', author_association: 'OWNER', body: 'Check logs' }],
        local_git: { repo_path: 'tool', base_sha: VALID_SHA_64 },
      }),
    );
    assert.equal(res.ok, true);
    for (const k of Object.keys(res.payload)) {
      assert.ok(SNAPSHOT_KEYS.has(k), `unexpected key: ${k}`);
    }
    if (res.payload.local_git) {
      for (const k of Object.keys(res.payload.local_git)) {
        assert.ok(LOCAL_GIT_KEYS.has(k), `unexpected local_git key: ${k}`);
      }
    }
  });

  it('rejects invalid JSON, empty input, unknown fields, and empty comment body', () => {
    assert.equal(parseSnapshotJson('   ').ok, false);
    assert.equal(parseSnapshotJson('{bad').ok, false);
    assert.equal(parseSnapshotJson('[]').ok, false);

    const unknownTop = parseSnapshotJson(
      JSON.stringify({ repo: 'a/b', pr_number: 1, head_sha: VALID_SHA_40, extra: true }),
    );
    assert.equal(unknownTop.ok, false);
    assert.match(unknownTop.error, /unknown field/i);

    const unknownComment = parseSnapshotJson(
      JSON.stringify({
        repo: 'a/b',
        pr_number: 1,
        head_sha: VALID_SHA_40,
        comments: [{ kind: 'review', author_login: 'x', body: 'hi', foo: 1 }],
      }),
    );
    assert.equal(unknownComment.ok, false);
    assert.match(unknownComment.error, /unknown field/i);

    const emptyComment = parseSnapshotJson(
      JSON.stringify({
        repo: 'a/b',
        pr_number: 1,
        head_sha: VALID_SHA_40,
        comments: [{ kind: 'review', author_login: 'x', body: '   ' }],
      }),
    );
    assert.equal(emptyComment.ok, false);
    assert.match(emptyComment.error, /empty/i);
  });
});

describe('buildFetchPayload', () => {
  it('builds a valid strict FetchReq payload with zero unknown keys', () => {
    const res = buildFetchPayload({
      repo: '  acme/tool  ',
      pr_number: '99',
      session_id: '  sess-1  ',
      manifest_id: '  eg_github  ',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      repo: 'acme/tool',
      pr_number: 99,
      session_id: 'sess-1',
      manifest_id: 'eg_github',
    });
    for (const k of Object.keys(res.payload)) {
      assert.ok(FETCH_KEYS.has(k), `unexpected fetch key: ${k}`);
    }
  });

  it('rejects missing or invalid fields', () => {
    const base = { repo: 'acme/tool', pr_number: '1', session_id: 's1', manifest_id: 'm1' };
    assert.equal(buildFetchPayload({ ...base, repo: '' }).ok, false);
    assert.equal(buildFetchPayload({ ...base, pr_number: '0' }).ok, false);
    assert.equal(buildFetchPayload({ ...base, session_id: '   ' }).ok, false);
    assert.equal(buildFetchPayload({ ...base, manifest_id: '' }).ok, false);
  });
});
