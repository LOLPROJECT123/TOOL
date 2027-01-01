# Usage meter

One answer per chat about context, speed and money. `UsageMeterStrip` and
`UsageMeterDetails` (`web/src/components/usage-meter/`) read these routes and
are mounted in both the phone composer (`web/src/mobile/home/Composer.tsx`) and
the desktop layout (`web/src/App.tsx` via `DesktopMeter`, which wraps
`UsageMeterStrip`). Auto-compact settings and background failure notices
(`AutoCompactPanel` and `AutoCompactNotices`) are likewise mounted on both
mobile (`web/src/mobile/home/HomeScreen.tsx`) and desktop (`web/src/App.tsx`).
Only the owner can ask; agents, helpers and phones get 403. Nothing here calls
a provider, and no chat text is returned.

## Routes

| Route | What it does |
| --- | --- |
| `GET /api/usage-meter?session=<chat>` | The answer for one chat. |
| `GET /api/usage-meter/history?days=30` | Paid spend per local day and provider, at most 400 days. |
| `PUT /api/usage-meter/balance/<provider>` | Store a balance you typed: `{"amount": 10, "currency": "USD", "date": "2026-05-01"}`. |
| `DELETE /api/usage-meter/balance/<provider>` | Forget it. |

## Every number says how it is known

A value has `kind` (`exact`, `estimated`, `unknown`), and when known also
`value`, `source`, `measured_at` and `unit`. An unknown value has no number;
it is never shown as 0. `at_least: true` means a part is missing, so the real
figure is that or more. It is not said where the figure may also be too high
(an upper-bound price, say).

`source` is one of: provider reported, spend ledger, price table, engine
reported, owner entered, TOOL's estimate, reported by a local program
([plan-usage.md](plan-usage.md)).

## Context and speed

"Last reply" means the chat's last finished one. A request that failed or was
stopped is stepped over, up to 19 in a row; after 20, the context and speed are
unknown. They are also unknown once a chat has 2,000 recorded requests, because
the context view records no more after that.

- `context.used` is what the next request carries from that one: its input
  tokens plus the reply's output tokens. It is exact when the provider or
  engine reported the input count, otherwise TOOL's estimate for the input is
  used.
- `context.total` is a window that is really known: the one a local engine
  says it has loaded (or TOOL started it with), the one the request named, or
  a limit the price catalogue states for that model (an estimate). A size TOOL
  only assumed is not shown: then `total` and `percent` are unknown. When more
  than one is known, the engine's is shown, then the request's, then the
  catalogue's. A catalogue value of exactly 128,000 from the live OpenRouter
  sync counts as unknown, because the sync fills that in for a model that states
  none. An engine's window is an estimate: the address a chat used is not
  recorded, so the usual address is asked.
- `context.model` is the model of that last reply (`model_is_last_request:
  true`). If you have just picked another model, its context is not known yet,
  and a screen should show it as unknown.
- `speed.last_reply` is exact only when the reply's token counts were
  reported. This route gives no speed for a reply while it is being written.

### The speed on screen

While a reply is written, desktop and phone show an estimate that the page
counts itself: from the first words, not from the request, at about four bytes
a token, marked "live est.". The line under the reply shows the same figure
and, apart from it, how long the first words took. There is no live figure for
a reply picked up again, for one that arrives in one piece, or before enough
text has come.

The meter leaves out the last reply's speed while a reply is being written,
after it ends until the figures have been read again, and when another model is
selected. The details say which of these it is, or "Not measured" when no speed
was measured.

### The engine's own timings

A chat reply's `metrics` (in the answer to a sent message, and in the `done`
event of a streamed one) may carry `engine_timings`, the local engine's own
figures for that reply:

```json
{"source": "engine_reported", "prompt_tokens_read": 6, "prompt_tokens_cached": 30,
 "prompt_ms": 30.0, "read_tok_per_sec": 200.0,
 "written_tokens": 35, "write_ms": 700.0, "write_tok_per_sec": 50.0}
```

`prompt_tokens_read` leaves out the cached ones, and `prompt_tokens_cached` is
absent when the engine does not say. Times are in milliseconds. They are read
from a `timings` object as llama.cpp's server sends it, from an engine on this
computer or the local network. Ollama, LM Studio and vLLM give none through the
way TOOL calls them today. A stopped reply, or one whose connection broke, has
none. When the field is absent the figures are unknown, not 0; figures that do
not agree with each other or with the reply's token counts are left out whole.

`metrics.tok_per_sec` is separate and stays TOOL's own: output tokens over the
whole wait (`tok_per_sec_source` `whole_reply`), or `estimated` when the token
count is TOOL's own. The engine's figures are saved with the reply like its
other figures; they are not in the usage records, not used for money and not
mixed into the meter's `speed.last_reply`.

## Money

Amounts are in US dollars.

- **Today** and **since the ledger began** come from the spend ledger. "Today"
  is this computer's local day. History has no row for a day with no paid
  call.
- **Spent** counts settled calls only. **Reserved** (a call still running) and
  **unconfirmed** (a call that may have been billed, with no confirmed cost,
  including one still held when TOOL was restarted) are shown separately.
  While there are unconfirmed calls, spent is "at least", unless a price
  behind it may be too high.
- `unconfirmed_calls` is the number of unconfirmed calls, on each provider's
  line and on the period as a whole. It is 0 only when there are none, and
  `null` for this chat's paid lines, where it is not known.
- A call answered by a model whose price is not known can hold $0. Then that
  provider's unconfirmed amount, and the period's, are unknown: what the other
  calls hold is no limit either way. A really free call does not do this, and
  spent is not affected.
- When a paid service answers with another model name that has no price, TOOL
  keeps that name beside the cost; a Temporary chat keeps none.
- A settled figure is an estimate when its price was typed in, is an upper
  bound or has no price for cached input, when the price row is gone, when the
  call may not have been billed, or when it was carried over from before the
  ledger existed. Carried-over spend has no date, so it is only in the total
  since the ledger began.
  A price row counts as gone once no row with that provider and source is on
  file, for example after a later price sync. This also goes for a cost
  OpenRouter billed: the ledger does not record how a cost was found.
- Local models show "no cost".

### Why this chat and today can differ

The spend ledger does not record which chat a call belonged to. **This chat**
is therefore added up from the replies saved in the chat, and is always an
estimate, marked "at least" unless a price behind it may be too high. A call that failed or was stopped saved no reply,
so it counts in today's and the all-time figures but not in this chat's. When
some of a chat's amounts may be too high and another call is left out, a note
says the real amount can be lower or higher. This chat's reserved and
unconfirmed amounts are unknown.

## How the totals are kept

Settled and unconfirmed calls do not change again, so their sums are kept in
memory and a request reads only newer and still running calls. Everything is
read again after a restart, when a price row changes, or when the ledger does
not hold what was read before. About every 15 minutes of use a full read is
compared with the kept sums, and the fresh one is used if they differ. A ledger
row changed by hand is noticed at that comparison. Each answer is read from one
moment of the database.

## Balances and plans

`/api/usage-meter` itself never calls a provider, so its `reported` field is
always unknown, and so are the subscription plan slots. Opt-in provider balance
queries for DeepSeek, OpenRouter and Ollama Cloud live on separate
`/api/provider-balances` routes (see [provider-balances.md](provider-balances.md)).
A balance you typed, minus the spend recorded
from then on, is an estimate. For a balance dated the day you typed it, spend
is counted from the moment you typed it; for an earlier date, from the start of
that day. Dates are from the year 2000 on. If a call written after you typed a
balance carries an earlier time than it, or a later time than today, what is
left is unknown until you enter it again. Balances typed before this version
get no such check. Spend outside TOOL is not counted. If more
was used than you entered, the answer says so instead of showing a negative
number. A balance in another currency is kept as typed and never converted.
