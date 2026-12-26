# Agents and files in the workspace

TOOL's file tools refuse an agent's write if the file changed since that agent
read it. Commands in the sandbox, you and other programs can still change any
file. TOOL does not stop that, but it notices before an agent writes over it.

## What is checked

- An agent has to read an existing file with the read tool before it writes over
  it. Otherwise the answer is `blocked_not_read`.
- If the file's content changed since that read, the answer is
  `blocked_file_changed`. The agent reads it again and then writes.
- The check is made before you are asked to approve the write, and again at the
  write. If the first check refuses, no approval is used up. If the file changes
  in the short time after that, the approval is used and the agent has to ask
  again.
- A read counts only for the agent that made it, in that chat. A helper reads
  for itself.
- After its own write an agent can write again. After an edit it can too, if it
  had read the file as it was before the edit.
- A new file needs no read. Neither does a file that is gone since it was read.
- File-tool writes run one at a time.

## What is not checked

- You, Code Mode and spec changes are never refused by this check.
- Edits (`file_edit`) need no earlier read: they change only the text they name.
- Search results and commands such as `cat` do not count as reading.
- Sandboxed commands, your editor, git and other programs can change any file.

## Good to know

- The read tool reads UTF-8 text only, so an agent cannot replace an existing
  file that holds anything else, such as an image.
- TOOL keeps what was read in memory. After a restart an agent reads again. It
  also reads again if it has read more than 256 files since.
- An approval covers the path and the new text. It does not cover what the file
  held before. If the file changes and the agent reads it again, the same
  approval can still be used for the same text.
