# Airplane Mode

While Airplane Mode is on, TOOL itself sends nothing off this computer. Models
on this computer keep working.

## Turning it on and off

The switch is called Airplane Mode: on the computer's page under Settings, and in
the phone layout under Settings, Privacy & Security. While a page cannot tell how
it stands, it says so, treats it as on, and sends what you write to models on
this computer only.

`PUT /api/settings/airplane-mode` with `{ "enabled": true }` or
`{ "enabled": false }`. `GET` on the same address says how it stands. Only the
owner can read or change it.

It is stored with your settings, so it stays on after a restart until you turn
it off. A stored value that cannot be read counts as on.

## What it does

- A message, bot, team, council, side question or `/v1` request for a model
  that is not on this computer is refused, with Airplane Mode named as the
  reason. That includes models on other computers of yours.
- The egress proxy calls only addresses on this computer.
- Downloads, provider balances, web search and the price catalog are not
  fetched.
- It is asked again right before sending, so a request that was still being
  prepared when you turned it on is not sent.

A server on this computer that isn't Ollama may pass a request on, and TOOL
can't tell.

A reply that is already being written is finished.

A command you or an agent runs can use the network where this computer has no
sandbox for commands. Your browser and other programs aren't held.

## What it leaves as it was

Chats, queued messages and notes keep the privacy level you chose. Turning
Airplane Mode off gives them that level again. A queued message that could not
be sent stays in the queue with the reason.

`GET /api/settings/local-only` answers `"airplane": true` while it is on. Its
`source` is `"airplane"` unless the Local Only environment variable or setting
is on too.
