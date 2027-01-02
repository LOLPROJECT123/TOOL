# Memory notes

Notes are short facts the AI is given as background. A note is used only after
you approve it, and only until it expires (90 days unless set otherwise). You
review them on the **Memory to review** page, on the computer and on the phone
layout.

Notes come from you, from an agent you gave the `memory.propose` permission, or
from **Suggest notes from a chat**. Nothing is written in the background.

## Suggest notes from a chat

A model on this computer (the one set for Improve prompt) reads the newest part
of one saved chat, when you press the button. It can suggest:

- up to five new notes;
- new text for a note the chat uses;
- the removal of such a note.

New notes, new texts and removals together are at most five per run. The model
is shown the notes in use under short numbers (as many as fit the same size
budget as a prompt's notes, newest approval first), not under their ids. A
suggestion that names no such note, or more than one, or cannot be read, is
left out and counted. A new text is also left out when the chat has a stricter
privacy setting than the note, because it could not be approved; removing the
note can still be suggested. One change at a time waits for a note, and a
removal you rejected is not suggested again until you delete rejected notes.

## Deciding on a change

A waiting change shows the note as it is beside what approving would make of
it, with the words that differ marked. A removal shows the whole note. Each is
decided on its own.

- Until you approve, prompts use the note exactly as it was.
- If the note has changed, was replaced or removed, or has expired since the
  suggestion was made, the change cannot be approved. Reject it.
- Approving takes the old note out of use. On the computer it stays readable
  under **Show decided notes** until you press **Delete rejected and expired**;
  the phone layout does not list it.
- A replacement you or an agent propose is held to the same rule: it cannot be
  approved once the note it names is out of use.

## Limits

- The suggestion only sees the notes that fit the budget above, so a change to
  an older note may not be suggested.
- The model can be wrong about what a chat says. Read both texts before you
  approve.
