# Context tab

For the open chat, the Context tab shows what each request to the model was made of, what changed, what was tucked away, and what TOOL recorded. Only the owner can open it. Nothing is sent anywhere.

## What the numbers mean

- **Bytes** are measured on the message list that is sent, after truncation and secret redaction. They count message text, not the surrounding JSON.
- **Tokens per part** are an estimate from the byte count.
- **Input, cache read and cache write tokens** are the provider's figures, or "not reported".
- **Cache hit ratio** (`cache_hit_ratio`) is `cached_tokens / input_tokens`, clamped to `0.0..=1.0` and rounded to 4 decimal places. It is `null` whenever the provider omitted cache read tokens, omitted input tokens, or reported `0` input tokens. Nothing is guessed or filled in as `0.0`.
- **Prefix changed** (`prefix_changed`) compares the SHA-256 digest of a turn's leading static parts (base instructions, preamble, skills, and notes) against the immediately preceding recorded turn in the same chat, including across page boundaries. It is `null` for the first turn or when either turn is an older row without a digest, `false` when the digests match, and `true` when they differ. Only the opaque 64-character hex digest is stored; none of the prompt, instruction, preamble, skill, or note text is saved.
- **Does not add up** means the parts and the separately measured total differ. Nothing is adjusted.
- **Model named in the reply** is the name the provider sent back, shown beside the model you asked for. If the provider sent none, the tab says "answering model not reported". A longer dated name is shown as sent; TOOL does not call it a different model. Rows from earlier versions kept the name only when it differed.
- **Declined** means the provider refused the request. No reply was kept, nothing was sent to another model, and only the provider's category is recorded.
- **Cut off** means the provider said the reply reached the length limit.

## Said versus recorded

For each of your messages, TOOL lists the tool runs, approvals, refusals and tool results it wrote down in this chat before your next message, grouped by who did them: the assistant or its agents, you, TOOL itself, or "the record does not say". Your own actions are never counted as the reply's. It does not read the reply to guess what it claims, and no model judges it. So it cannot tell you that a sentence in a reply is false, only what is on record.

- "Done" means TOOL recorded that the action ran. The audit log does not hold exit codes, so it does not mean the action worked.
- A request for approval shows what really answered it. A code for a different request does not answer it.
- At most 200 actions per message and 50 unlinked ones are shown; the tab says when there are more.
- In a branched chat, copied messages point to the other chat for their actions. This is known until TOOL restarts.
- A denied approval is not written to the audit log. An unanswered request shows "Waiting" for 15 minutes, then "Unknown".
- Records that cannot be tied to one chat and message are listed as "not linked".

## Tucked away

The difference compares the full text of the tucked-away messages (for a large tool output stored outside the prompt, its pointer) with the summary. Chats with a small window send shortened versions of long messages, so the real saving can be smaller. It can show that the prompt grew. The size of the stored copy on disk includes metadata and is shown separately. "Intact" means the stored copies match their recorded hashes; putting them back runs further checks. A reply says so when what was sent for it had been shortened: how many earlier messages or tool results, or that your own message is over the size TOOL shortens at and was sent whole. That size follows a window, taken in this order: the one the request names; else, for a local provider, the one the engine on this computer reports; else, for a local provider, 16384 tokens. A cloud model's request that names none is not shortened. TOOL's own pages name none. Only Ollama and llama.cpp report a window; other local providers (LM Studio, vLLM, MLX) are counted with 16384. While Ollama has the model unloaded, the last window it reported for it is used. A reported window above 16384 is used only if what would be sent with nothing shortened, after any compaction for this message and with room for the most that notes and skills can add, stays under the size where compaction would start without a limit of your own; otherwise 16384 is counted with. The engine is asked at most once for a message: when automatic compaction is on and the chat is long enough to need it, or when something in the request could be shortened. An address elsewhere is not asked. Shortened notes, skills and summaries are not counted. A reply kept after you press Stop and a copy of a chat do not say it.

A reply also keeps the size of the system text TOOL put in the request (the instructions for the explanation level, the small-window preamble, notes, skills and summaries): its bytes with secrets redacted, without the separators between the parts, an estimate of its tokens from the byte count, and the profile's name where one was used. The text itself is not kept with the reply. Older replies, a reply kept after you press Stop, a reply from the built-in stand-in (no model is sent the text) and a copy of a chat have no figures.

## What is stored

One row per request: sizes, counts, part labels, provider and model names, the refusal category if any, an opaque SHA-256 digest of the leading static parts, and reported usage. No prompt, reply, note, skill or file text.

## Limits

- Recording stops at 2,000 requests per chat, and the tab says so.
- TOOL has no way to delete a chat yet. When one is added, it must also remove these records.
- A request is recorded only if it was sent. One that was blocked first (Local Only, a missing key) shows "not recorded", as do messages from before this feature. One stopped with the Stop button also shows "not recorded", because Stop ends the task.
- When the client names no context window, the tab measures use against TOOL's default of 16384 tokens and says so, even if the engine reported another window.
- Requests from outside the chat screen (`/v1`, bots, teams) are not covered.
- If Claude rejects replayed reasoning and the request is sent again without it, the row shows the first attempt.
