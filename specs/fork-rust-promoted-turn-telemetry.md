# Rust: telemetry command id of a promoted queue item, and turn admission

## Rule

When `sendQueuedNow` promotes a queued item, the turn it starts reports the queued item's own command id as
`sourceCommandId` in every telemetry fact (`turn.started`, `turn.terminal`, and the rest of the turn's facts).

The kernel restarts the promoted item under a fresh command id (`<sendQueuedNow commandId>:send`), because the item's
own id is already in the kernel's command ledger. That fresh id stays an internal detail of the kernel and the
projection. The Rust telemetry maps it back to the queued item's id when the turn starts.

## Reference

- Node `apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/commands/handlers/queue.ts` (`sendQueuedNow`):
  the promoted turn is started with `inputId: queueItem.sourceCommandId`.
- Host engine `packages/shared/src/conversation-telemetry/conversationTelemetryEngine.ts`: the prompt seed is created
  once, when the renderer's `sendText` for the queued item is acknowledged, and is keyed by that command id
  (`acceptPromptSeed`, `lifecyclesByCommandId`). A promotion creates no new seed. A fact whose `sourceCommandId` has no
  seed is buffered and never reported.

## Before and after

Before: a turn promoted by `sendQueuedNow` carried `<commandId>:send`. The Host found no lifecycle for it, so the
promoted turn produced no `message_completion` and no `agent_step`. Desktop E2E `v4-sendnow` on the Rust runtime
observed `{"send_btn":2,"agent_step":1,"message_completion":1}` where Node reports two completions.

After the command id fix alone the Host reports two completions, but both read `is_first_message: "unknown"` and
`send_mode: "unknown"` (the turn admission below is missing). With both, the promoted turn reports `send_mode: "queued"` and
`is_first_message: "0"`, and the first one `direct` and `1`.

## Turn admission

Node also sends `v4/telemetry/turn-admission` for each turn that runs an input (`conversation-telemetry-facts.ts`
`normalizeTurnAdmission`, `v4-bridge.ts`). It carries `isFirstMessage` and `sendMode` (`queued` when the input was
admitted with delivery `queue`, `direct` for `startNow`), and the Host copies both onto the turn's `message_completion`
(`messageTelemetry.ts` `recordPromptAdmissionTelemetry`: `is_first_message`, `send_mode`; "unknown" when absent).

Rust sent no such notification, so every `message_completion` from the Rust runtime read `is_first_message: "unknown"`
and `send_mode: "unknown"`. The telemetry now builds it when a turn that runs an input starts:

- `isFirstMessage` is true for the first input of the session. A session opened with real inputs in its history
  starts the count there (`Telemetry::seed_inputs`). Node reads the persisted admission sequence; Rust counts inputs
  that started a turn, which agrees for an ordinary session. A background wake turn has no input and no admission.
- `sendMode` is read from the admitted delivery remembered with the input. A promoted item keeps the delivery it was
  queued with (the lookup goes through the queued item's own command id).
- The notification goes out on the same channel and write as the model request metrics, with its own method.

## State owner

The projection (`Projection::remember_promotion`) holds the fresh-to-source mapping, written by the `sendQueuedNow`
handler next to `remember_input`. The telemetry reads it once per `TurnStarted` (`Telemetry::alias_command`) and
drops the entry.

## Acceptance

- `telemetry_tests.rs` `a_promoted_turn_reports_the_queued_items_source_command` and
  `a_turn_admission_names_first_message_and_send_mode`.
- Desktop E2E `queue/conversation-session-v4-sendnow` on the Rust runtime.
