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
graphics reading is the one from the last hardware scan. If the free graphics
memory is not known, a model that fits in the free system memory shows as
fitting and says so, and a larger one shows as unknown. A reading that may be
wrong never makes a model too large. Where there is more
than one graphics card, only one is counted. Speed is shown as reported when
every reply in it had a token count from the provider or engine, otherwise as
estimated.

An Ollama model that Ollama says runs on another computer is listed with the
API models: it counts as paid with no known price, and Local Only does not
allow it. If Ollama does not say where a model runs, it is treated the same
way and shown as unknown. TOOL does not send to a model that runs elsewhere,
including one whose name asks Ollama to forward it, so it cannot be chosen.
Models split over several files cannot be chosen either. If a file header is
too long to tell, the picker says so and does not suggest that model.

No linked device reports models yet, so the Fleet group is empty.

A paid model also shows its provider's balance, from what TOOL already has
stored: the last answer of a balance check that is switched on
([provider balances](provider-balances.md)), with its age, or otherwise the
amount you typed on the usage meter, marked as yours, with spending since then
not taken off. The typed amount is also shown when TOOL has stopped asking the
provider and you typed it after the last answer. With neither it says "Balance: unknown." Opening or refreshing
the picker asks no provider, and a balance never changes the choice, the order
or which models can be chosen. Only the owner can read it.

## How the memory is split

Each model on this computer shows: the model file (measured, or reported by
Ollama), context memory (estimated), extra files and engine working memory
(estimated), what the system keeps free (the hardware scan's figure,
estimated) and what is left or short (estimated), against the memory free now.
Where the scan says the system and the graphics processor share one memory, it
is one pool and counted once. What is left is not shown for a model that is
already loaded, or when the graphics reading may be wrong. Where the free
graphics memory is not known and the model fits in system memory, what is left
of the system memory is shown.

## Dense or mixture of experts

For each model this computer runs, the picker says which it is. A mixture of
experts has to fit into memory as a whole, but only some of its experts work on
each word.

This comes only from the model file’s own header, or from what the local
Ollama says about the model. Names are not used. Total parameters are counted
from the header’s list of weights, or are Ollama’s count. The active number is
an estimate worked out from that list (all weights, with each expert layer
counted for the experts in use). TOOL does not read a list from Ollama, so for
its models the active size is not known. A file is called dense only if its whole
list of weights was read and shows no experts. An Ollama model is called dense only if Ollama
says it has none. Anything missing or contradictory is shown as not known. A
split file has no size of its own. It does not change the automatic choice.

## Context size

TOOL suggests the largest of 8K, 16K, 32K and 64K that is not above the
model's own limit and is estimated to fit. If a number is missing, the model is
loaded already, or none of these fits, it says "not known". When TOOL starts
llama.cpp from the picker it uses your size, else the suggested one, else the
size the memory estimate was worked out for. A size that is too large needs a
second confirmation.

If an engine loaded a model with a smaller context than the chat needs, the
picker says so, with the size the engine reports and the estimated need, and
what you can do. TOOL does not change Ollama's settings.

## Models changed to refuse less

A model is marked "Changed so it refuses less. TOOL has not tested it." when
its name, or the name, base name, fine-tune or tags in its file header, say so
as whole words ("abliterated", "uncensored", "decensored", "refusal removed"
and close spellings). The picker says whether the name or the header told it.
Such a model is never chosen automatically and never loaded while you type. You
can choose, pin and load it yourself. Privacy, sandbox, approval and network
rules are the same as for any model. This is not a file check result, and a
model that says nothing about it in its name or header is not recognised.

A new chat does not start with such a model. It starts with the first model on
this computer, in the hardware scan's order, that is not one of them. If there
are only such models, or they cannot be checked in time, it starts with the
built-in diagnostic in Local Only and never with a paid model.

Where there is no model on this computer, the desktop page starts with a paid
model only if Local Only is off, you have allowed paid models and saved a
Gemini or OpenRouter key. Otherwise it keeps the built-in diagnostic. It says
how to continue only where a key is saved, Local Only is off and paid models
are not allowed, or that cannot be read. With no key, with Local Only on or
when the lock cannot be read, it says nothing.

## Automatic choice

The privacy level is applied first. Blocked files, models changed to refuse
less, models that are not
running, too large, or with a context smaller than your prompt, the chat so far
and room for a reply are skipped. A paid model is
used only if you allow it and its price is known. Then: models on your own
hardware first, then fit, code test results (at least 3 runs), already
loaded, price and speed. With nothing to go on, your current model
stays. The same facts give the same answer.

A model you pin to a chat is never replaced. If it disappears or is blocked,
the picker says so and asks. If the saved pin cannot be read, nothing is sent
until you remove it.

## Automatic per chat

The gateway can keep, per chat, a choice between **Automatic** and a fixed
model, with an effort level. A chat with nothing stored is fixed. All three
routes are for the owner only.

The desktop page offers **Automatic** in the model list beside the message box
and in the model picker, off until you turn it on for a chat. Effort (Low,
Medium, High, Max) shows only then. Before each message, also a queued one, the
page asks for a model and checks it like one you picked; a queued message keeps
it. If that does not work, nothing is sent, your words stay in the box and the
reason is shown. After a reply the page says which model was picked and why. A
pinned model goes first, and side questions do not use Automatic. Choosing a
model yourself turns Automatic off for the chat; that is saved first, and until
it is, nothing is sent. The line about the picked model is shown for a message
sent at once, not for a queued one, and is gone after a reload. If you make the
privacy level stricter while a message is being prepared, it is not sent. The
phone layout offers Automatic in the same way: the Model button reads "Model:
Automatic" with the effort, and the model list has Automatic and Effort.

A waiting message keeps the model and the privacy level it was queued with.
Choosing a stricter level or no longer allowing paid models does not change it;
remove it from the list to stop it. The gateway still applies the chat's own
level, the Local Only lock and the spend limits when it sends.

- `GET /model-picker/chat?session=…` returns `mode`, `effort` and
  `last_model`. Before anything is stored, `effort` is the chat's efficiency
  word if it is one of the levels, otherwise `auto`.
- `PUT /model-picker/chat` takes `session_id`, `mode` (`auto` or `fixed`) and,
  optionally, `effort` (`low`, `medium`, `high`, `max` or `auto`).
- `POST /model-picker/resolve` takes `session_id`, `privacy_class` and
  `prompt`, for a chat set to Automatic. It returns the model, the reasons, up
  to two others with why not, and the effort used, or one reason why there is
  none. Nothing is sent to a model, started or loaded. The message is looked at
  in memory only. Sending it afterwards passes the usual checks. With the
  optional `explain: true` the pick is not kept as the chat's last model.

A pinned model beats Automatic. The stricter of the chat's privacy level and
the request's applies, and the same models are skipped as described above. No
effort level allows a paid model. Effort changes the order only; models on your
own hardware still come before paid ones.

| Effort | Order |
| --- | --- |
| Low | Fastest known speed first; unknown speeds after those |
| Medium, Auto | The order under Automatic choice |
| High, Max | Models something is known about; for coding, test results (3 runs or more; a model that passed none ranks below untried ones); then the larger file, "larger model (estimate)" |

High and Max currently give the same order. Size does not tell how good a model
is. A task recognised from its words as high-stakes counts as at least High.
Where two models rank equally, the chat keeps its last one.

The stored choice stays until you change it. A branched chat starts without
one.

## Explain a choice

The card on the **Teams & Auto-Router** page asks `POST /model-picker/resolve`
about a message you type, for a chat set to Automatic, and shows the answer:
the model, the reasons, up to two others with why not, and the effort and
privacy level used. Nothing is sent or saved: the card sends `explain: true`,
so the pick is not kept as the chat's last model and has no effect on later
messages. The privacy level starts at the chat's own.

Automatic's choice for a chat message is made only by the model picker.

The decision helper does not name a task type for this. The picker tells the
task from the words of the message and asks no model.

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
Hardware & Models (see [engine-host.md](engine-host.md)). The server starts with the context size
described above. It runs one model: before another is started, TOOL names the
one that will stop and asks. A replacement can still fail after the old server
has stopped; then no server is running and the reason is shown.

**LM Studio.** Load it in LM Studio.

Before loading, the estimate is shown against free memory. A model marked "too
large" needs a second confirmation. TOOL never unloads a model on its own to
make room. It does not unload a model that is answering in TOOL. A request
record that was never marked finished (for example after the gateway ended)
shows as "may still be answering", and you decide. Benchmarks and requests from
other programs are not seen.

One load or unload runs at a time per engine. A load has a time limit of 10
minutes (llama.cpp: the server has 5 minutes to start). Cancel closes TOOL's request to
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
- A message sent at the same instant as an unload or a stop is not held back,
  and its reply is cut off.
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
