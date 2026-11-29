use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rust_cli_kernel_api::model::{ModelSelection, QuerySource, RequestOptions};
use rust_cli_kernel_api::side_request::SideSource;
use serde_json::json;

use super::*;

const ROOT: &str = "/mem";

fn scope() -> AgentScope<'static> {
    AgentScope {
        root: ROOT,
        working_directory: "/work",
    }
}

fn request() -> ModelRequest {
    ModelRequest {
        selection: ModelSelection::new("p", "m"),
        system: Vec::new(),
        messages: Vec::new(),
        tools: Vec::new(),
        tool_choice: None,
        max_tokens: 5000,
        thinking: None,
        temperature: None,
        betas: Vec::new(),
        source: QuerySource::Side(SideSource::GoalVerification),
        options: RequestOptions::default(),
    }
}

fn call(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: ToolUseId::new(id),
        name: name.to_owned(),
        input,
    }
}

fn reply(content: Vec<ContentBlock>) -> Reply {
    Reply {
        content,
        model: "m".to_owned(),
        stop_reason: None,
        usage: None,
    }
}

fn say(text: &str) -> Reply {
    reply(vec![ContentBlock::Text {
        text: text.to_owned(),
    }])
}

fn output(text: &str, is_error: bool) -> ToolOutput {
    ToolOutput {
        content: vec![ToolResultContent::Text {
            text: text.to_owned(),
        }],
        is_error,
        display: Value::Null,
    }
}

type Script = Box<dyn Fn(usize) -> Result<Reply, ModelError> + Send + Sync>;
type Handler = Box<dyn Fn(&[AgentCall]) -> Vec<Executed> + Send + Sync>;

struct Fake {
    script: Script,
    handler: Handler,
    known: Vec<&'static str>,
    renders: Mutex<Vec<Vec<Message>>>,
    executed: Mutex<Vec<Vec<String>>>,
    generated: AtomicUsize,
    ids: AtomicUsize,
    fail_render: bool,
    cancel_on_generate: Option<CancellationToken>,
}

impl Fake {
    fn new(script: impl Fn(usize) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Self {
        Self {
            script: Box::new(script),
            handler: Box::new(|calls| {
                calls
                    .iter()
                    .map(|call| Executed {
                        id: call.id.clone(),
                        output: output(&format!("ran {}", call.name), false),
                        after: Vec::new(),
                    })
                    .collect()
            }),
            known: vec!["Read", "Write", "Edit", "Bash", "Agent", "Grep", "Glob"],
            renders: Mutex::default(),
            executed: Mutex::default(),
            generated: AtomicUsize::new(0),
            ids: AtomicUsize::new(0),
            fail_render: false,
            cancel_on_generate: None,
        }
    }
}

#[async_trait]
impl AgentHost for Fake {
    async fn render(&self, entries: &[Message]) -> Result<ModelRequest, String> {
        if self.fail_render {
            return Err("no request".to_owned());
        }
        self.renders.lock().unwrap().push(entries.to_vec());
        Ok(request())
    }

    async fn generate(
        &self,
        _request: ModelRequest,
        _cancel: &CancellationToken,
    ) -> Result<Reply, ModelError> {
        let index = self.generated.fetch_add(1, Ordering::SeqCst);
        if let Some(token) = &self.cancel_on_generate {
            token.cancel();
        }
        (self.script)(index)
    }

    fn knows(&self, tool: &str) -> bool {
        self.known.contains(&tool)
    }

    async fn execute(&self, calls: Vec<AgentCall>, _cancel: &CancellationToken) -> Vec<Executed> {
        self.executed
            .lock()
            .unwrap()
            .push(calls.iter().map(|call| call.name.clone()).collect());
        (self.handler)(&calls)
    }

    fn message_id(&self) -> MessageId {
        MessageId::new(format!("gen-{}", self.ids.fetch_add(1, Ordering::SeqCst)))
    }
}

fn prompt() -> Vec<Message> {
    vec![Message::User(UserMessage {
        id: MessageId::new("prompt"),
        content: vec![ContentBlock::Text {
            text: "extract".to_owned(),
        }],
        origin: UserOrigin::Human,
        intent: None,
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
    })]
}

fn results(entries: &[Message]) -> Vec<(String, String, bool)> {
    entries
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => user.content.iter().find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => Some((
                    tool_use_id.as_str().to_owned(),
                    match &content[0] {
                        ToolResultContent::Text { text } => text.clone(),
                        _ => String::new(),
                    },
                    *is_error,
                )),
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_reply_without_a_tool_call_ends_the_run() {
    let host = Fake::new(|_| Ok(say("Nothing to save.")));
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(ending, Ending::Finished { requests: 1 });
    assert!(host.executed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_tool_round_feeds_the_next_request_with_the_assistant_turn_and_the_results() {
    let host = Fake::new(|index| {
        Ok(if index == 0 {
            reply(vec![call(
                "t1",
                "Read",
                json!({ "file_path": "/mem/MEMORY.md" }),
            )])
        } else {
            say("Nothing to save.")
        })
    });
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(ending, Ending::Finished { requests: 2 });
    let renders = host.renders.lock().unwrap();
    assert_eq!(renders[0].len(), 1);
    assert_eq!(renders[1].len(), 3);
    assert_eq!(
        results(&renders[1]),
        vec![("t1".to_owned(), "ran Read".to_owned(), false)]
    );
    assert!(matches!(&renders[1][1], Message::Assistant(_)));
}

#[tokio::test]
async fn the_fifth_response_still_runs_its_tools_and_no_sixth_request_follows() {
    let host = Fake::new(|index| {
        Ok(reply(vec![call(
            &format!("t{index}"),
            "Read",
            json!({ "file_path": "/mem/MEMORY.md" }),
        )]))
    });
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(ending, Ending::Finished { requests: 5 });
    assert_eq!(host.generated.load(Ordering::SeqCst), 5);
    assert_eq!(host.executed.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn denied_calls_get_their_text_in_place_and_never_reach_the_host() {
    let host = Fake::new(|index| {
        Ok(if index == 0 {
            reply(vec![
                call("a", "Read", json!({})),
                call("b", "Agent", json!({})),
                call("c", "Bash", json!({ "command": "git commit -m x" })),
                call(
                    "d",
                    "Write",
                    json!({ "file_path": "/mem/x.md", "content": "c" }),
                ),
                call("e", "Missing", json!({})),
                call(
                    "f",
                    "Write",
                    json!({ "file_path": "/etc/x.md", "content": "c" }),
                ),
            ])
        } else {
            say("done")
        })
    });
    run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(
        host.executed.lock().unwrap().clone(),
        vec![vec!["Read".to_owned(), "Write".to_owned()]]
    );
    let renders = host.renders.lock().unwrap();
    let found = results(&renders[1]);
    let ids: Vec<_> = found.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d", "e", "f"]);
    assert_eq!(found[0], ("a".to_owned(), "ran Read".to_owned(), false));
    assert_eq!(
        found[1],
        (
            "b".to_owned(),
            "only Read, Grep, Glob, read-only Bash, and Edit/Write within /mem are allowed"
                .to_owned(),
            true
        )
    );
    assert!(
        found[2]
            .1
            .starts_with("Only read-only shell commands and rm")
    );
    assert_eq!(found[3], ("d".to_owned(), "ran Write".to_owned(), false));
    assert_eq!(
        found[4].1,
        "<tool_use_error>Error: No such tool available: Missing</tool_use_error>"
    );
    assert!(found[5].2);
}

#[tokio::test]
async fn a_call_without_a_result_gets_the_missing_result_text() {
    let mut host = Fake::new(|index| {
        Ok(if index == 0 {
            reply(vec![
                call("a", "Read", json!({})),
                call("b", "Grep", json!({})),
            ])
        } else {
            say("done")
        })
    });
    host.handler = Box::new(|calls| {
        vec![Executed {
            id: calls[1].id.clone(),
            output: output("only b", false),
            after: Vec::new(),
        }]
    });
    run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    let renders = host.renders.lock().unwrap();
    assert_eq!(
        results(&renders[1]),
        vec![
            ("a".to_owned(), MISSING_RESULT.to_owned(), true),
            ("b".to_owned(), "only b".to_owned(), false),
        ]
    );
}

#[tokio::test]
async fn results_follow_the_calls_order_and_the_batch_messages_follow_the_results() {
    use rust_cli_kernel_api::message::AttachmentMessage;
    let mut host = Fake::new(|index| {
        Ok(if index == 0 {
            reply(vec![
                call("a", "Read", json!({})),
                call("b", "Read", json!({})),
            ])
        } else {
            say("done")
        })
    });
    host.handler = Box::new(|calls| {
        calls
            .iter()
            .rev()
            .map(|call| Executed {
                id: call.id.clone(),
                output: output(call.id.as_str(), false),
                after: vec![Message::Attachment(AttachmentMessage {
                    id: MessageId::new(format!("notice-{}", call.id.as_str())),
                    source: "notice".to_owned(),
                    text: String::new(),
                    data: Value::Null,
                })],
            })
            .collect()
    });
    run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    let renders = host.renders.lock().unwrap();
    let second = &renders[1];
    // prompt, assistant, result a, result b, then the notices in the order the results were taken.
    assert_eq!(second.len(), 6);
    assert_eq!(
        results(second),
        vec![
            ("a".to_owned(), "a".to_owned(), false),
            ("b".to_owned(), "b".to_owned(), false),
        ]
    );
    assert!(matches!(&second[4], Message::Attachment(found) if found.id.as_str() == "notice-a"));
    assert!(matches!(&second[5], Message::Attachment(found) if found.id.as_str() == "notice-b"));
}

#[tokio::test]
async fn a_tool_error_is_a_result_not_a_failure() {
    let mut host = Fake::new(|index| {
        Ok(if index == 0 {
            reply(vec![call("a", "Edit", json!({ "file_path": "/mem/a.md" }))])
        } else {
            say("done")
        })
    });
    host.handler = Box::new(|calls| {
        vec![Executed {
            id: calls[0].id.clone(),
            output: output("File has not been read yet", true),
            after: Vec::new(),
        }]
    });
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(ending, Ending::Finished { requests: 2 });
    let renders = host.renders.lock().unwrap();
    assert_eq!(
        results(&renders[1]),
        vec![(
            "a".to_owned(),
            "File has not been read yet".to_owned(),
            true
        )]
    );
}

#[tokio::test]
async fn a_close_while_the_request_is_in_flight_runs_no_tool() {
    let cancel = CancellationToken::new();
    let mut host = Fake::new(|_| {
        Ok(reply(vec![call(
            "a",
            "Write",
            json!({ "file_path": "/mem/x.md", "content": "c" }),
        )]))
    });
    host.cancel_on_generate = Some(cancel.clone());
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &cancel).await;
    assert_eq!(ending, Ending::Aborted);
    assert!(host.executed.lock().unwrap().is_empty());
    assert_eq!(host.generated.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_close_before_the_first_request_sends_nothing() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let host = Fake::new(|_| Ok(say("x")));
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &cancel).await;
    assert_eq!(ending, Ending::Aborted);
    assert_eq!(host.generated.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_cancelled_request_is_an_abort_and_any_other_error_a_failure() {
    let cancel = CancellationToken::new();
    let mut host = Fake::new(|_| Err(ModelError::Cancelled));
    host.cancel_on_generate = Some(cancel.clone());
    assert_eq!(
        run_agent_loop(&host, prompt(), 5, &scope(), &cancel).await,
        Ending::Aborted
    );
    let host = Fake::new(|_| {
        Err(ModelError::Network {
            message: "down".to_owned(),
        })
    });
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(ending, Ending::Failed("network error: down".to_owned()));
    assert_eq!(host.generated.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_request_that_cannot_be_built_ends_the_run() {
    let mut host = Fake::new(|_| Ok(say("x")));
    host.fail_render = true;
    let ending = run_agent_loop(&host, prompt(), 5, &scope(), &CancellationToken::new()).await;
    assert_eq!(ending, Ending::Failed("no request".to_owned()));
}
