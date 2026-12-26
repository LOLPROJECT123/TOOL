# Usage report

The Metrics & Usage page has a card with two lists for the last 7, 30 or 90 days:

- **Who used paid models**: calls, settled cost and calls that are not confirmed, per owner, bot, agent or phone. All of the owner's own sign-ins are "You".
- **How much was reused from the provider's cache**: per chat, the input tokens and how many of them the provider read from its cache.

## Where the figures come from

`GET /api/usage-report?days=1..90` (default 30), for the owner only. It reads the spending ledger and the usage records on a connection of its own that cannot write. It adds no table and sends nothing.

- A period is the last N times 24 hours. A bot's monthly limit counts the calendar month instead, so the two figures can differ.
- **Settled** is the cost recorded for a finished call. Some of these are estimates. Where no cost was stored, the amount held for the call counts, as it does for the limits.
- **Not confirmed** is every other paid call, including one still running. Its amount is an upper bound and is never part of the settled sum. If one of the prices is not known, no bound is given.
- Local calls, calls refused before they were sent and spend carried over from before the ledger are left out of the first list.
- Token figures count only the calls that reported cache use. The number of calls that did not is shown next to them. If none did, the figures are "not known".
- A stored amount or token count that cannot be read is counted as "not readable", not as 0.
- All temporary chats are one line. Calls that belong to no saved chat (bots, the `/v1` interface) are "Other calls".

## Limits

- Only the newest 20,000 records of each kind are read. The card says when calls of the period may be older than those.
- Each list shows at most 100 lines and says how many are not shown.
- Chat titles are shown on this page only.
