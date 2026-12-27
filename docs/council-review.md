# Council review

Three reviewers (security, architecture, verification) read a text and each gives a
score and any blockers. You choose the three models. **The result is advice.** If the
review of an OpenSpec change does not approve, you can still apply the change yourself in
a separate step (see "Applying a change").

All routes are owner only, under `/api`.

## Ask for a review

`POST /council/sessions`

```json
{
  "openspec_change_id": "rate-limit",
  "reviewers": [
    { "provider": "ollama", "model_id": "qwen3:8b" },
    { "provider": "llamacpp", "model_id": "llama", "endpoint": "http://127.0.0.1:8080/v1" },
    { "provider": "lmstudio", "model_id": "gemma" }
  ]
}
```

Send either `openspec_change_id` or `submission` (your own text, up to 64,000
characters). Other fields are optional:

| field | meaning | default |
|---|---|---|
| `privacy_class` | `local_only`, `fleet`, `self_hosted` or `api_ok` | the chat's class for a change, `local_only` for your own text |
| `allow_paid` | needed for a paid or third-party reviewer | `false` |
| `budget.max_input_tokens_per_reviewer` | 512 to 64000 | 16000 |
| `budget.max_tokens_per_reviewer` | output, 512 to 4000 | 1024 |
| `budget.max_total_cost_usd` | up to 0.50 | 0.50 |
| `budget.ttl_secs` | how long the result can be used, 60 to 3600 | 900 |

## What is sent, and to whom

- Each reviewer gets its rubric, the gateway's general first line, and your text quoted
  between two marker lines. What looks like a secret is hidden before it is sent, as for
  every model call, and the result then says so. The hash is of the text as written.
- Reviews are blind. A text with an `author:`, `signed-off-by:`, `co-authored-by:`,
  `reviewed-by:`, `generated-by:` or `generated-with:` line is refused, and so is one
  that is not UTF-8 or has hidden or direction-changing characters. Emoji are fine,
  with their usual selector or joiner. The message names the character and the line.
  Text in scripts that need a joiner or non-joiner character (for example Persian or
  some Indic writing) is refused too.
- The privacy level is the stricter of the chat's and the request's, and Local Only
  while the lock is on. It is checked again before every reviewer. If it changes during
  a review, nothing more is sent and the result says `stopped`.
- A paid reviewer needs `allow_paid` and paid models allowed in the model settings.
- A text that does not fit is refused before anything is sent. A local engine's context
  is taken into account only where the engine reports it (llama.cpp style `/props` on
  this computer). Other engines are not asked, and may cut a long text themselves. When
  the text and the reply could be more than 4,096 tokens there, the result says so.
- A review is not approved when an engine counts fewer input tokens than one per 8
  characters of the text (a long run of one character counted as four), since it cannot
  have read all of it. An engine that reports no count, or 0, cannot be checked this way;
  with 0 the result says so.

## Reading the result

- `approved`: all three answered, each score is at least 80, and there are no blockers.
- `independence`, as the engines reported it (the gateway cannot check which model ran):
  - `shown`: three different model names, each reviewer on its own server (host and
    port; all names of this computer are one host).
  - `different_models_same_server`: three different names, with Ollama reviewers sharing
    a server. Ollama answers with the model asked for.
  - `not_shown`: a model name repeats, or reviewers share a server through an engine that
    may ignore the name (llama.cpp, Basalt, Magnitude, vLLM, LM Studio, OpenAI
    compatible).
  - `unknown`: an engine did not say which model answered.
- A token count that is not known is `null`. A cost marked `reserved, not confirmed` is
  money held for a call whose real cost is not known.
- A review belongs to the change it was made for and to that exact text.

## A review runs on its own

A review is saved as `running` before the first reviewer is asked, and goes on if the
connection closes. Each has a `status`: `running`, `approved`, `not_approved`, `stopped`
or `interrupted` (the gateway ended first, so the result is unknown; marked at the next
start). A second gateway started on the same data folder and another port also marks the
first one's running reviews; each shows its real result when it ends. Asked to stop one
it marked, the second gateway answers `finished`.

- `GET /council/sessions?openspec_change_id=<id>`: the newest 20 reviews of a change.
- `POST /council/sessions/{id}/stop`: nothing more is sent. The call in progress is
  dropped; money reserved for it stays held. The answer is `stopped`, `stopping`,
  `finished`, or `not_here` (the review runs in another gateway, which was not told).

## Applying a change

The apply route takes no body, or a JSON object sent with `Content-Type: application/json`.
Any other body is refused.

A change needs no review. Once one was asked for, the newest review of the current text
counts: unless it approved, applying is refused. You can apply anyway by sending
`apply_despite_review` with that review's id to the apply route. Only the owner can, and
the audit log records it.

An approval after a review of the same text that did not approve counts as the newest one;
the change screen and the apply audit row say that there was an earlier "no".

An approving review that has expired or been used does not block applying the identical
text: `ttl_secs` only limits naming it as the result to use (`council_review_id`).

The change screen shows the newest review, with Stop while it runs, offers
"Apply anyway" when it did not approve, and provides a collapsible
"Start council review" form for proposed changes. The form defaults to
`local_only` with `allow_paid` off and lets you pick the three reviewers
(and optional budget limits) before sending `POST /council/sessions`.

The newest 200 reviews are kept, and also every running one and, for each change still
open, the newest review of each of its texts.

## Limits

- The privacy level is read before each reviewer. A change made while that reviewer's
  call is being set up counts from the next one.
