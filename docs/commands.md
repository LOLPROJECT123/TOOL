# Slash commands and side questions

## Commands

Type `/` at the start of the message box to see the list. Arrow keys move,
Enter chooses the highlighted entry, Tab completes, Escape closes. A command
does what its button does, with the same permissions and confirmations.

An entry is highlighted on its own only when its name or alias starts with what
you typed. Other matches, such as words found in a description, are listed; pick
one with the arrow keys or the mouse.

| Command | What it does |
| --- | --- |
| `/help` | Show the list |
| `/new` | Start a new chat |
| `/sessions` | Show and search your chats |
| `/compact`, `/compress` | Tuck away earlier messages |
| `/stop` | Stop the reply being written |
| `/btw`, `/side` | Ask a side question |
| `/model` | Jump to the model picker |
| `/settings`, `/config` | Open Settings |
| `/usage` | Open usage and cost figures |
| `/approvals`, `/skills`, `/memory` | Open Terminal & Sandbox |
| `/agents` | Open the agents page |
| `/eval` | Open the Eval Arena |

Approved skills also appear as `$name`. Choosing one turns it on for this chat.
Enter turns a skill on only if you typed `/$name` or selected it yourself.

- An unknown command is not sent to a model. You get near matches instead.
- To send a message that starts with a slash, type two: `//stop` sends `/stop`.
- A path such as `/usr/bin` is sent as ordinary text.

## Side questions (`/btw`)

A side question is about the current chat and does not change it. You can ask
one while a reply is being written.

- The model gets a copy of what is recorded: recent messages, the reply in
  progress, background commands, finished tool work, changed files (names and
  counts), pending approvals (what and since when) and usage. Missing items say
  "Not available". Approval codes and secrets are removed.
- It gets no tools.
- The answer cites records like `[S2]`. Only square brackets count as a
  citation; `(S3)` is read as ordinary writing. An answer without valid
  citations is marked "Not backed by recorded data". A valid citation shows
  that the record exists, not that the answer reads it correctly: check the
  recorded data.
- Your local model is used unless you pick a paid model for that one question.
  Paid models are not available under Local Only or for a chat with a stricter
  privacy level.
- The panel shows the last 20 side questions of a chat. Older ones stay stored
  and are not shown. A chat keeps at most 500; after that, or if an entry is
  too large, you still get the answer and the panel says it was not saved.
- "Add summary to chat" only puts text in the message box. You send it.
- A local engine that handles one request at a time can make the side question
  wait, or delay the next main reply. Asking with another model may unload the
  one in use.
- The list of changed files covers the whole shared workspace, not only this
  chat, also when you pick a paid model.
