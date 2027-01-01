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

## Decisions

You can dismiss an item, send it to your inbox, or ask for approval of one
action. Confirming records the decision; carrying actions out is not built yet.
