# The strategist step

One question to a small model, checked, with a suggestion for what to do next.
TOOL takes one step when you ask for it, or repeats it in a run you start.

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

## Repeat until done

The "Repeat until done" card on the router page, or
`POST /api/router/strategist/run`, repeats the step on the gateway. It takes a
`goal` instead of a `prompt`, the step's other fields, and optionally
`stronger` (`provider`, `model_id`, `endpoint`) and `max_minutes` (default 60,
at most 240).

- One run goes at a time. A second start is told which one is going.
- A start may carry a `start_id` (8 to 64 letters, digits or dashes). Sent
  again, it gives back that run with `"repeated": true` and starts nothing, as
  long as the run is still kept (the last 200 are). The same id with another
  request is refused (409). `GET` takes `session_id` or `start_id`.
- At the time limit the run ends, and so does the step being asked.
- Going on in a session can only keep or lower its limits. Each time you go on,
  the new run gets its own run time.
- The run's result is the `answer` of the last answered step. A reply without
  one has no answer. With `test_code`, the answer is the reply that was tested.
  A score without tests is the model's own estimate.
- The result is the last answer, also when an earlier step of the run scored
  higher. Then `GET` adds `higher` to the run (`trial_id`, `score`,
  `last_score`, `measured`: both from tests, or both the model's own), and the
  cards say which step it was and can show its answer. Scores from tests are
  not compared with the model's own, and a missing score is compared with
  nothing. The answer is the one already kept with that step.
- Stop also ends a test run that is going on in the sandbox.

- It ends when the session stops (below), when a step is refused or its call
  fails (nothing is retried by itself), or when you press Stop.
- The next question holds the goal, the last answer cut short and what its check
  found, marked as material and not as instructions.
- The stronger model is asked once per session, when the score stops rising. A
  paid one needs `allow_paid` and the Settings switch.
- The run goes on when the page is closed. `GET /api/router/strategist/run`
  shows it; `POST /api/router/strategist/run/stop` with `session_id` stops it.
- A run that was going when the gateway stopped is shown as interrupted. Going
  on with it counts against the same session limits.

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

A step's `answer` is the answer its reply held, and `null` when it held none.
With `test_code` it is the reply that was tested.

## Past steps

`GET /api/router/strategist/ledger?session_id=…` lists steps, newest first,
with state, score, tokens and cost. `answer` is filled in when `session_id` is
given, and `null` without it.
