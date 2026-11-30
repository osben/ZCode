# Off-peak task creation from the Automations form

## Background

The Automations form (`OffPeakEditView`) creates an off-peak task from a project. Its submit always
sends `projectId` (the form cannot submit without a selected project). The OffPeakCreate tool path
sends only `workspacePath` and has no `projectId`.

A desktop E2E run on the Linux box (2026-11-30) showed `off-peak-task.createTask OK (ok:false)` in
0.2-0.3 ms for the form path, no ticket request, and no row in `tasks-index.sqlite`.

## Cause (confirmed by reading the wiring, not yet by a box rerun)

`OffPeakTaskService.createTask` resolves the execution directory of a `projectId` through the
injected `prepareProjectExecution`. Without it the service throws `project.creation-unavailable`,
which is reported as `client_validation` and the UI stays on the form with a toast.

`createLocalServices` (`packages/services/src/node.ts`) built `OffPeakTaskService` without that
dependency. Upstream passes it. The fork's first commit on top of upstream 3.16.2 (`a6cfcca1c`)
removed the line from the constructor call, so every form creation has failed since then. The tool
path skips the branch, which is why it kept working.

## Rules

- Owner: `ProjectService.prepareSession` resolves the project directories. `createLocalServices`
  owns the wiring and passes the same `prepareProjectExecution` closure it gives the automation
  service.
- `OffPeakTaskServiceDeps.prepareProjectExecution` is required, so an omission is a type error.
- Event order in `createTask`: validate params, resolve the model selection, prepare the project
  execution snapshot (only with `projectId`), check the bound session, take the ticket, persist.
  A project that cannot be prepared fails with `client_validation` before any ticket is taken.
- The persisted task carries the frozen snapshot (`projectId`, `hostId`, `workspacePath`,
  `workspaceIdentity`, `additionalDirectories`).

## Acceptance

- Unit: `packages/services/test/offPeakTaskServiceProjectExecution.test.ts` (fork manifest).
- Type: `pnpm typecheck` fails if the dependency is not wired.
- E2E (box): the four off-peak specs create a row after form submit.

## E2E harness notes

- `resolveMochaTimeout` is an explicit per-spec allowlist (the outer Mocha timer cannot be lifted by
  `this.timeout` in the case). The subagent-inheritance and team-plan specs wait up to 180 s inside
  the case, so they are listed with 5 minutes.
- The team-plan spec waits for `getCodingPlanSupport` to report supported after the connection
  switch before it creates the task.
