import test from 'node:test';
import assert from 'node:assert/strict';
import {
  classifyDiffLine,
  classifyDiffLines,
  diffEmptyState,
  extractUntrackedFiles,
  findMainWorktreePath,
  formatCount,
  formatDeleteResultMessage,
  formatPlainLabel,
  isAgentWorktree,
  isCurrentRequest,
  isManagedWorktree,
  parseCheckpoints,
  parseOpenSpecChanges,
  parsePrFeedbackItems,
  parseWorktreeDiff,
  parseWorktrees,
  revealHiddenChars,
  shortSha,
  shouldShowForceDelete,
  validateBaseRef,
  validateWorktreeTaskId,
  worktreeStatusBadge,
  createPendingName,
  withFailure,
  withoutFailure,
} from './logic.ts';

test('a success of one worktree does not take away another one\'s failure', () => {
  const failures = withFailure(withFailure({}, 'delete:a', 'A'), 'create:b', 'B');
  assert.deepEqual(withoutFailure(failures, 'create:b'), { 'delete:a': 'A' });
  assert.deepEqual(withoutFailure(failures, 'delete:c'), failures);
});

test('a create is busy under the name the gateway is asked for', () => {
  assert.equal(createPendingName('Fix Login Bug!'), 'fix-login-bug');
  assert.equal(createPendingName(''), '');
});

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

test('isManagedWorktree allows only <main>/.harness-worktrees/<task_id> across separators', () => {
  const posixMain = { task_id: 'main', path: '/repo/', branch: 'main', head: 'abc', dirty_files: 0, is_main: true };
  const posixChild = { task_id: 'fix-1', path: '/repo/.harness-worktrees/fix-1', branch: 'harness/fix-1', head: 'abc', dirty_files: 0, is_main: false };
  const external = { task_id: 'fix-1', path: '/other/fix-1', branch: 'other', head: 'abc', dirty_files: 0, is_main: false };
  const nested = { task_id: 'fix-1', path: '/repo/.harness-worktrees/sub/fix-1', branch: 'other', head: 'abc', dirty_files: 0, is_main: false };
  const traversal = { task_id: '../fix-1', path: '/repo/.harness-worktrees/../fix-1', branch: 'other', head: 'abc', dirty_files: 0, is_main: false };

  const mainPath = findMainWorktreePath([posixChild, posixMain]);
  assert.equal(mainPath, '/repo/');
  assert.equal(isManagedWorktree(posixMain, mainPath), false);
  assert.equal(isManagedWorktree(posixChild, mainPath), true);
  assert.equal(isManagedWorktree(external, mainPath), false);
  assert.equal(isManagedWorktree(nested, mainPath), false);
  assert.equal(isManagedWorktree(traversal, mainPath), false);
  assert.equal(isManagedWorktree(posixChild, null), false);

  const winMain = 'C:\\Users\\me\\repo\\';
  const winChild = { task_id: 'wt-win', path: 'C:\\Users\\me\\repo\\.harness-worktrees\\wt-win', branch: 'harness/wt-win', head: 'abc', dirty_files: 0, is_main: false };
  assert.equal(isManagedWorktree(winChild, winMain), true);

  const winMixedChild = { task_id: 't1', path: 'c:/repo/.harness-worktrees/t1', branch: 'harness/t1', head: 'abc', dirty_files: 0, is_main: false };
  assert.equal(isManagedWorktree(winMixedChild, 'C:/Repo'), true);
});

test('isAgentWorktree identifies agent-prefixed copies', () => {
  assert.equal(isAgentWorktree({ task_id: 'agent-abc-1', path: '', branch: '', head: '', dirty_files: 0, is_main: false }), true);
  assert.equal(isAgentWorktree({ task_id: 'fix-login', path: '', branch: '', head: '', dirty_files: 0, is_main: false }), false);
});

test('worktreeStatusBadge says Not counted instead of Clean when notice reports it', () => {
  const uncounted = {
    task_id: 'wt-1',
    path: '/repo/.harness-worktrees/wt-1',
    branch: 'harness/wt-1',
    head: 'abc',
    dirty_files: 0,
    is_main: false,
    notice: 'Changed files were not counted: git config failed',
  };
  assert.deepEqual(worktreeStatusBadge(uncounted), { text: 'Not counted', warn: true });
  assert.deepEqual(worktreeStatusBadge({ ...uncounted, notice: undefined, dirty_files: 0 }), { text: 'Clean', warn: false });
  assert.deepEqual(worktreeStatusBadge({ ...uncounted, notice: undefined, dirty_files: null }), { text: 'Changes unreadable', warn: true });
  assert.deepEqual(worktreeStatusBadge({ ...uncounted, notice: undefined, dirty_files: 2 }), { text: '2 changes', warn: true });
});

test('extractUntrackedFiles pulls ?? entries even alongside tracked modified files', () => {
  const mixed = [
    ' M src/app.ts',
    'M  src/index.ts',
    '?? src/new-file.ts',
    'D  src/old.ts',
    '?? docs/notes.md',
  ];
  assert.deepEqual(extractUntrackedFiles(mixed), ['src/new-file.ts', 'docs/notes.md']);
  assert.deepEqual(extractUntrackedFiles([' M src/app.ts']), []);
  assert.deepEqual(extractUntrackedFiles([]), []);
});

test('diffEmptyState distinguishes empty, untracked-only, and non-empty diffs', () => {
  assert.equal(diffEmptyState({ task_id: 'a', path: 'p', stat: '', diff: '', changed_files: [] }), 'empty');
  assert.equal(diffEmptyState({ task_id: 'a', path: 'p', stat: '', diff: '   \n', changed_files: ['new-file.ts'] }), 'untracked-only');
  assert.equal(diffEmptyState({ task_id: 'a', path: 'p', stat: '', diff: '+line', changed_files: ['a.ts'] }), 'has-diff');
});

test('isCurrentRequest rejects stale generations or mismatched ids', () => {
  assert.equal(isCurrentRequest('wt-1', 'wt-1', 3, 3), true);
  assert.equal(isCurrentRequest('wt-2', 'wt-1', 3, 3), false);
  assert.equal(isCurrentRequest('wt-1', 'wt-1', 4, 3), false);
  assert.equal(isCurrentRequest(null, 'wt-1', 3, 3), false);
});

test('formatDeleteResultMessage covers notice, force, and default delete results', () => {
  assert.equal(
    formatDeleteResultMessage('fix-auth', false, '  Branch kept because it has unmerged commits.  '),
    'Removed fix-auth. Branch kept because it has unmerged commits.',
  );
  assert.equal(
    formatDeleteResultMessage('fix-auth', true, ''),
    'Removed fix-auth and its branch.',
  );
  assert.equal(
    formatDeleteResultMessage('fix-auth', false),
    "Removed fix-auth. Its branch was deleted too, unless it has commits that aren't in the main folder's current branch.",
  );
});

test('shouldShowForceDelete enables force only for modified/untracked files, never locked worktrees', () => {
  const clean = { task_id: 'wt-1', path: '', branch: '', head: '', dirty_files: 0, is_main: false };
  assert.equal(shouldShowForceDelete(clean, null), false);
  assert.equal(shouldShowForceDelete(clean, 'contains modified or untracked files'), true);
  assert.equal(shouldShowForceDelete({ ...clean, dirty_files: 2 }, 'is locked with `git worktree lock`'), false);
  assert.equal(shouldShowForceDelete(clean, 'is locked with `git worktree lock`'), false);
  assert.equal(shouldShowForceDelete({ ...clean, dirty_files: 2 }, 'worktree is in use'), true);
  assert.equal(shouldShowForceDelete({ ...clean, dirty_files: 2 }, null), true);
  assert.equal(shouldShowForceDelete({ ...clean, notice: 'Changed files were not counted: oops' }, null), true);
  assert.equal(shouldShowForceDelete(clean, 'some other refusal'), false);
});

test('revealHiddenChars makes control, C1, soft hyphen, zero-width, tag, and bidi characters visible', () => {
  assert.equal(revealHiddenChars('safe text'), 'safe text');
  assert.equal(revealHiddenChars('a\u202Eb'), 'a⟨U+202E⟩b');
  assert.equal(revealHiddenChars('a\u200Bb'), 'a⟨U+200B⟩b');
  assert.equal(revealHiddenChars('a\u0007b'), 'a⟨U+0007⟩b');
  assert.equal(revealHiddenChars('a\u2066b\u2069c'), 'a⟨U+2066⟩b⟨U+2069⟩c');
  assert.equal(revealHiddenChars('a\u00ADb'), 'a⟨U+00AD⟩b');
  assert.equal(revealHiddenChars('a\u{E0001}b'), 'a⟨U+E0001⟩b');
  assert.equal(revealHiddenChars('a\u{E007F}b'), 'a⟨U+E007F⟩b');
  assert.equal(revealHiddenChars('a\u2028b\u2029c'), 'a⟨U+2028⟩b⟨U+2029⟩c');
  assert.equal(revealHiddenChars('a\u2061b\u2064c'), 'a⟨U+2061⟩b⟨U+2064⟩c');
  assert.equal(revealHiddenChars('a\u0080b\u009Fc'), 'a⟨U+0080⟩b⟨U+009F⟩c');
});

test('formatPlainLabel turns internal enum names into plain words', () => {
  assert.equal(formatPlainLabel('review_change_request'), 'Change requested');
  assert.equal(formatPlainLabel('awaiting_approval'), 'Waiting for approval');
});

test('parseWorktrees rejects malformed payloads and preserves unreadable dirty_files as null', () => {
  const res = parseWorktrees({
    worktrees: [
      { task_id: 'wt-1', path: '/repo/wt-1', branch: 'harness/wt-1', head: 'deadbeef', dirty_files: 'many', is_main: false },
    ],
  });
  assert.equal(res.ok, true);
  assert.equal(res.value[0].dirty_files, null);
  assert.equal(formatCount(res.value[0].dirty_files, 'change'), 'unreadable');
  assert.equal(parseWorktrees(null).ok, false);
  assert.equal(parseWorktrees({}).ok, false);
  assert.equal(parseWorktrees({ worktrees: 'nope' }).ok, false);
  assert.equal(parseWorktrees({ worktrees: [{ task_id: '' }] }).ok, false);
});

test('parseWorktreeDiff, parseOpenSpecChanges, parsePrFeedbackItems, parseCheckpoints validate shapes', () => {
  assert.equal(parseWorktreeDiff({ task_id: 'wt-1' }).ok, false);
  assert.equal(parseWorktreeDiff({ task_id: 'wt-1', path: 'p', stat: '', diff: '', changed_files: 'bad' }).ok, false);
  assert.equal(parseOpenSpecChanges({}).ok, false);
  assert.equal(parseOpenSpecChanges({ changes: [{}] }).ok, false);
  assert.equal(parsePrFeedbackItems({ items: [{ id: 'x', repo: 'o/r', pr_number: '42', status: 'open', class: 'c' }] }).ok, false);
  const cp = parseCheckpoints({
    checkpoints: [{ id: 'cp-1', session_id: 's1', label: 'Before refactor', event_count: null, git_head: '1234567890abcdef', workspace_path: '/repo', created_at: '2026-01-02T00:00:00Z' }],
  });
  assert.equal(cp.ok, true);
  assert.equal(cp.value[0].event_count, null);
  assert.equal(shortSha(cp.value[0].git_head), '1234567');
});

test('classifyDiffLines tracks hunk state so --- / +++ inside hunks are del/add', () => {
  assert.equal(classifyDiffLine('diff --git a/a.ts b/a.ts', false), 'meta');
  assert.equal(classifyDiffLine('--- a/a.ts', false), 'meta');
  assert.equal(classifyDiffLine('+++ b/a.ts', false), 'meta');
  assert.equal(classifyDiffLine('--- old', true), 'del');
  assert.equal(classifyDiffLine('+++ new', true), 'add');

  const lines = classifyDiffLines('diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- old\n+++ new\n');
  assert.deepEqual(
    lines.map((l) => l.kind),
    ['meta', 'meta', 'meta', 'hunk', 'del', 'add'],
  );
  assert.deepEqual(classifyDiffLines(''), []);
});

test('validateWorktreeTaskId and validateBaseRef validate inputs cleanly', () => {
  assert.deepEqual(validateWorktreeTaskId('Fix Login Bug!'), { ok: true, value: 'fix-login-bug' });
  assert.equal(validateWorktreeTaskId('').ok, false);
  assert.equal(validateWorktreeTaskId('---!!!---').ok, false);
  assert.equal(validateWorktreeTaskId('a'.repeat(65)).ok, false);

  assert.deepEqual(validateBaseRef(''), { ok: true, value: undefined });
  assert.deepEqual(validateBaseRef(' origin/main '), { ok: true, value: 'origin/main' });
  assert.equal(validateBaseRef('-branch').ok, false);
  assert.equal(validateBaseRef('a..b').ok, false);
  assert.equal(validateBaseRef('bad ref').ok, false);
});
