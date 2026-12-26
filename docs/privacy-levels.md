# Privacy levels

Each chat has a privacy level, and the gateway has a Local Only lock. The level decides by address where a message may go.

| Level | Messages go to |
|---|---|
| Local Only, and the lock | models on this computer |
| Linked devices | models on this computer, until devices can be linked |
| My own computers | this computer and addresses on your own network |
| Outside providers allowed | any destination you have set up |

A word TOOL does not know counts as Local Only. While the lock is on, every chat counts as Local Only.

Under Local Only and linked devices, a custom OpenAI-compatible server is not used, also at an address on this computer: TOOL cannot tell whether it passes messages on. Use a local engine (Ollama, llama.cpp, LM Studio, vLLM).

## Which address is what

- **This computer:** `127.0.0.1` (and the rest of `127.x.x.x`), `::1`, `localhost` and names ending in `.localhost`. TOOL does not look these names up.
- **Your network:** private IPv4 addresses, private IPv6 addresses, mesh addresses (`100.64.0.0/10`) and names ending in `.local`.
- **The internet:** everything else.

`0.0.0.0`, link-local and cloud metadata addresses are never sent to, at any level. Use `127.0.0.1` for a model on this computer.

A request that is refused causes no network traffic and no charge, and the reply says why.

An engine on another computer needs the level "My own computers".

"Improve prompt" and the decision helper use a model on this computer.

## Limits

- TOOL judges the address it connects to. A program on this computer that passes messages on is not seen, except Ollama models that Ollama itself reports as running elsewhere.
- This computer's own network address, a container's host and a virtual machine's host count as the network.
- Names other than `localhost` and `.local` are not looked up and count as the internet.
- "My own computers" includes mesh addresses (`100.64.0.0/10`, which some internet providers also use for their own network) and IPv6 private addresses; a `.local` look-up is a question on the local network and its answer is pinned.
- Bots, delegation and channel @mentions follow the gateway lock only.
- A chat's level is fixed when the chat is created.
- No engine on a second computer was used in testing.
