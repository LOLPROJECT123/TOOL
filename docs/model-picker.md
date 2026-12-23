# Model picker

The picker lists what you can use: models on this computer, on linked devices
and from API providers you have a key for.

## What the values mean

Every value says where it came from: **measured** (read or timed here),
**reported** (said by an engine or the model file), **estimated** (worked out)
or **unknown**. Nothing is filled in when it is not known.

The fit badge shows its sum: model file + context memory + extra (vision
add-on file and about 0.65 GB of engine working memory), against free memory.
It is an estimate. Context memory assumes 16-bit, the engines' default. The
graphics reading is the one from the last hardware scan; if it cannot be read
or may be wrong, a model larger than it shows as unknown. Where there is more
than one graphics card, only one is counted. Speed is shown as estimated.

An Ollama model that Ollama says runs on another computer is listed with the
API models: it counts as paid with no known price, and Local Only does not
allow it. If Ollama does not say where a model runs, it is treated the same
way and shown as unknown. TOOL does not send to a model that runs elsewhere,
including one whose name asks Ollama to forward it, so it cannot be chosen.
Models split over several files cannot be chosen either. If a file header is
too long to tell, the picker says so and does not suggest that model.

No linked device reports models yet, so the Fleet group is empty.

## Automatic choice

The privacy level is applied first. Blocked files, models that are not
running, too large, or with a context smaller than your prompt, the chat so far
and room for a reply are skipped. A paid model is
used only if you allow it and its price is known. Then: models on your own
hardware first, then fit, code test results (at least 3 runs), already
loaded, price and speed. With nothing to go on, your current model
stays. The same facts give the same answer.

A model you pin to a chat is never replaced. If it disappears or is blocked,
the picker says so and asks. If the saved pin cannot be read, nothing is sent
until you remove it.

## In the chat

Open **Model picker** beside the model list. The chat keeps the model you chose.
A chat with a pin uses its pin, and the list is locked until you remove it. If
the chosen model is no longer available, it is shown as such and nothing is
sent until you choose another one. It is never swapped for a different model.

A llama.cpp server started by TOOL and the file it serves are shown as one
entry.

Choosing a model here does not skip any check: privacy, spend and file checks
run again when you send a message. Only the owner can use the picker.

## Load and unload

What is shown as loaded is what the engine reports. A request the engine only
accepted is not enough: TOOL asks again and shows loading, loaded (with memory
and until when), not loaded, or that it could not tell.

**Ollama.** Load, Unload and "Keep loaded" (5 minutes, 30 minutes, until you
unload it) use Ollama's empty `/api/generate` request with `keep_alive`, and
the loaded list comes from `/api/ps`. Sources: "Load a model", "Unload a model"
and "List Running Models" in
<https://github.com/ollama/ollama/blob/main/docs/api.md>, and `keep_alive` in
<https://github.com/ollama/ollama/blob/main/docs/faq.mdx>. TOOL does this only
over plain http on this computer, and never for a model that runs elsewhere. A
later request can change how long a model stays.

**llama.cpp.** Start and Stop use the same path and checks as the panel on
Hardware & Models (see engine-host.md). The server starts with the context size
the memory estimate was worked out for. It runs one model: before another is
started, TOOL names the one that will stop and asks.

**LM Studio.** Load it in LM Studio.

Before loading, the estimate is shown against free memory. A model marked "too
large" needs a second confirmation. TOOL never unloads a model on its own to
make room. It does not unload a model that is answering in TOOL. A request
record that was never marked finished (for example after the gateway ended)
shows as "may still be answering", and you decide. Benchmarks and requests from
other programs are not seen.

One load or unload runs at a time per engine. A load has a time limit of 5
minutes (llama.cpp: the server's own limit). Cancel closes TOOL's request to
Ollama, which may still finish loading; for llama.cpp it stops the server.

**Load while I type** is off by default. When on, typing in a chat with an
Ollama model loads it, only if it is installed here, Ollama lists no loaded
model, it is estimated to fit, and no check of it failed. With the switch off,
typing sends nothing. TOOL records no file check for Ollama's own
copies, so these show as "not checked by TOOL". At most one such load runs, with
a minute between looks, also after you unload something. Your own actions come
first.

Loading, unloading and these settings are for the owner only, and each is
written to the audit log with the model (a file path as its file name).

## Limits

- Requests that other programs send to an engine are not seen, so TOOL cannot
  tell that a model is answering them.
- A message sent at the same instant as an unload is not held back.
- Ollama decides by itself what to remove from memory when it loads a model and
  has no room, or has reached its own limit of loaded models.
- Loading while you type does not start llama.cpp.
- Not available: several hosted servers, automatic unloading of the least used
  model, downloads, presets, tuning, speculative decoding, embeddings, vision,
  a command line, fleet devices.

- File checks compare size and modified time between full checks.
- Ollama and llama.cpp are asked for live facts; LM Studio's list comes from
  the last hardware scan.
- Speed is the median of recent replies on this gateway.
- File reading has a time limit; a file not reached in time is not chosen
  automatically.
