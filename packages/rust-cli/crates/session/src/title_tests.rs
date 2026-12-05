//! 会话标题的触发、时序与改名（titles.md §2、§4）：真实的会话 actor 与主循环，脚本模型。
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::stream::{self, BoxStream, StreamExt};
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::message::{StopReason, Usage, UserMessage};
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{ModelError, ModelEvent, ModelPort, ModelRequest, QuerySource};
use rust_cli_kernel_api::session_api::{Command, CommandEnvelope, Delivery, SessionHandle};
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::testing::{MemoryStore, ScriptedModel, text_response};
use tokio::sync::Notify;

use super::*;
use crate::TitleModel;
use crate::test_support::{Setup, envelope, finished, submit, until};

fn titles(model: Arc<dyn ModelPort>) -> Option<TitleModel> {
    Some(TitleModel {
        model,
        directory: None,
        node_prompt: false,
    })
}

fn titled(event: &KernelEvent, expected: &str) -> bool {
    matches!(event, KernelEvent::TitleChanged { title, .. } if title == expected)
}

fn generated(facts: &[Fact]) -> Vec<Fact> {
    facts
        .iter()
        .filter(|fact| matches!(fact, Fact::TitleGenerated { .. }))
        .cloned()
        .collect()
}

/// 标题请求的用量事实（工作线 F73，usage.md §2.1.1）。
fn title_calls(facts: &[Fact]) -> Vec<ModelCall> {
    facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::ModelCalled { call }
                if call.source == QuerySource::Side(SideSource::SessionTitle) =>
            {
                Some(call.clone())
            }
            _ => None,
        })
        .collect()
}

/// 等标题请求的用量事实提交（失败的请求没有界面事件可等）。
async fn until_title_call(store: &MemoryStore) -> ModelCall {
    let session = SessionId::new("sess_1");
    for _ in 0..500 {
        if let Some(call) = title_calls(&store.facts(&session)).pop() {
            return call;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("no usage row for the title request");
}

/// 带用量的文本响应：开头的输入用量，结尾是合并好的累计用量（输入不变、输出 6，query.md §1.10）。
fn with_usage(
    mut events: Vec<Result<ModelEvent, ModelError>>,
) -> Vec<Result<ModelEvent, ModelError>> {
    let started = Usage {
        input_tokens: 20,
        output_tokens: 1,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 4,
    };
    for event in &mut events {
        match event {
            Ok(ModelEvent::MessageStart { usage, .. }) => *usage = started,
            Ok(ModelEvent::MessageDelta { usage, .. }) => {
                *usage = Usage {
                    output_tokens: 6,
                    ..started
                };
            }
            _ => {}
        }
    }
    events
}

#[tokio::test]
async fn the_first_input_title_comes_first_then_the_generated_title() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main.clone());
    setup.titles = titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    let seen = until(&mut events, |event| titled(event, "Hook trust digest")).await;
    let first = seen
        .iter()
        .position(|event| titled(event, "Explain the hook trust digest"))
        .expect("first_input title");
    let done = seen
        .iter()
        .position(|event| titled(event, "Hook trust digest"))
        .unwrap();
    assert!(first < done);
    let facts = generated(
        &built
            .store
            .facts(&rust_cli_kernel_api::ids::SessionId::new("sess_1")),
    );
    let [Fact::TitleGenerated { title, message }] = facts.as_slice() else {
        panic!("one generated title expected: {facts:?}");
    };
    assert_eq!(title, "Hook trust digest");
    assert!(message.is_some());
    assert_eq!(
        built.session.view().await.unwrap().meta.title,
        "Hook trust digest"
    );
    assert_eq!(title_model.requests().len(), 1);
    // 工作线 F64：标题请求与提交这条输入的回合是同一个 `options.run`（每请求头的 `x-query-id`，model.md §2.4）。
    let turn = main.requests()[0].options.run.clone();
    assert!(turn.is_some());
    assert_eq!(title_model.requests()[0].options.run, turn);
}

#[tokio::test]
async fn short_inputs_and_later_turns_do_not_generate() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["a"]),
        text_response(&["b"]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(Vec::new()));
    let mut setup = Setup::new(main);
    setup.titles = titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "hi")).await;
    let seen = until(&mut events, finished).await;
    assert!(seen.iter().any(|event| titled(event, "hi")));
    // 第二个回合即使够长也不生成（每个会话只在首个回合尝试一次）。
    built
        .session
        .send(submit("c2", "now a much longer second message"))
        .await;
    until(&mut events, finished).await;
    assert!(title_model.requests().is_empty());

    // 已有 user 消息的会话（resume）不生成。
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["c"])]));
    let mut setup = Setup::new(main);
    setup.titles = titles(title_model.clone());
    setup.messages = vec![Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("msg_old"),
        content: vec![ContentBlock::Text {
            text: "earlier".to_owned(),
        }],
        origin: UserOrigin::Human,
    })];
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c3", "a long enough follow up message"))
        .await;
    until(&mut events, finished).await;
    assert!(title_model.requests().is_empty());
}

/// 等放行才回复的标题模型。
struct Gated {
    open: Arc<Notify>,
    served: Arc<AtomicUsize>,
}

impl ModelPort for Gated {
    fn stream(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        let (open, served) = (self.open.clone(), self.served.clone());
        stream::once(async move {
            open.notified().await;
            served.fetch_add(1, Ordering::SeqCst);
            stream::iter(text_response(&["Generated name"]))
        })
        .flatten()
        .boxed()
    }
}

#[tokio::test]
async fn a_rename_before_the_title_arrives_wins() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let open = Arc::new(Notify::new());
    let served = Arc::new(AtomicUsize::new(0));
    let mut setup = Setup::new(main);
    setup.titles = titles(Arc::new(Gated {
        open: open.clone(),
        served: served.clone(),
    }));
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "please name this session later"))
        .await;
    until(&mut events, finished).await;
    let ack = built
        .session
        .send(envelope(
            "c2",
            Command::Rename {
                title: "Mine".to_owned(),
            },
        ))
        .await;
    assert!(matches!(
        ack,
        rust_cli_kernel_api::session_api::Ack::Accepted { .. }
    ));
    until(&mut events, |event| titled(event, "Mine")).await;
    open.notify_one();
    while served.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    for _ in 0..20 {
        assert_eq!(built.session.view().await.unwrap().meta.title, "Mine");
    }
    // 丢弃的标题照样写用量行（Node 在请求结束时就写），之后也没有 `TitleGenerated`。
    until_title_call(&built.store).await;
    let facts = built
        .store
        .facts(&rust_cli_kernel_api::ids::SessionId::new("sess_1"));
    assert!(generated(&facts).is_empty());
    assert!(
        facts
            .iter()
            .any(|fact| matches!(fact, Fact::TitleChanged { title } if title == "Mine"))
    );
}

/// Fork (specs/fork-rust-automations.md): `DisableTitleGeneration` also covers a title request already in flight: its
/// result is not applied (the usage row is still written, like a discarded title).
#[tokio::test]
async fn disabling_titles_drops_a_title_already_in_flight() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let open = Arc::new(Notify::new());
    let served = Arc::new(AtomicUsize::new(0));
    let mut setup = Setup::new(main);
    setup.titles = titles(Arc::new(Gated {
        open: open.clone(),
        served: served.clone(),
    }));
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "please name this session later"))
        .await;
    until(&mut events, finished).await;
    let ack = built
        .session
        .send(envelope("c2", Command::DisableTitleGeneration))
        .await;
    assert!(matches!(
        ack,
        rust_cli_kernel_api::session_api::Ack::Accepted { .. }
    ));
    open.notify_one();
    while served.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    until_title_call(&built.store).await;
    let title = built.session.view().await.unwrap().meta.title;
    assert_eq!(title, "please name this session later");
    let facts = built
        .store
        .facts(&rust_cli_kernel_api::ids::SessionId::new("sess_1"));
    assert!(generated(&facts).is_empty());
}

/// 标题请求在请求结束时写一行用量（工作线 F73，usage.md §2.1.1）：单独一批，锚在起标题时的首条输入（标题晚于第二条
/// 输入回来也一样）；没有首字时间；这个 ID 没有消息。
#[tokio::test]
async fn the_title_request_writes_a_usage_row_in_the_prompt_turn() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["one"]),
        text_response(&["two"]),
    ]));
    let open = Arc::new(Notify::new());
    let served = Arc::new(AtomicUsize::new(0));
    let mut setup = Setup::new(main);
    setup.titles = titles(Arc::new(Gated {
        open: open.clone(),
        served,
    }));
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "please name this session later"))
        .await;
    until(&mut events, finished).await;
    built
        .session
        .send(submit("c2", "and here is a second message"))
        .await;
    until(&mut events, finished).await;
    open.notify_one();
    until(&mut events, |event| titled(event, "Generated name")).await;

    let session = SessionId::new("sess_1");
    let facts = built.store.facts(&session);
    let [call] = title_calls(&facts).try_into().expect("one title usage row");
    assert_eq!(call.status, CallStatus::Completed);
    assert_eq!(call.stop_reason, Some(StopReason::EndTurn));
    assert_eq!((call.started_at_ms, call.completed_at_ms), (1_000, 1_000));
    assert_eq!(call.first_token_at_ms, None, "no first token, as in Node");
    assert_eq!((call.tool_calls, call.retries), (0, 0));
    assert!(call.error.is_none());
    assert!(
        !facts.iter().any(|fact| matches!(
            fact,
            Fact::MessageAppended { message } if message.id() == &call.message
        )),
        "the row has no assistant message"
    );
    let prompts: Vec<MessageId> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::MessageAppended {
                message: message @ Message::User(user),
            } if matches!(user.origin, UserOrigin::Human) => Some(message.id().clone()),
            _ => None,
        })
        .collect();
    assert_eq!(prompts.len(), 2);
    // 最后两批：标题的用量（首条输入的轮次）、生成的标题（当前轮，第二条输入）。
    let turns = built.store.batch_turns(&session);
    let anchor = |index: usize| {
        turns[turns.len() - index]
            .as_ref()
            .map(|turn| turn.prompt.clone())
    };
    assert_eq!(anchor(2), Some(prompts[0].clone()));
    assert_eq!(anchor(1), Some(prompts[1].clone()));
    assert!(matches!(facts.last(), Some(Fact::TitleGenerated { .. })));
}

/// 失败的标题请求也写一行（Node 在失败时同样记 `error`），用量取已经报告的部分。
#[tokio::test]
async fn a_failed_title_request_still_writes_a_usage_row() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]));
    let mut events = with_usage(text_response(&["{\"title\": \"Half"]));
    events.truncate(3);
    events.push(Err(ModelError::Overloaded {
        message: "busy".to_owned(),
    }));
    let title_model = Arc::new(ScriptedModel::new(vec![events]));
    let mut setup = Setup::new(main);
    setup.titles = titles(title_model);
    let built = setup.build().await;
    let mut stream = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut stream, finished).await;
    let call = until_title_call(&built.store).await;
    assert_eq!(call.status, CallStatus::Error);
    assert!(matches!(call.error, Some(ModelError::Overloaded { .. })));
    assert_eq!(call.stop_reason, None);
    assert_eq!(
        call.usage
            .map(|usage| (usage.input_tokens, usage.output_tokens)),
        Some((20, 1))
    );
    let facts = built.store.facts(&SessionId::new("sess_1"));
    assert!(generated(&facts).is_empty());
}

fn node_titles(model: Arc<dyn ModelPort>) -> Option<TitleModel> {
    Some(TitleModel {
        model,
        directory: None,
        node_prompt: true,
    })
}

/// Fork (Node desktop titles): the first-input title starts once its turn completed (core `turn.ts`
/// `maybeStartDeferredSessionTitleGeneration`), not while the turn runs.
#[tokio::test]
async fn node_desktop_titles_wait_for_the_turn_to_complete() {
    let gate = Arc::new(Notify::new());
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]).gated(gate.clone()));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, |event| {
        titled(event, "Explain the hook trust digest")
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(title_model.requests().is_empty());
    gate.notify_one();
    let seen = until(&mut events, |event| titled(event, "Hook trust digest")).await;
    assert!(seen.iter().any(finished));
    assert_eq!(title_model.requests().len(), 1);
}

/// Fork (specs/fork-rust-reply-language.md, L10): the title request of the first turn is asked in the latest announced reply
/// language; a clear text as the latest, or no announcement, keeps Node's rule. The history seeds what the Host's
/// announcements left there.
#[tokio::test]
async fn node_desktop_titles_follow_the_announced_reply_language() {
    use rust_cli_kernel_api::message::{AttachmentMessage, Message};
    use rust_cli_kernel_api::reply_language;
    let announce = |text: &str| {
        Message::Attachment(AttachmentMessage {
            id: rust_cli_kernel_api::ids::MessageId::new("msg_language"),
            source: reply_language::SOURCE.to_owned(),
            text: rust_cli_base::reminder::wrap(text),
            data: serde_json::Value::Null,
        })
    };
    let rule = "- Use the user's primary language.";
    let cases = [
        (
            "announced",
            vec![announce(&reply_language::body("日本語"))],
            Some(
                "- Write the title in 日本語. Keep technical terms and code identifiers in their original form.",
            ),
        ),
        (
            "cleared",
            vec![
                announce(&reply_language::body("日本語")),
                announce(reply_language::CLEARED),
            ],
            None,
        ),
        ("never announced", Vec::new(), None),
    ];
    for (name, history, expected) in cases {
        let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]));
        let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
            "{\"title\":\"Hook trust digest\"}",
        ])]));
        let mut setup = Setup::new(main);
        setup.titles = node_titles(title_model.clone());
        setup.messages = history;
        let built = setup.build().await;
        let mut events = built.session.subscribe(None);
        built
            .session
            .send(submit("c1", "Explain the hook trust digest"))
            .await;
        until(&mut events, |event| titled(event, "Hook trust digest")).await;
        let system = title_model.requests()[0].system[0].text.clone();
        match expected {
            Some(line) => {
                assert!(system.contains(line), "{name}: {system}");
                assert!(!system.contains(rule), "{name}");
            }
            None => assert!(system.contains(rule), "{name}: {system}"),
        }
    }
}

/// Fork (Node desktop titles): a turn that does not complete starts no title.
#[tokio::test]
async fn node_desktop_titles_skip_a_failed_turn() {
    let main = Arc::new(ScriptedModel::new(vec![
        vec![Err(ModelError::InvalidRequest {
            message: "bad".to_owned(),
        })],
        text_response(&["Sure."]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(title_model.requests().is_empty());

    // The next completed turn is still the first (Node counts completed turns only) and gets the title.
    built
        .session
        .send(submit("c2", "Explain the hook trust digest again"))
        .await;
    until(&mut events, |event| titled(event, "Hook trust digest")).await;
    assert_eq!(title_model.requests().len(), 1);
}

/// Fork (specs/fork-agent-runtime-selection.md, Conversation quotes): a quoted input is titled, and seeds the title
/// request, by its typed text only (Node `titleFromInput(displayInput)`).
#[tokio::test]
async fn a_quoted_input_is_titled_by_its_typed_text() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main.clone());
    setup.titles = titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    let typed = "Explain the hook trust digest";
    let intent: rust_cli_kernel_api::input_intent::InputIntent = serde_json::from_value(
        serde_json::json!({"text": typed, "conversationQuotes": [{"text": "QUOTED_SELECTION"}]}),
    )
    .unwrap();
    built
        .session
        .send(CommandEnvelope {
            id: CommandId::new("c1"),
            command: Command::SubmitWith {
                kind: rust_cli_kernel_api::session_api::QueuedKind::Text,
                text: typed.to_owned(),
                content: Vec::new(),
                delivery: Delivery::Queue,
                execution: None,
                behind_held: false,
                lease: None,
                intent: Some(Box::new(intent)),
            },
        })
        .await;
    let seen = until(&mut events, |event| titled(event, "Hook trust digest")).await;
    assert!(
        seen.iter()
            .any(|event| titled(event, "Explain the hook trust digest"))
    );
    let requests = title_model.requests();
    assert!(asked_with(&requests[0], "Explain the hook trust digest"));
    assert!(!asked_with(&requests[0], "QUOTED_SELECTION"));
    // The turn itself still reads the quotes.
    assert!(format!("{:?}", main.requests()[0].messages).contains("QUOTED_SELECTION"));
}

fn asked_with(request: &ModelRequest, seed: &str) -> bool {
    format!("{:?}", request.messages).contains(seed)
}

/// Fork (Node desktop titles, specs/session-title-polish.md §6.4 scenario 1): an attempt that gives no title is retried
/// once by a later input, with the first input as the seed; a third input makes no request.
#[tokio::test]
async fn node_desktop_titles_retry_once_with_the_first_input_as_seed() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["a"]),
        text_response(&["b"]),
        text_response(&["c"]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(vec![
        text_response(&[""]),
        text_response(&["{\"title\":\"Hook trust digest\"}"]),
    ]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, finished).await;
    until_title_call(&built.store).await;
    assert_eq!(title_model.requests().len(), 1);
    assert!(generated(&built.store.facts(&SessionId::new("sess_1"))).is_empty());

    built
        .session
        .send(submit("c2", "and now the second part please"))
        .await;
    until(&mut events, |event| titled(event, "Hook trust digest")).await;
    let requests = title_model.requests();
    assert_eq!(requests.len(), 2);
    assert!(asked_with(&requests[1], "Explain the hook trust digest"));

    built
        .session
        .send(submit("c3", "a third message that is long enough"))
        .await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(title_model.requests().len(), 2);
}

/// Fork (Node desktop titles): the retry's seed is stored seeded and normalized (Node `sessionTitleSeed.input =
/// normalizeTitleInput(sanitizeTitleSeed(input))`), and the request seeds it again (`buildTitleMessages`), so a nested
/// mention is reduced twice.
#[tokio::test]
async fn node_desktop_titles_retry_with_the_stored_seed_seeded_again() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["a"]),
        text_response(&["b"]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(vec![
        text_response(&[""]),
        text_response(&["{\"title\":\"Parser module\"}"]),
    ]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit(
            "c1",
            "[[x](./a.ts)](./b.ts) explain the parser module",
        ))
        .await;
    until(&mut events, finished).await;
    until_title_call(&built.store).await;
    built
        .session
        .send(submit("c2", "and now the second part please"))
        .await;
    until(&mut events, |event| titled(event, "Parser module")).await;
    let requests = title_model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].messages[0].content[0].block,
        ContentBlock::Text {
            text: "x explain the parser module".to_owned()
        }
    );
}

/// Fork (scenario 2): a short first input makes no request; the next long input is titled from itself.
#[tokio::test]
async fn node_desktop_titles_title_the_input_after_a_short_first_one() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["a"]),
        text_response(&["b"]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Dark mode\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "hi")).await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(title_model.requests().is_empty());
    built
        .session
        .send(submit("c2", "please add dark mode"))
        .await;
    until(&mut events, |event| titled(event, "Dark mode")).await;
    let requests = title_model.requests();
    assert_eq!(requests.len(), 1);
    assert!(asked_with(&requests[0], "please add dark mode"));
}

/// Fork (scenario 3): a rename after a failed attempt stops the retries.
#[tokio::test]
async fn node_desktop_titles_do_not_retry_after_a_rename() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["a"]),
        text_response(&["b"]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[""])]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, finished).await;
    until_title_call(&built.store).await;
    built
        .session
        .send(envelope(
            "c2",
            Command::Rename {
                title: "Mine".to_owned(),
            },
        ))
        .await;
    until(&mut events, |event| titled(event, "Mine")).await;
    built
        .session
        .send(submit("c3", "and now the second part please"))
        .await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(title_model.requests().len(), 1);
    assert_eq!(built.session.view().await.unwrap().meta.title, "Mine");
}

/// Fork (scenario 4): a reopened session retries only while its stored title is still automatic.
#[tokio::test]
async fn node_desktop_titles_retry_a_reopened_session_only_with_an_automatic_title() {
    for pending in [false, true] {
        let main = Arc::new(ScriptedModel::new(vec![text_response(&["c"])]));
        let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
            "{\"title\":\"Follow up\"}",
        ])]));
        let mut setup = Setup::new(main);
        setup.titles = node_titles(title_model.clone());
        setup.title_pending = pending;
        setup.messages = vec![Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: MessageId::new("msg_old"),
            content: vec![ContentBlock::Text {
                text: "earlier".to_owned(),
            }],
            origin: UserOrigin::Human,
        })];
        let built = setup.build().await;
        let mut events = built.session.subscribe(None);
        built
            .session
            .send(submit("c1", "a long enough follow up message"))
            .await;
        if pending {
            until(&mut events, |event| titled(event, "Follow up")).await;
            let requests = title_model.requests();
            assert_eq!(requests.len(), 1);
            assert!(asked_with(&requests[0], "a long enough follow up message"));
        } else {
            until(&mut events, finished).await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(title_model.requests().is_empty());
        }
    }
}

/// Fork (scenario 5): no retry while the first request is still running.
#[tokio::test]
async fn node_desktop_titles_do_not_retry_while_a_request_runs() {
    let gate = Arc::new(Notify::new());
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["a"]),
        text_response(&["b"]),
    ]));
    let title_model = Arc::new(
        ScriptedModel::new(vec![text_response(&["{\"title\":\"Hook trust digest\"}"])])
            .gated(gate.clone()),
    );
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, finished).await;
    built
        .session
        .send(submit("c2", "and now the second part please"))
        .await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(title_model.requests().len(), 1);
    gate.notify_one();
    until(&mut events, |event| titled(event, "Hook trust digest")).await;
    assert_eq!(title_model.requests().len(), 1);
}

/// Fork: a rename while the first turn runs settles the deferred title without a request (Node re-checks the mode
/// after the turn and finds the session settled).
#[tokio::test]
async fn node_desktop_titles_skip_the_deferred_request_after_a_rename() {
    let gate = Arc::new(Notify::new());
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]).gated(gate.clone()));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, |event| {
        titled(event, "Explain the hook trust digest")
    })
    .await;
    let ack = built
        .session
        .send(envelope(
            "c2",
            Command::Rename {
                title: "Mine".to_owned(),
            },
        ))
        .await;
    assert!(matches!(
        ack,
        rust_cli_kernel_api::session_api::Ack::Accepted { .. }
    ));
    gate.notify_one();
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(title_model.requests().is_empty());
    assert_eq!(built.session.view().await.unwrap().meta.title, "Mine");
}

/// Fork: an input without text keeps the `New session` placeholder in memory too, and the first real input replaces it
/// (Node `persistSession`, specs/fork-rust-agent-parity.md, Blank first input title).
#[tokio::test]
async fn a_blank_first_input_keeps_the_placeholder_until_a_real_input() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["One."]),
        text_response(&["Two."]),
    ]));
    let built = Setup::new(main).build().await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", " ")).await;
    until(&mut events, |event| titled(event, "New session")).await;
    until(&mut events, finished).await;
    built.session.send(submit("c2", "real question")).await;
    until(&mut events, |event| titled(event, "real question")).await;
}

/// Fork (specs/fork-rust-agent-parity.md "ACP external agents", rule 8): an ACP agent names the session itself, so
/// no model title is requested for its turns.
#[tokio::test]
async fn an_acp_selection_generates_no_model_title() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main.clone());
    setup.titles = titles(title_model.clone());
    let built = setup.build().await;
    let ack = built
        .session
        .send(CommandEnvelope {
            id: rust_cli_kernel_api::ids::CommandId::new("cmd_model"),
            command: Command::SetModel {
                selection: rust_cli_kernel_api::model::ModelSelection::new("acp:cursor", "cursor"),
            },
        })
        .await;
    assert!(matches!(ack, Ack::Accepted { .. }), "{ack:?}");
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(title_model.requests().is_empty());
}

/// Fork (specs/fork-rust-automations.md, automation runs): after `DisableTitleGeneration` the first input still names
/// the session, and no title request runs, even after the turn completed.
#[tokio::test]
async fn a_session_with_title_generation_disabled_keeps_its_first_input_title() {
    let main = Arc::new(ScriptedModel::new(vec![
        text_response(&["Sure."]),
        text_response(&["Again."]),
    ]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = node_titles(title_model.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    let ack = built
        .session
        .send(envelope("c0", Command::DisableTitleGeneration))
        .await;
    assert!(matches!(ack, Ack::Accepted { .. }), "{ack:?}");
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    let seen = until(&mut events, finished).await;
    assert!(
        seen.iter()
            .any(|event| titled(event, "Explain the hook trust digest"))
    );
    built
        .session
        .send(submit("c2", "Explain the hook trust digest again"))
        .await;
    until(&mut events, finished).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(title_model.requests().is_empty());
}

/// Fork (parity step 4, item D, review finding 0): a completed session-title request is announced like the other completed
/// model requests, with Node's query source `session_title`, and the announcement matches its stored usage row.
#[tokio::test]
async fn the_title_request_is_announced_as_a_completed_request() {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["Sure."])]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = titles(title_model);
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(submit("c1", "Explain the hook trust digest"))
        .await;
    let seen = until(&mut events, |event| titled(event, "Hook trust digest")).await;
    let announced: Vec<ModelCall> = seen
        .iter()
        .filter_map(|event| match event {
            KernelEvent::ModelRequestCompleted { call }
                if call.source.node_name() == "session_title" =>
            {
                Some((**call).clone())
            }
            _ => None,
        })
        .collect();
    let stored = title_calls(&built.store.facts(&SessionId::new("sess_1")));
    assert_eq!(stored.len(), 1, "one title usage row");
    let [call] = announced
        .try_into()
        .expect("one announcement for the title request");
    assert_eq!(call.status, CallStatus::Completed);
    assert_eq!(call.message, stored[0].message);
}
