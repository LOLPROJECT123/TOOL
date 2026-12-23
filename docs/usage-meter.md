# Usage meter

One answer per chat about context, speed and money. It is what later meter
screens read. Only the owner can ask; agents, helpers and phones get 403.
Nothing here calls a provider, and no chat text is returned.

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
figure is that or more.

`source` is one of: provider reported, spend ledger, price table, engine
reported, owner entered, TOOL's estimate.

## Context and speed

- `context.used` is the last request's input tokens as the provider or engine
  reported them, otherwise TOOL's estimate for that request.
- `context.total` is the window that request used. It is an estimate when the
  request named none and TOOL assumed one.
- `context.model` is the model of the chat's last recorded request
  (`model_is_last_request: true`). If you have just picked another model, its
  context is not known yet, and a screen should show it as unknown.
- `speed.last_reply` is exact only when the reply's token counts were
  reported. Speed while a reply is being written is not part of this.

## Money

Amounts are in US dollars.

- **Today** and **since the ledger began** come from the spend ledger. "Today"
  is this computer's local day.
- **Spent** counts settled calls only. **Reserved** (a call still running) and
  **unconfirmed** (a call that may have been billed, with no confirmed cost)
  are shown separately. While there are unconfirmed calls, spent is "at least".
- A settled figure priced from an upper-bound price row, or carried over from
  before the ledger existed, is an estimate. Carried-over spend has no date,
  so it is only in the total since the ledger began.
- Local models show "no cost".

### Why this chat and today can differ

The spend ledger does not record which chat a call belonged to. **This chat**
is therefore added up from the replies saved in the chat, and is always an
estimate marked "at least". A call that failed or was stopped saved no reply,
so it counts in today's and the all-time figures but not in this chat's. This
chat's reserved and unconfirmed amounts are unknown.

## Balances and plans

No provider is asked for a balance yet, so `reported` is unknown, and so are
the subscription plan slots. A balance you typed, minus the spend recorded
from that date on, is an estimate. Spend outside TOOL is not counted. If more
was used than you entered, the answer says so instead of showing a negative
number. A balance in another currency is kept as typed and never converted.
