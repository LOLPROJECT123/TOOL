# Failure types and regression cases

The gateway sorts what it has already recorded into a small fixed list of
failure types, and lets the owner keep a finding as a regression case.

- Rules use recorded status and structure only. No model judges anything, and
  the wording of an error is never read to guess a cause. The one text matched
  is the whole fixed message of the gateway's own model location check.
- Anything unclear is **Unknown**, and Unknown is counted.
- A gate that refused on purpose is listed apart. It is not a failure.
- Where one recorded word covers a refusal and other ways of not finishing, it
  is listed as **Refused or not completed** and counted as neither.
- Owner only. Agents, helpers and phones get 403.

It is on the Eval Arena screen.

## What is read

| Source | Rows read |
| --- | --- |
| Eval runs | newest 200 |
| Eval trials | newest 5000 |
| Tool audit log | newest 5000 |
| Saved assistant chat messages | the newest 10000 event rows are searched |

The scan only reads. Each finding names its table, row id, time and, for eval
runs and trials, the app version. A trial has no time of its own, so it shows
when its run started. Audit and chat rows do not record a version. A finding
from the audit log or a saved message names its chat when the row belongs to
one. Each type lists at most its newest 200 rows, and the
counts cover every row read.

## Failure types

| Type | Exact rule |
| --- | --- |
| Malformed tool call | trial failed, category `tool_call`, marked malformed |
| Wrong tool or arguments | trial failed, category `tool_call`, not marked malformed, reply stored whole and not blank |
| Wrong format | trial failed, reply stored whole, not the asked-for shape (or category `format`) |
| Unsupported quote | evidence trial failed, right shape, and the quote is not in the source or the answer is right |
| Wrong answer | trial failed, reply stored whole, right shape, nothing above matched |
| Sandbox error | trial `not_graded`; audit `error`/`failed` for `shell_exec`, `network_fetch`, `shell_bg`; a probe `not_started` |
| Local engine failed | audit `failed` from the engine host: not ready, ended on its own or would not stop |
| Tool error | audit `error` for `file_read`, `file_write`, `file_edit`, `file_search` |
| Timed out | audit `timed_out` |
| Provider error | trial `error` with at least one call sent |
| Stopped at a limit | run `stopped_token_limit` |
| Result changed between trials | one run, arm and task has a passed and a failed trial |
| Empty reply | saved assistant message with blank text, or a failed trial's reply stored whole and blank |
| Unknown | recorded as not successful, or unreadable, and no rule fits |

Apart from the malformed mark, a failed trial is sorted only when the stored
text hashes to the reply's hash (so it was not cut or redacted); otherwise it
is Unknown. Rules about the shape of a reply also need the task to read the
same as when it was asked.

## Refusals (not failures)

Untrusted-text command, secret trap, read-only or approval-limit policy,
workspace boundary, approval or step check (unusable, locked out, wrong or
mismatched approval), workspace state check, model integrity, adapter check,
spec change check, agent access ended (audit outcomes), and spend limit, Local
Only and pinned setting changed (eval run status). Also a model that runs on
another computer, or whose location could not be checked (eval trials).

## Refused or not completed

The record uses one word for both, so it cannot say which:

- outgoing request `denied`: a refusal, a failed connection or a missing key
- skill or adapter action `refused`: a refusal, an internal error or a name
  that was not found
- engine host start `refused`: a check refused it, or the program could not be
  started
- pull request feedback `denied`: Local Only, or the pull request changed
  after approval

## Incomplete

The report says **incomplete**, with the reason, when: an eval run lacks some
of its trials, a stored trial cannot be read, older rows were past a limit, a
long chat reply was skipped, or GateLog could not record an outcome.

## What the counts miss

No failure listed does not mean nothing failed:

- Chat replies and side questions that fail, and tool calls refused for bad arguments, are never
  kept as rows.
- A command that ends with an error code is stored as `executed`, so it is not
  counted.
- A command stopped at its time limit can be stored as a sandbox error rather
  than a timeout.
- A model refused because it runs elsewhere leaves a record only for eval
  trials, not for chats or other calls.

## Regression cases

1. Press **Review** on a finding. The gateway builds the case from the source
   row: type, input, expected outcome and origin.
2. Recognized secrets are removed first and each text field is then cut to
   1024 bytes. Recognition is by known shapes and values, so read the text.
3. Press **Save**. The gateway saves only if the text is still the one shown.

Up to 200 cases are kept. At the limit, saving stops and says so. Nothing is
removed, nothing is saved automatically, and nothing is sent anywhere. A saved
case is a record; it does not run by itself.

## API

`GET /api/failures`, `GET /api/failures/draft?table&row_id&type_id`,
`GET /api/failures/cases`, `POST /api/failures/cases`
(`{table, row_id, type_id, digest}`).
