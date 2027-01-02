# The Anthropic-compatible endpoint

Programs on this computer can ask one model for one reply in the shape of
Anthropic's Messages API: `POST /v1/messages`.

This is a first part: **text only, not streamed, no tools.** A program that
needs streaming or tools does not work with it yet. Coding agents such as
Claude Code need both.

## Signing in

TOOL reads its own token from `Authorization: Bearer …`, not from `x-api-key`.
In Anthropic's SDKs, set the base address and the auth token, not the API key:

```
ANTHROPIC_BASE_URL=http://127.0.0.1:7700
ANTHROPIC_AUTH_TOKEN=<your TOOL token>
```

The same callers are let in as for `/v1/chat/completions`.

## What works

| Field | Notes |
|---|---|
| `model` | Required. No model is swapped for another. |
| `max_tokens` | Required. A value below 512 is sent as 512. |
| `system` | A string or a list of `text` blocks, joined by line breaks. |
| `messages` | Roles `user` and `assistant`; the last one is `user`. `content` is a string or a list of `text` blocks, joined by line breaks. |
| `temperature` | 0.4 when not given. Claude, Gemini and the built-in diagnostic are not sent it. |
| `provider` | A TOOL field. Needed when the model name does not say which provider runs it, for example `ollama`. |
| `privacy_class` | A TOOL field, as for chat. |

TOOL puts a short instruction of its own, asking for clear answers, ahead of
`system` and your messages.

Which provider answers is worked out as for
[`/v1/chat/completions`](openai-compatible.md), and so are Local Only, Airplane
Mode, the spending limit, the model integrity check, the check for passwords and
keys, and the usage records.

## What is refused

These are refused by name, before anything is sent or counted: `stream: true`,
`tools`, a `tool_choice` other than `auto` or `none`, `thinking` (unless
disabled), `stop_sequences`, `mcp_servers`, `container`, `output_format`,
`output_config.format`, content blocks that are not text (images, documents,
tool calls and results, thinking), and a last message of role `assistant`,
which asks to continue its text.

`null`, `false` for `stream` and empty lists ask for nothing and pass.

## What is left unused and named

Other fields, for example `top_p` or `top_k`, are not used and are listed in
`harness_telemetry.ignored_fields`, by the rules of
[`/v1/chat/completions`](openai-compatible.md). `metadata` is not listed. Other
keys on a text block, such as `cache_control`, are not used and are listed too,
as `messages.content.<key>` or `system.<key>`.

## The reply

`id`, `type`, `role`, `model`, `content` (one `text` block), `stop_reason`
(`end_turn`, or `max_tokens` when the provider says the length limit cut the
reply off), `stop_sequence` (always `null`) and `usage`.

- `usage.input_tokens` counts **all** input tokens, including those read from or
  written to a provider's cache. Anthropic counts those separately.
- When a provider does not give both token counts, `usage` holds TOOL's own
  estimate and `harness_telemetry.tokens_estimated` is `true`.
- `harness_telemetry` has what `/v1/chat/completions` reports there, and
  `cached_tokens`, `cost` and `cost_source`. `cost_source` says where the cost
  comes from, for example `free_destination` (nothing is paid there),
  `openrouter_billed` (OpenRouter's own figure) or
  `reserved_upper_bound_usage_not_reported` (the most it could have cost).

## Errors

Errors have Anthropic's shape, with TOOL's reason and a `code`:

```json
{
  "type": "error",
  "error": {
    "type": "invalid_request_error",
    "message": "TOOL does not support `stream` here yet. Leave it out and send the request again.",
    "code": "unsupported_parameter"
  }
}
```

A body that is too large gets 413. A request the provider declined has the code
`provider_declined` and, when the provider gave one, its label in `category`.
The status is the one `/v1/chat/completions` gives for the same reason. A
sign-in that is missing or not allowed is answered before this route, in TOOL's
own shape.
