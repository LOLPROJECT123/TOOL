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

## Limits

- File checks compare size and modified time between full checks.
- Ollama and llama.cpp are asked for live facts; LM Studio's list comes from
  the last hardware scan.
- Speed is the median of recent replies on this gateway.
- File reading has a time limit; a file not reached in time is not chosen
  automatically.
