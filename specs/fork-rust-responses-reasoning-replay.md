# zcode-rs: replay OpenAI Responses reasoning items (fork)

Status: implemented 2026-12-02. Follows [fork-chatgpt-live-model-catalog.md](fork-chatgpt-live-model-catalog.md)
rule 20, which left this out. Runtime context: [fork-rust-chatgpt-plan.md](fork-rust-chatgpt-plan.md).

## Problem (2026-12-02)

Both runtimes send `store: false` and `include: ["reasoning.encrypted_content"]` on OpenAI Responses requests
for reasoning models (verified live with PR 724). The server keeps nothing, so a reasoning item survives into
the next request only if the client sends it back in `input`.

- Node sends it back. The AI SDK stream puts `{openai: {itemId, reasoningEncryptedContent}}` on each reasoning
  part, core stores that as the part's `metadata`, and the upstream transform replays it by item id
  (`toOpenAiResponsesReplayContent` in `apps/zcode-cli/packages/adapters/src/model/transform.ts`).
- zcode-rs drops it. The Responses decoder keeps only the summary text in a `thinking` block, the store writes
  no `metadata.openai`, and the Responses writer skips thinking. Every request after a tool call starts the
  model's reasoning from scratch.

## Sources

- `@ai-sdk/openai` 3.0.65 `convertToOpenAIResponsesInput`, `store: false` with an item id: one input item per id,
  `{"type": "reasoning", "id", "encrypted_content", "summary": [{"type": "summary_text", "text"}]}`. Later parts
  of the same id append their summary text and replace `encrypted_content` when they carry one. An empty text
  adds no summary entry.
- AI SDK stream: `reasoning-start` on `output_item.added` and `reasoning-end` on `output_item.done`, both with
  `providerMetadata.openai = {itemId, reasoningEncryptedContent}` (`null` when absent). A reasoning item with
  an empty summary still produces a reasoning part, so Node stores it with empty text and the metadata.
- Node replay rules: `toOpenAiResponsesReplayContent` (transform.ts), `normalizeOpenAiReasoningHistory` and
  `isOpenAiEncryptedReasoningRejection` (`reasoning-history-normalization.ts`).

## Rules

### Canonical block and storage

1. `ContentBlock::Thinking` gains an optional `openai` field: `item_id` and `encrypted_content` (optional), plus
   an in-memory `origin` (provider and model of the request that produced it, never serialized).
   Blocks without it serialize exactly as before.
2. The store writes a reasoning part with the field as Node does:
   `metadata = {"openai": {"itemId": "<id>", "reasoningEncryptedContent": "<ciphertext>" | null}}`. A thinking
   block that has both a signature and the field is not produced by any decoder; if it occurs, both keys are
   written. Cold read maps `metadata.openai.itemId` (non-empty string) back into the field and takes the
   origin from the record's `providerId` and `modelId`.
3. The headless stream-json writer and the App event mapping list block fields one by one and stay unchanged,
   so they do not carry the field. The App reads Node's stored parts, which carry the same `metadata` from
   either runtime.

### Decoder

4. The Responses decoder keeps the reasoning item's `id` from `output_item.added` (or `.done`). On
   `output_item.done` it opens the thinking block when no summary text arrived but the item has an id, emits one
   new `BlockDelta::OpenAiReasoning { item_id, encrypted_content }` delta, then ends the block. So a reasoning
   item with an empty summary and a ciphertext still yields one thinking block (the common case when no
   reasoning summary is requested).
5. A whole (non-streaming) `response` body goes through the same path.
6. The query assembler applies the delta to the open thinking block and stamps `origin` from the request's
   model selection when it builds the assistant message (rule 1).

### Writer (Responses only)

7. The lowering keeps, per assistant message, the reasoning segments in block order. The Chat Completions
   writer is unchanged: it still joins the reasoning text into `reasoning_content`.
8. Replay filter, as `toOpenAiResponsesReplayContent` with `store: false`:
   - segments without an item id are not sent (no Responses reasoning item exists for them);
   - an item id is kept only when at least one of its segments in this message has a non-empty ciphertext;
     all segments of that id are then kept and merged into one input item, in first-seen position;
   - reasoning that has no text and no tool call after it in the same message is dropped (a reasoning item
     without its following output item is a 400 that would fail every later request).
9. Each kept item is written before the message's text and function calls, as
   `{"type": "reasoning", "id", "encrypted_content", "summary": [...]}` with the AI SDK key order. Summary
   entries come from the non-empty segment texts. `encrypted_content` is the last non-empty ciphertext seen.
10. Cross-model rule (Node `removeCrossModelReasoning` for OpenAI ciphertext): the query normalization drops
    the field from a thinking block whose `origin` is known and differs from the request's provider or model.
    Blocks without an origin are kept (Node keeps blocks of messages without provider or model ids). The
    thinking text stays.
11. Not changed: `openai_reasoning_model`, the system prompt role, `store`, `include`, Chat Completions,
    Anthropic Messages.

### Rejection repair

12. A 400 on an OpenAI Responses request whose error names the ciphertext (provider code
    `invalid_encrypted_content`, or the message contains `encrypted content` / `encrypted_content` together with
    `could not be verified` / `has expired`, Node `isOpenAiEncryptedReasoningRejection`) and whose body carries
    reasoning input items is resent once at once with every `reasoning` input item removed. The resend spends
    no retry budget. A second rejection ends the request with the error.
13. The removed item ids are remembered by the model port (`Route.rejected_reasoning` in the model crate's
    transport, one set shared by every clone of the port's route; the CLI builds one port per process), and later
    Responses requests leave them out before encoding. The match reads the error code and the error message only,
    never the rest of the body (a gateway may echo the request input). This is the fork's replacement for Node's persisted `signedReasoningReset`
    marker: after a restart, the first request that carries an old rejected item pays one rejected attempt
    again. Accepted divergence; the marker would need a new stored field shared with Node.

## Event order

```mermaid
sequenceDiagram
  participant S as Responses SSE
  participant D as ResponsesStream (model crate)
  participant A as Assembler (query)
  participant T as Store (node-store)
  participant N as normalize (query)
  participant W as Responses writer
  S->>D: output_item.added {id: rs_1, type: reasoning}
  S->>D: reasoning_summary_text.delta (optional)
  D->>A: BlockStart thinking / BlockDelta Thinking
  S->>D: output_item.done {id, encrypted_content, summary}
  D->>A: BlockDelta OpenAiReasoning {rs_1, ciphertext}, BlockStop
  A->>T: assistant (thinking.openai + origin)
  T->>T: reasoning part metadata.openai {itemId, reasoningEncryptedContent}
  Note over N: next request
  N->>N: drop field when origin != request provider/model
  N->>W: ApiMessage
  W->>W: filter by item id, drop trailing reasoning
  W-->>S: input [..., {type: reasoning, id, encrypted_content, summary}, function_call, ...]
  alt 400 invalid_encrypted_content (rules 12 and 13)
    S-->>W: rejection
    W->>W: strip reasoning items, remember their ids in Route.rejected_reasoning
    W-->>S: same request without reasoning (once, no retry budget)
    Note over W: later requests: leave_out the remembered ids before encoding
  end
```

## Acceptance

- Model crate unit: the decoder turns an item with an empty summary and a ciphertext into a thinking block
  with the field; streamed summary text plus a ciphertext gives one block with both; a whole body does the same.
- Model crate unit: the Responses writer replays an item in the AI SDK shape, merges segments of one id, drops
  items without ciphertext and trailing reasoning, and leaves Chat Completions unchanged.
- Model crate wire suite: a two-request scenario where the second body's `input` carries the first response's
  reasoning item; a rejection (400 `invalid_encrypted_content`) is resent once without reasoning items, and the
  next request leaves the rejected id out; a second rejection ends the request; the ChatGPT plan endpoint replays
  and repairs the same way.
- Query unit: the assembler applies the delta; normalization drops the field on a model or provider switch.
- Store: append writes `metadata.openai` as Node does and hydrate reads it back (round trip), and a Node-shaped
  record hydrates into the field.
