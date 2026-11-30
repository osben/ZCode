//! Fork (slice 3 layer B, specs/fork-rust-automations.md "Background shell commands in the work"): which background
//! commands of the session belong to an off-peak run, and what that does to the run's work, notices and cancel.
//!
//! Node tags every runtime task registered while the run is open with the run's execution. The shell ledger (the
//! executor) owns liveness and ack here, so this actor owns one more fact: the tag. It is written from the ledger
//! itself, with no change to a tool or to the executor's wire types: a turn that carries a run's execution reads the
//! ledger when it launches (the baseline: commands that existed before are not the run's) and adopts every id that is not
//! in the baseline when it reads again (a notice arrives, the turn ends, the run's work is read).

use std::collections::{BTreeMap, BTreeSet};

use rust_cli_kernel_api::agents::OffPeakAgentWork;
use rust_cli_kernel_api::env::Origin;
use rust_cli_kernel_api::env_shell::{BackgroundStatus, BackgroundTask};
use rust_cli_kernel_api::ids::ShellTaskId;

use crate::actor::Actor;
use crate::lane::Waiting;

#[derive(Default)]
pub(crate) struct OffPeakShells {
    /// The run each tagged command belongs to. An entry goes once the ledger no longer lists the command.
    tagged: BTreeMap<ShellTaskId, String>,
    /// While a turn that carries a run's execution runs: that execution and the ledger's ids when the turn launched.
    baseline: Option<(String, BTreeSet<ShellTaskId>)>,
    /// Runs the Host cancelled: a notice that arrives for their work is acked and dropped (Node `offPeakCancelled`).
    cancelled: BTreeSet<String>,
}

impl OffPeakShells {
    /// The tagged commands of `execution`.
    fn of(&self, execution: &str) -> Vec<ShellTaskId> {
        self.tagged
            .iter()
            .filter(|(_, run)| run.as_str() == execution)
            .map(|(task, _)| task.clone())
            .collect()
    }

    pub(crate) fn is_cancelled(&self, execution: &str) -> bool {
        self.cancelled.contains(execution)
    }
}

impl Actor {
    /// The ledger's background commands: running ones, and ended ones whose notice is not acked. None when it cannot be read
    /// (unknown is never "nothing").
    async fn ledger(&self) -> Option<Vec<ShellTaskId>> {
        self.deps
            .machines
            .primary_machine()
            .shell()
            .shell_state(&self.meta.workspace, &self.meta.id)
            .await
            .map(|state| state.background)
            .ok()
    }

    /// A turn that carries run `execution` is about to launch: the commands that exist now are not the run's.
    pub(crate) async fn open_off_peak_baseline(&mut self, execution: &str) {
        let existing = self.ledger().await.unwrap_or_default();
        self.off_peak_shells.baseline =
            Some((execution.to_owned(), existing.into_iter().collect()));
    }

    /// The turn ended: what it started is tagged, and nothing is adopted after it by this turn.
    pub(crate) async fn close_off_peak_baseline(&mut self) {
        if self.off_peak_shells.baseline.is_some() {
            self.adopt_off_peak_shells().await;
            self.off_peak_shells.baseline = None;
        }
    }

    /// Tags every command in the ledger that is not in the baseline of the running turn. The only writer of a tag.
    async fn adopt_off_peak_shells(&mut self) -> Option<Vec<ShellTaskId>> {
        let ledger = self.ledger().await?;
        if let Some((execution, baseline)) = &self.off_peak_shells.baseline {
            for task in &ledger {
                if !baseline.contains(task) {
                    self.off_peak_shells
                        .tagged
                        .entry(task.clone())
                        .or_insert_with(|| execution.clone());
                }
            }
        }
        Some(ledger)
    }

    /// The run a notice's source belongs to (Node stamps the queued command with the source task's `offPeakExecutionId`): an
    /// agent's notice carries it, a command's is looked up in the tags.
    pub(crate) async fn notice_off_peak(&mut self, notice: &Waiting) -> Option<String> {
        match notice {
            Waiting::Agent(notice) => notice.off_peak_execution.clone(),
            Waiting::Shell(notice) => {
                self.adopt_off_peak_shells().await;
                self.off_peak_shells
                    .tagged
                    .get(&notice.notice.task)
                    .cloned()
            }
            Waiting::MonitorEnd { notice, .. } => {
                self.adopt_off_peak_shells().await;
                self.off_peak_shells
                    .tagged
                    .get(&notice.notice.task)
                    .cloned()
            }
            _ => None,
        }
    }

    /// Node `readWork` for the run's commands: a tagged command that is still running, and one that ended whose notice is not
    /// acked yet. A ledger or status read that fails counts as running.
    pub(crate) async fn off_peak_shell_work(&mut self, execution: &str) -> OffPeakAgentWork {
        let ledger = self.adopt_off_peak_shells().await;
        let Some(ledger) = ledger else {
            let running = !self.off_peak_shells.of(execution).is_empty();
            return OffPeakAgentWork {
                running,
                notifying: false,
            };
        };
        self.off_peak_shells
            .tagged
            .retain(|task, _| ledger.contains(task));
        let mut work = OffPeakAgentWork::default();
        let machine = self.deps.machines.primary_machine();
        let background = machine.background();
        for task in self.off_peak_shells.of(execution) {
            let request = BackgroundTask {
                session: self.meta.id.clone(),
                task,
                notify_stop: false,
            };
            match background.background_command(request).await {
                Ok(Some(info)) if info.status == BackgroundStatus::Running => work.running = true,
                // Ended with its notice pending, or acked since the ledger was read: a pending notice is waited for.
                Ok(_) => work.notifying = true,
                Err(_) => work.running = true,
            }
        }
        work
    }

    /// Node `OffPeakRuntimeExecution.cancel` for the session's own state: the run's commands are stopped without a notice,
    /// its queued notices are dropped and acked (an unacked notice would be delivered again when the session opens), and a
    /// notice that arrives later for its work is dropped (`enqueue_notice`).
    pub(crate) async fn off_peak_cancel(&mut self, execution: &str) {
        self.off_peak_shells.cancelled.insert(execution.to_owned());
        self.adopt_off_peak_shells().await;
        let context = self.deps.operations.next(
            self.meta.workspace.environment.clone(),
            Origin::User {
                session: Some(self.meta.id.clone()),
            },
        );
        let machine = self.deps.machines.primary_machine();
        let background = machine.background();
        for task in self.off_peak_shells.of(execution) {
            let request = BackgroundTask {
                session: self.meta.id.clone(),
                task: task.clone(),
                notify_stop: false,
            };
            if let Err(error) = background
                .stop_background_command(context.clone(), request)
                .await
            {
                tracing::warn!(%error, task = %task, "an off-peak command was not stopped");
            }
        }
        for dropped in self.inbox.drop_off_peak(execution) {
            self.ack_notice(&dropped).await;
        }
    }
}
