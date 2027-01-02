# Check what this model can do

When the llama.cpp server that TOOL started is ready (see engine-host.md), the
owner can press **Check this model** on the Hardware & Models screen. TOOL
sends a few short requests of its own to that server and says, for each thing
it tried, what happened. The requests hold only TOOL's fixed text and two small
pictures TOOL makes itself: nothing of yours, and no address of a picture or a
file.

| Check | "Works" only when |
|---|---|
| Plain reply | the answer has status 200 and some text |
| Reply in parts | at least two parts with reply text come and the stream ends properly |
| JSON by a given form | the reply is JSON with exactly the asked fields and types |
| One tool call | the asked tool is called with arguments that parse and fit |
| Several tool calls | both asked tools are called, each the same way |
| Stops at the limit | the reply ends because of the limit, at exactly 8 tokens by the engine's count |
| Embeddings | a list of numbers comes back |
| Pictures | for both of two small pictures, the answer names the colour of the left half |
| Context (`context_floor_64k`) | not a pass or fail: shows the loaded context per slot the server reports (`n_ctx` from `/props`) as **Reported by the server**, and says when it is less than the 64,000 tokens coding agents usually want; nothing reported (or `n_ctx: 0`): **Not tested** |

The request for JSON names the asked fields in its words as well as in the
form, so a reply that fits does not show that the engine enforces the form.
When the parts of a streamed reply arrive is not timed, and parts that hold
only the model's thinking do not count as reply.

## The results

* **Works:** the answer passed the check above. TOOL checks the answer itself.
* **Does not work:** an answer came and did not pass.
* **Refused by the engine as it was started:** the engine refused the request
  itself. Recent versions of llama.cpp have Jinja templates, which tool calls
  need, on by default;
  its `--embeddings` is off by default and limits a server to embeddings only,
  so a server started for chat refuses the embeddings check.
* **Reported by the server:** a figure the server states, neither passed nor
  failed. Only the context row uses it.
* **Not tested:** there was nothing to judge: the time limit (3 minutes a
  request) passed, the answer was over TOOL's size limit (1 MiB), the
  connection was lost, the server stopped or was replaced, it was busy, the
  request did not fit the context, the reply was cut off at TOOL's limit (512
  tokens) before it was complete, the model used that whole limit on thinking,
  the reply to the limit check ended before the limit, TOOL's check before
  sending refused the model (for example because its file changed), or you
  cancelled. A tool call in a reply cut off at the limit is not judged.

For pictures, the two have different answers, so one word given to both does
not pass. A server that refuses pictures, or does not answer with just the colour
of the left half, shows "Does not work" with the reason; such an answer does not
mean the server is broken. Where the server says it has no vision part (llama.cpp asks for
"mmproj"), the result is "Not tested". A server TOOL starts has a vision part
only if you picked a vision file for it (see engine-host.md).

A check that fails is tried once more. If the two tries differ, the page says
so, for example "Worked in 1 of 2 tries". A model can answer differently each
time, so a result shows what happened in these tries, not what always happens.

## What is kept

For each run: the model file's SHA-256 (as TOOL saw it just before the server
started), its name, the program and the version it reports, the settings, the
results with a reason in TOOL's own words, and the time. No text the model
wrote is kept. A result is marked "Checked with another model file", "another
program" or "other settings" when the running server differs. A program that
was replaced at the same path and reports the same version is not noticed.

The page lists the newest 50 results and says how many older ones are stored.
Results stay until you delete them.

One check runs at a time. **Cancel** ends it. Closing the page does not. A run
that was cut off because TOOL restarted shows as "Ended early". Before each
request the model file gets the same check as before a chat; if it changed or
failed that check, nothing more is sent.

A check and a measurement (engine-measure.md) can run at the same time. A
comparison restarts the server, so a check that is running then shows as "Ended
early". A measured round during which a check asked the server something counts
as disturbed.

The requests of a check are in neither the usage list nor the traces. Nothing
else in TOOL changes what it does because of a result.

## Routes

For the owner only: `GET` and `POST /api/engine-check` (the body of `POST` is
`{"sha256": "..."}`, the model file's hash as the page saw it),
`POST /api/engine-check/cancel`, `DELETE /api/engine-check/{id}`. The server's
key stays inside the part of TOOL that started the server.

## Limits

Tested with a stand-in program, not with a real llama.cpp server.
