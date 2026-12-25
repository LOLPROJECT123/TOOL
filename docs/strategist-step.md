# The strategist step

One question to a small model, checked, with a suggestion for what to do next.
TOOL takes one step when you ask for it. It does not repeat it or act on the
suggestion by itself.

Only the owner can use it.

## Ask for a step

`POST /api/router/strategist/step`

| Field | Meaning |
|---|---|
| `session_id` | Your name for this line of work. Steps with the same name share one budget. |
| `prompt` | The question. |
| `target_score` | 0 to 1. The session stops when a checked answer reaches it. |
| `test_code` | Optional. Python tests run in the OS sandbox against the code in the answer. Without them, the score is the one the model states about its own answer. |
| `provider`, `model_id`, `endpoint` | Optional. Without them the `draft` utility model is used. No paid model is picked for you. |
| `privacy_class` | Optional. It can only make the session stricter. |
| `budget` | Optional: `max_trials` (1 to 12), `max_total_tokens` (256 to 150000), `max_total_cost_usd` (up to 1.00), `stagnation_limit` (1 to 5). A field left out keeps the session's value. Later requests can lower a value, not raise it. |
| `allow_paid` | Needed for a paid model, together with "allow paid models" in Settings. |

A step can be stopped like a chat reply: send an `x-run-id` header and call
`POST /api/stops/{id}`.

## Limits

- The budget counts for the whole session.
- The gateway's run limits (`HARNESS_RUN_CAP_USD`, default $0.50, and
  `HARNESS_RUN_MAX_STEPS`, default 8) count for the whole session too.
- Money is what the spend ledger holds for the session's calls. A call whose
  cost is not confirmed counts with what was reserved for it.
- Tokens are the provider's own counts. When it reports none, or a step fails or
  is stopped after sending, the reservation stays counted and the step's tokens
  are shown as not measured.
- One step of a session runs at a time.
- A step that was running when the gateway stopped is shown as possibly billed,
  and what was reserved for it stays counted.
- The 200 most recently used sessions are kept. An older one is forgotten with
  its steps, its budget and its kept privacy class (the gateway lock and a
  chat's class still apply); the spend ledger keeps the money.
- If TOOL cannot write how a step ended, the session says so and takes no step
  until TOOL is restarted.

## What comes back

A decision: `continue_local`, `compact_and_retry`, `escalate_frontier`
(suggestions), or one that stops the session: `halt_converged`,
`halt_budget_exceeded`, `halt_not_verified` (the code could not be run in a
sandbox), `halt_declined` (the provider declined). After a stop, use a new
`session_id` to start over.

A score is `null` when there is none: the step is running, failed, was
declined, gave an unreadable reply, or could not be checked.

## Past steps

`GET /api/router/strategist/ledger?session_id=…` lists steps, newest first,
with state, score, tokens and cost.
