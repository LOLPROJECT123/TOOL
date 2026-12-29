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
| `/autocompact [on\|off\|percent]` | Say how automatic compaction is set for this chat, or change it |
| `/stop` | Stop the reply being written |
| `/btw`, `/side` | Ask a side question |
| `/branch [name]`, `/fork` | Copy this chat and go on in the copy |
| `/model` | Jump to the model picker |
| `/settings`, `/config` | Open Settings (on the phone, the phone's own settings screen) |
| `/usage` | Open usage and cost figures: Metrics & Usage, or Usage and limits on the phone |
| `/approvals` | Full layout: open Terminal & Sandbox. The phone layout says where waiting approvals are |
| `/skills` | Full layout: open Terminal & Sandbox. Phone layout: open Plugins |
| `/memory` | Full layout: open Terminal & Sandbox. Phone layout: open the memory notes in Settings |
| `/agents` | Full layout: open the agents page. The phone layout says it is not there |
| `/eval` | Full layout: open the Eval Arena. The phone layout says it is not there |
| `/tasks` | Phone layout: open the Agent tab. The full layout says it has no tasks page |
| `/context` | Full layout: open the Context page. The phone layout says it is not there |
| `/voice` | Phone layout: open Voice. Full layout: open Settings, where voice is set up |
| `/queue` | Show messages waiting to be sent in this chat |

Approved skills also appear as `$name`. Choosing one turns it on for this chat.
Enter turns a skill on only if you typed `/$name` or selected it yourself.

- An unknown command is not sent to a model. You get near matches instead.
- To send a message that starts with a slash, type two: `//stop` sends `/stop`.
- A path such as `/usr/bin` is sent as ordinary text.

`/autocompact` changes this chat only, the same setting as the compaction panel.
A percent (1 to 85) is of the window of the model you have chosen. Under
Automatic it is of the model picked last, and the next message may get another
one. The percent is saved as the panel's token limit, so it stays that many
tokens if you switch models. A lower limit for all chats still applies. While
that model is not known, for instance before Automatic has picked one, a percent
is refused.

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

### Ask about this

On the desktop layout, mark a passage in a reply and press "Ask about this"
under it. With nothing marked, the whole reply is taken. A panel opens with the
passage as a quote and an empty question; nothing is sent until you press Ask.

- The passage goes as part of the question's own text, as if you had typed it.
  At most the first 1200 characters are sent, and the panel says when it was cut.
- The answer stays in the panel. "Add answer to composer" only puts text in the
  message box.
- Stop ends a question under way. Closing the panel does not stop an answer that
  is on its way.

## Branching a chat (`/branch`)

`/branch` makes a copy of the open chat and opens the copy. The first chat stays
as it is. Nothing is sent to a model. Without a name the copy is called
"Branch of" and the first chat's title; a name has at most 200 characters.

- Copied: messages and tool results in order with their pins, tucked-away
  messages with their summaries (you can put them back in the copy), and the
  chat's privacy class, model, chosen model and automatic compaction setting.
- Skills are off in the copy, also ones that were on. You are told so; turn on the ones you need there.
- A message that is still being answered is not copied, and you are told so.
- Not copied: waiting messages, approvals, question-card answers, side questions, running commands and
  agents, reasoning, notes kept only for the first chat, and records of cost or
  actions. The copy starts with no costs and nothing is counted twice.
- If anything cannot be copied, you get an error and no new chat.
- Works in both the full layout and the phone layout (Home).

## Your own commands

In desktop Settings (under "Your slash commands") or phone Settings (under
"Custom slash commands"), save a text with a name. Then type
`/name` and some words in the message box: the text appears there with your
words filled in. You read it and send it. Nothing is sent or run by itself,
and Undo (or Ctrl+Z / Cmd+Z) brings back what you typed.

- `$ARGUMENTS` stands for all the words; `$1` to `$9` for one word each.
  Words are split at spaces and line breaks. Quotes do not keep words together.
- A placeholder with no word is left empty and the box says which.
- Without `$ARGUMENTS`, words that no placeholder uses are added at the end.
- Filling in happens once: a `$1` you type stays `$1`. There is no shell, no
  file include, no environment variable and no command inside a command.
- A result starting with `/` is written with one more `/` in the box, so it is
  sent as text.
- Names are 2 to 32 lower-case letters, digits or hyphens, starting with a
  letter. Built-in commands and aliases always win; a saved command with such a
  name shows "Name taken" until you rename it.
- At most 100 commands, 16 KB of text each, 200 characters of description, and
  256 KB after filling in. Hidden and direction-changing characters are
  refused. Ordinary emoji are fine. Flags spelled with tag characters, and
  text that needs a joiner between letters (as some Persian and Hindi does),
  can't be saved yet.
- Import reads one Markdown file you pick and shows it; it is saved only when
  you press Save. A top block between `---` lines is read as settings only if
  it has a name or description; otherwise it is part of the text. Export
  downloads a Markdown file. Files in the workspace are never loaded by
  themselves.

```
---
name: review
description: Review one file
---
Review $1 and list problems.
```

The text stays in the local database. It is not written to logs or the audit
log. Only the owner can see or change it.
