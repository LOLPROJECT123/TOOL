import test from 'node:test';
import assert from 'node:assert/strict';
import {
  classifyDiffLine,
  classifyDiffLines,
  formatCount,
  parseCheckpoints,
  parseOpenSpecChanges,
  parsePrFeedbackItems,
  parseWorktreeDiff,
  parseWorktrees,
  shortSha,
  validateBaseRef,
  validateWorktreeTaskId,
} from './logic.ts';

test('parseWorktrees accepts valid payload and preserves numeric dirty_files', () => {
  const res = parseWorktrees({
    worktrees: [
      {
        task_id: 'main',
        path: '/repo',
        branch: 'main',
        head: 'abc1234def5678',
        dirty_files: 0,
        is_main: true,
      },
      {
        task_id: 'fix-auth',
        path: '/repo/.harness-worktrees/fix-auth',
        branch: 'harness/fix-auth',
        head: '111222333444',
        dirty_files: 3,
        is_main: false,
        notice: 'Filters skipped',
      },
    ],
  });
  assert.equal(res.ok, true);
  assert.equal(res.value.length, 2);
  assert.equal(res.value[0].dirty_files, 0);
  assert.equal(res.value[1].dirty_files, 3);
  assert.equal(res.value[1].notice, 'Filters skipped');
});

test('parseWorktrees marks unreadable dirty_files as null (never 0)', () => {
  const res = parseWorktrees({
    worktrees: [
      {
        task_id: 'wt-1',
        path: '/repo/wt-1',
        branch: 'harness/wt-1',
        head: 'deadbeef',
        dirty_files: 'many',
        is_main: false,
      },
    ],
  });
  assert.equal(res.ok, true);
  assert.equal(res.value[0].dirty_files, null);
  assert.equal(formatCount(res.value[0].dirty_files, 'change'), 'unreadable');
});

test('parseWorktrees rejects malformed payloads', () => {
  assert.equal(parseWorktrees(null).ok, false);
  assert.equal(parseWorktrees({}).ok, false);
  assert.equal(parseWorktrees({ worktrees: 'nope' }).ok, false);
  assert.equal(parseWorktrees({ worktrees: [{ task_id: '' }] }).ok, false);
});

test('parseWorktreeDiff validates required fields', () => {
  const ok = parseWorktreeDiff({
    task_id: 'wt-1',
    path: '/repo/.harness-worktrees/wt-1',
    stat: '1 file changed',
    diff: '@@ -1 +1 @@\n-old\n+new\n',
    changed_files: ['a.ts'],
  });
  assert.equal(ok.ok, true);
  assert.deepEqual(ok.value.changed_files, ['a.ts']);

  assert.equal(parseWorktreeDiff({ task_id: 'wt-1' }).ok, false);
  assert.equal(parseWorktreeDiff({ task_id: 'wt-1', path: 'p', stat: '', diff: '', changed_files: 'bad' }).ok, false);
});

test('parseOpenSpecChanges handles valid and invalid responses', () => {
  const ok = parseOpenSpecChanges({
    changes: [
      {
        change: {
          change_id: 'add-auth',
          session_id: 's1',
          title: 'Add auth',
          state: 'proposed',
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T01:00:00Z',
        },
        approval_status: 'waiting',
      },
    ],
  });
  assert.equal(ok.ok, true);
  assert.equal(ok.value[0].change_id, 'add-auth');
  assert.equal(ok.value[0].approval_status, 'waiting');

  assert.equal(parseOpenSpecChanges({}).ok, false);
  assert.equal(parseOpenSpecChanges({ changes: [{}] }).ok, false);
});

test('parsePrFeedbackItems validates items honestly', () => {
  const ok = parsePrFeedbackItems({
    items: [
      {
        id: 'i1',
        repo: 'org/repo',
        pr_number: 42,
        head_sha: 'abcdef123456',
        source_kind: 'review_comment',
        author_login: 'octocat',
        author_assoc: 'MEMBER',
        body_redacted: 'Check edge case',
        flags: [],
        class: 'review_comment',
        status: 'open',
        outdated: true,
        untrusted_notice: 'Untrusted.',
        created_at: '2026-01-02T00:00:00Z',
      },
    ],
  });
  assert.equal(ok.ok, true);
  assert.equal(ok.value[0].pr_number, 42);
  assert.equal(ok.value[0].outdated, true);

  assert.equal(parsePrFeedbackItems({ items: [{ id: 'x', repo: 'o/r', pr_number: '42', status: 'open', class: 'c' }] }).ok, false);
});

test('parseCheckpoints marks unreadable event_count as null (never 0)', () => {
  const ok = parseCheckpoints({
    checkpoints: [
      {
        id: 'cp-1',
        session_id: 's1',
        label: 'Before refactor',
        event_count: null,
        git_head: '1234567890abcdef',
        workspace_path: '/repo',
        created_at: '2026-01-02T00:00:00Z',
      },
    ],
  });
  assert.equal(ok.ok, true);
  assert.equal(ok.value[0].event_count, null);
  assert.equal(formatCount(ok.value[0].event_count, 'event'), 'unreadable');
  assert.equal(shortSha(ok.value[0].git_head), '1234567');

  assert.equal(parseCheckpoints({ checkpoints: 'bad' }).ok, false);
});

test('classifyDiffLine and classifyDiffLines handle unified diff syntax', () => {
  assert.equal(classifyDiffLine('diff --git a/a.ts b/a.ts'), 'meta');
  assert.equal(classifyDiffLine('index 111..222 100644'), 'meta');
  assert.equal(classifyDiffLine('--- a/a.ts'), 'meta');
  assert.equal(classifyDiffLine('+++ b/a.ts'), 'meta');
  assert.equal(classifyDiffLine('@@ -1,2 +1,2 @@'), 'hunk');
  assert.equal(classifyDiffLine('+const x = 1;'), 'add');
  assert.equal(classifyDiffLine('-const x = 0;'), 'del');
  assert.equal(classifyDiffLine(' const y = 2;'), 'context');

  const lines = classifyDiffLines('--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n');
  assert.equal(lines.length, 5);
  assert.deepEqual(
    lines.map((l) => l.kind),
    ['meta', 'meta', 'hunk', 'del', 'add'],
  );
  assert.deepEqual(classifyDiffLines(''), []);
});

test('validateWorktreeTaskId normalizes and rejects invalid names', () => {
  assert.deepEqual(validateWorktreeTaskId('Fix Login Bug!'), { ok: true, value: 'fix-login-bug' });
  assert.deepEqual(validateWorktreeTaskId('  task_123  '), { ok: true, value: 'task_123' });
  assert.equal(validateWorktreeTaskId('').ok, false);
  assert.equal(validateWorktreeTaskId('---!!!---').ok, false);
  assert.equal(validateWorktreeTaskId('a'.repeat(65)).ok, false);
});

test('validateBaseRef allows empty or valid refs and rejects unsafe input', () => {
  assert.deepEqual(validateBaseRef(''), { ok: true, value: undefined });
  assert.deepEqual(validateBaseRef(' origin/main '), { ok: true, value: 'origin/main' });
  assert.equal(validateBaseRef('-branch').ok, false);
  assert.equal(validateBaseRef('a..b').ok, false);
  assert.equal(validateBaseRef('bad ref').ok, false);
});

test('formatCount and shortSha never fabricate values', () => {
  assert.equal(formatCount(0, 'file'), '0 files');
  assert.equal(formatCount(1, 'file'), '1 file');
  assert.equal(formatCount(2, 'file'), '2 files');
  assert.equal(formatCount(undefined, 'file'), 'unreadable');
  assert.equal(formatCount(Number.NaN, 'file'), 'unreadable');
  assert.equal(formatCount(-1, 'file'), 'unreadable');
  assert.equal(shortSha(null), 'unavailable');
  assert.equal(shortSha(''), 'unavailable');
  assert.equal(shortSha('abcdef123456'), 'abcdef1');
});
