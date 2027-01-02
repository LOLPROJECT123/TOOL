# Eval arena

Measures one model on a built-in task set, twice (arm A and arm B), with
exactly one setting changed. Every number comes from a graded reply or from
what the provider reported or, where marked, an upper bound. There is no AI
judge and no built-in score.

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
  **not graded**: not passed, not failed, and counted separately. On Windows
  the three coding tasks may stay ungraded even with Python installed, as they
  do on our Windows CI.
- Expected answers are never sent to the model or logged, and are not returned
  by the API while a run is going. A run in progress returns progress only, no
  reply text.
- Every call carries the gateway's default system prompt (TOOL's own
  instructions), as well as the task, unless an arm switches it off.
  A skill is sent as its own system message, wrapped differently from chat.

## What can differ between A and B

One of: strategy, temperature, max output tokens (512 to 4096), one approved
skill, or one registered llama.cpp LoRA adapter (the model you pick must be
the adapter's base). Temperature cannot be compared for Claude or Gemini,
because this app does not send one to them.

Or TOOL's own instructions: choose **With and without TOOL's own
instructions** and A is sent without them, B with them, to the same model with
everything else the same. This measures TOOL's prompt on a model, not TOOL
against another program. A skill's text and the task are sent in both. Some
models' chat templates put in a default text of their own when no system
message is sent; arm A then carries that one, and TOOL cannot see it. Runs
from before this could be switched off sent the instructions in both arms.

- **Vote** takes three replies and compares the parsed answers.
- **Debate** is answer, critique, revise.
- **Cascade** asks again, once, only when the harness can see a fault without
  the expected answer (unreadable format, a quote that is not in the source).
  It is never told whether an answer was right: a test that leaks the key into
  the retry would report a score no real use could reach.

A and B trials alternate, and take turns going first.

## Claim check

On a finished run you can type a token saving that someone claims. It is
checked for arm B against arm A, the baseline. Nothing is filled in.

- A verdict needs two arms that differ only in TOOL's own instructions: A, the
  baseline, without them and B with them. Every other run reads **Can't
  compare**, with the settings in which A and B differ.
- A task with a trial that was not graded, ended in an error or is missing is
  left out of both arms, and the number left out is shown. With none left there
  is no verdict.
- When a call did not report its usage, the token counts are upper bounds:
  there is no verdict and no saving is worked out.
- A verdict needs at least 20 tasks. Local and LAN models show "$0 API cost".

## Stored runs side by side

A table over the newest 50 runs that are no longer going, one line for each
arm: model, the setting the run changed and what this arm had, solved /
graded, cost per solved task and median time per trial. It says when there are
more runs than it shows.

- Runs are grouped by task set (name, version and hash) and grader version,
  because only runs of one group can be compared. A run that does not record
  these stands alone.
- No winner is named across runs, and no interval is computed between them.
- A stopped, cancelled, failed or interrupted run is marked **Partial
  results**. Costs read as in a run's own table: "None solved", "$0 API cost"
  for local and LAN models, and upper bounds marked as such.
- Runs saved by the old benchmark were not measured and are left out.
- Reading it starts nothing and sends nothing to a model.
- It is part of the computer's Eval arena screen. The phone layout has no Eval
  arena yet.

## Runs shown under a skill version

In Skills, an opened version lists the benchmark runs that sent exactly its
text: the same skill, version and content hash, newest first, at most 50.

- A finished run shows its model, cases, solved / graded for each arm, and the
  same comparison sentence as this page. A stopped, failed or interrupted run
  is named as such and shows no result.
- It is a record, not a verdict. The version still says "not evaluated", and
  nothing is approved, chosen or switched on because of a run.
- Only the computer's browser shows the list. The phone layout does not yet.
- Reading it starts nothing and sends nothing over the network.

## When a run stops early

If 5 trials in a row fail in one arm (the provider answers with an error, or
the call cannot be sent, for example because the key was removed), the run
stops and shows the last reason. A failed call that was sent to a paid provider
keeps its reserved amount in that provider's spending limit.

## Numbers

- **Solved / graded**: trials that passed out of those judged. Errors and
  not-graded trials are shown separately.
- **Median time per trial** includes errored trials and code grading.
- **Cost per solved task** (each trial of a task counts once) includes what
  failed and errored trials cost.
  "None solved" when nothing passed. Local and LAN models show "$0 API cost".
- **Upper bounds**: when a call was sent and the provider did not report its
  usage (including a call that failed, or a token count no call could have),
  the most it could have used is counted. Total tokens and tokens per task are
  then marked as upper bounds, and so are total cost and cost per solved task
  for a paid provider. A difference between A and B in them may come only from
  those bounds.
- **A versus B**: the difference in pass rate per task, with a 95% paired
  bootstrap interval over tasks (fixed seed). At least 10 tasks must be graded
  in both arms; with fewer there is no interval and no winner. A side is named
  only when the interval excludes 0 and a two-sided exact sign test over tasks
  (ties left out) is below 0.05; otherwise the result is "No clear difference".
  A run that did not finish gets no verdict.
- **Errors and not graded** are shown per arm beside the comparison. If the two
  arms differ in them and counting errors as failures would change the result,
  it is "No clear difference".
- **Stored runs**: the table is built from the stored trials; a task's text is
  shown only if it has not changed. The grader version of the run is shown. If
  a stored trial cannot be read, the count is shown and no side is named.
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

## What limits the money of a whole run

A run that calls a paid model needs a **budget in US dollars for the whole
run**, given when you start it: more than 0, at most $100. No amount is filled
in. A run on a local model, or on your own server, needs none.

Free or paid goes by the address. A server on this computer or your network
that passes requests on to a paid service counts as free: TOOL can't see that,
so no budget or spending limit covers it.

- Before each paid call, what the run has spent or holds reserved, plus the
  highest estimate of this call, must fit in the budget. Otherwise the call is
  not sent and the run ends as **Stopped: the budget of $X was reached**.
- A call that was sent and failed, was cancelled or reported no usage keeps
  its whole reservation. A run interrupted by a restart still shows what it
  had spent or reserved.
- The check uses the highest estimate. What the provider then reports or bills
  is recorded as it is, also if it is more than was reserved.
- The other limits still apply and the lowest wins: the provider's spend cap
  ($5 by default), the run cap for one trial ($0.50 by default, not for the
  whole run), the calls of one trial and the token limit.
- Without a price on file for the model, a paid call cannot be checked and is
  not sent.
- A run that stopped early has **partial results**: its numbers cover only
  what ran, and no winner is named.

## Outside claims, not reproduced yet

- A 57% figure for MiniMax: **Not reproduced yet.**
- An 87% figure for HarnessMM: **Not reproduced yet.**

Vendor claims are not repeated here as facts.
