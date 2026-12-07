# Provider model discovery (`GET <baseUrl>/models`)

Most OpenAI-compatible and Anthropic-compatible servers list their models at `<baseUrl>/models`
(OpenAI, Anthropic, OpenRouter, vLLM, llama.cpp `llama-server`, llama-swap, LM Studio, Ollama's `/v1`).
Before this change a custom provider in Model Settings was filled in by hand, model by model. Now the
provider card asks the server for its list and offers the models it does not have yet.

## Product rules

- Scope: custom (personal) providers, that is providers without a `templateId`, with an API key access
  and a non-blank Base URL. Built-in and template providers keep their catalogs; the Ollama entry keeps
  its own detector (specs/ollama-local-provider.md).
- The Models header of the provider card gets a **Fetch models** button next to **Add model**.
- Automatic offer: when the card shows a provider that has a Base URL and **no models**, it runs
  discovery once on its own. It runs again when the Base URL, API format or API key the card shows
  changes (debounced 500 ms), and only while the provider still has no models. A provider that already
  has models never probes on its own; the button is the way to refresh.
- Result line under the header (only when discovery found models that are not in the provider yet):
  "Found N models on this server." with a **Choose** button. No line when nothing new was found or the
  request failed during an automatic run (silent: an automatic probe must not show errors for a half
  typed address).
- **Fetch models** (manual) opens the picker dialog directly. While loading it shows a spinner; on
  failure it shows "Could not load models: <reason>" with a Retry button.
- Picker dialog: one row per discovered model: checkbox, id, the server's display name when it differs
  from the id, and the context length when known. Models already in the provider are shown checked and
  disabled with an "Added" tag. A "Select all" toggle covers the selectable rows. **Add selected**
  adds the checked new models in server order, one at a time. A failure stops, shows the error and keeps
  the dialog open; running it again adds only what is still missing (the plan is computed from the
  provider's current models, so it is idempotent). While a batch is adding, the dialog cannot be
  closed (Escape, outside click, close button), so a later failure stays visible. While a fetch is
  running, Add selected is hidden: the previous list is not on screen and must not be added.
- A discovered model is added with `useRecommendedConfig: true` (smart rule: the catalog still fills
  known models) and, when the server reported it, `properties.contextWindow`. Nothing else is guessed.
- Discovery never removes or edits models.

## Discovery (host RPC)

`IProviderSettingsService.discoverProviderModels({ apiType, baseUrl, apiKey? })` →
`{ ok: true, models: DiscoveredProviderModel[] } | { ok: false, error: string }`, where
`DiscoveredProviderModel = { id, name?, contextWindow? }`.

- Read-only; never writes settings or files. Runs on the host's services assembly with Node `fetch`, like
  `detectOllama`, so a remote workspace's call reaches the host that owns the workspace. The UI resolves
  the service for the Settings workspace target (`useWorkspaceServices`), not the local Host that
  Settings uses for provider mutations. A change of workspace host drops the current result and any request in
  flight, like a change of address.
- The renderer passes the values the card currently shows (the draft), so discovery works before the
  connection fields are saved.
- Address: an http(s) URL. An address without a scheme is read as `http://` only for a loopback host
  (`localhost`, `127.x.x.x`, `[::1]`); any other address without a scheme is `invalid address`, so a key
  is never sent in plain text to a remote host the user did not mark as `http://`.
- Request: `GET <baseUrl without trailing slashes>/models`, timeout 5 s per request,
  `accept: application/json`, redirects refused (a cross-origin redirect would carry `x-api-key`).
- Pagination (Anthropic shape): while a page has `has_more: true` and a string `last_id`, the next page
  is `GET .../models?after_id=<last_id>&limit=1000`, at most 10 pages; the lists are joined in order.
  A list that still has more after 10 pages is `too many models`, never a partial list.
  - `openai-chat-completions` and `openai-responses`: `Authorization: Bearer <apiKey>` when a key is given.
  - `anthropic-messages`: `x-api-key: <apiKey>` and `Authorization: Bearer <apiKey>` when a key is
    given, plus `anthropic-version: 2023-06-01`.
- Response: the array under `data` (OpenAI and Anthropic shape) or `models`. Each entry needs a non-blank
  string `id` (Ollama-style entries with only `name` or `model` use that as the id). `name` is `name` or
  `display_name` when it is a non-blank string different from the id. `contextWindow` is the first
  positive integer among `context_length`, `context_window`, `max_model_len`, `max_context_length`,
  `meta.n_ctx`, `top_provider.context_length`. Duplicate ids keep the first entry; order is the
  server's.
- Errors: `invalid address` (not an http(s) URL), `HTTP <status>`, `timed out`, a network error code
  (`ECONNREFUSED` ...), `invalid response` (not JSON or no model array), `too many models`, and `request failed` for any
  other error. A raw error message is never returned or logged: fetch puts header values, the key
  included, into some messages.
- Logging: `info` once per call with ok/model count or the error. Never the address or the key.

## Ownership and order

```
card draft (baseUrl, apiType, apiKey) ──► useProviderModelDiscovery (UI hook, newest response wins)
      │                                         │ discoverProviderModels RPC (read-only, host)
      ▼                                         ▼
 picker dialog ── Add selected ──► addPersonalModel(providerId, id, config, true)   (existing write path)
```

The hook keeps only the newest response: a response for an older input (address edited since) is
dropped. The provider view stays the only owner of the model list; the hook only holds the last
discovery result.

## Acceptance

- Unit (services): headers per API type, URL join with and without trailing slash, parsing of OpenAI,
  Anthropic, llama-swap (`context_length`, `meta.n_ctx`), vLLM (`max_model_len`) and Ollama-style
  shapes, duplicate ids, every error class, no key or address in logs.
- Unit (UI): the add plan skips present models and keeps server order; config carries `contextWindow`
  only when known; the automatic offer runs only for an empty provider with a Base URL.
- Manual: a llama-swap provider at `http://127.0.0.1:9999/v1` lists its models and adds the chosen ones.
