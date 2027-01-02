# Starting llama.cpp from TOOL

TOOL can start, stop and restart a `llama-server` that is **already installed**.
This panel installs, downloads and bundles nothing. It is on the Hardware &
Models screen, for the owner only.

## What you choose

* **Program:** one of the `llama-server` files found in your `PATH` and the usual
  llama.cpp folders. The version shown is what the program says; TOOL does not
  verify it.
* **Model file:** a `.gguf` file TOOL has recorded. It is hashed and scanned again
  right before the start. A changed or quarantined file is refused. Models
  split over several files are not supported yet.
* **Settings:** see the table. There is no free-text field for arguments.
* **Vision file** (optional): lets the model take pictures. TOOL's chats can't
  send pictures yet; for now only Check this model uses it. See below.

| Setting | Values | When not set | llama.cpp flag |
|---|---|---|---|
| Context in all, shared by the slots | 256 to 1,048,576 | from the model file | `--ctx-size` |
| Parallel slots | 1 to 16 | 1 | `--parallel` |
| GPU layers | 0 to 999 | automatic | `--n-gpu-layers` |
| Flash attention | auto, on, off | the engine's default | `--flash-attn` |
| KV cache type, K and V separately | f16, q8_0, q4_0 | the engine's default | `--cache-type-k`, `--cache-type-v` |
| Prompt cache in RAM | 0 to 32,768 MiB | 1024 MiB | `--cache-ram` |
| Top-k | 0 to 1000 | as the server has it | `--top-k` |
| Top-p | 0 to 1 | as the server has it | `--top-p` |
| Min-p | 0 to 1 | as the server has it | `--min-p` |
| Repeat penalty | 0.5 to 2 | as the server has it | `--repeat-penalty` |

The last four are sampling defaults of the server. A change counts from the next
start of the server. TOOL sends its own temperature with each message, so
temperature isn't offered here. If the picked program's help does not list one
of them, the page says so.

The context per slot is the total divided by the slots, so 64K with 4 slots is
16K for each chat. The page shows both. The engine may shrink values that were
left unset, such as the context, to fit the memory, so the page says "up to".

A flag is used only when the program's `--help` names it:

* A value you chose that the program cannot take means no start, with the flag
  named. For flash attention, `on` and `off` need a build whose help lists
  `--flash-attn [on|off|auto]`. Older builds have a switch only: `auto` and
  "not set" start them too, and there both mean off.
* A flag counts only where the help lists it as an option, not where a
  description mentions it.
* The 1024 MiB default for the prompt cache is left out if the program has no
  `--cache-ram`, so that such a build still starts.
* A quantized V cache (q8_0 or q4_0) is refused with flash attention off, and
  on a build where `--flash-attn` is only a switch.

llama.cpp's own default for the prompt cache is 8192 MiB. The cache is RAM used
besides the model and its context. The model picker's memory figures do not
include it yet.

## Vision file

llama-server needs a second file, usually named `mmproj…gguf`, for a model to
take pictures. TOOL's chats can't send pictures yet; for now only Check this
model uses it.

The page offers the ones TOOL has recorded in the model file's own folder (a
`.gguf` with `mmproj` in its name), each with its name and size. It is **off**
until you pick one. TOOL records a file when its model scan finds it (at start
and on Rescan): in TOOL's models folder, `~/models`, LM Studio's models, the
Hugging Face cache and the folders in `HARNESS_MODEL_DIRS`. So put the vision
file beside the model file and rescan. The llama.cpp panel is not on the phone
page.

* The picked file is checked like the model file (hashed and scanned right
  before the start) and passed with `--mmproj`. If it is gone, changed,
  quarantined or somewhere else, or if the program's help does not list
  `--mmproj`, nothing is started.
* A start that fails with a vision file says so. TOOL does not start the server
  again without it.
* "Save for this model" keeps the choice with the other settings, by the file's
  SHA-256. Restart, and a measurement that restarts the server, keep it. "Use
  B" on the measurement keeps the saved choice. The model picker starts without
  one.
* While the server is starting or ready, the page says "Pictures: on" only if
  the server's `/props` answer says `modalities.vision` is true. Otherwise it
  says "asked for, not confirmed", and "not known" while the status can't be
  read.
* The model picker's memory estimate counts the largest vision file beside a
  model, whether or not you pick one. This panel makes no estimate.

The flag and the `modalities.vision` field are as llama.cpp's server names them;
they were tested with a stand-in program only, not with a real llama-server or
vision model.

## Saved settings

"Save for this model" keeps the settings for one model file, by the file's
SHA-256. A file with other contents, under the same name or not, does not get
them. The page lists what saving would change, and each value says whether you
set it, it is TOOL's default, it comes from the model file or it is as the
server has it. The panel fills
its fields from the saved settings. Save, Remove, Start and Restart are refused
if the file is no longer the one that was opened; settings that cannot be used
can always be removed. Restart uses the choices of the last
start, not settings saved since. The model picker does not use them yet.
`/api/engine-host/restart` takes an empty body, or a JSON object sent with
`Content-Type: application/json`; any other body is refused.

Routes, for the owner only: `GET`, `PUT` and `DELETE
/api/engine-host/settings/{model}`.

## What TOOL always does

* Listens on `127.0.0.1` only, on a free port.
* Creates a new random key for every start. It is kept in memory and given to the
  program in `LLAMA_API_KEY`, never on the command line. Chats send it only to
  that server on `127.0.0.1` while the process is running.
* Gives the server no config file from outside TOOL's control: on Windows it
  does not get `APPDATA` or `PROGRAMDATA`; elsewhere its config folder is an
  empty one of TOOL's. If `/etc/llama/config.ini` or
  `/etc/llama.cpp/config.ini` exists, TOOL does not start it.
* Turns the server's web page off and gives it no agent tools, MCP or RPC.
* Reads the program's `--help` first. If a needed flag is missing, it does not
  start it.
* Counts the server as ready only when it refuses a request without the key and
  answers one with it.
* Ends the server, and what it started, when you stop it or when TOOL ends.

One server runs at a time. After TOOL restarts, it is stopped.

The model picker can also start and stop it (see model-picker.md). It uses the
same start and every check above, with default settings and the context size
you choose there or the one it suggests (see model-picker.md). The panel here
uses what you type, or the model's own setting.

## What it does not do

* **It is not sandboxed.** GPU access does not work inside TOOL's OS sandbox, so
  the server runs with your user account's access.
* Context, slots and speed are shown only as the server reports them; otherwise
  "not reported". Speed is the average since the last check.
* Prompt speed, waiting requests and the layers on the graphics card are
  "unknown" unless the server reports them. The layers come from its log line
  `load_tensors: offloaded N/M layers to GPU`; if some are not on the card, the
  page says that replies are slower.
* The settings were tested with a stand-in program, not with a real
  llama-server.
* The residency check and the live engine probe do not have the key, so they
  report nothing for this server. To time it, use "Measure this model" (see
  engine-measure.md).
* No downloads here, no presets, automatic tuning, several models at once, embeddings,
  or control of Ollama or LM Studio. LM Studio is never bundled.
