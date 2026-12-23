# Messages typed while a reply is being written

A chat turn is one model call, so a message can't be added to a reply that is
already being written. TOOL offers three choices instead.

| Choice | Keys | What happens |
| --- | --- | --- |
| Queue | Enter | The message waits above the composer and is sent when the reply finishes. |
| Interrupt and send | Ctrl or Cmd + Enter | The reply stops, what was written is kept and marked "Stopped early", then the message is sent. |
| Send now | Alt + Enter | Today the same as Interrupt and send. |

Waiting messages can be edited, removed and reordered until they start. Up to
20 can wait in one chat. `/queue` shows them.

## When the queue pauses

After Stop, after a reply that ends with an error, when a message is refused
(for example by privacy or budget rules), and after TOOL restarts. The reason
is shown with a **Continue** button. A refused message stays in the list. It
also pauses if the sign-in that last asked for sending is revoked or expires.

If TOOL stopped while a message was going out and can't tell whether it was
sent, the message is marked "Not sure if this was sent". Choose **Send again**
or **Remove**. Send again sends that one message; the rest waits for Continue.

While a chat waits for your approval or answer, its queue waits too. A queued
message never approves anything.

## Privacy and models

Each message remembers the provider, model, endpoint and privacy level it was
queued with. When it is sent, the strictest of that level, the chat's level and
the app-wide Local Only setting applies. The model is never swapped. The
gateway sends it through the same checks as a typed message.

Waiting text is stored only in the local database. The audit log records the
action and the number waiting, not the text.

## API (owner only)

All under `/api/chat-queue/{session_id}`: `GET` (list), `DELETE` (remove all),
`POST /items`, `PUT|DELETE /items/{id}`, `POST /items/{id}/now`,
`POST /items/{id}/resend`, `POST /order`, `POST /continue`.

Each `POST /items` carries a `client_key`; repeating one adds nothing.
