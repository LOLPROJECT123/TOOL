# Agents and files in the workspace

TOOL's file tools refuse an agent's write or edit if the file changed since that
agent read it. Commands in the sandbox, you and other programs can still change
any file. TOOL does not stop that, but it notices before an agent writes over it.

## What is checked

- An agent has to read an existing file with the read tool before it writes over
  it. Otherwise the answer is `blocked_not_read`.
- An edit is refused when the file changed since it was read. The answer is
  `blocked_file_changed`, as it is for a write. The agent reads the file again
  and then writes or edits.
- The check is made before you are asked to approve, and again at the write. If
  the first check refuses, no approval is used up. If the file changes in the
  short time after that, the approval is used and the agent has to ask again.
- A read counts only for the agent that made it, in that chat. A helper reads
  for itself.
- After its own write an agent can write again. After an edit it can too, if it
  had read the file as it was before the edit.
- A new file needs no read. Neither does a file that is gone since it was read.
- File-tool writes run one at a time.
- A write or edit is also refused while another agent has claimed the file. The
  answer is `blocked_file_claimed`. See [Claiming a file](agent-team.md).

## What is not checked

- You, Code Mode and spec changes are never refused by this check.
- Edits (`file_edit`) need no earlier read. With none, an edit is made if the
  text it names is in the file.
- Search results and commands such as `cat` do not count as reading.
- Sandboxed commands, your editor, git and other programs can change any file.

## Good to know

- The read tool reads UTF-8 text only, so an agent cannot replace an existing
  file that holds anything else, such as an image.
- TOOL keeps what was read in memory. After a restart an earlier read is not
  known: an agent reads again before it writes over a file, and an edit is not
  compared with what was read before. The same goes for a file read more than
  256 files ago.
- An approval covers the request the agent made. It does not cover what the file
  held before. If the file changes and the agent reads it again, the same
  approval can still be used for the same request.
