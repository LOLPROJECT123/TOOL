# Hidden values

TOOL marks the keys, tokens and passwords it recognises as `[REDACTED_SECRET]`
before a model sees them. It can miss one that has no known form. The file
itself keeps the real value.

- The file tools do not write a placeholder over a value, and do not make a
  hidden value visible.
- `edit_hashline` does not replace a line that holds a hidden value. To change
  the text beside it, use `file_edit`.
- A search finds a line only by the text that is shown.

A key you save in Settings is hidden in messages too, when it has 8 characters
or more and is not a common word. After a restart a saved key is known from its
first use on. A key that TOOL knows stays hidden after you change or remove it,
until TOOL restarts. TOOL cannot write a saved key into a file for you.

To change a hidden value, edit the file yourself.

**Shell commands work on the real file.** A script or an editor started from the
shell can read, change or remove a hidden value. TOOL marks what it recognises
in the output, but it does not check the change. Look at a command before you
approve it, and keep important keys outside the project folder.
