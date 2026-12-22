# Model picker

The picker lists what you can use: models on this computer, on linked devices
and from API providers you have a key for.

## What the values mean

Every value says where it came from: **measured** (read or timed here),
**reported** (said by an engine or the model file), **estimated** (worked out)
or **unknown**. Nothing is filled in when it is not known.

The fit badge shows its sum: model file + context memory + extra (vision
add-on file and about 0.65 GB of engine working memory), against free memory.
It is an estimate. Context memory assumes 16-bit, the engines' default.

No linked device reports models yet, so the Fleet group is empty.

## Automatic choice

The privacy level is applied first. Blocked files, models that are not
running, too large or with too small a context are skipped. A paid model is
used only if you allow it and its price is known. Then: models on your own
hardware first, then fit, code test results (at least 3 runs), already
loaded, price and measured speed. With nothing to go on, your current model
stays. The same facts give the same answer.

A model you pin to a chat is never replaced. If it disappears or is blocked,
the picker says so and asks.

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
