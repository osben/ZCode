# Rust agent: upstream 4.1.2 PDF reference, tool wording, SendMessage texts

Scope: items R5, R6 and R7 of the 4.1.2 binary diff plan. Evidence is the 4.1.2 CLI bundle
(`raw/b-glm/zcode.cjs`) against 4.0.0 (`raw/a-glm/zcode.cjs`). Upstream source is not published, so this
spec quotes the bundle.

## R5: PDF attachments over 10 pages

### What 4.1.2 does

Functions (bundle names): `isPdfOverWholeInputPageLimit`, `createPdfPageLimitReferenceText`,
`canReadPdfPageLimitReference`, `readPdfAttachmentPageCount`, `projectMessagesForInputFormat`.

- A user content block of type `file`, media type `application/pdf`, with a data URL and a page count above 10
  (`source.pageCount > 10`) is replaced when the request is built, if the model reads PDF pages
  (`supportsPdf` and the model does not reject `pages`) and the file has no path or the path ends in `.pdf`.
- The replacement is a text block:
  `PDF file: <path or name> (<N> pages, <size>). This PDF is too large to read all at once. You MUST use the Read tool with the pages parameter to read specific page ranges (e.g., pages: "1-5"). Do NOT call Read without the pages parameter or it will fail. Start by reading the first few pages to understand the structure, then read more as needed. Maximum 20 pages per request.`
- Page count comes from a `pdfDocumentPort.getPageCount` (pdfinfo). When it is unavailable or fails, the log line
  is `PDF attachment page count unavailable; the PDF will be sent whole`: the PDF stays a document block.

### What Rust does today

Rust never forwards a user-attached PDF to the model as a media block:

- `protocol-zcode/src/attachments.rs` `inline_form` returns `None` for `application/pdf` and for `video/*`
  (video has its own reader, PDF has none), and `path_reference` returns `None` for PDF.
- `body` then yields `AttachedBody::Omitted`, which `kernel-api/src/prompt_attachment.rs` `blocks` renders as the
  metadata-only note. There is no `AttachedBody` variant that carries a PDF.
- PDFs reach the model only through the Read tool (`tools/src/read_pdf.rs`), which already requires `pages` above
  10 pages. Mentions (`@file.pdf`) already give the same reference text for a PDF estimated above 10 pages
  (`tools/src/mentions.rs` `pdf_reference`).

### Decision

Skipped. The 4.1.2 projection rewrites a block Rust never builds, so there is nothing to threshold. Adding page
counting at attachment ingest would also invent a behavior 4.1.2 does not have for PDFs of 10 pages or fewer
(Rust sends them as the metadata note, not as a document). Forwarding PDFs as media is a separate feature
and is not part of this change.

## R6: wording

Each row: 4.1.2 text, Rust location, action.

| Item                                    | 4.1.2 text (added)                                                                                                                                                                                                                                                                           | Rust location                                                                      | Action                                                                                                                                |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| Bash background                         | `... No \`&\` needed. You will be notified when it exits \u2014 do not poll its output file while waiting. Foreground \`sleep\` of N seconds or more is blocked; ...`                                                                                                                        | `prompts/tools/Bash.json`, anchor `MONITOR_ANCHOR` in `tools/src/bash_settings.rs` | add the sentence after `No \`&\` needed.`; the Monitor sentence now follows it                                                        |
| ResumeWorkflowRun                       | `- The resumed run is backgrounded: you will be notified with the final output when it completes. Do not poll it; continue with other work, or end your turn if the user asked you to wait.`                                                                                                 | not edited (generated file)                                                        | unchanged, see "Generated descriptions and shared skill"                                                                              |
| GetWorkflowRun                          | `- This is an instant snapshot and never waits. To wait for a run THIS session started, end your turn: its completion notification wakes you. GetWorkflowRun is the right tool when you need the state now, or when the run belongs to another session (its notification never comes here).` | not edited (generated file)                                                        | unchanged, see "Generated descriptions and shared skill"                                                                              |
| Run started / resumed / amended results | `It is still running \u2014 you will be notified with the final output when it completes. Do not poll it; continue with other work, or end your turn if the user asked you to wait.`                                                                                                         | `workflow_create.rs`, `workflow_amend.rs`, `workflow_run_tools.rs`                 | replace the 4.0.0 tail (`Do not wait for it or poll it with TaskOutput; continue with other work unless the user asked you to wait.`) |
| Fill hole result                        | `... Do not poll the run; you will be notified when it completes.`                                                                                                                                                                                                                           | `workflow_fill_hole.rs` (was `Do not wait for the run.`)                           | replace                                                                                                                               |
| Stall report                            | the line ends at `Tell the user if they are waiting on it.` (the `TaskOutput with block=false shows its current activity.` sentence is gone)                                                                                                                                                 | `agents/src/stall.rs`, `stall_golden.json`                                         | drop the sentence                                                                                                                     |

The golden file `stall_golden.json` pins the Node 4.0.0 report text; it is updated together with the code.

### Generated descriptions and shared skill

`tools/assets/node_workflow_tools.json` is generated from the fork's Node workflow tools
(`pnpm rust-agent:workflow-tools:check`), which still carry the 4.0.0 text. The GetWorkflowRun and
ResumeWorkflowRun descriptions therefore stay as generated and change when the 4.1.x Node source lands.
The result texts built in Rust (create, amend, resume, fill) are not generated and follow 4.1.2.

The bundled `dynamic-workflows` skill is the Node-owned pack (`apps/zcode-cli/packages/bundled-skills`, found at runtime by
`crates/ext/src/skills/bundled.rs`). 4.1.2 did change it (the TaskOutput bullets around line 776 and the amend
sentence "Do not wait for it or poll it"), but it is shared with Node, so it is kept and moves with the 4.1.x sync.

### Bash backgrounded result

The Bash description says not to poll the output file, while the backgrounded result says "To check interim output, use
Read on that file path." That pair is upstream's: the 4.1.2 bundle keeps the result text unchanged from 4.0.0
(`Command running in background with ID: ... To check interim output, use <Read> on that file path.`). Rust keeps
`bash_output.rs` as is.

### CreateSession `model`

4.1.2 text: `A model id from ListModels, either \`modelId\` or \`providerId/modelId\`. It must match exactly one configured
model. Append \`$<level>\` to use one of that row's \`reasoningLevels\`; without the suffix the model's highest level is
used. Omit the field to use the configured default.`

Skipped. Rust has no CreateSession tool: session creation is an RPC/command (`CreateSession` struct in
`kernel-api`), not a model-facing tool, and `grep CreateSession` over `prompts/` and `tools/assets` finds only the
ListModels description. That description already carries the 4.1.2 sentence (`Append \`$<level>\` to pick a
reasoning level from that row's \`reasoningLevels\``), and `tools/src/model_reference.rs` already parses
`provider/model$level` (`split_level`, unknown level refused with the list of levels). No behavior is missing.

## R7: SendMessage failure texts

New in 4.1.2 (bundle functions around `Ycc` and `bXo`):

- `<agentId> could not take the message right now. Nothing was queued; send it again in a moment. If it has finished by then, SendMessage resumes it with the message.` (running agent whose message sink refuses)
- `<agentId> was stopped before it could take the message. The message was not delivered.` (agent stopped while a resume was starting)

Rust has no counterpart paths: `agents/src/messaging.rs` `send` always enqueues into the agent mailbox
(`Enqueued::Steered`, `AfterStop`), and a stop that races a resume queues the message behind the stop instead of
refusing it. The 4.0.0 text `Cannot resume local agent ... its previous run is still stopping` is also absent in
Rust for the same reason. There is no Rust text that differs from 4.1.2, so nothing is changed.

The parked-agent notification note (`This agent stopped with background work of its own still running. ...`) is
identical in `prompts/agents/notification_note_keepalive.txt`.

## Tests

Existing tests that pin the old text are updated first and fail before the code change:

- `tools/src/bash_tests.rs`, `bash_sleep_tests.rs`, `bash_settings_tests.rs`: Bash description.
- `tools/src/workflow_run_tools_tests.rs`, `workflow_create_tests.rs`: workflow result text.
- `tools/src/workflow_amend_tests.rs`: the amended-run result carries the no-poll, end-your-turn tail and no TaskOutput (new assertions).
- `tools/src/workflow_fill_hole_tests.rs`: fill result tail (new assertion if no test pinned it).
- `agents/src/stall_golden.json` and its test: stall report.
