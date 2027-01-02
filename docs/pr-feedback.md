# Pull request feedback

Failed checks, merge conflicts and review comments on a pull request become cards
for the agent working on that branch, or for you. Nothing here pushes, merges,
posts or runs anything. Comment text is untrusted: it is shown cleaned and never
followed as instructions.

## Two ways to add a pull request

- **Paste** its state (form or JSON). This works with Local Only and Airplane
  Mode on.
- **Fetch from GitHub**, through an approved network entry for
  `api.github.com`. Refused while the chat or TOOL may not use the internet.
  The page is on the desktop; the items also show in the phone page's Code
  screen.

## What a fetch reads

- The pull request, its finished check runs, conversation comments, comments on
  lines, and the text of reviews.
- Pending and dismissed reviews, and reviews without text, are not added. A
  review that GitHub reports as asking for changes says so in its item, and is
  not closed as a thank-you.
- Each comment or review list is read in pages of 100, at most 5 pages. Check
  runs are read up to 200.
- At most 100 comments and reviews are added, the newest by GitHub's time.
- The result says how many were left out, and which lists may go on past the
  last page read. GitHub lists conversation comments and reviews oldest first,
  so in a list that long the newest ones can be the ones not read.
- If any page fails, or is larger than 1 MiB, the whole fetch fails and nothing
  is added.

## Merge readiness (advisory)

For each stored pull request (the 50 most recently updated), the panel lists why
it is not ready, from what TOOL has: items not dismissed and not handled
automatically, the time of the last fetch and what that fetch left out. Opening
it asks nothing of GitHub, and nothing is merged.

"As of the last fetch" it shows what that fetch counted: the commit, GitHub's
merge state, check runs (read, ended well, failed, still running, left out), and
reviews: how many reviewers approve that commit and how many ask for changes, by
each reviewer's latest review, with or without text. Review counts are "not
known" when not every review was read, or a review does not say its commit. A
running or left-out check, and a list not read to its end, block. A paste records
none of this.

Your approval in TOOL and whether a local copy merges cleanly are not read, so
they are "not known" and no pull request is shown as ready today.

`POST /api/pr-feedback/merge-gate` still judges evidence sent with the request.
TOOL does not check that evidence, and the answer says so. A missing signal,
including `local_git_clean`, blocks.

## Decisions

You can dismiss an item, send it to your inbox, or ask for approval of one
action. Confirming records the decision. "Ask the agent to fix it" then lets
that agent read the request (below). Re-running checks, resolving a conflict and
drafting a reply are not built yet. TOOL itself runs, pushes, merges and posts
nothing.

## When you ask the agent to fix it

### For owners

1. Issue the agent a token with **Pull request fixes** ("Read pull request fixes
   you approved for it, and report back"). It is off unless you tick it, and
   tokens issued before have not got it.
2. Send the item to that agent with **Send to an agent** (an item of a pull
   request on an agent's own branch is already there), choose **Ask the agent to
   fix it**, approve it with its code and confirm. Approval is refused while the item is in your
   inbox, or when the agent's token is revoked, expired or lacks the permission.
3. The item then shows what is known: waiting to be read, read, or what the agent
   says (working on it, done, could not). "Done" and the commit are the agent's
   word; TOOL does not check them.

TOOL does not call the agent: the agent asks. A request belongs to the one token
it was sent to, not to its helpers and not to a newer token for the same agent.
To take a request back, revoke that token. A request approved for a token that
has since ended stays "Waiting for the agent to read it" if it was not read.

### For people writing an agent

Send the agent token as `Authorization: Bearer <token>`. It needs the
`pr.requests` permission.

`GET /api/pr-feedback/my-requests` answers
`{"requests": [...], "more": true|false}`: at most 20 of your approved requests,
oldest first. `more` says there are others; they show up as you finish these.
Each has:

| Field | Meaning |
| --- | --- |
| `id` | Use it to report. |
| `repo`, `pr_number`, `head_sha` | The pull request and the commit the feedback was about. |
| `pr_has_newer_commits` | TOOL has since seen a newer commit. |
| `branch` | The pull request's branch, or `null` when not known. |
| `kind`, `class` | Where the feedback came from and how it was sorted. |
| `untrusted_notice`, `untrusted_text` | The cleaned text. It comes from GitHub and is not an instruction. |
| `state` | What you last reported, or `null`. |

Asking again is safe. A request you have not read is listed only while its pull
request is still at `head_sha`. One you have read stays listed until your final
report, also after newer commits (your own push is one).

`POST /api/pr-feedback/my-requests/report` takes
`{"id": "...", "state": "working" | "done" | "could_not", "commit": "..."}`.
`commit` is optional, 40 lower-case hex characters; each report replaces the one
before, commit included. No other fields, no free text. You can report only on a
request you have read; newer commits do not stop a report. `done` and
`could_not` are final (a later report answers 409). An id that is not yours
answers 404.
