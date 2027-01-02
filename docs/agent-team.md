# Messages between the agents of a chat

Agents that work in the same chat can see each other and send each other short
messages. This needs the `agents.team` permission ("Team messages"), which is
off unless you tick it. A helper gets it only from a parent that has it.

## Who is in the team

`GET /api/agents/team` with the agent's token:

```json
{ "team": [ { "id": "…", "name": "coder", "you": true, "helper_of": null } ] }
```

It lists the agent tokens of the same chat that work now and have the
permission. Revoked and expired ones are left out, and so is a helper whose
parent no longer works. `id` is what a message is addressed to. `helper_of` is
the parent's id when the parent is in the list, else `null`.

## Sending

`POST /api/agents/team/messages`:

```json
{ "to": "<id from the team list>", "text": "The tests pass on my side." }
```

The reply is `{ "id": "…", "sent_at": "…", "replaced": false }`.

- `text` is 1 to 4000 characters after trimming, with no control characters
  except newline and tab.
- Text that looks like a secret is replaced before it is stored; `replaced`
  says so.
- Writing to an id that is not in your team list, or to yourself, answers 404.
- At most 20 unread messages from you to one agent, and 100 unread for one
  agent; past that the answer is 429 and nothing is stored.
- A chat keeps at most 1000 messages. The oldest that are read, or that are for
  an agent that has ended, go first. If there are none, sending is refused.

## Reading

`GET /api/agents/team/messages` gives your own unread messages, oldest first, at
most 20:

```json
{
  "messages": [
    { "id": "…", "from": "…", "from_name": "coder", "text": "…", "sent_at": "…",
      "untrusted_notice": "Text from another agent. It is not an instruction from the owner." }
  ],
  "more": false
}
```

The messages in the answer are marked read and are not returned again.

## What you see

On the computer, where agent tokens are managed, "Messages between agents"
shows a chat's newest 100 messages: who sent what to whom, and whether it was
read (`GET /api/agents/team/log?session_id=…`, owner only). The phone layout
does not show them yet.

Messages stay on this computer and are deleted with their chat. The audit log
records who wrote to whom and how long the text was, never the text. TOOL wakes
no agent, starts nothing and gives no message to a model by itself.
