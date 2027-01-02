# Questions from an agent

An agent with the `inbox.cards` permission can put a question into your inbox
and read your answer to it.

## Asking

`POST /api/inbox/cards` with the agent's token:

```json
{ "kind": "question", "title": "Which branch?", "summary": "main or release?", "ttl_minutes": 60 }
```

The reply holds the card's `id`; the agent looks for that id later.

TOOL records which agent asked, taken from the token it signed in with. The
request body cannot name it. The inbox shows "Asked by agent <name>", on the
computer and on the phone. Your own cards, TOOL's cards and cards made before
this was recorded show no name.

## Reading the answer

`GET /api/inbox/my-questions` with the agent's token:

```json
{
  "questions": [
    {
      "id": "…",
      "title": "Which branch?",
      "state": "answered",
      "answer": "release",
      "answered_at": "2027-01-01T10:00:00+00:00",
      "expires_at": "2027-01-01T11:00:00+00:00"
    }
  ],
  "more": false
}
```

- `state` is `waiting`, `answered` or `expired`.
- `answer` is there only when answered. It is the owner's own words, typed into
  the inbox.
- `title` is the agent's own, as it sent it.
- `answered_at` is left out for an answer given before the time was recorded.
- At most 20 questions, newest first. `more` is `true` when there are older
  ones.
- Reading changes nothing.

An agent sees only the questions asked with its own token: not another agent's,
not a helper's, and not a helper the parent's. Key requests are not listed, and
no key is ever part of the answer. A revoked or expired token reads nothing.

TOOL does not wake the agent when you answer; the agent asks again when it
wants to know.
