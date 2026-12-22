# Context tab

For the open chat, the Context tab shows what each request to the model was made of, what changed, what was tucked away, and what TOOL recorded. Only the owner can open it. Nothing is sent anywhere.

## What the numbers mean

- **Bytes** are measured on the message list that is sent, after truncation and secret redaction. They count message text, not the surrounding JSON.
- **Tokens per part** are an estimate from the byte count.
- **Input, cache read and cache write tokens** are the provider's figures, or "not reported".
- **Does not add up** means the parts and the separately measured total differ. Nothing is adjusted.
- **Model named in the reply** is shown only when it differs from the model you asked for.

## Said versus recorded

For each of your messages, TOOL lists the tool runs, approvals, refusals and tool results it wrote down before your next message. It does not read the reply to guess what it claims, and no model judges it. So it cannot tell you that a sentence in a reply is false, only what is on record.

- "Done" means TOOL recorded that the action ran. The audit log does not hold exit codes, so it does not mean the action worked.
- A denied approval is not written to the audit log. An unanswered request shows "Waiting" for 15 minutes, then "Unknown".
- Records that cannot be tied to one chat and message are listed as "not linked".

## What is stored

One row per request: sizes, counts, part labels, provider and model names, and reported usage. No prompt, reply, note, skill or file text.

## Limits

- Recording stops at 2,000 requests per chat, and the tab says so.
- TOOL has no way to delete a chat yet. When one is added, it must also remove these records.
- A request that was blocked before sending, or stopped with the Stop button, shows "not recorded". So do messages from before this feature.
- Requests from outside the chat screen (`/v1`, bots, teams) are not covered.
- If Claude rejects replayed reasoning and the request is sent again without it, the row shows the first attempt.
