//! Fork: the OffPeak tools' requests to the desktop Host's off-peak store (Node `offpeak-port.ts` `requestClient`;
//! specs/fork-rust-automations.md, slice 3). Every request carries the owner session's `workspace` ref, and the Host's
//! result is checked against the method's reply schema. A business failure of `offPeak/create` is a reply, not an error.

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::off_peak::{OffPeakError, OffPeakPort};
use serde_json::Value;

use rust_cli_kernel_api::off_peak_ticket::TicketSource;

use crate::context::Context;
use crate::inbound::Inbound;
use crate::off_peak_control::LIFECYCLE;
use crate::off_peak_ticket::{LifecycleSink, RunTickets};

/// Node `OFF_PEAK_CREATE_FROM_OFF_PEAK_RUN_ERROR`.
const CREATE_FROM_OFF_PEAK_RUN: &str =
    "Cannot create an idle-time task while running an idle-time task.";

pub struct HostOffPeak {
    context: Arc<Context>,
}

impl HostOffPeak {
    pub fn new(context: Arc<Context>) -> Self {
        Self { context }
    }
}

/// The run's lifecycle notifications to the Host. Awaited: `ticket_needed` is the only trigger of the Host's renewal,
/// so it must not be dropped when the outbound queue is full.
struct PeerLifecycle {
    context: Arc<Context>,
}

#[async_trait]
impl LifecycleSink for PeerLifecycle {
    async fn send(&self, note: &Value) -> bool {
        self.context.peer.notify(LIFECYCLE, note).await
    }
}

#[async_trait]
impl OffPeakPort for HostOffPeak {
    /// Fork (slice 3 layer B): the ticket source of the open run `execution`, bound to the run's own session.
    fn ticket(&self, _session: &SessionId, execution: &str) -> Option<TicketSource> {
        let owner = self.context.off_peak.open_session(execution)?;
        let sink: Arc<dyn LifecycleSink> = Arc::new(PeerLifecycle {
            context: self.context.clone(),
        });
        Some(TicketSource(Arc::new(RunTickets::new(
            self.context.off_peak.clone(),
            owner,
            execution,
            sink,
        ))))
    }

    fn bind_notice_turn(
        &self,
        session: &SessionId,
        turn: &rust_cli_kernel_api::ids::TurnId,
        execution: &str,
    ) -> Option<rust_cli_kernel_api::off_peak::NoticeTurnBinding> {
        let selection =
            self.context
                .off_peak
                .bind_notice_turn(session.as_str(), turn.as_str(), execution)?;
        let sink: Arc<dyn LifecycleSink> = Arc::new(PeerLifecycle {
            context: self.context.clone(),
        });
        // The turn's own round is the one `bind_notice_turn` retained and `turn_finished` releases, so the source holds none.
        Some(rust_cli_kernel_api::off_peak::NoticeTurnBinding {
            selection,
            ticket: TicketSource(Arc::new(RunTickets::new(
                self.context.off_peak.clone(),
                session.as_str().to_owned(),
                execution,
                sink,
            ))),
        })
    }

    fn child_binding(
        &self,
        session: &SessionId,
    ) -> Option<rust_cli_kernel_api::off_peak::ChildBinding> {
        let choice = self.context.off_peak.bind_child(session.as_str())?;
        let execution = choice.execution.clone();
        let ticket = choice.ticketed.then(|| {
            let sink: Arc<dyn LifecycleSink> = Arc::new(PeerLifecycle {
                context: self.context.clone(),
            });
            TicketSource(Arc::new(
                RunTickets::new(
                    self.context.off_peak.clone(),
                    choice.session,
                    execution.clone(),
                    sink,
                )
                .holding_a_round(),
            ))
        });
        Some(rust_cli_kernel_api::off_peak::ChildBinding {
            execution,
            selection: choice.selection,
            ticket,
        })
    }

    fn bind_title(
        &self,
        session: &SessionId,
        execution: &str,
    ) -> Option<rust_cli_kernel_api::off_peak::TitleBinding> {
        let choice = self
            .context
            .off_peak
            .bind_title(session.as_str(), execution)?;
        let sink: Arc<dyn LifecycleSink> = Arc::new(PeerLifecycle {
            context: self.context.clone(),
        });
        Some(rust_cli_kernel_api::off_peak::TitleBinding {
            selection: choice.selection,
            ticket: TicketSource(Arc::new(
                RunTickets::new(
                    self.context.off_peak.clone(),
                    choice.session,
                    choice.execution,
                    sink,
                )
                .holding_a_round(),
            )),
        })
    }

    fn overrides_child_selection(&self, session: &SessionId) -> bool {
        self.context
            .off_peak
            .overrides_child_selection(session.as_str())
    }

    fn tools_enabled(&self, session: &SessionId) -> bool {
        self.context.off_peak.tools_enabled(session.as_str())
    }

    async fn request(
        &self,
        session: &SessionId,
        method: &str,
        mut params: Value,
    ) -> Result<Value, OffPeakError> {
        // Fail closed before anything is sent: only a method with a reply schema is an off-peak request, and params
        // that are not an object cannot carry the workspace.
        if !matches!(
            method,
            rust_cli_kernel_api::off_peak::CREATE | rust_cli_kernel_api::off_peak::LIST
        ) || !Inbound::get().knows_reply(method)
        {
            return Err(OffPeakError::new(format!(
                "{method} is not an off-peak method"
            )));
        }
        if !self.context.off_peak.tools_enabled(session.as_str()) {
            return Err(OffPeakError::new(
                "The off-peak tools are not enabled for this session",
            ));
        }
        // Node `createProtocolOffPeakPort`: an off-peak run cannot queue more off-peak work. The turn denylist and the
        // tool's own refusal come first; this is the third guard, checked before any request reaches the Host.
        if method == rust_cli_kernel_api::off_peak::CREATE
            && self.context.off_peak.has_open_run(session.as_str())
        {
            return Err(OffPeakError::new(CREATE_FROM_OFF_PEAK_RUN));
        }
        let Some(fields) = params.as_object_mut() else {
            return Err(OffPeakError::new(format!(
                "{method} params must be an object"
            )));
        };
        let workspace = self
            .context
            .workspace_ref(session.as_str())
            .ok_or_else(|| OffPeakError::new("Session workspace is unavailable"))?;
        fields.insert("workspace".to_owned(), workspace);
        let result = self
            .context
            .peer
            .request(method, &params)
            .await
            .map_err(|error| OffPeakError {
                code: Some(error.code),
                message: error.message,
            })?;
        Inbound::get()
            .reply(method, &result)
            .map_err(|error| OffPeakError::new(format!("invalid {method} reply: {error}")))?;
        Ok(result)
    }
}

#[cfg(test)]
#[path = "off_peak_port_tests.rs"]
mod tests;
