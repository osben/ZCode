//! 输入能力在会话里的接线（docs/specs/rust-cli/tui-input.md §1.1、§2.2）：普通输入的 `@` 提及在输入之后、UPS
//! 之前产生 attachment；bash 模式记两条人类消息后调模型，被中断时记 caveat、输入与中断消息。

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::message::{ContentBlock, Message};
use rust_cli_kernel_api::session_api::SessionHandle;
use rust_cli_kernel_api::testing::{ScriptedModel, text_response};
use rust_cli_kernel_api::tool::{ToolProgress, ToolUseContext};
use rust_cli_kernel_api::user_input::{BashRun, InputAttachment, UserInputs};
use serde_json::json;
use tokio::sync::mpsc;

use rust_cli_kernel_api::session_api::{Command, Delivery, KernelEvent, TurnOutcome};

use crate::test_support::{Setup, envelope, finished, submit, until};

fn bash(id: &str, line: &str) -> rust_cli_kernel_api::session_api::CommandEnvelope {
    envelope(
        id,
        Command::Bash {
            command: line.to_owned(),
            delivery: Delivery::Queue,
        },
    )
}

/// 每个 `@名字` 给一个 `file` attachment（文字是 `<system-reminder>\nfile 名字\n</system-reminder>`）。
pub(crate) struct FakeInputs;

#[async_trait]
impl UserInputs for FakeInputs {
    async fn mentions(&self, input: &str, _context: ToolUseContext) -> Vec<InputAttachment> {
        input
            .split_whitespace()
            .filter_map(|word| word.strip_prefix('@'))
            .map(|name| InputAttachment {
                source: "file".to_owned(),
                text: format!("<system-reminder>\nfile {name}\n</system-reminder>"),
                data: json!({ "filename": name }),
            })
            .collect()
    }

    async fn bash(
        &self,
        command: &str,
        context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> BashRun {
        match command {
            "slow" => {
                context.cancel.cancelled().await;
                BashRun::Interrupted
            }
            "boom" => BashRun::Failed {
                message: "spawn failed".to_owned(),
            },
            other => BashRun::Completed {
                stdout: format!("ran {other}"),
                stderr: String::new(),
            },
        }
    }
}

fn kinds(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| match message {
            Message::User(user) => match &user.content[..] {
                [ContentBlock::Text { text }] => format!("user:{text}"),
                other => format!("user:{other:?}"),
            },
            Message::Attachment(attachment) => format!("attachment:{}", attachment.source),
            Message::Assistant(_) => "assistant".to_owned(),
            Message::System(_) => "system".to_owned(),
        })
        .collect()
}

#[tokio::test]
async fn mentions_are_committed_after_the_input() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["seen"])]));
    let mut setup = Setup::new(model.clone());
    setup.inputs = Arc::new(FakeInputs);
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built.session.send(submit("c1", "look @a.txt @dir")).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    assert_eq!(
        kinds(&view.messages),
        [
            "user:look @a.txt @dir",
            "attachment:file",
            "attachment:file",
            "assistant"
        ]
    );
    let Message::Attachment(first) = &view.messages[1] else {
        panic!("attachment expected");
    };
    assert_eq!(first.data["filename"], "a.txt");
    // 模型收到 attachment 的文字。
    let request = format!("{:?}", model.requests()[0].messages);
    assert!(request.contains("file a.txt") && request.contains("file dir"));
}

#[tokio::test]
async fn plain_input_without_mentions_adds_nothing() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let mut setup = Setup::new(model);
    setup.inputs = Arc::new(FakeInputs);
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built.session.send(submit("c1", "mail me at a@b.c")).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    assert_eq!(
        kinds(&view.messages),
        ["user:mail me at a@b.c", "assistant"]
    );
}

#[tokio::test]
async fn bash_mode_records_input_and_output_then_queries() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["listed"])]));
    let mut setup = Setup::new(model.clone());
    setup.inputs = Arc::new(FakeInputs);
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built.session.send(bash("c1", "ls")).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    assert_eq!(
        kinds(&view.messages),
        [
            "user:<bash-input>ls</bash-input>",
            "user:<bash-stdout>ran ls</bash-stdout><bash-stderr></bash-stderr>",
            "assistant"
        ]
    );
    let request = format!("{:?}", model.requests()[0].messages);
    assert!(
        request.contains("<bash-stdout>ran ls</bash-stdout>"),
        "{request}"
    );
    // Fork: only the bash input maps to its command (node-store anchors it; the output is a synthetic message).
    assert_eq!(
        view.commands.keys().collect::<Vec<_>>(),
        vec![view.messages[0].id()]
    );
    // 标题写成 `! 命令`。
    assert_eq!(view.meta.title, "! ls");
}

#[tokio::test]
async fn an_interrupted_bash_command_does_not_query() {
    let model = Arc::new(ScriptedModel::new(vec![]));
    let mut setup = Setup::new(model.clone());
    setup.inputs = Arc::new(FakeInputs);
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built.session.send(bash("c1", "slow")).await;
    until(&mut events, |event| {
        matches!(event, KernelEvent::TurnStarted { .. })
    })
    .await;
    built.session.send(envelope("i1", Command::Interrupt)).await;
    let seen = until(&mut events, finished).await;
    assert!(seen.iter().any(|event| matches!(
        event,
        KernelEvent::TurnFinished {
            outcome: TurnOutcome::Interrupted,
            ..
        }
    )));
    let view = built.session.view().await.unwrap();
    let texts = kinds(&view.messages);
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert!(
        texts[0]
            .starts_with("user:<local-command-caveat>The command below was run directly in ZCode")
    );
    assert_eq!(texts[1], "user:<bash-input>slow</bash-input>");
    assert_eq!(texts[2], "user:[Request interrupted by user]");
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn bash_while_running_waits_for_the_turn_to_end() {
    let model = Arc::new(ScriptedModel::new(vec![
        text_response(&["first"]),
        text_response(&["second"]),
    ]));
    let mut setup = Setup::new(model.clone());
    setup.inputs = Arc::new(FakeInputs);
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built.session.send(bash("c1", "slow")).await;
    until(&mut events, |event| {
        matches!(event, KernelEvent::TurnStarted { .. })
    })
    .await;
    built.session.send(bash("c2", "pwd")).await;
    let queued = until(
        &mut events,
        |event| matches!(event, KernelEvent::QueueChanged { items } if !items.is_empty()),
    )
    .await;
    let Some(KernelEvent::QueueChanged { items }) = queued.last() else {
        panic!("queue expected");
    };
    assert_eq!(items[0].text, "<bash-input>pwd</bash-input>");
    built.session.send(envelope("i1", Command::Interrupt)).await;
    until(&mut events, finished).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    let texts = kinds(&view.messages);
    assert!(
        texts.contains(
            &"user:<bash-stdout>ran pwd</bash-stdout><bash-stderr></bash-stderr>".to_owned()
        ),
        "{texts:?}"
    );
}

#[tokio::test]
async fn submitted_content_keeps_its_images_and_queues_while_running() {
    let image = ContentBlock::Image {
        source: rust_cli_kernel_api::message::ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
        },
        name: None,
    };
    let content = vec![
        ContentBlock::Text {
            text: "what is [Image #1]".into(),
        },
        image.clone(),
    ];
    let model = Arc::new(ScriptedModel::new(vec![
        text_response(&["first"]),
        text_response(&["a png"]),
    ]));
    let mut setup = Setup::new(model.clone());
    setup.inputs = Arc::new(FakeInputs);
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built.session.send(bash("c1", "slow")).await;
    until(&mut events, |event| {
        matches!(event, KernelEvent::TurnStarted { .. })
    })
    .await;
    let ack = built
        .session
        .send(envelope(
            "c2",
            Command::SubmitContent {
                content: content.clone(),
                delivery: Delivery::Steer,
            },
        ))
        .await;
    assert!(matches!(
        ack,
        rust_cli_kernel_api::session_api::Ack::Accepted { .. }
    ));
    built.session.send(envelope("i1", Command::Interrupt)).await;
    until(&mut events, finished).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    let user = view
        .messages
        .iter()
        .find_map(|message| match message {
            Message::User(user) if user.content.len() == 2 => Some(user.content.clone()),
            _ => None,
        })
        .expect("the image input");
    assert_eq!(user, content);
    // 带图片的输入不在工具边界并入（D9）：回合结束后单独发，模型收到 image 块。
    let request = format!("{:?}", model.requests().last().unwrap().messages);
    assert!(request.contains("iVBORw0KGgo="), "{request}");
}

/// Fork: an input whose intent carries a shared context ref puts the context text in the model history before the
/// input (Node `turn.ts`), once: the next input with the ref does not add it again. The message is hidden (`Meta`) and
/// carries the stored message's id, which the store does not write again.
#[tokio::test]
async fn an_input_with_a_shared_context_ref_gets_the_context_before_it() {
    use rust_cli_kernel_api::ids::{CommandId, SessionId};
    use rust_cli_kernel_api::message::UserOrigin;
    use rust_cli_kernel_api::session_api::{CommandEnvelope, QueuedKind};
    let model = Arc::new(ScriptedModel::new(vec![
        text_response(&["one"]),
        text_response(&["two"]),
    ]));
    let setup = Setup::new(model.clone());
    let built = setup.build().await;
    built.store.set_shared_context(
        &SessionId::new("sess_1"),
        "ctx-1",
        "msg_sess_1_shared_context",
        "the shared context",
    );
    let with_ref = |id: &str, text: &str| CommandEnvelope {
        id: CommandId::new(id),
        command: Command::SubmitWith {
            intent: Some(Box::new(
                serde_json::from_value(json!({
                    "text": text,
                    "sharedContextRefs": [{"kind": "shared_context_import", "context_id": "ctx-1"}],
                }))
                .unwrap(),
            )),
            kind: QueuedKind::Text,
            text: text.to_owned(),
            content: Vec::new(),
            delivery: Delivery::Queue,
            execution: None,
            behind_held: false,
            lease: None,
        },
    };
    let mut events = built.session.subscribe(Some(0));
    built.session.send(with_ref("c1", "hello")).await;
    until(&mut events, finished).await;
    built.session.send(with_ref("c2", "again")).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    assert_eq!(
        kinds(&view.messages),
        [
            "user:the shared context",
            "user:hello",
            "assistant",
            "user:again",
            "assistant"
        ]
    );
    let Message::User(context) = &view.messages[0] else {
        panic!("user expected");
    };
    assert_eq!(context.id.as_str(), "msg_sess_1_shared_context");
    assert_eq!(
        context.origin,
        UserOrigin::Meta {
            source: "shared_context".to_owned()
        }
    );
    // The model read the context first, and only once.
    let first = format!("{:?}", model.requests()[0].messages);
    assert!(
        first.find("the shared context") < first.find("hello"),
        "{first}"
    );
    let second = format!("{:?}", model.requests()[1].messages);
    assert_eq!(second.matches("the shared context").count(), 1, "{second}");
}

/// Node `turn.ts` throws "shared context content is unavailable" when the context text cannot be read: the turn fails
/// with that message, the model is not called and the input is not stored.
#[tokio::test]
async fn a_turn_whose_shared_context_cannot_be_read_fails() {
    use rust_cli_kernel_api::ids::CommandId;
    use rust_cli_kernel_api::session_api::{CommandEnvelope, QueuedKind};
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["never"])]));
    let built = Setup::new(model.clone()).build().await;
    let mut events = built.session.subscribe(Some(0));
    built
        .session
        .send(CommandEnvelope {
            id: CommandId::new("c1"),
            command: Command::SubmitWith {
                intent: Some(Box::new(
                    serde_json::from_value(json!({
                        "text": "hello",
                        "sharedContextRefs": [{"kind": "shared_context_import", "context_id": "missing"}],
                    }))
                    .unwrap(),
                )),
                kind: QueuedKind::Text,
                text: "hello".to_owned(),
                content: Vec::new(),
                delivery: Delivery::Queue,
                execution: None,
                behind_held: false,
                lease: None,
            },
        })
        .await;
    let seen = until(&mut events, finished).await;
    let outcome = seen.iter().find_map(|event| match event {
        KernelEvent::TurnFinished { outcome, .. } => Some(outcome.clone()),
        _ => None,
    });
    assert!(
        matches!(&outcome, Some(TurnOutcome::Failed { message, .. }) if message == "shared context content is unavailable"),
        "{outcome:?}"
    );
    assert!(model.requests().is_empty());
    assert!(built.session.view().await.unwrap().messages.is_empty());
}
