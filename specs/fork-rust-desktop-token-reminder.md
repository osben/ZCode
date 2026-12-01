# Rust desktop agent: total_tokens budget

Status: rule in force from this change.

## Rule

1. The desktop app-server (`Controller::app`, the `node_desktop` profile) sends no `<total_tokens>` text: not the
   system prompt's "Token budget" section, and not the per-step `total_tokens_reminder` attachment. A provider-visible
   `tool_result` therefore carries only the tool's own output.
2. `ContextConfig.token_budget` is the one switch. Its only writer is `Controller.token_budget` in
   `crates/cli/src/assemble/mod.rs`; the app-server sets it to `false`. The TUI and `-p` keep `true` (unchanged).
3. No second gate: nothing downstream (`reminder_fold`, `query/normalize`) looks at the budget. With the switch off no
   attachment exists, so nothing is folded into the last `tool_result`.

## Evidence

- Node 3.18.x always sent the budget (`context/builder.ts` `buildTotalTokensSection()` with no argument). #589 (06873c198,
  2026-11-19) turned the Rust app-server on to match it.
- The 4.0.0 sync (a4b444514, 2026-11-23, merged as #633) changed Node: `buildTotalTokensSection(this.config.totalTokensReminder === true)`,
  default off, opt-in through the app setting `totalTokensReminderEnabled` (default `false`, `validationAppSettings.ts`) or the CLI
  option `--total-tokens-reminder on`. The desktop E2E `goals/conversation-session-total-tokens-reminder` (TT01-TT10)
  asserts that no request holds `<total_tokens>` by default.
- Rust kept sending it. The gate at 9c4b95860 found the extra
  `<system-reminder><total_tokens>N tokens left</total_tokens></system-reminder>` appended to the provider-visible
  `tool_result` in v4-permission, running-send-now (twice) and bash-direct-output.

## Not covered

The Host setting `totalTokensReminderEnabled` (and the TUI/`-p` default) is not read by the Rust app-server: with the setting on,
Node sends the budget and Rust still does not. Reading it needs the per-session path of `session/requestRuntimePreferences`
(`protocol-zcode/src/subagent_config.rs`), as the memory switch does. Follow-up.

## Tests

- `crates/cli/src/assemble/mod_tests.rs`: `the_desktop_composition_sends_no_total_tokens_budget`.
- `crates/context/src/lib_tests.rs`: `without_the_token_budget_a_tool_result_step_adds_no_reminder` (history ends in a tool
  result, the step Node's reminder used to follow).
