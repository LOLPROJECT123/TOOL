# Stop for replies that are not streamed

A normal chat reply is streamed and has its own Stop
(`POST /api/sessions/{id}/cancel`). This page is about the replies that arrive
in one piece. The side question (`/btw`), a bot's chat, a hand-off, a team
channel post, a team project run, Improve prompt and "Suggest notes from a
chat" (`POST /api/memory/curated/suggest`) have this Stop. A note suggestion
writes only after the model has answered, without a pause: a stop before that
saves no note.

## How it works

The page gives the run an id of its own: 128 random bits, as 32 lowercase hex
characters, in the header `x-run-id`. To stop it, the page calls
`POST /api/stops/{id}`. Only the owner can. The answer is one of:

- `stopped`: the run has ended. Its request is closed and its reservation is
  settled.
- `stopping`: not ended yet. The page asks again. A stop that arrives before
  its run also reads like this, and the run is then refused when it arrives.
- `finished`: the reply was ready first. It is shown as usual.

A stopped request answers `409` with `{"stopped": true}`. A stop starts no
other model. An id belongs to the caller who used it, is refused while a run
with it is going, and is never logged. A request that arrives again with the id
of a run that has ended is not run again: it gets the stopped reply, or `409`
"already used" if the run had answered. At most 256 early stops and 256 ended
runs are remembered, for 60 seconds. A request without the header behaves as
before. So does one whose page is closed, or whose panel is closed: closing is
not stopping, and a side question whose panel was closed is still answered and
kept.

## What a stop leaves behind

- A paid call that was sent stays counted, as `unconfirmed` spend. The usage
  meter shows it. The provider may still bill it.
- A call that was not sent yet costs nothing.
- No usage figures are written for a stopped call: they are not known.
- A local engine is told by closing the connection. It may need a moment to
  stop.

## Side questions: where a stop can fall

| Waiting for | On disk after a stop |
| --- | --- |
| the request body | nothing |
| reading the chat's data | nothing |
| the engine's answer about the model | an audit line "side question asked"; a reservation settled at $0, "not sent" |
| the model's reply | the audit line; an `unconfirmed` reservation |

After the reply has arrived nothing waits any more, so it is saved whole or not
at all. While timing records are on, a request stopped once its turn has begun
also leaves that turn there as `cancelled` (see [trace-log.md](trace-log.md)).

## Bots and channels: where a stop can fall

A turn waits for two things only: the request body and the model (which covers
the question about the model). Everything in between is written without a pause.

| Stopped while | Bot's chat | Hand-off | Channel post |
| --- | --- | --- | --- |
| the body is on its way | nothing | nothing | nothing |
| a model is answering | your message | the hand-off lines in both chats | your post and the replies of the bots before it |

In the second row the bot is left idle, "the last reply did not finish", and
the call stays `unconfirmed` if it was sent; stopped before that, it is $0, "not sent". A channel's later bots do not start. A stopped
call is not added to a member's spend in the channel; it is in the spend ledger.

## Hand-offs that go on by themselves

The bots page hands a task over with `"background": true`. The gateway answers
`202` with an `id` at once and runs the turn by itself, so closing the page does
not stop it. `POST /api/stops/{id}`, with the same answers, stops it, and both
bots' chats say what came of it: finished, did not finish and why, or stopped.
A stopped one may already have been sent, and what was used stays counted. One
that was running when TOOL was restarted is shown as not finished at the next
start. Without `background`, the request waits for the reply as before and takes
`x-run-id`.

A bot takes one hand-off at a time, and a bot that is busy with another turn is
refused one by name. At most 4 run at once. A message to the bot, or a mention
in a channel, can still start a turn beside a hand-off. The chat's read
(`GET /api/bots/{id}/messages`) lists the running ones under `handoffs`.

## Team runs

A team run waits for the request body and then for one model after another. Its
result is saved only when the last one has answered, so a stop keeps none of it:
no turn, no decision log. The calls already made stay counted, and the one that
was stopped stays `unconfirmed`. No later member is asked.
