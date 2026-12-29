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
| `messages` | Roles `system`, `developer` (same as `system`), `user`, `assistant` and `tool`. `content` is a string or a list of `text` parts, joined by line breaks. Other keys on a text part are not used. |
| `tools`, `tool_choice` | Function tools, for some providers. See "Tools" below. |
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

## Tools

TOOL never runs a tool here: it passes your tools to the model and the model's
calls back to you.

- Providers: `openai`, `openrouter`, `ollama`, `llamacpp`, `lmstudio` and
  `vllm`. Any other is refused. A model or engine may still not take tools, or
  may write a call as ordinary text, which stays text.
- TOOL does not pass a model's reasoning back to it, also through
  `openrouter`. A model that needs it to go on after a call may refuse.
- `tools`: up to 128 entries of type `function`, each with a `name` of 1 to 64
  letters, digits, `_` or `-`, starting with a letter or `_`. A tool may be up
  to 64 KiB, all of them 512 KiB.
- `parallel_tool_calls` is not passed on: a reply may hold several calls, also
  with `false`, which is listed in `ignored_fields`.
- `tool_choice`: `"auto"`, `"none"`, `"required"` or one named function. Local
  engines may ignore it, so they take only `"auto"`.
- Calls arrive in `message.tool_calls`, with `finish_reason` `"tool_calls"`, or
  `"length"` when the reply was cut off. `content` is `null` when the model
  only made calls.
- To go on, send the assistant message with its `tool_calls`, then one
  `{"role": "tool", "tool_call_id": …, "content": …}` message for every call,
  directly after it, and the same `tools` again.
- A flagged call cannot always be sent back: local engines take only arguments
  that are a JSON object, and every provider only valid names. Leave out that
  call and its result, and tell the model in an ordinary message.
- **Check the arguments before you use them.** They are returned as the model
  wrote them, broken or not, as OpenAI does.
  `harness_telemetry.tool_calls_flagged` lists the position (`index`, from 0)
  and the `reason` for a call that is not in order: `not_json`,
  `not_an_object`, `repeated_key` (a key given twice), `unknown_name` or
  `not_asked_for` (a call although `tool_choice` was `"none"`).
- What you send is checked for secrets like any message. Arguments of an
  earlier call that hold one are sent as a note that TOOL hid them. A secret in
  a tool's name or parameters, or in a call's id or name, is refused with status
  400 before anything is sent or counted.

## What is refused

These get status 400 before anything is sent or counted:

- with `tools`: a provider not listed above, a type other than `function`,
  `strict: true`, and tool results that do not match the calls
- without `tools`: `tool_choice` other than `"none"` or `"auto"`, and `tool`
  messages or `tool_calls` in the history
- the old form: `functions` (unless empty), and `function_call` other than
  `"none"` or `"auto"`
- a `response_format` whose `type` is not `"text"`
- `stream: true`
- `n` above 1, `logprobs: true`, `top_logprobs` above 0, `stop` and
  `logit_bias` (unless empty)
- `modalities` with anything but `"text"`, `audio`, `prediction`,
  `web_search_options`
- images, audio, files or other parts that are not text
- messages with role `function`, `tool_calls` on a message that is not from the
  assistant, and `function_call`, `images` or `audio` on any message (unless
  empty)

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
| 400 | `invalid_value` | An unknown role, two different token limits, or tools, calls or results that cannot be read or do not fit together. The error gives a position, never a name. |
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
`null` are not listed. Keys inside `tools` and `tool_calls` that TOOL does not
read are listed the same way, for example `tools.function.<key>`.

Some are not listed because nothing is lost: `stream: false`, `n: 1`,
penalties of 0, `user`, `metadata`, `store: false`,
`parallel_tool_calls: true`, `stream_options`, and the harmless values of the
refused fields, such as `tool_choice: "auto"`.
