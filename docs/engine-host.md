# Starting llama.cpp from TOOL

TOOL can start, stop and restart a `llama-server` that is **already installed**.
It installs, downloads and bundles nothing. The panel is on the Hardware &
Models screen, for the owner only.

## What you choose

* **Program:** one of the `llama-server` files found in your `PATH` and the usual
  llama.cpp folders. The version shown is what the program says; TOOL does not
  verify it.
* **Model file:** a `.gguf` file TOOL has recorded. It is hashed and scanned again
  right before the start. A changed or quarantined file is refused. Models
  split over several files are not supported yet.
* **Settings:** context size (256 to 1,048,576), GPU layers (0 to 999), parallel
  slots (1 to 16), KV cache type (f16, q8_0, q4_0). There is no free-text field
  for arguments.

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
* The residency check, the live engine probe and the timing run
  (`POST /api/autotune/bench`) do not have the key, so they report nothing for
  this server.
* No downloads, presets, automatic tuning, several models at once, embeddings,
  vision, or control of Ollama or LM Studio. LM Studio is never bundled.
