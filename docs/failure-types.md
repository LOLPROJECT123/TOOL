# Failure types and regression cases

The gateway sorts what it has already recorded into a small fixed list of
failure types, and lets the owner keep a finding as a regression case.

- Rules use recorded status and structure only. No model judges anything, and
  the wording of an error is never read to guess a cause. The one text matched
  is the whole fixed message of the gateway's own model location check.
- Anything unclear is **Unknown**, and Unknown is counted (except chat turns,
  see [Chat turns](#chat-turns) below).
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
| Timing records of chat turns (`trace_spans`, see [trace-log.md](trace-log.md)) | newest 5000 chat turns that did not end with a reply |

The scan only reads. Each finding names its table, row id, time and, for eval
runs and trials, the app version. A trial has no time of its own, so it shows
when its run started. Audit, chat and timing entries show no version. A finding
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
| Stopped at a limit | run `stopped_token_limit` or `stopped_budget` |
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
mismatched approval), file changed or not read
([agent-files.md](agent-files.md)), workspace state check, model integrity,
adapter check, spec change check, agent access ended (audit outcomes), and spend
limit, Local Only and pinned setting changed (eval run status). Also a model
that runs on another computer, or whose location could not be checked (eval
trials).

## Refused or not completed

The record uses one word for both, so it cannot say which:

- outgoing request `denied`: a refusal, a failed connection or a missing key
- skill or adapter action `refused`: a refusal, an internal error or a name
  that was not found
- engine host start `refused`: a check refused it, or the program could not be
  started
- pull request feedback `denied`: Local Only or the privacy level, or the pull request changed
  after approval

## Chat turns

Failed chat replies come from the timing records, one record for each turn.

| Status of the turn | Listed as |
| --- | --- |
| `failed` (also an engine that did not answer) | **Chat reply failed** (a failure) |
| `declined` | **Provider declined a chat reply** (a refusal) |
| `refused`, reason `spend_refused` | **Spend limit stopped a chat reply** (a refusal) |
| `refused`, any other reason | **Chat request not sent** (refused or not completed) |
| `cancelled`, `interrupted` | not listed |
| `ok`, `running` | not listed |
| any other | **Chat turn not classified** (in neither count) |

An entry shows only the fixed reason word, the model that was asked for and the
time the turn started. No error text, prompt, reply or chat title is read into
it. Only a turn that ended `ok` saves a blank reply, except when the database
fails partway through saving it. So a blank reply is listed once, as an empty
reply. A request turned down before your message was stored has no timing
record. A turn cut off by a restart shows as having no recorded end until the
timing page is opened.

## Incomplete

The report says **incomplete**, with the reason, when: an eval run lacks some
of its trials, a stored trial cannot be read, older rows were past a limit, a
long chat reply was skipped, or GateLog could not record an outcome.

For chat turns it also says so when:

- recording of timing records is off now, or was switched off at some time
- the table is full (it holds at most 20,000 records), so older ones may be gone
- records could not be saved since the gateway started
- a turn still `running` after 15 minutes has no recorded end
- the table is missing or cannot be read; the rest of the report still works

## What the counts miss

No failure listed does not mean nothing failed:

- Side questions that fail are not counted. The timing records keep a turn for
  them, but the list reads only those of chat replies; the same goes for bots,
  teams and the other kinds in [trace-log.md](trace-log.md). Council checks, the
  strategist step and its runs, voice, downloads and engine checks have no
  timing record, and temporary chats never do, by design.
- Tool calls refused for bad arguments are never kept as rows.
- Failed chat replies are known only from timing records.
- A command that ends with an error code is stored as `executed`, so it is not
  counted.
- A command stopped at its time limit can be stored as a sandbox error rather
  than a timeout.
- A model refused because it runs elsewhere is named as that only for eval
  trials. In a chat it is listed as a request that was not sent; other calls are
  not listed.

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
