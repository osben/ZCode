# ChatGPT plan: live model catalog and reasoning levels (fork)

Status: implemented 2026-12-02. Phase 3 of [chatgpt-plan-signin.md](chatgpt-plan-signin.md) ("dynamic
per-account catalog refresh"). Runtime side: [fork-rust-chatgpt-plan.md](fork-rust-chatgpt-plan.md).

## Problem (2026-12-02)

- The fork's ChatGPT plan models carried only `contextWindow`. No `optionSpecs.reasoningLevel`, so the picker
  offered no reasoning level and no `reasoning.effort` went on the wire: the server chose the effort.
- The list was static (7 models). The server already lists `gpt-6.2-sol`, `gpt-6.2-astra`, `gpt-6.1-terra`.
- Rust's ChatGPT shaping removed `include: ["reasoning.encrypted_content"]` for `gpt-6*`: it keeps it only for
  the AI SDK 3.0.65 reasoning models (`o1`, `o3`, `o4-mini`, `gpt-5*`).

## Sources

- OpenAI SIWC docs (models-and-inference): `GET https://api.openai.com/v1/models` with
  `Authorization: Bearer <access token>`. Response: top-level `models` array; keep entries with
  `visibility == "list"` in server order; show `display_name`; send `slug` as `model`. Refresh on account switch.
  The docs name no other fields.
- Codex CLI's catalog (another client, `chatgpt.com/backend-api/codex/models`) carries per model
  `context_window`, `default_reasoning_level` and `supported_reasoning_levels[].effort`. The parser accepts these
  fields when `/v1/models` returns them, and ignores their absence.

## Rules

### Static table (floor)

1. The fork table in `packages/provider-node/src/zcode-builtin-release.ts` and both bundled
   `zcode-builtin.json` files list, in server order: `gpt-6.2-sol`, `gpt-6.2-astra`, `gpt-6.1-terra`,
   `gpt-6.1-sol`, `gpt-6-astra`, `gpt-6-sol`, `gpt-6-luna`, `gpt-5.6-sol`, `gpt-5.6-terra`, `gpt-5.6-luna`.
2. Every model rule has `optionSpecs.reasoningLevel`: `values` `["low", "medium", "high", "xhigh"]`, `map`
   `{"reasoning": {"effort": reasoningLevel}}` (stored multi-line, as every nested bundled map, F98-01), `default` `medium` for `gpt-6-sol`, `gpt-6-luna`,
   `gpt-5.6-terra`, `gpt-5.6-luna`, else `low` (the server's defaults on 2026-12-02). `max` and `ultra` are not in
   the static table: they are offered only when the live catalog lists them for that model, because a level the
   direct route rejects fails every turn (`subscription_sharing_unsupported_capability`, never retried).
3. Context windows: 500000 for `gpt-6.2-sol`, `gpt-6.1-terra`, `gpt-6.1-sol`; 272000 for the rest.
4. The ChatGPT entries are fork-owned. Every decoded catalog (bundled, Active cache, remote download) gets
   its `account:chatgpt-plan` provider rule and model rules replaced by the fork table when they differ from it,
   and the Active cache is rewritten. This replaces the earlier "existing entries win" rule: an Active cache
   written by an older fork build carried the old list without reasoning specs, and kept it.

### Live catalog (Host owns it)

5. Owner: the Desktop Host (`SiwcAuthService`), the only holder of the access token (rule 7 of
   fork-rust-chatgpt-plan.md). Neither the Node worker nor zcode-rs calls `/v1/models`.
6. Fetch per signed-in account: on Host start, after a ChatGPT sign-in or sign-out (`onChatGptPlanSessionChange`),
   and every 6 hours while the Host runs. One fetch per account at a time; a newer trigger while one runs is
   coalesced into one follow-up run.
7. Request: `GET {SIWC_RESOURCE}/models`, bearer from `resolveAccessToken(accountKey)`; on HTTP 401 one retry
   with `forceRefresh: true`. Timeout 15 s. No other headers. The token never appears in logs.
8. Parse: `models` must be an array. Keep objects with a non-empty string `slug` and `visibility == "list"`, in
   server order, first slug wins on duplicates. Per model, optional:
   - `displayName` from `display_name` (non-empty string);
   - `contextWindow` from `context_window` (positive integer);
   - `reasoningLevels` from `supported_reasoning_levels[].effort` (non-empty unique strings, server order);
   - `defaultReasoningLevel` from `default_reasoning_level` when it is one of `reasoningLevels`.
     A response that fails these checks, or that keeps zero models, is a failed fetch.
9. Record: credential key `fork_chatgpt-plan:<accountKey>:models`, value
   `{"version":1,"models":[{"slug":…,"displayName"?,"contextWindow"?,"reasoningLevels"?,"defaultReasoningLevel"?}]}`.
   It is a fork-owned key (`fork_` prefix), next to the account's `oauth:chatgpt:<accountKey>:*` slot; never a
   `setting.json` key. The Host writes it only when the normalized value changed. No timestamps in it, so an
   unchanged catalog never republishes.
10. A failed fetch keeps the previous record and logs `warn` with the account-free reason (`http-<status>`,
    `timeout`, `invalid-shape`, `empty`). It never blocks or fails the provider registry.
11. Every successful fetch logs `info` once per Host process with the model count and the sorted union of field
    names seen on model objects (names only, never values). This is how the real response shape is confirmed.
    A response that fails the parse (`invalid-shape`, `empty`) logs the sorted top-level key names, the field names
    of its first 5 model entries and their distinct `visibility` strings (32 characters at most), nothing else.
12. Sign-out of an account (the account index record removed) deletes its catalog record. A terminal refresh
    failure leaves the record; the account is not listed without tokens, so the record is inert.
13. After a write the Host calls `accountProviderConfigSource.refresh("chatgpt-plan-catalog-changed")`.

### Derivation (Node and Rust, same rules)

14. Input per account: the record from rule 9, parsed with the same checks as rule 8 (unknown fields ignored, an
    unreadable, undecryptable or invalid record counts as absent).
15. Without a record the account's entry is the template, exactly as before.
16. With a record: - `builtinModelIds` of that account's provider rule = the record's slugs, in order; - one model rule per slug: the template model rule for that slug when it exists (cloned), else
    `{enabled: true, properties: {contextWindow: 272000}}`; - `properties.contextWindow` = the record's `contextWindow` when present; - when the record has `reasoningLevels`: `optionSpecs.reasoningLevel` = `{values: reasoningLevels,
default: defaultReasoningLevel, else the template default when it is one of the levels, else none (Node `null`,
Rust omits the key; both fall back to the last level), map: the template map}`; otherwise the cloned
    template spec stays; - template model rules for slugs the record does not list are not cloned for that account.
17. Revision: the record's normalized JSON enters the account's revision input (Node `revisionKey` HMAC input,
    Rust `ChatGptAccount::to_json`), so a changed catalog republishes. `zcodeBuiltinRevision` is unchanged.

### Encrypted reasoning on the wire

18. Node (unchanged, upstream v4.0.0 `withOpenAiResponsesReplayOptions`): for every `openai-responses` provider,
    ChatGPT plan included, `include: ["reasoning.encrypted_content"]` is sent when the reasoning option map wrote
    `reasoning` for this request (AI SDK 3.0.65 adds it too for `o1`, `o3`, `o4-mini`, `gpt-5*`). With rule 2 the
    plan models now have a reasoning map, so `gpt-6*` requests carry `reasoning.effort` and `include`.
19. Rust ChatGPT shaping (fork-rust-chatgpt-plan.md rule 13) keeps `include` when the model is an AI SDK reasoning
    model **or** the option patches wrote `reasoning`, matching Node. `openai_reasoning_model` and the system
    prompt role are unchanged for every provider.
20. Lowering returned reasoning items into the next turn's `input` was out of scope here; zcode-rs now does it
    for every OpenAI Responses provider: [fork-rust-responses-reasoning-replay.md](fork-rust-responses-reasoning-replay.md).

### Desktop Node worker (added 2026-12-02)

Bug found 2026-12-02 while benchmarking: on Desktop the Node agent worker (`zcode-protocol` entrypoint) had
zero ChatGPT plan providers in its registry (`provider_registry.ready` config revision without the `#chatgpt:`
part), so every ChatGPT selection failed with `provider ... is not in the workspace model registry`. The Host
delivered the account (`account:chatgpt-plan:<key>`, entitled), but the worker's own derivation listed no
accounts. Cause (code evidence): `startProcessProviderRegistryRuntime` built its credential store with the
default system cipher, while Desktop credentials use the key held by Main and the worker's other credential
reads go through the Host cipher bridge (`createProtocolCredentialCipher`, "never fall back to the local system
store"). The failed decryption was swallowed by `listAccounts().catch(() => [])`. The worker also ignored the
rule 9 record, so live-only slugs such as `gpt-6-luna` were missing even with accounts. Whether Node ChatGPT ever
worked on Desktop is unknown: the system-cipher store dates back to the fork base (a6cfcca1c), and the
2026-12-02 "Node" check of PR 724 most likely ran on zcode-rs (PR 721 made Rust the default in both apps).

21. On Desktop (not standalone) the worker's ChatGPT derivation reads the shared credential file through the
    Host cipher bridge, the same cipher the entrypoint gives its other credential stores. It never uses the
    system key store. The bridge is created before the registry starts.
22. The Desktop worker never writes credentials: it skips the legacy SIWC migration (the Host owns every
    `oauth:chatgpt:*` write). Its store gets a decrypt-only view of the bridge cipher: no `needsMigration`, so
    reading pre-v2 values never re-encrypts the file, and `encrypt` throws. Standalone keeps its current behavior.
23. The worker derivation reads the rule 9 record per account and applies rules 14 to 17, exactly as the Host
    (same parser `parseChatGptPlanModelCatalogRecord`, the record folded into `revisionKey`). Standalone does too.
24. Before the Host connects the bridge rejects, the derivation degrades to no ChatGPT entries (unchanged
    fail-closed behavior). Every Host account delivery (`syncAccountProviderConfig`) refreshes the registry,
    which re-reads the derived config source, so the entries appear on the first delivery. No timer or retry.

## Event order

```mermaid
sequenceDiagram
  participant H as Host (SiwcAuthService)
  participant O as api.openai.com/v1/models
  participant C as credentials (fork_ record)
  participant A as accountProviderConfigSource
  participant N as Node derivation
  participant R as zcode-rs derive
  Note over H: Host start / sign-in / sign-out / every 6 h
  H->>H: resolveAccessToken(accountKey)
  H->>O: GET /models (Bearer)
  O-->>H: {models:[...]}
  H->>H: parse + normalize (rule 8)
  alt changed
    H->>C: save fork_chatgpt-plan:<key>:models
    H->>A: refresh("chatgpt-plan-catalog-changed")
    A->>N: read: listAccounts() + records → derive, new revision
    N-->>R: account provider config delivered
    R->>C: accounts(): read record → derive
  else unchanged or failed
    Note over H: keep previous record (warn on failure)
  end
```

Desktop Node worker (rules 21 to 24):

```mermaid
sequenceDiagram
  participant W as Node worker registry
  participant B as Host cipher bridge
  participant H as Host
  Note over W: worker start: bridge created, registry starts
  W->>B: decrypt (account index)
  B-->>W: reject (Host not connected yet)
  Note over W: registry without ChatGPT entries
  H->>W: connect, then account provider config (syncAccountProviderConfig)
  W->>W: registryService.refresh("host-account-config")
  W->>B: decrypt index, tokens, scopes, fork_ catalog record
  B->>H: credential cipher request
  H-->>B: plaintext
  B-->>W: values
  Note over W: account:chatgpt-plan:<key> with live slugs, revision has #chatgpt:
```

## Acceptance

- Unit (provider): derivation with a record replaces the model list, applies context and levels, keeps the
  template spec when levels are absent, and changes the revision when the record changes.
- Unit (services): parser keeps only listed models in order, reads optional fields, rejects empty or malformed
  bodies; fetcher retries a 401 once with a forced refresh, writes only on change, keeps the record on failure,
  deletes it on sign-out.
- Unit (provider-node): the fork table has the 10 models with reasoning specs.
- Rust: `accounts()` reads the record; `derive` applies rule 16; ChatGPT shaping keeps `include` when the
  reasoning patch is present and removes it otherwise for non-AI-SDK-reasoning models.
- Live (installed build): the log shows the `/v1/models` field names and model count; the picker lists the
  server's models with their reasoning levels; a turn on a non-default level succeeds.
- Unit (bootstrap, fork test): the Desktop worker registry uses the given cipher, not the system store; with a
  rejecting cipher it has no ChatGPT entries; after the cipher works and a host account sync runs,
  `account:chatgpt-plan:<key>` exists with the record's slugs, including one the template lacks; the Desktop
  worker writes nothing to the credential file.
- Live (Desktop, Node runtime): the worker log shows the `#chatgpt:` revision part and a turn on `gpt-6-luna`
  succeeds without a keychain prompt.
