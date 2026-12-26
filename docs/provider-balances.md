# Provider balances

TOOL can ask three providers how much money is left on your account. It is off
until you turn it on, one provider at a time.

## What is asked, and from whom

| Provider | Request | Shown |
| --- | --- | --- |
| DeepSeek | `GET https://api.deepseek.com/user/balance` | The balance in each currency |
| OpenRouter | `GET https://openrouter.ai/api/v1/credits` and `GET https://openrouter.ai/api/v1/key` | Account credits left, granted credits, and this key's own limit if it has one |
| Ollama Cloud | `GET https://ollama.com/api/balance` | Included and purchased credits. Older plans: the share left of the session and the week |

The vendor pages these follow:
<https://api-docs.deepseek.com/api/get-user-balance>,
<https://openrouter.ai/docs/api-reference/credits/get-credits>,
<https://openrouter.ai/docs/api-reference/limits>,
<https://docs.ollama.com/api/balance>.

Each request carries the key you stored for that provider, to that host only.
Nothing else is sent: no chat text, file, project name or usage figure. A key in
an environment variable is not used. Admin and management keys are not needed.
If a provider says your key may not read the balance, TOOL says so and stops
asking. With OpenRouter, a key that may not read the account's credits still
shows its own limit, if it has one.

## When

Only when something asks: opening a screen that shows balances asks a provider
at most every 15 minutes, and a refresh you press at most every 60 seconds.
There is no background timer. If a provider asks TOOL to wait, it waits (one day
at most). The model picker shows the balances already stored, beside paid
models, and asks nobody.

After a refused key (401 or 403) TOOL stops asking that provider, also after a
restart, until you store the key again or turn the provider off and on.

With Local Only on, for the gateway or for the chat you are in, or with a chat privacy level that does not allow the internet, nothing is sent.
The last answer is shown with its age. Airplane mode also stops these requests.

## Old and unknown

An answer is marked old after 15 minutes, or when a later attempt failed. An old
answer stays on screen with its time. A figure TOOL cannot read is "unknown"
with a reason, never 0. Amounts keep the provider's digits and currency, and
different currencies are never added or converted.

A balance is only shown. It changes no model choice, no spending limit and no
spend record.

## Turning it on and off

In the desktop layout, open **Metrics & Usage**, find the panel "Utility models,
prices and model suggestion" and press **Show balances** under "Provider
balances". Opening this, and each change or question there, asks the providers
you switched on. Each is asked at most every 15 minutes, unless you press **Ask
now**. Nothing is asked while it stays closed, and nothing repeats on a timer. Each provider has a
switch, with what turning it on does written beside it, its amounts and how old
they are, and **Ask now**. The Ollama Cloud key is stored in the same place.

The card does not know which chat you are in. It follows Local Only for the whole
gateway (Settings, Privacy), not the Local Only switch at the side.

The same with requests, as the owner:

| Request | What it does |
| --- | --- |
| `GET /api/provider-balances` | All three: on or off, key stored or not, last answer |
| `PUT /api/provider-balances/<provider>` with `{"enabled": true}` | Turn on (`false`: off) |
| `POST /api/provider-balances/<provider>/refresh` | Ask now |

`<provider>` is `deepseek`, `openrouter` or `ollama_cloud`. Add `?session=<chat>`
to the first and last to apply that chat's privacy setting too.

Keys are stored with `POST /api/providers/key` and
`{"provider": "...", "api_key": "..."}`. DeepSeek and OpenRouter can also be
picked under Providers & BYOK Vault. Ollama Cloud: store its key in the card above, or with this
request, as `ollama_cloud`. It is separate
from `ollama`, the engine on your computer: the cloud key is never sent there,
and storing it adds no model to any list.

## Why not OpenAI, Anthropic, Gemini or xAI

TOOL has no adapter for them or for any subscription plan. It knows of no way to
read their balance with an ordinary API key, and it does not ask for an admin or
management key or a sign-in. You can type such a balance in yourself (see [the usage meter](usage-meter.md)).
