//! Bash 工具（shell-permissions.md §1）。
//!
//! 语义在这里，进程在执行环境里：`start_command` 起命令（stdout 与 stderr 合流写进输出文件），
//! `watch_command` 按游标读输出直到终态。前台命令在本次调用里等结果；后台命令拿到输出文件就返回，
//! 终态以通知送达。超时默认 2 分钟、前台最多 10 分钟，后台默认 10 分钟、最多 2 小时。主线程的 cwd
//! 在调用之间延续（越出工作区时重置），子代理固定在当前 cwd。中断：调用被取消时向执行环境发取消，
//! 等到终态再返回 `Cancelled`。权限由判决链（`rust-cli-policy`）判，工具自身不做检查。

use async_trait::async_trait;
use futures_util::StreamExt;
use rust_cli_base::proto::exit;
use rust_cli_kernel_api::env::{CommandEvent, CommandKind, EnvPath, Outcome, StartCommand};
use rust_cli_kernel_api::env_shell::{
    self, BackgroundCommand, CwdScope, SandboxPolicy, ShellKind, TimeoutBackground,
};
use rust_cli_kernel_api::machine::CommandEvents;
use rust_cli_kernel_api::machine_param::MachineParam;
use rust_cli_kernel_api::tool::{
    PromptContext, Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc;

use crate::bash_output::{self as output, INLINE_LIMIT};
use crate::bash_settings::BashSettings;
use crate::common::env_failure;
use rust_cli_kernel_api::tool::text;
use rust_cli_kernel_api::tool_names;
use rust_cli_prompts::Definition;

pub const NAME: &str = tool_names::BASH;

// 缺陷修复：Bash 提示原来总用缺省的文字。启动参数点名了
// Glob / Grep（它们在工具清单里）时提示另点名 `find`、`grep`；缺省不点名。工具清单就是唯一来源：
// 这两个工具可见就用点名的写法。
const WITHOUT_SEARCH_TOOLS: &str = "`cat`, `head`, `tail`, `sed`, `awk`, or `echo`";
const WITH_SEARCH_TOOLS: &str = "`find`, `grep`, `cat`, `head`, `tail`, `sed`, `awk`, or `echo`";

/// 进度里带上这一块输出的最后这么多个字节。
const PROGRESS_TAIL_BYTES: usize = 2_000;
/// Fork (node_desktop): Node's progress constants (`execution-utils.ts`) — the first preview read
/// happens after `DEFAULT_PROGRESS_THRESHOLD_MS`, then every `DEFAULT_PROGRESS_INTERVAL_MS`, and
/// each read covers at most `DEFAULT_PROGRESS_TAIL_BYTES` of the output file.
const DESKTOP_PROGRESS_DELAY: Duration = Duration::from_millis(2_000);
const DESKTOP_PROGRESS_INTERVAL: Duration = Duration::from_millis(1_000);
const DESKTOP_PROGRESS_TAIL_BYTES: usize = 4_096;
/// 校验错误码：命令是被拦下的 sleep 一类。
const SLEEP_BLOCKED_CODE: i32 = 10;

#[derive(Debug, Deserialize)]
struct Input {
    command: String,
    #[serde(default)]
    timeout: Option<f64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    run_in_background: Option<bool>,
    #[serde(default, rename = "dangerouslyDisableSandbox")]
    dangerously_disable_sandbox: Option<bool>,
}

/// 最后一个子命令的命令名（退出码解释用）。
fn last_command(command: &str) -> String {
    let analysis = rust_cli_policy::analyze(command);
    analysis
        .commands
        .last()
        .map(|invocation| invocation.name.clone())
        .or_else(|| command.split_whitespace().next().map(str::to_owned))
        .unwrap_or_default()
}

/// 前台命令到了超时能不能转到后台（shell-permissions.md §1.2.1）：第一个子命令的第一个词不是 `sleep` 就能；拆不出
/// 子命令时也能。
fn moves_on_timeout(command: &str) -> bool {
    let analysis = rust_cli_policy::analyze(command);
    let Some(first) = analysis.commands.first() else {
        return true;
    };
    first.command_text.split_whitespace().next() != Some("sleep")
}

pub struct BashTool {
    /// 由 `settings` 渲染出的描述与 schema（构造时算一次）。
    definition: Definition,
    /// 进程级设置：超时、后台期限、去掉一行、Monitor（[`BashSettings`]）。
    settings: BashSettings,
    /// 默认的 sandbox 规则；None 表示不套 sandbox（默认 `sandbox.enabled = false`）。
    sandbox: Option<SandboxPolicy>,
    /// 读文件的命令记进的 readFileState（tools-files.md §4.2）；None 时不记。
    files: Option<std::sync::Arc<crate::file_state::ReadFileState>>,
}

impl Default for BashTool {
    /// 缺省设置（单次 `-p` 的写法）。
    fn default() -> Self {
        Self::new(BashSettings::default())
    }
}

impl BashTool {
    pub fn new(settings: BashSettings) -> Self {
        Self {
            definition: settings.render(),
            settings,
            sandbox: None,
            files: None,
        }
    }

    /// 读文件的命令（`cat`、`head`、`sed -n` 等）正常结束后把文件记进这份 readFileState（文件工具用的同一份，
    /// tools-files.md §4.2）。
    #[must_use]
    pub fn with_file_state(
        mut self,
        files: std::sync::Arc<crate::file_state::ReadFileState>,
    ) -> Self {
        self.files = Some(files);
        self
    }

    /// 开启 sandbox：命令默认在这些规则下执行，`dangerouslyDisableSandbox` 时不套。
    #[must_use]
    pub fn with_sandbox(mut self, sandbox: SandboxPolicy) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    fn sandbox_for(&self, input: &Input) -> Option<SandboxPolicy> {
        if input.dangerously_disable_sandbox == Some(true) {
            return None;
        }
        self.sandbox.clone()
    }
}

/// Reads the event stream to the terminal event. Returns the output file, the first
/// [`INLINE_LIMIT`] bytes, the total streamed bytes and the terminal event; on cancellation the
/// cancel is sent first and the terminal event is still awaited. With `desktop` (node_desktop)
/// progress is not sent per chunk: like Node, one update per second after the initial delay,
/// carrying the `outputPreview` built by Node's algorithm.
struct Collected {
    output_file: String,
    head: Vec<u8>,
    total: u64,
    finished: CommandEvent,
}

/// Fork (node_desktop): per-tick progress state — the retained output tail (kept across chunks)
/// and the previous tick's line count.
struct DesktopProgress {
    tail: Vec<u8>,
    previous_lines: u64,
    next: tokio::time::Instant,
}

impl DesktopProgress {
    fn new() -> Self {
        Self {
            tail: Vec::new(),
            previous_lines: 0,
            next: tokio::time::Instant::now() + DESKTOP_PROGRESS_DELAY,
        }
    }

    fn extend(&mut self, data: &[u8]) {
        self.tail.extend_from_slice(data);
        let extra = self.tail.len().saturating_sub(DESKTOP_PROGRESS_TAIL_BYTES);
        if extra > 0 {
            self.tail.drain(..extra);
        }
    }

    /// One tick: build the preview from the tail by Node's `buildBashOutputPreview`; the line
    /// count carries to the next tick.
    fn tick(&mut self, total: u64, task: &str, timeout_ms: u64) -> ToolProgress {
        let text = String::from_utf8_lossy(&self.tail).into_owned();
        let preview =
            crate::bash_preview::build(&text, self.tail.len() as u64, total, self.previous_lines);
        self.previous_lines = preview.total_lines;
        ToolProgress {
            data: json!({
                "type": "bash_progress",
                "output": text,
                "totalBytes": total,
                "taskId": task,
                "timeoutMs": timeout_ms,
                "outputPreview": crate::bash_preview::to_value(&preview),
            }),
        }
    }
}

async fn collect(
    context: &ToolUseContext,
    mut events: CommandEvents,
    progress: &mpsc::Sender<ToolProgress>,
    task: &str,
    timeout_ms: u64,
    desktop: bool,
) -> Result<Collected, ToolError> {
    let operation = context.operation.operation.clone();
    let mut output_file = String::new();
    let mut head = Vec::new();
    let mut total: u64 = 0;
    let mut cancelled = false;
    let mut desktop_progress = desktop.then(DesktopProgress::new);
    loop {
        let event = tokio::select! {
            event = events.next() => event,
            () = context.cancel.cancelled(), if !cancelled => {
                cancelled = true;
                context.machine.commands().cancel(operation.clone()).await.map_err(env_failure)?;
                continue;
            }
            () = async {
                match desktop_progress.as_ref() {
                    Some(state) => tokio::time::sleep_until(state.next).await,
                    None => std::future::pending().await,
                }
            }, if desktop_progress.is_some() => {
                let Some(state) = desktop_progress.as_mut() else { continue };
                let ticked = state.tick(total, task, timeout_ms);
                state.next += DESKTOP_PROGRESS_INTERVAL;
                let _ = progress.try_send(ticked);
                continue;
            }
        };
        let Some(event) = event else {
            return Err(ToolError::Failed {
                message: "the command output stream ended without a result".to_owned(),
            });
        };
        match event.map_err(env_failure)? {
            CommandEvent::Started { output } => output_file = output.as_str().to_owned(),
            CommandEvent::Output { data, .. } => {
                total += data.len() as u64;
                let room = INLINE_LIMIT.saturating_sub(head.len());
                head.extend_from_slice(&data[..data.len().min(room)]);
                if let Some(state) = desktop_progress.as_mut() {
                    state.extend(&data);
                    continue;
                }
                let tail = String::from_utf8_lossy(
                    &data[data.len().saturating_sub(PROGRESS_TAIL_BYTES)..],
                )
                .into_owned();
                let _ = progress.try_send(ToolProgress {
                    data: json!({
                        "type": "bash_progress",
                        "output": tail,
                        "totalBytes": total,
                        "taskId": task,
                        "timeoutMs": timeout_ms,
                    }),
                });
            }
            // 到了超时、转到了后台：结果是转后台的说明，之后的输出与终态不再等（取消已发出时照旧等终态）。
            moved @ (CommandEvent::Backgrounded | CommandEvent::BackgroundedBy { .. })
                if !cancelled =>
            {
                return Ok(Collected {
                    output_file,
                    head,
                    total,
                    finished: moved,
                });
            }
            CommandEvent::Backgrounded | CommandEvent::BackgroundedBy { .. } => {}
            finished @ CommandEvent::Finished { .. } => {
                if cancelled {
                    return Err(ToolError::Cancelled);
                }
                return Ok(Collected {
                    output_file,
                    head,
                    total,
                    finished,
                });
            }
        }
    }
}

/// 后台命令：只等 `Started` 拿到输出文件。
async fn started(mut events: CommandEvents) -> Result<String, ToolError> {
    while let Some(event) = events.next().await {
        if let CommandEvent::Started { output } = event.map_err(env_failure)? {
            return Ok(output.as_str().to_owned());
        }
    }
    Err(ToolError::Failed {
        message: "the background command did not start".to_owned(),
    })
}

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        NAME
    }

    /// 在点名的机器上执行命令（remote-exec.md §20.5.1）。
    fn machine_param(&self) -> MachineParam {
        MachineParam::RunsThere
    }

    /// 判决链按 Bash 的规则检查这条命令（shell-permissions.md §4.5）；没有 command 时是空命令。
    fn permission_subject(
        &self,
        input: &Value,
    ) -> Option<rust_cli_kernel_api::permission::PermissionSubject> {
        Some(rust_cli_kernel_api::permission::PermissionSubject::Shell {
            command: input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
    }

    fn input_schema(&self) -> Value {
        self.definition.schema.clone()
    }

    fn description(&self, context: &PromptContext) -> String {
        let search_tools = context
            .tool_names
            .iter()
            .any(|name| name == crate::glob::NAME || name == crate::grep::NAME);
        if search_tools {
            self.definition
                .description
                .replacen(WITHOUT_SEARCH_TOOLS, WITH_SEARCH_TOOLS, 1)
        } else {
            self.definition.description.clone()
        }
    }

    fn is_read_only(&self, input: &Value) -> bool {
        input
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| rust_cli_policy::is_read_only(command, false))
    }

    fn is_concurrency_safe(&self, input: &Value) -> bool {
        self.is_read_only(input)
    }

    fn max_result_size_chars(&self) -> Option<usize> {
        Some(INLINE_LIMIT)
    }

    async fn validate_input(
        &self,
        input: &Value,
        _context: &ToolUseContext,
    ) -> rust_cli_kernel_api::tool::Validation {
        use rust_cli_kernel_api::tool::Validation;
        if !self.settings.monitor
            || input.get("run_in_background").and_then(Value::as_bool) == Some(true)
        {
            return Validation::Ok;
        }
        let command = input
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match crate::bash_sleep::blocked(command) {
            Some(what) => Validation::Invalid {
                message: rust_cli_prompts::monitor::bash_blocked(&what),
                error_code: Some(SLEEP_BLOCKED_CODE),
            },
            None => Validation::Ok,
        }
    }

    async fn call(
        &self,
        input: Value,
        context: ToolUseContext,
        progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        let input: Input =
            serde_json::from_value(input).map_err(|error| ToolError::InvalidInput {
                message: error.to_string(),
            })?;
        match self.run(input, context, progress, true).await? {
            Ran::Text(body) => Ok(text(body)),
            Ran::Shown(output) => Ok(output),
            Ran::Failed { code, output } => Err(ToolError::Failed {
                message: output::failure(code, &output),
            }),
        }
    }
}

/// 一次执行的结果（[`Tool::call`] 与 bash 模式共用，docs/specs/rust-cli/tui-input.md §2.2）。
pub(crate) enum Ran {
    /// 结果的文字：成功的输出（超长时是 `<persisted-output>` 预览）或后台命令的启动说明。
    Text(String),
    /// Fork (node_desktop)：带界面数据的结果（桌面的 bash_output display），文字同 `Text`。
    Shown(ToolOutput),
    /// 退出码表示失败或超时：合流的输出（超时时前面是超时说明），不带 `Exit code N`。
    Failed { code: i32, output: String },
}

impl BashTool {
    /// bash 模式（用户在输入框里 `!命令`）：不套 sandbox（`dangerouslyDisableSandbox: true`），
    /// 前台、默认超时，同一个 shell 状态与 cwd。
    pub(crate) async fn run_typed(
        &self,
        command: &str,
        context: ToolUseContext,
        progress: mpsc::Sender<ToolProgress>,
    ) -> Result<Ran, ToolError> {
        let input = Input {
            command: command.to_owned(),
            timeout: None,
            description: None,
            run_in_background: None,
            dangerously_disable_sandbox: Some(true),
        };
        // 用户在输入框里的命令到了超时照旧结束（不转后台）。
        self.run(input, context, progress, false).await
    }

    /// `may_move`：前台命令到了超时可以转到后台（模型的调用；shell-permissions.md §1.2.1）。
    async fn run(
        &self,
        input: Input,
        context: ToolUseContext,
        progress: mpsc::Sender<ToolProgress>,
        may_move: bool,
    ) -> Result<Ran, ToolError> {
        let background = input.run_in_background == Some(true);
        let timeouts = &self.settings.timeouts;
        let deadline = self.settings.background_deadline;
        let timeout_ms = timeouts.effective(input.timeout, background);
        let description = input
            .description
            .clone()
            .unwrap_or_else(|| input.command.clone());
        // 修 bug（工作线 F69）：以前前台命令到了超时一律结束，长编译、长测试被杀。现在请执行环境转到后台继续跑，
        // 之后的期限是后台命令的缺省期限（交互会话没有）；第一个词是 `sleep` 的命令照旧结束。
        let on_timeout = (may_move && !background && moves_on_timeout(&input.command)).then(|| {
            TimeoutBackground {
                command: BackgroundCommand {
                    description: description.clone(),
                    tool_use: Some(context.tool_use.clone()),
                    kind: Default::default(),
                },
                deadline_ms: deadline.then(|| timeouts.effective(None, true)),
            }
        });
        let deadline_ms = on_timeout.as_ref().and_then(|moved| moved.deadline_ms);
        // 交互会话的后台命令没有期限。
        let start_timeout = (!background || deadline).then_some(timeout_ms);
        // Fork (node_desktop): the desktop resolves output files by the model's tool call
        // (`<root>/<session>/<toolCallId>-stdout.log`, Node's adapter layout), so the task id
        // is the sanitized tool-call id there; the CLI keeps the operation-derived id.
        let task = if self.settings.node_desktop {
            output::desktop_task_id(context.tool_use.as_str())
        } else {
            output::task_id(&context.operation.operation)
        };
        let workspace = &context.workspace;
        // 子代理不改主线程的 cwd：在子会话的当前目录启动（派生时取自父会话，
        // tools-files.md §3.3）、结束后不保留。
        // 修复线 F68（审计 T3）：主线程的后台命令也这样。以前后台命令用会话范围，结束时把 cwd 写回会话；后台命令
        // 什么时候结束不确定，会话的当前目录会在之后任意两个工具调用之间跳走（竞态）。
        // Fork (project memory, slice 4): the memory agent's command starts where its extraction was scheduled and, like a
        // subagent's, leaves Main's shell directory alone.
        let isolated = context.session_ops.isolated_files();
        let (cwd, cwd_scope) = if context.agent.is_some() || background || isolated.is_some() {
            let current = match isolated {
                Some(files) => files.working_directory,
                None => {
                    env_shell::current_dir(
                        context.machine.shell().as_ref(),
                        workspace,
                        &context.session,
                    )
                    .await
                }
            };
            (current, CwdScope::Pinned)
        } else {
            let roots = vec![workspace.root.clone()];
            (workspace.root.clone(), CwdScope::Session { roots })
        };
        let start = StartCommand {
            timeout_ms: start_timeout,
            shell: ShellKind::Bash,
            cwd_scope,
            sandbox: self.sandbox_for(&input),
            kind: if background {
                CommandKind::Background {
                    background: BackgroundCommand {
                        description,
                        tool_use: Some(context.tool_use.clone()),
                        kind: Default::default(),
                    },
                }
            } else {
                CommandKind::Foreground { on_timeout }
            },
            ..StartCommand::new(input.command.clone(), cwd.clone(), task.clone())
        };
        let events = context
            .machine
            .commands()
            .start_command(workspace, context.operation.clone(), start)
            .await
            .map_err(env_failure)?;
        if background {
            let file = started(events).await?;
            let mut text = output::backgrounded(&task, &file);
            if changes_directory(&input.command) {
                text.push('\n');
                text.push_str(&output::background_cwd_hint(cwd.as_str()));
            }
            return Ok(self.backgrounded(file_on_machine(text, &context), &file));
        }
        let collected = collect(
            &context,
            events,
            &progress,
            task.as_str(),
            timeout_ms,
            self.settings.node_desktop,
        )
        .await?;
        if collected.finished == CommandEvent::Backgrounded {
            return Ok(self.backgrounded(
                file_on_machine(
                    output::moved_to_background(
                        timeout_ms,
                        &task,
                        &collected.output_file,
                        deadline_ms,
                    ),
                    &context,
                ),
                &collected.output_file,
            ));
        }
        // 用户的转后台键或低延迟投递（修复线 L-A，tui-input.md §11）：对照实现的两种说法。
        if let CommandEvent::BackgroundedBy { reason } = collected.finished {
            return Ok(self.backgrounded(
                file_on_machine(
                    output::backgrounded_by(reason, &task, &collected.output_file),
                    &context,
                ),
                &collected.output_file,
            ));
        }
        let CommandEvent::Finished {
            output_unreadable,
            outcome,
            exit_code,
            timed_out,
            cwd_reset,
            output_bytes,
            output_limit,
        } = collected.finished
        else {
            return Err(ToolError::Failed {
                message: "unexpected command event".to_owned(),
            });
        };
        let head = String::from_utf8_lossy(&collected.head).into_owned();
        if let Outcome::Failed { message, .. } = &outcome
            && !timed_out
        {
            return Err(ToolError::Failed {
                message: message.clone(),
            });
        }
        // 缺陷修复（审查 R2-18）：执行环境因输出文件超过上限结束了命令（终态也是 `Cancelled`），不是用户取消。
        // 说明放在输出前、退出码 137 按错误报告（shell-permissions.md §1.3、§2.2）。
        if let Some(note) = output_limit {
            return Ok(Ran::Failed {
                code: exit_code.unwrap_or(exit::signal_exit(exit::SIGKILL)),
                output: output::killed_for_size(&note, &head),
            });
        }
        if matches!(outcome, Outcome::Cancelled | Outcome::Interrupted) {
            return Err(ToolError::Cancelled);
        }
        // Fork (node_desktop): Node settles the foreground result by reading the merged output
        // file once the process exited; the environment reports the file size it saw then, so a
        // value below the streamed bytes means that read failed (for example the file was deleted
        // mid-run) and Node's unavailable text replaces the output.
        if self.settings.node_desktop
            && (output_unreadable.is_some() || output_bytes < collected.total)
        {
            let code = match output_unreadable {
                Some(code) => code,
                None => read_failure_code(&context, &collected.output_file).await,
            };
            return Ok(Ran::Text(output::unavailable(
                &collected.output_file,
                &code,
            )));
        }
        let head = if timed_out && self.settings.node_desktop {
            output::desktop_timed_out(timeout_ms, &head)
        } else if timed_out {
            output::timed_out(timeout_ms, &head)
        } else {
            head
        };
        let code = exit_code.unwrap_or(1);
        if timed_out || output::is_error(&last_command(&input.command), code) {
            return Ok(Ran::Failed { code, output: head });
        }
        let reset = cwd_reset.as_ref().map(EnvPath::as_str);
        let total = output_bytes.max(head.len() as u64);
        // 读文件的命令：记进 readFileState（输出太长、给的是预览时，记录不算在上下文里）。
        if let Some(files) = &self.files {
            let truncated = total > INLINE_LIMIT as u64;
            crate::bash_reads::record(files, &context, &input.command, (code, truncated)).await;
        }
        let summary = output::success(&head, total, &collected.output_file, reset);
        // 输出太长时结果给的是输出文件（`<persisted-output>`），远端时同样写明机器。
        let body = if total > INLINE_LIMIT as u64 {
            file_on_machine(summary, &context)
        } else {
            summary
        };
        // Fork (node_desktop): Node's `createBashResultDisplay` — only a result whose file was kept
        // (past the inline cap) carries the bounded `bash_output` header and the file path the
        // desktop renders (packages/shared/src/bash-output-display.ts); `output` is the raw merged
        // head, not the trimmed model text.
        if self.settings.node_desktop && total > INLINE_LIMIT as u64 {
            let mut shown = text(body);
            shown.display = json!({
                "kind": "bash_output",
                "output": head,
                "truncated": true,
                "outputPath": collected.output_file,
            });
            return Ok(Ran::Shown(shown));
        }
        Ok(Ran::Text(body))
    }
}

impl BashTool {
    /// The result of a command that went to the background. Under node_desktop it carries its output file in a
    /// hook-only display: Node's backgrounded result sets `persistedOutputPath` to the task's output file, which the
    /// PostToolUse input names in `artifactRefs`. Node shows no display for it, so the pipeline drops this one after
    /// the hook (specs/fork-rust-hook-request-id-artifact-refs.md).
    fn backgrounded(&self, body: String, output_file: &str) -> Ran {
        if !self.settings.node_desktop {
            return Ran::Text(body);
        }
        let mut shown = text(body);
        shown.display = json!({
            "kind": crate::pipeline_hooks::HOOK_ONLY_DISPLAY,
            "outputPath": output_file,
        });
        Ran::Shown(shown)
    }
}

/// Fork (node_desktop): the errno name for the settlement read failure — Node's unavailable text
/// carries the OS error code (`ENOENT` and friends). The file was unreadable at settlement, so it
/// is missing (`ENOENT`) or something equally unusual (`unknown`); the plain stat keeps this
/// best-effort instead of failing the result over a diagnostic lookup.
async fn read_failure_code(context: &ToolUseContext, output_file: &str) -> String {
    use rust_cli_kernel_api::env_files::StatFile;
    let request = StatFile {
        path: EnvPath::new(output_file),
    };
    match context
        .machine
        .files()
        .stat(&context.workspace, request)
        .await
    {
        Ok(None) => "ENOENT".to_owned(),
        Ok(Some(_)) | Err(_) => "unknown".to_owned(),
    }
}

/// 结果写了输出文件的路径、调用又在远端机器上时，加一句文件在哪台机器（远端执行 F98，remote-exec.md §25.2.3）。
///
/// 缺陷修复（Docker 试用 L1）：以前只写路径与“use Read on that file path”，模型照做（不写 `machine`）在本机读，得到
/// “File does not exist”；文件在执行命令的那台机器上。本机的调用不变（逐字照参照版本）。
fn file_on_machine(text: String, context: &ToolUseContext) -> String {
    if context.machine.is_primary() {
        return text;
    }
    let note = rust_cli_prompts::texts::render(
        rust_cli_prompts::texts::remote_output_file(),
        &[("machine", context.machine.name().as_str())],
    );
    format!("{text}\n{note}")
}

/// 命令的任一子命令去掉包装（`timeout`、`nohup`、安全的环境变量等）后第一个词是 `cd`、`pushd`、`popd` 或 `chdir`。
/// 解析不了时按 `&&`、`||`、`;`、`|`、换行粗拆。
fn changes_directory(command: &str) -> bool {
    const NAMES: [&str; 4] = ["cd", "pushd", "popd", "chdir"];
    let analysis = rust_cli_policy::analyze(command);
    let parts: Vec<String> = if analysis.has_parse_errors
        || analysis.has_unsupported_syntax
        || analysis.commands.is_empty()
    {
        command
            .split(['&', '|', ';', '\n'])
            .map(|part| part.trim_start().trim_start_matches(['(', '{']).to_owned())
            .collect()
    } else {
        analysis
            .commands
            .into_iter()
            .map(|invocation| invocation.command_text)
            .collect()
    };
    parts.iter().any(|part| {
        rust_cli_policy::strip_safe_wrappers(part)
            .split_whitespace()
            .next()
            .is_some_and(|word| NAMES.contains(&word))
    })
}

#[cfg(test)]
#[path = "bash_tests.rs"]
mod tests;
