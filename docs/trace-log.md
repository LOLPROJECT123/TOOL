# Local tracing

TOOL notes when each part of a turn (a chat reply, or another request to a
model) ran, for how long, and how it ended. The Context tab shows it as a timeline and can save it as a file. Everything
stays in the local database. Nothing is sent anywhere.

## What is recorded

One span for each turn, one for each model call inside it, and one when older
messages were tucked away to make room. A turn is one reply or one request of
these kinds, kept as a fixed word (`origin`):

| `origin` | A turn is |
| --- | --- |
| `chat` | a chat reply |
| `bot` | a bot's reply, however it was asked (not a simulated one) |
| `side_question` | a side question |
| `improve_prompt` | Improve prompt |
| `decision` | a question to the decision helper |
| `team` | a team run; each time a member is asked is one model call in it |
| `cascade` | a cascade run: the draft and any escalation |
| `v1` | a request to `/v1/chat/completions` |
| `compaction` | your own "Compact now"; it asks no model |

Rows from before the word was kept have none, and are chat replies.

A turn belongs to the chat it was asked in: a chat reply, a side question,
"Compact now", and Improve prompt when it names a chat that exists. The others
belong to no chat, and their chat id is empty.

A span holds: ids and parent, the origin, start,
length, status, provider, model asked, model served (as the provider reported it; empty if it reported none), input,
output and cache-read token counts as the provider reported them, time to the
first visible text and how it was obtained (empty when there was no text, and
for the built-in engine), a reason from a fixed list, retry count, TOOL
version, privacy class, and whether the request left this computer. That is
"yes" only when a reply came back from another computer, "no" when nothing was
sent or the model is on this computer, and "not known" otherwise. A refusal's
category is kept; its explanation and any partial reply are not.

It never holds prompts, replies, reasoning, titles, notes, tool arguments or
output, file paths, addresses, account names, keys or error text, other than
what a model name itself says. A model name
that looks like a path keeps only its last part and a leading host is removed.
A name with other characters than model names use, longer than 100 characters,
shaped like an email address or starting with `arn:` is not stored. A model
name is otherwise stored as you or the server gave it, so `owner/model` can
contain a person's name.

A number that was not reported stays empty; it is never written as 0. The retry
count is empty for Claude.

## Status and refusals

`ok`, `refused` (nothing was sent), `failed`, `cancelled` (Stop),
`declined` (the provider refused the request; reason `provider_declined`,
counted apart from errors), `interrupted` (the gateway stopped first; no length
is known) and `running`. A
span still running after the 15-minute run limit is shown as `end_not_recorded`;
a team run that goes on longer is shown so until it ends.
A reply that could not be saved is `failed`; an engine that does not answer is
`failed` with `engine_unreachable`.

A chat turn begins once your message is stored. A request turned down before
that (the chat is busy, or a model file failed its check) has no span. A
request turned down after it (spending limit, Local Only, a safety check) has a
span with status `refused`.

A turn of another kind begins once the request is understood and a model is
known for it (a team: its members). A request that cannot be read or names no
model has no span, and neither has one that the chat would turn down before its
turn begins at the same point: `/v1`, cascade and team requests that name a
model file that failed its check, and "Compact now" on a chat that is busy or
does not exist. A team run has no span either when the run limits cannot be
read.

It ends when the request does. A caller that goes away is `cancelled`, and so is
a routing question to the decision helper that is given up after its 8 seconds.
PR feedback's question has the same 8 second limit. The status follows the request and the reason follows the latest model call. A
turn that gave the caller what was asked for is `ok`, also when a later model
call failed, was declined or was refused (a cascade that answered with its draft
after an escalation failed); the turn keeps that call's reason. A turn without
an answer says how its latest model call ended, except that one refused after a
request had already been sent is `failed`. A turn with no answer and nothing
sent is `refused`, or `failed` with `internal` when the gateway itself could not
go on.

The compaction span runs from the start of the turn until the context is ready,
so it includes reading the history.

## Limits

- Temporary chats are never traced.
- Not recorded: council checks, the strategist step and its runs, voice,
  downloads and engine checks. Evaluations, the arena and benchmarks keep their
  own records.
- No turn runs a tool today, so there is no tool span.
- The list of failure types reads chat replies only.
- At most 20,000 spans are kept. Over that, while more than half of them are
  not from chat replies, the oldest of those are removed first, so many `/v1`
  requests or bot replies do not push out your chats. Otherwise the oldest span
  goes. Trimming can cut an old trace in half.
- Spans are written by a background queue on its own database connection. If
  the queue is full, or the database stays busy, spans are dropped and counted
  on screen; a chat does not wait for a span to be queued or written. It does
  read the on/off switch when a turn starts, and because SQLite takes one writer
  at a time, a write of the gateway's can wait for a span that is being written.
- Switching recording off stops new rows. Rows already kept stay.

## The export file

OTLP JSON, with OpenTelemetry GenAI names from
[semantic-conventions-genai](https://github.com/open-telemetry/semantic-conventions-genai)
v0.1.0 (status: Development). `harness.ttft_ms` is the time to the first
visible text; the OpenTelemetry first-chunk name also counts reasoning, so it is
not used. Fields without an OpenTelemetry name start
with `harness.`. A span whose length is not known has no end time.
