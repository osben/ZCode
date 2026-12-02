//! Fork (specs/fork-rust-compaction-context-order.md): the announcements a compaction with a kept tail places before the
//! summary, and the commit order that carries them.

use rust_cli_base::sync::LockUnpoisoned;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::compaction::{CompactResult, PostCompactContext};
use rust_cli_kernel_api::ids::{AgentId, MessageId};
use rust_cli_kernel_api::message::{AttachmentMessage, CompactTrigger, Message};
use rust_cli_kernel_api::orchestration::{ContextRequest, OrchestrationError};
use rust_cli_kernel_api::testing::{FakeTool, ListTools};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::engine::Engine;
use crate::test_support::{
    FakeFileStates, Reply, ScriptedRunner, human, ports_with_files, request, tool_round,
};

/// Records what it is asked for (the kept count and the boundary id) and answers with one rule-files announcement.
#[derive(Default)]
struct Leading(Mutex<Vec<(usize, MessageId)>>);

#[async_trait]
impl PostCompactContext for Leading {
    async fn post_compact(
        &self,
        _request: ContextRequest,
        _kept: &[Message],
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        Ok(Vec::new())
    }

    async fn leading(
        &self,
        _request: ContextRequest,
        kept: &[Message],
        boundary: &MessageId,
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        self.0
            .lock_unpoisoned()
            .push((kept.len(), boundary.clone()));
        Ok(vec![AttachmentMessage {
            id: MessageId::new("msg_rules"),
            source: "instructions".to_owned(),
            text: "<system-reminder>\nrules\n</system-reminder>".to_owned(),
            data: Value::Null,
        }])
    }
}

async fn compact(trigger: CompactTrigger, agent: Option<AgentId>) -> (CompactResult, Arc<Leading>) {
    let runner = ScriptedRunner::new(vec![Reply::Text("<summary>S</summary>".to_owned())]);
    let read = Arc::new(FakeTool::new("Read", true, "1\talpha"));
    let mut ports = ports_with_files(
        runner,
        Arc::new(ListTools(vec![read])),
        FakeFileStates::with(&["/Users/dev/project/a.txt"]),
    );
    let leading = Arc::new(Leading::default());
    ports.context = leading.clone();
    let mut history = vec![human("u1", "go")];
    history.extend(tool_round(1, "Read", "/Users/dev/project/a.txt"));
    history.push(human("u2", "next"));
    let mut request = request(history, trigger);
    request.agent = agent;
    let result = Engine { ports: &ports }
        .run(&request, true, &CancellationToken::new(), None)
        .await
        .unwrap();
    (result, leading)
}

/// A compaction that keeps a tail asks for the announcements with the id of the boundary it commits, and
/// `into_messages` puts them between the boundary and the summary.
#[tokio::test]
async fn a_kept_tail_brings_the_announcements_before_the_summary() {
    let (result, leading) = compact(CompactTrigger::Reactive, None).await;
    assert!(result.boundary.preserved.is_some());
    {
        let calls = leading.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, 1);
        assert_eq!(calls[0].1, result.boundary.id);
    }
    assert_eq!(result.leading.len(), 1);
    let summary = result.summary.id.as_str().to_owned();
    let ids: Vec<String> = result
        .into_messages()
        .iter()
        .map(|message| message.id().as_str().to_owned())
        .collect();
    assert_eq!(ids[1], "msg_rules");
    assert_eq!(ids[2], summary);
}

/// Nothing is kept for a manual compaction, so the next step announces after the summary as before; a subagent's
/// compaction has no such announcements either.
#[tokio::test]
async fn no_kept_tail_or_a_subagent_gets_no_announcements_before_the_summary() {
    let (result, leading) = compact(CompactTrigger::Manual, None).await;
    assert!(result.boundary.preserved.is_none());
    assert!(result.leading.is_empty());
    assert!(leading.0.lock().unwrap().is_empty());

    let (result, leading) = compact(CompactTrigger::Reactive, Some(AgentId::new("agent_1"))).await;
    assert!(result.leading.is_empty());
    assert!(leading.0.lock().unwrap().is_empty());
}
