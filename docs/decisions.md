# Decisions

The decision helper is a small local model that answers one narrow question
about a text: which of your labels fits, or the values of a few typed fields.
Pick its model as **Decision helper** under the utility models. It must run on
this computer; there is no fallback to another model, local or paid. Pull
request feedback uses it to sort review comments, and **Try a decision** asks
it one question.

It may answer "no decision": when it says none of the choices fits, when it is
not sure enough, or when its reply cannot be used.

A decision is the answer of a model that can be wrong. Never let it be the only
check before something destructive or hard to undo.

## How sure it is

The model states how sure it is. That is its own claim, not a measurement. To
see how far to trust it, mark answers **Right** or **Wrong**.

Beside a new answer, TOOL says what your marks of the same model (same provider
and model name) say about answers about as sure: "right about 70% of the time
(from 12)". It needs 30 marked answers from that model, and 5 in the same
tenth of sureness; below that it says how many there are and how many it needs.
The figure is smoothed, so a few marks never read as certain. The table under
the card counts the marked answers of all models together.

The record is only shown. It changes neither what the model answers nor when
there is no decision.

## Many at once

`POST /api/decide/batch` takes up to 25 items, for the owner only. The answer
counts `completed` (a reply came, "no decision" among them), `failed` (asked,
no usable reply) and `not_run` (never asked, because the batch stopped early).
The three add up to `total`.

## What is kept

The input text is not stored, only a fingerprint of it. Choice answers are
kept; the values of typed fields are not.
