import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { HEAD_BINDING_NOTE, hasHeadBinding } from './approvalWording.ts';

describe('approvalWording', () => {
  it('explains HEAD-only binding and uncommitted edits in plain words', () => {
    assert.match(HEAD_BINDING_NOTE, /current git commit \(HEAD\) only/);
    assert.match(HEAD_BINDING_NOTE, /Uncommitted file edits made after approval will not stop it\./);
  });

  it('detects anchored HEAD-bound approval summaries', () => {
    assert.equal(
      hasHeadBinding('shell_exec (WorkspaceWrite): echo hi @ HEAD 0123456789ab (commit only; uncommitted edits not bound)'),
      true,
    );
    assert.equal(
      hasHeadBinding('file_write (WorkspaceWrite): a.txt @ HEAD (no commits yet) (commit only; uncommitted edits not bound)'),
      true,
    );
    // Pre-change pending rows without the parenthetical
    assert.equal(hasHeadBinding('shell_exec (WorkspaceWrite): echo hi @ HEAD 0123456789ab'), true);
    assert.equal(hasHeadBinding('file_write (WorkspaceWrite): a.txt @ HEAD (no commits yet)'), true);
  });

  it('rejects non-git summaries and unanchored or malformed HEAD markers', () => {
    assert.equal(hasHeadBinding('shell_exec (WorkspaceWrite): echo hi'), false);
    assert.equal(hasHeadBinding("Egress key use 'x'"), false);
    assert.equal(hasHeadBinding('shell_exec (WorkspaceWrite): echo foo @ HEAD 0123456789ab --extra'), false);
    assert.equal(hasHeadBinding('shell_exec (WorkspaceWrite): echo foo @ HEAD bar'), false);
    assert.equal(hasHeadBinding('shell_exec (WorkspaceWrite): echo foo @ HEAD 0123456789AB'), false);
    assert.equal(hasHeadBinding('shell_exec (WorkspaceWrite): echo foo @ HEAD 012345'), false);
  });
});
