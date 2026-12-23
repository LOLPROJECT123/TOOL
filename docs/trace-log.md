# Local tracing

TOOL notes when each part of a chat turn ran, for how long, and how it ended.
The Context tab shows it as a timeline and can save it as a file. Everything
stays in the local database. Nothing is sent anywhere.

## What is recorded

One span for each chat turn, one for its model call, and one when older
messages were tucked away to make room. A span holds: ids and parent, start,
length, status, provider, model asked, model served (only if different), input,
output and cache-read token counts as the provider reported them, time to first
token and how it was obtained, a reason from a fixed list, retry count, TOOL
version, privacy class, and whether the request left this computer.

It never holds prompts, replies, reasoning, titles, notes, tool arguments or
output, file paths, addresses, account names, keys or error text. A model name
that looks like a path keeps only its last part.

A number that was not reported stays empty; it is never written as 0. The retry
count is empty for Claude.

## Status and refusals

`ok`, `refused` (nothing was sent), `failed`, `cancelled` (Stop),
`interrupted` (the gateway stopped first; no length is known) and `running`.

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
- The newest 20,000 spans are kept.
- Spans are written by a background queue. If it is full, spans are dropped and
  counted on screen; a chat never waits.
- Switching recording off stops new rows. Rows already kept stay.

## The export file

OTLP JSON, with OpenTelemetry GenAI names from
[semantic-conventions-genai](https://github.com/open-telemetry/semantic-conventions-genai)
v0.1.0 (status: Development). `gen_ai.response.time_to_first_chunk` is written
only for a measured, streamed reply. Fields without an OpenTelemetry name start
with `harness.`. A span whose length is not known has no end time.
