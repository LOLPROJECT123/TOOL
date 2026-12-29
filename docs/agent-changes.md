# Applying an agent's changes

An agent with its own copy of the project (a git worktree) works in that copy.
Its changes reach your files only when you apply them: on the agent copies card,
"Show changes" lists them and offers to apply them. The page uses two routes of
the gateway, for the owner only:

- `GET /api/worktrees/agents/{task_id}/changes` shows what the copy changed
  since it was made, new files included, with a `hash`. A file whose changed
  lines hold characters that hide or reorder text is marked
  `hidden_characters`; one where only the line ends differ is marked
  `only_line_ends`.
- `POST /api/worktrees/agents/{task_id}/apply` with `{"hash": "..."}` applies
  exactly what that hash stands for. If the copy changed since, nothing is
  applied and the new changes are returned.

Agents, their helpers and phones cannot call either one. Nothing is applied on
its own.

## What applying does

It writes your working files. It does not commit, stage, run a hook or change a
git setting. The audit log gets one entry before the first file is written and
one at the end, as numbers, without file contents.

## What is not applied

All files are checked before any is written. If one cannot be applied, none is,
and the answer says which and why:

- a file you changed since the copy was made, even elsewhere in the file;
- a file in a git folder or a folder of git hooks (`core.hooksPath` from any
  settings in force for the project, `.husky`, `.githooks`);
- a link, or a path that goes through one or leads somewhere else (such as a
  short Windows name);
- a file that is not text, or larger than 1 MiB;
- more than 200 files or 4 MiB at once;
- a submodule or a repository inside the project;
- a file that would become executable;
- a file that became a folder, or a folder that became a file;
- a name Windows cannot keep, one that differs from another only in upper and
  lower case, one that starts or ends with a space or a quote or starts with
  `~`, or one with characters that hide or reorder text;
- a path outside the project.

Files git ignores are left out, and at most 50 of them are named. The copy's own
`.gitignore` decides what counts as ignored.

The file a copy started with is read with the `.gitattributes` of the starting
commit, which needs git 2.41 or later. With an older git, the answer says so
when your file does not match.

## When something goes wrong

If writing fails part way (a full disk, a file in use), the files already
written are put back, a deleted one with its permissions. If that fails too, the
answer names those files and the state each is in.

If the gateway or the computer stops in the middle, apply again: files that are
already as the copy has them are passed over, and the rest are written. The one
file that was being written at that moment may be left partly written. Applying
again then refuses it and names the starting commit: restore it with git (or
delete it, if it was new) and apply again. Where the file is empty or the
beginning of the agent's version, the answer says that it may have been left
partly written; otherwise it says that the file was changed. Every file that was
replaced or deleted matched the starting commit, so git still has it.

A file is deleted by its path after its folders were checked for links; another
program that swaps a folder for a link in that instant is not held back.

A copy made before this feature has no record of where it started; make a new
copy for the agent.
