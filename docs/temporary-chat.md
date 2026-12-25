# Temporary chat

A chat that TOOL never saves. On a phone it is a tile under More.

## What is kept

The messages live only in the open page. The gateway answers one request at a
time and keeps nothing of them. No chat, history, memory, search entry, context
record or trace is made.

These are kept, without any text of the chat, so that spending caps hold:

- the spending and usage figures (amount, tokens, model, time), under the label
  `temporary`;
- one audit line, "temporary chat reply", with the model and the time. The
  Context tab of other chats may list it among actions not linked to a turn.

With a cloud model, the provider receives the messages and may keep them under
its own terms. TOOL has no say in that. A local engine or app you use may keep
its own records too.

The page stores nothing on the device. The chat is gone when you close or leave
it. A reply you copy goes to the device's clipboard. What the phone's own
keyboard does with typed words is not under TOOL's control.

## The same rules as a normal chat

Local Only and the lock of the computer running Harness hold, as do the egress
check, the model file check and the spending caps. It starts on a local model
and Local Only. A paid or third-party model is used only when you pick it for
this chat. The privacy choice here is for this chat only.

The model gets no tools, files, memory or other chat.

If a reply fails, or you stop waiting, your message returns to the box and
nothing is sent again by itself. If the provider declines a request, its
refusal is shown as plain text, the usage figures are kept and your message
returns to the box. A reply that the length limit ended says so. A local model has 30 minutes to
answer, and one reached over the internet 10 minutes. A paid provider may still count a request that
was stopped.

## Request

`POST /api/temp-chat/reply`, owner only. The body has `provider`, `model_id`,
`endpoint`, `privacy_class` (left out: Local Only), `messages` (roles `user` and
`assistant` only) and `allow_paid`. At most 200 messages and 256 KB of text;
more is refused, never cut. A model with a small context may leave out the
oldest messages itself.

`POST /api/temp-chat/destination`, owner only, takes `provider` and `endpoint`
and answers whether such a request goes out to the internet. The page asks it
to decide whether to say that the provider receives your messages.

## Not there yet

Replies arrive whole, not word by word. No attachments, no saving later, no
full-layout screen, and no use from a phone over the network.
