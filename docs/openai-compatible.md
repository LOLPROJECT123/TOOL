# The OpenAI-compatible endpoint

Other apps can send chat requests to TOOL in the OpenAI format:

- `GET /v1/models` lists the models in TOOL's price list.
- `POST /v1/chat/completions` asks one model for one reply.

Local Only, the spending limit and the model integrity check apply to these
requests as they do to chats in TOOL.

It does not do everything the OpenAI API does. What it cannot do, it refuses;
what it leaves unused, it names.

## What works

| Field | Notes |
|---|---|
| `model` | Required. |
| `messages` | Roles `system`, `developer` (same as `system`), `user` and `assistant`. `content` is a string or a list of `text` parts, joined by line breaks. Other keys on a text part are not used. |
| `temperature` | 0.4 when not given. Claude, Gemini and the built-in diagnostic are not sent it; when you give one for them, it is listed in `ignored_fields`. |
| `max_tokens`, `max_completion_tokens` | The same thing; 4096 when not given. A value below 512 is raised to 512, so a reply can be longer than you asked. Two different values are refused. The built-in diagnostic does not use it, and lists it in `ignored_fields`. |
| `provider` | TOOL's own field: which provider runs the model. Needed when the model name does not say (see the README). |
| `privacy_class` | TOOL's own field: `"local_only"` keeps this request on your computer. |

TOOL puts a short instruction of its own, asking for clear answers, ahead of
your messages.

The reply is a `chat.completion` object with `usage`, and a `harness_telemetry`
object with `provider_used`, `resolved_model`, `tok_per_sec`, `ttft_ms` and
`ignored_fields`. With `"provider": "local_builtin"` no model runs: the built-in
diagnostic answers with a fixed text that quotes the first 160 characters of the
last user message, and `harness_telemetry.diagnostic` is `true`.

## What is refused

These get status 400 before anything is sent or counted:

- `tools`, `functions` (unless empty), and `tool_choice`, `function_call` other
  than `"none"` or `"auto"`
- a `response_format` whose `type` is not `"text"`
- `stream: true`
- `n` above 1, `logprobs: true`, `top_logprobs` above 0, `stop` and
  `logit_bias` (unless empty)
- `modalities` with anything but `"text"`, `audio`, `prediction`,
  `web_search_options`
- images, audio, files or other parts that are not text
- messages with role `tool` or `function`, or with `tool_calls`,
  `function_call`, `images` or `audio` (unless empty)

A field set to `null` counts as not given.

```json
{
  "error": {
    "message": "TOOL does not support `stream` here yet. Leave it out and send the request again.",
    "type": "invalid_request_error",
    "param": "stream",
    "code": "unsupported_parameter"
  }
}
```

Other refusals use the same shape:

| Status | `code` | When |
|---|---|---|
| 400 | `invalid_value` | An unknown role, or two different token limits. |
| 400 | `provider_required` | No `provider`, and the model name does not say which one. The error repeats the model's name, cut to 200 characters. |
| 400 | `unknown_provider` | TOOL has no provider of that name; names are lowercase. The error repeats the name, cut to 60 characters. |
| 400 | `unsupported_provider` | `openai_compat` needs an address, and `/v1` has no field for one. |
| 400 | `unreadable_body` | The body is not the JSON TOOL expects. |
| 413 | `request_too_large` | The body is over the size limit. |
| 415 | `unsupported_content_type` | The content type is not `application/json`. |

The only things these errors repeat from your request are those two names.
In a provider's name, anything but letters, digits, `_`, `-` and `.` is shown
as `_`. Errors from the later checks (model integrity, the spending limit,
Local Only) and from the provider itself have their own wording.

## What is left unused and named

Any other field, for example `top_p`, `seed`, `presence_penalty`,
`frequency_penalty` or `reasoning_effort`, is not used.
`harness_telemetry.ignored_fields` lists the names, never the values: sorted, at
most 20 names of at most 60 characters, with other signs shown as `_`. When
there are more, `ignored_fields_more` says how many.

Other keys on a message are listed as `messages.<key>`, for example
`messages.name`. `refusal`, `annotations`, `tool_call_id` and keys set to
`null` are not listed.

Some are not listed because nothing is lost: `stream: false`, `n: 1`,
`top_p: 1`, penalties of 0, `user`, `metadata`, `store: false`,
`parallel_tool_calls`, `stream_options`, and the harmless values of the refused
fields, such as `tool_choice: "auto"`.
