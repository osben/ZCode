# zcode-rs: hook request id, artifact refs and attachment summary

Follow-up to `specs/fork-rust-hook-blocked-prompt-inputs.md`, section 2 ("Known differences left"). Same Node-compatible
hook stdin (`createCompatibleHookStdin`, `core/src/hooks/configured-runner-input.ts`), same scope: only the app-server's
Node-compatible path (`node_desktop`) changes. The Claude Code input, HTTP hooks and prompt hooks do not. Status: built.

## 1. PermissionRequest `requestId`

Node (`tool/executor/permission-flow.ts`): `const requestId = "perm_" + crypto.randomUUID()` is made once per approval
attempt, before anything runs. The same id goes to the permission broker request, to `emitPermissionRequested` (the
`PermissionRequested` event the desktop answers by that id) and to `runPermissionRequestHooks`, whose input carries it as
`requestId`. A PermissionRequest hook rewrite that asks again (`rewrite`, `permission-flow.ts`) ends the attempt and the
next attempt makes a new id.

Rust before: the pipeline ran the PermissionRequest hooks first (D10: hooks decide before the user is asked), and the
session actor minted the interaction id later, when it registered the ask (`Actor::ask`). The hook input had no
`requestId`.

Rust now, one owner for the id per ask:

- `NodeHookFields::request_id` (kernel-api `hooks.rs`) carries it to `hooks/src/input.rs`, which writes `requestId` for
  PermissionRequest.
- `InteractionRequest::Permission` has a new optional `interaction` field (kernel-api `orchestration.rs`), the id the
  ask is registered under. `InteractionRequest::preset_interaction()` reads it.
- `Pipeline::ask` mints the id from `Ids::interaction()` before the hooks run, only under `node_hooks` and only when an
  id source is set (`Pipeline::with_interaction_ids`, wired in `runtime/src/assemble.rs` when `node_desktop`). It puts the
  id on the hook event and presets it on the request that `prompt` sends.
- Every owner that registers a permission ask uses a preset id instead of minting: the session actor (`turn_interact.rs`
  `Actor::ask`) and the closed-session registry (`detached.rs`). A subagent's sink forwards the request unchanged
  (`agents/src/child.rs`), so the parent registers it under the same id.
- Without a preset (ACP asks, questions and plan approvals, a pipeline without the id source, the Claude Code path) the
  actor mints the id as before. That is the only other minting site and it never sees a request that has an id.
- A once-only ask (guarded dangerous command) runs no PermissionRequest hook, so it gets no preset. The second ask after
  a hook rewrote the input (`recheck`) also gets none: it is a new attempt, as in Node.
- Id format: Rust keeps its own prefix (`interaction_<uuid>`), Node's is `perm_<uuid>`. The format is opaque to the
  desktop, which only matches the id between the event and its answer.

Order of the two events for one ask: Node registers the broker request, publishes `PermissionRequested`, and races the
hooks against the user. Rust runs the hooks first and registers afterwards, so a hook that allows or denies never shows
the dialog. That order is unchanged. The id is the same one in both.

Tests: `tools/src/pipeline_hook_tests.rs` `the_permission_request_hook_sees_the_id_of_the_ask_it_precedes` (hook id equals
the preset on the request; none without the source, none off Node hooks), `session/src/grant_mode_tests.rs`
`a_preset_id_is_the_id_the_ask_is_registered_under`, `hooks/src/input_tests.rs`
`node_input_carries_the_stop_count_the_permission_reason_and_the_attachments` and
`the_node_only_inputs_are_not_sent_on_other_events_or_in_the_claude_code_input`.

## 2. PostToolUse `artifactRefs`

Node (`tool/executor/call-runner.ts`): `serializeOutput` runs before the post hook. Its `artifactPath` is
`artifact?.path ?? artifact?.uri ?? findArtifactPath(output)` (`result-serialization.ts`): the artifact the result budget
persisted, else the first of `persistedOutputPath`, `rawOutputPath`, `artifactPath`, `outputPath` on the output.
`runPostToolUseHooks` passes it as `artifactRefs: [artifactPath]`. The hook still receives the raw `output`.

Two cases were missing in Rust:

1. The budget artifact. Rust persisted it after the PostToolUse hook (`budget::apply`), so the hook could not name it.
   Now, under `node_hooks`, `Pipeline::call` applies the budget first (`budget::apply_located`, which also returns the
   `zcode-artifact://` URI of what it persisted), puts that URI in `artifactRefs` (it wins over a display path, as in
   Node), and sends the hook the raw output as before. The budgeted result is what the model gets, so the artifact is
   written once. Rust has no local file path for an artifact, so the URI stands where Node's `path ?? uri` has the URI
   fallback.
   Order dependency checked: the persisted text only depends on the output and the budget, not on hook results. The one
   hook result that changes the output is `updated_tool_output` (Claude Code style hooks). If a hook rewrites the output,
   the budget is applied to the rewrite, as before, and the artifact from the first run stays unreferenced. Node has no
   output rewrite in the executor, so under Node hooks this is rare. Without `node_hooks` the order is unchanged (hook,
   then budget).
2. A backgrounded Bash result. Node's `toBackgroundedBashOutput` sets `rawOutputPath` and `persistedOutputPath` to the
   task's output file for every background start (explicit `run_in_background`, timeout moved, user moved). Rust has no
   such key on a content-block result. Under `node_desktop` a backgrounded Bash result now carries a display of kind
   `hook_only` with `outputPath` (`BashTool::backgrounded`). `with_artifact_refs` reads it like any display path, and
   `Pipeline::call` drops that display right after the hook (`drop_hook_only_display`), so the App, the stored result and
   the projection never see it. Node has no display for a backgrounded result (`createBashResultDisplay` returns
   `undefined`), so the user-visible result is unchanged.

Tests: `pipeline_hook_tests.rs` `under_node_hooks_the_post_tool_use_names_the_budget_artifact`,
`a_hook_only_display_reaches_the_hook_and_not_the_result`; `bash_tests.rs`
`a_backgrounded_desktop_result_names_its_output_file_for_the_hook`.

## 3. UserPromptSubmit `attachmentsSummary`

Node builds the line from `TurnState.attachments`, which the desktop path maps from the App's `AttachmentRef` with
`mapAttachmentRef` (`zcode-protocol-v4/commands/attachment-refs.ts`). Reading that mapping showed the earlier rule was
wrong for URI refs: an image, video or PDF URI ref is `{ content: ref, path: ref.fileName }`, and the summary prefers
`path`, so the line shows the file name, not `inline:<length of the URI>`. Rust now follows the mapping
(`session/src/hooks.rs` `attachments_summary`):

| App ref                                                | Node attachment                              | Line                                           |
| ------------------------------------------------------ | -------------------------------------------- | ---------------------------------------------- |
| local path (no `scheme://`)                            | `path` = the path                            | `<n>:<type>:<path>`                            |
| URI ref, image, video or PDF                           | `content` = URI, `path` = file name          | `<n>:<type>:<file name>`                       |
| URI ref, text material (topic history, clipboard text) | `content` = URI, type `file`                 | `<n>:file:inline:<UTF-16 length of URI> chars` |
| URI ref, other file, at most 64 KiB                    | `content` = decoded text, `path` = file name | `<n>:file:<file name>`                         |
| URI ref, other file, over 64 KiB                       | only display metadata                        | `<n>:file`                                     |
| no ref (not sent by the App), stored copy only         | n/a                                          | `<n>:<type>:inline:<length of stored URI>`     |

The scheme test is Node's `^[a-zA-Z][a-zA-Z\d+.-]*://`. A file name of an empty string takes the next rule (Node's
`path` is falsy then).

This also settles the "web-remote artifact URI length" gap from the earlier spec: for the types that matter the line no
longer shows a URI length at all, and the one case that still does (text material) uses the URI the App sent, which is
what Node's summary reads (it runs on the attachments before they are resolved).

Not done, no Rust data source:

- Node's `url` attachment type (`resolveTurnAttachment`, a `resource_link`). The App's `AttachmentRef` has no URL kind
  and `protocol-zcode` never builds one, so no Rust input can be a `url` attachment.
- TUI pasted `Image` and `Video` blocks. Node's TUI sends image data URLs as `content`, but the Node-compatible hook
  stdin is only built for the desktop app-server, which sends `File` blocks. The Rust TUI does not use that stdin.
- A text file over 64 KiB that fails to decode (Node: `{ type: "file" }`, line `<n>:file`). Rust does not decode it at
  hook time. A file at most 64 KiB that does not decode as text would show `<n>:file` in Node and `<n>:file:<name>` here.

Test: `session/src/hooks_tests.rs` `the_attachments_summary_follows_node` (every row of the table);
`the_prompt_event_carries_the_attachments_summary` is unchanged.

## Not verified

Node itself was not run. Expected values come from the Node source in this repository (named above). The id format and
the URI value of `artifactRefs` differ from Node's by design (see sections 1 and 2).
