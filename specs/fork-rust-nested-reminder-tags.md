# Rust: nested reminder tags in wrapped mid-turn bodies

## Rule

When the body of a mid-turn input (a typed steer, a coordinator steer, a peer or subagent message) is sent to the model
inside a `<system-reminder>` wrapper, the body's own `<system-reminder` and `</system-reminder` tags are neutralised: the
opening `<` becomes `&lt;`. The match is case-insensitive and needs a word boundary after the name, so `</system-reminder\t>`
counts and `<system-reminders>` does not. The wrapper itself stays one pair.

- The rule applies where the text is wrapped for the user role: the reminder folded into a tool result (a model without
  system turns), the reminder after a user message, and the MCS fallback reminder (a steer right after a text-only reply).
- It does not apply where the text is folded into the run's system message (MCS with a user or tool anchor). That message
  has no wrapper, and Node sends the body as typed there.
- The stored attachment text and the row the user sees keep the body as typed.

## Reference

Node `apps/zcode-cli/packages/core/src/system-reminder/source.ts` `escapeNestedSystemReminderTags`, pattern
`/<\/?system-reminder\b/gi`, replacement `&lt;` plus the tag without its `<`. The desktop E2E helper
`incoming-message-evidence.ts` states it for the wire: a wrapped user-role body has `<(/?system-reminder\b)` replaced by
`&lt;$1`.

## Before

Rust wrote the body into the wrapper as typed. A child's or a parent's mid-turn message that contained
`</system-reminder>` could end the reminder early and make the rest read as an instruction outside it. The desktop case
BG25 (`conversation-session-subagent-respond-to-coordinator`) failed on Rust in the non-MCS tool and text cases for this
reason (the wire carried `</system-reminder>` where Node sends `&lt;/system-reminder>`).

## Owner

`rust_cli_base::reminder::neutralize_nested` (re-exported by `prompts`), called from `query` `normalize.rs` at the two
places that wrap such a body for the user role.

## Acceptance

- `base` `reminder.rs` test `nested_reminder_tags_lose_their_opening_bracket`.
- `query` `normalize_tests.rs` `a_steer_body_cannot_close_the_reminder_it_is_wrapped_in`: tool-result fold, MCS fallback,
  and the unchanged system fold.
- Desktop E2E BG25 non-MCS cases, Rust runtime (box).
