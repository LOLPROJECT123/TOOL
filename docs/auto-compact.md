# Automatic compaction

When a chat nears its model's window, TOOL tucks away earlier messages before
the next message is sent. It is the same compaction as `/compact`: a summary
cut from the messages, with no model call, and every original kept. It is on by
default.

## When it happens

Only when the window is really known. In this order:

1. what a local engine on this computer says it has loaded,
2. the window the request names,
3. a limit the price catalogue states for that model,
4. what Ollama last reported for that model while the gateway has been running:
   it unloads an idle model and then says nothing about it.

Otherwise nothing is compacted automatically, and the settings answer says so.
If a provider then answers that the message is too long, the error says that
`/compact` helps. Nothing is compacted or sent again because of it. A local
engine's error carries only a status code, so nothing is added to it.

It starts at 85% of the window, or the window less the room for the reply
(4096 tokens, or a quarter of a small window), whichever is lower. A limit you
set, for every chat or for one, applies when it is lower still. The size of the
next request is the estimate of the chat's history, or what the last reply's
request was reported to take plus what was added since, whichever is more.
The reported message was sent whole and is cut from then on: the report loses
the same share of itself as that request loses by estimate, rounded up, so
that rounding alone never makes it too low.

A local engine gets up to 0.8 seconds to say what it has loaded, before your
message is stored. Leaving the chat meanwhile does not lose the message, and
Stop keeps it from being sent to the model.

## What stays

The last four messages and pinned messages. When a chat holds tool outputs, a
message and the tool outputs after it stay or go together. A later compaction
takes an earlier summary's lines over into the new one, which keeps the whole
list. The model is sent at
most an eighth of the window of it (less where a small window cuts every
message shorter): the newest lines, and how many earlier ones are left out. If
what stays fills the window and folding would free little, nothing is done and
the answer says so. A request that does not fit the window is compacted
whenever that makes it fit. If pinned messages keep it from fitting, the
answer says so. Each of these two is said once, and again only after the chat
was back under the threshold or the gateway restarted. It counts as said when
it goes out with an answer: a send that is refused or fails before that says
it the next time. A streamed reply carries it in its first frame; a client
that leaves before reading it finds it there if it attaches again while the
run is kept, and is not told a second time. A client that leaves during a
non-streamed answer does not see the notice, and it counts as told.

Pin messages the model must always see.

A chat with a reply being written is not touched, and `/compact` is refused
for it.

## Undo

Putting messages back pauses automatic compaction for that chat until you turn
it on again. A later round's list holds the earlier rounds' lines, so rounds
are put back newest first.

## Where the switch is

On the phone layout, open a chat, tap the Model button above the message box and then "Long chats: shorten automatically". The panel has the choice for that chat (as in all chats, on, off), below it the setting for all chats, the chat's own limit, and what would happen at the next send. On the full desktop layout, open a chat and press "Auto-compact" by the message box; the same panel opens.

## Routes (owner only)

| Route | What it does |
| --- | --- |
| `GET /api/autocompact`, `PUT /api/autocompact` | The setting for every chat: `{"enabled": true, "limit_tokens": 50000}`. A field left out or `null` means the default. |
| `GET /api/sessions/{id}/autocompact` | One chat: what applies, and `outlook` with `state`, `message`, `window` (exact, estimated or unknown), `threshold` and `next_message_tokens`. `provider`, `model_id`, `endpoint` and `context_limit` may name what a message can name, so that the same window is used. Only an engine on this computer is asked. |
| `PUT /api/sessions/{id}/autocompact` | The chat's own setting. `"enabled": true` also ends a pause. |

`state` is `off`, `unknown_window`, `ok`, `soon` (from 90% of the threshold),
`next_message` or `cannot_help`. A chat's answer to a message carries
`compaction` and `auto_compaction_notice` when something happened.

The answer is for a short message. `next_message_tokens` does not include the
text you are about to type, so a long message can change what happens.
