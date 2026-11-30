//! Node `refreshOffPeakTurnAfterTakeover` rebuilds the context prefix because the harness text depends on the request
//! model. Here the system blocks are built again every round, and the model identity (which lives in the history) is
//! announced at the switch, so the first request on the user's model already carries both.
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::{AttachmentMessage, Message};
use rust_cli_kernel_api::model::{ModelError, ModelSelection, SystemBlock};
use rust_cli_kernel_api::off_peak_ticket::{OffPeakTicketSource, Ticket, TicketSource};
use rust_cli_kernel_api::orchestration::{
    BuiltContext, ContextBuilder, ContextRequest, OrchestrationError,
};
use rust_cli_kernel_api::testing::{ScriptedModel, text_response, tool_use_response};
use serde_json::json;

use crate::RunScope;
use crate::run::tests::{parts, request};

/// A source whose run is the user's from its second poll on.
struct Takeover {
    polls: AtomicUsize,
    user: ModelSelection,
}

#[async_trait]
impl OffPeakTicketSource for Takeover {
    async fn acquire(&self) -> Result<Ticket, ModelError> {
        Ok(Ticket {
            id: "tkt_1".to_owned(),
            auth: None,
        })
    }

    fn refused_as_expired(&self, _provider: &str, _error: &ModelError) -> bool {
        false
    }

    async fn expired(&self, _ticket_id: &str) -> Result<(), ModelError> {
        Ok(())
    }

    fn user_selection(&self) -> Option<ModelSelection> {
        let polls = self.polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (polls > 0).then(|| self.user.clone())
    }
}

/// A context that records the model each round was built for and announces a model identity, as the real assembler does
/// against the history.
#[derive(Default)]
struct IdentityContext {
    built_for: Mutex<Vec<String>>,
}

#[async_trait]
impl ContextBuilder for IdentityContext {
    async fn build(
        &self,
        request: ContextRequest,
        _history: &[Message],
    ) -> Result<BuiltContext, OrchestrationError> {
        self.built_for
            .lock()
            .unwrap()
            .push(request.selection.model.clone());
        Ok(BuiltContext {
            system: vec![SystemBlock {
                text: format!("system for {}", request.selection.model),
                cache_control: None,
            }],
            attachments: Vec::new(),
        })
    }

    async fn model_announcement(
        &self,
        request: ContextRequest,
        _history: &[Message],
    ) -> Result<Option<AttachmentMessage>, OrchestrationError> {
        Ok(Some(AttachmentMessage {
            id: MessageId::new("msg_identity"),
            source: "model_identity".to_owned(),
            text: format!("You are {}", request.selection.model),
            data: json!({"identity": request.selection.model}),
        }))
    }
}

#[tokio::test]
async fn a_takeover_announces_the_new_model_before_its_first_request() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Read", &json!({"file_path": "a"})),
        text_response(&["done"]),
    ]));
    let request = request("go");
    let mut user = rust_cli_kernel_api::testing::selection();
    user.model = "user-model".to_owned();
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    let context = Arc::new(IdentityContext::default());
    let mut parts = parts(model.clone(), Vec::new());
    parts.context = context.clone();
    let mut scope = RunScope::new(&request, sink, parts, Abort::new());
    scope.off_peak_ticket = Some(TicketSource(Arc::new(Takeover {
        polls: AtomicUsize::new(0),
        user: user.clone(),
    })));
    crate::run::run(Arc::new(scope), request).await.unwrap();
    let seen = model.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].selection, user);
    assert_eq!(
        context.built_for.lock().unwrap().last().map(String::as_str),
        Some("user-model"),
        "the second round's system blocks are built for the user's model"
    );
    let announced = seen[1]
        .messages
        .iter()
        .any(|message| format!("{message:?}").contains("You are user-model"));
    assert!(
        announced,
        "the identity of the user's model is in the history of the first request on it"
    );
}
