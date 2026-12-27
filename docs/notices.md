# Notices in "Needs you"

"Needs you" (in the Terminal tab) shows four kinds of notice. A notice only
tells you something: it cannot be answered or approved, and it changes nothing
else. Only the owner sees them. Agents and phones are refused.

Notices are read or worked out when you open the page, when you press "Check again" and
after you change something there. Nothing runs in the background, and no request
goes to any provider.

## Reminders

"Reminder: “Water the plants” was due Dec 20, 2026, 9:00 AM and is shown late. 2
earlier reminders of it came before."

For a scheduled task that was due. There is one notice for each task, for the
newest time, with the number of earlier ones you have not put away. The time is
shown in the time zone of the device you look at. "Late" means TOOL wrote the
reminder some time after it was due, for example because it was not running.
A reminder only reminds: nothing is run or sent. Deleting the task removes its
notice. TOOL keeps the last 200 reminders of a task; at that point the page says
"at least" for the earlier ones. If the reminders cannot be read, the page says so.

A task can wait for an event instead of a time:

"Reminder: “Water the plants”: an approval was decided, 3 times since Dec 20,
2026, 2:05 PM."

Events that follow each other are counted in one reminder until you put it away.
Two events remind:

- A chat reply finished: a reply saved in one of your chats, also one that ended
  at its length limit. Stopped and failed replies do not count, nor do replies to
  bots, delegated work and channels, or temporary chats.
- An approval was decided: approved or denied. An expired one does not count.

A task waiting for "the workspace changed" does not remind. A task made, changed
or resumed after an event is not reminded of it. An event is written just after
it happens: one not yet written when TOOL ends is lost, and what happened while
TOOL was off is not made up afterwards.

## Failed chat replies

"4 chat replies failed since yesterday."

Counts the chat turns of the last 24 hours whose timing record says they failed
or the local engine did not answer: the same turns the
[failure list](failure-types.md) counts as "Chat reply failed". Bot replies,
side questions and other requests are not counted. Replies a
provider declined, replies a spend limit stopped and replies you stopped are not
counted.

The count comes from [timing records](trace-log.md). If they were off at any time
in those 24 hours, or records could not be saved or are no longer kept, the page
says that failures may be missing. It does not show 0.

## Low balance

"DeepSeek balance is low: 1.80 USD, your limit is 5.00. Checked 2 hours ago."

You get this only after you set a limit for a provider and a currency, under
"Low balance limits". It uses the last [balance](provider-balances.md) TOOL got,
and only while the balance check for that provider is on. The notice says how old
that answer is.

- The amount has to be exact and in the currency of your limit. TOOL does not
  convert currencies.
- An unknown or missing amount is not low.
- Amounts that can stand in for each other (account and granted credits, included
  and purchased credits) are low only when every one of them is exact and below
  your limit. One notice names each of them. They are never added up.
- What is left on one key's own limit is checked on its own.
- Percent figures are not compared with a limit.

A limit that cannot give a notice says why: "Balance checks are off", "No
balance yet", "No exact USD amount in the last answer" (with your currency,
also when only some of the amounts are exact) or "The stored balance could not
be read". After a provider refused your key it says "TOOL has stopped asking for
this balance"; the last amount can still give a notice.

## Spending cap

"DeepSeek spending cap is reached: 5.00 of 5.00 USD used or held."

"DeepSeek: 0.05 of 5.00 USD is left; the last call was held at 0.12, so the next
one may be refused."

- A provider's cap: shown when the budgets page shows it as reached, or when less
  is left than the last paid call to it was held at.
- A bot's monthly limit: shown when what the bot used this month (UTC), held
  money included, is at the limit or past it, or when less is left than its last
  paid call was held at. A limit of 0 means the bot makes no paid calls, so it is
  not shown.

What the next call will be held at is not known before it is made: it can be
refused without a notice, and a smaller one can still pass after one. The cap of
one run and its step limit end with the run and have no notice.

## Show and Put away

"Show" adds details on the page. "Put away" hides the notice until there is
something new:

| Notice | Comes back when |
| --- | --- |
| Reminder | the task is due again, or the event happens again |
| Failed replies | a later reply fails |
| Low balance | an amount above 0 has fallen to half of what you put away or less, or to 0 or below; you saved or removed the limit; it went back up to the limit and fell again; or the provider's key changed |
| Provider cap | what is left has fallen to half or less, or to nothing; or the cap is different |
| Bot limit | what is left has fallen to half or less, or to nothing; a new month starts; or the limit is different |

That a balance went back up is only noticed when a balance was asked for in
between.

## What is stored

Two tables in the gateway's database: your low-balance limits, and for each
notice you put away its id and what it stated (a time; a cap with what was left
of it; your limit with each amount and its fixed label; or which reminder it was). No message, error, provider text, model name or
chat title is stored. The task's title is read when the page asks and is not
stored again here. The history entry of an event reminder names the task.

## Routes

| Route | What it does |
| --- | --- |
| `GET /api/notices` | The notices, what could not be read, and your limits |
| `POST /api/notices/{key}/put-away` `{"event": "…"}` | Puts away the notice you saw; refused if it has changed |
| `PUT /api/notices/low-balance/{provider}` `{"currency": "USD", "limit": "5.00"}` | Sets a limit; an empty `limit` removes it |
