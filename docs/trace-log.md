# Local tracing

TOOL notes when each part of a chat turn ran, for how long, and how it ended.
The Context tab shows it as a timeline and can save it as a file. Everything
stays in the local database. Nothing is sent anywhere.

## What is recorded

One span for each chat turn, one for its model call, and one when older
messages were tucked away to make room. A span holds: ids and parent, start,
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
span still running after the 15-minute run limit is shown as `end_not_recorded`.
A reply that could not be saved is `failed`; an engine that does not answer is
`failed` with `engine_unreachable`.

A turn begins once your message is stored. A request turned down before that
(the chat is busy, or a model file failed its check) has no span. A request
turned down after it (spending limit, Local Only, a safety check) has a span
with status `refused`.

The compaction span runs from the start of the turn until the context is ready,
so it includes reading the history.

## Limits

- Only chat turns are traced. Side questions, bots, the `/v1` proxy, benchmarks
  and other internal model calls are not.
- No chat turn runs a tool today, so there is no tool span.
- "Compact now" is not traced.
- The newest 20,000 spans are kept. Trimming can cut an old trace in half.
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
