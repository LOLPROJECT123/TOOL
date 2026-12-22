# Eval arena

Measures one model on a built-in task set, twice (arm A and arm B), with
exactly one setting changed. Every number comes from a graded reply or from
what the provider reported. There is no AI judge and no built-in score.

## Tasks

25 short tasks written for this project: extraction to JSON, arithmetic and
reasoning, instruction format, evidence questions (answer plus a real quote),
tool-call choice and three Python coding tasks. The set, its expected answers
and graders are locked by a SHA-256 stored with each run; changing one needs a
new suite or grader version.

- Graders compare the whole reply: parsed JSON with types, the one `FINAL:`
  line, or exact text. A quote must be an exact span of the source, at least
  three words, not text copied from the question, and it must contain the words
  that show the answer.
- Tool calls are checked with the gateway's tool validation. Nothing is run.
- Code runs only in the OS sandbox. Without a sandbox or Python it is
  **not graded**: not passed, not failed, and counted separately.
- Expected answers are never sent to the model, logged or returned by the API.
  While a run is going the API returns progress only, no reply text.

## What can differ between A and B

One of: strategy, temperature, max output tokens (512 to 4096), one approved
skill, or one registered llama.cpp LoRA adapter (the model you pick must be
the adapter's base). Temperature cannot be compared for Claude or Gemini,
because this app does not send one to them.

- **Vote** takes three replies and compares the parsed answers.
- **Debate** is answer, critique, revise.
- **Cascade** asks again, once, only when the harness can see a fault without
  the expected answer (unreadable format, a quote that is not in the source).
  It is never told whether an answer was right: a test that leaks the key into
  the retry would report a score no real use could reach.

A and B trials alternate, and take turns going first.

## Numbers

- **Solved / graded**: trials that passed out of those judged. Errors and
  not-graded trials are shown separately.
- **Median time per trial** includes errored trials and code grading.
- **Cost per solved task** (each trial of a task counts once) includes what
  failed and errored trials cost.
  "None solved" when nothing passed. Local and LAN models show "$0 API cost".
- **Upper bounds**: when a call was sent and the provider did not report its
  usage (including a call that failed), its full reservation is counted. Total
  tokens, tokens per task, total cost and cost per solved task are then marked
  as upper bounds, and a tokens or cost difference between A and B may come
  only from those reservations.
- **A versus B**: the difference in pass rate per task, with a 95% paired
  bootstrap interval over tasks (fixed seed). At least 10 tasks must be graded
  in both arms; with fewer there is no interval and no winner. If the interval
  includes 0 the result is "No clear difference". A run that did not finish
  gets no verdict.
- **Replies** are stored as a hash and a redacted excerpt. The owner can see the
  excerpts after a run ends. An error reason may name a local host and port.

## Limits

- 25 short tasks are useful for spotting big changes, not for ranking models.
  The interval covers which tasks were drawn, not every source of variation.
- The provider's server is trusted for token counts and the served model id.
  Local engines do not report a served model id here, and the gateway cannot
  check that a server really has the adapter loaded.
- A coding reply is a test of honest mistakes, not of a model that tries to
  fool the verifier.
- One run at a time, at most 250,000 tokens (you can lower it). The usual
  spend limits, Local Only and model file checks apply before every call.
- The $0.50 run cap applies to each trial, not to a whole run. What limits a
  whole run is the provider's spend cap ($5 by default) and the token limit.

## Outside claims, not reproduced yet

- A 57% figure for MiniMax: **Not reproduced yet.**
- An 87% figure for HarnessMM: **Not reproduced yet.**

Vendor claims are not repeated here as facts.
