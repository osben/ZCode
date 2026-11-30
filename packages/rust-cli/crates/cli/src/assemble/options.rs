//! 入口给内核的可选能力：自动记忆目录（docs/specs/rust-cli/memory.md §2）、压缩配置
//! （docs/specs/rust-cli/compact.md §2）、模型端口的流空闲看门狗（stall-visibility.md §2.2）与任务工具的
//! 开关（agents.md §7）。
//! 环境变量从启动时的快照取。

use std::ops::RangeInclusive;
use std::sync::Arc;

use rust_cli_base::secret::EnvSnapshot;
use rust_cli_kernel_api::env::WorkspaceRef;
use rust_cli_kernel_api::machine::MachineEnv;
use rust_cli_kernel_api::provider::ModelLimits;
use rust_cli_model::{
    BYTE_IDLE_MAX, BYTE_IDLE_MIN, ByteIdle, EVENT_IDLE_FLOOR, RetryPolicy, STALL_NOTICE, StreamIdle,
};
use rust_cli_paths::StoragePaths;
use rust_cli_runtime::{AutoCompactAt, CompactConfig, CompactThresholds};

/// 关掉自动压缩并去掉“Run /compact”提示的变量（F55：以前在一个函数里写了两次）。
const DISABLE_COMPACT: &str = rust_cli_base::names::env::DISABLE_COMPACT;

/// `IS_SANDBOX` 的名字与两种读法只在这里（修复线 F58，README §4.1）：两处用不同的
/// 真值判断。
const IS_SANDBOX: &str = rust_cli_base::names::env::IS_SANDBOX;

/// 过载时一直重试：`IS_SANDBOX` 有非空的值（值是字符串，JS 里非空字符串
/// 都是真，`"0"` 也是）。
pub(crate) fn is_sandbox(snapshot: &EnvSnapshot) -> bool {
    snapshot.raw(IS_SANDBOX).is_some()
}

/// root 下允许 bypass 模式（cli-args.md §5.2）：`IS_SANDBOX` 等于 `1`（不等于时拒绝，
/// `flags::refuse_root_bypass`）。
pub(crate) fn is_sandbox_one(snapshot: &EnvSnapshot) -> bool {
    snapshot.get(IS_SANDBOX) == Some("1")
}

/// 任务工具的显式开关：
/// `ZCODE_ENABLE_TASKS` 为假时关闭（优先）；`ZCODE_ENABLE_TODO_TOOLS` 为真时打开（
/// opt-in）；都没有时 None，按模型决定（`rust_cli_agents::task_tools_enabled`，agents.md §7）。
///
/// 环境变量的名字（修复线 F42，config.md §2.5）：本文件读的变量都是 `ZCODE_*`。
///
/// 缺陷修复（R4 F6）：原来入口不读这两个变量，opt-in 恒为假，默认模型下 TaskCreate 报
/// No such tool。
pub(crate) fn task_tools(snapshot: &EnvSnapshot) -> Option<bool> {
    if snapshot.off(rust_cli_base::names::env::ZCODE_ENABLE_TASKS) {
        Some(false)
    } else if snapshot.flag(rust_cli_base::names::env::ZCODE_ENABLE_TODO_TOOLS) {
        Some(true)
    } else {
        None
    }
}

/// Whether this process offers zcode-rs auto-memory. Fork: the desktop app-server never does, because Node's desktop
/// agent has no such section (specs/fork-rust-agent-parity.md, "No zcode-rs auto-memory on the desktop app-server").
pub(crate) fn offers_auto_memory(snapshot: &EnvSnapshot, node_desktop: bool) -> bool {
    !node_desktop && !snapshot.flag(rust_cli_base::names::env::ZCODE_DISABLE_AUTO_MEMORY)
}

/// Fork: how this process picks Project instruction files. The desktop app-server follows Node (nearest `AGENTS.md`, nothing
/// above the git root); the TUI and `-p` keep loading every ancestor (specs/fork-rust-agent-parity.md, "Project
/// instruction file lookup on the desktop app-server").
pub(crate) fn instruction_lookup(node_desktop: bool) -> rust_cli_runtime::InstructionLookup {
    if node_desktop {
        rust_cli_runtime::InstructionLookup::Node
    } else {
        rust_cli_runtime::InstructionLookup::AllAncestors
    }
}

/// Fork: which Communication text this process sends. The desktop app-server sends Node's text and honours the `communication`
/// override file; the TUI and `-p` keep the short zcode-rs sections (specs/fork-rust-communication-prompt.md).
pub(crate) fn communication_prompt(node_desktop: bool) -> rust_cli_runtime::CommunicationPrompt {
    if node_desktop {
        rust_cli_runtime::CommunicationPrompt::Node
    } else {
        rust_cli_runtime::CommunicationPrompt::Lean
    }
}

/// Fork: the Host's reply language reader is installed on the desktop app-server only; the TUI and `-p` have no Host to ask,
/// so they read nothing and announce nothing (specs/fork-rust-reply-language.md, L11).
pub(crate) fn reply_language(
    node_desktop: bool,
    reader: Option<Arc<dyn rust_cli_kernel_api::reply_language::ReplyLanguageSource>>,
) -> Option<Arc<dyn rust_cli_kernel_api::reply_language::ReplyLanguageSource>> {
    reader.filter(|_| node_desktop)
}

/// 自动记忆目录：建好后返回给提示词的展示文本（末尾带分隔符）；关闭或建不了时为 None。项目根经主 env 的文件端口
/// 找，目录的位置与建法由 `layout` 决定（deployment.md §19.1）。
pub(crate) async fn memory_dir(
    machine: &MachineEnv,
    layout: &crate::assemble::env_layout::EnvLayout,
    paths: &StoragePaths,
    workspace: &WorkspaceRef,
    snapshot: &EnvSnapshot,
    node_desktop: bool,
) -> Option<String> {
    if !offers_auto_memory(snapshot, node_desktop) {
        return None;
    }
    let project = rust_cli_memory::project_root(machine.files().as_ref(), workspace).await;
    layout
        .memory_dir(machine, paths, workspace, project.as_str())
        .await
}

/// `m` 后缀的倍数（百万 token）。
const MILLION_TOKENS: f64 = 1e6;
/// `k` 后缀与按千计的写法的倍数（千 token）。
const THOUSAND_TOKENS: f64 = 1e3;
/// 不带后缀时按千计的取值范围（`200` 是 200k）。
const BARE_THOUSANDS: RangeInclusive<f64> = 100.0..=1000.0;

/// `ZCODE_AUTO_COMPACT_WINDOW`：`200k`、`1m`、`100`–`1000`（按千计）或 token 数。
fn window(value: &str) -> Option<u64> {
    let text = value.trim().to_ascii_lowercase();
    let number = |digits: &str| digits.replace(['_', ','], "").parse::<f64>().ok();
    let tokens = if let Some(digits) = text.strip_suffix('m') {
        number(digits)? * MILLION_TOKENS
    } else if let Some(digits) = text.strip_suffix('k') {
        number(digits)? * THOUSAND_TOKENS
    } else {
        let parsed = number(&text)?;
        if BARE_THOUSANDS.contains(&parsed) {
            parsed * THOUSAND_TOKENS
        } else {
            parsed
        }
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (tokens.is_finite() && tokens > 0.0).then(|| tokens.round() as u64)
}

/// `limits`：压缩的上限查询（平台层或显式覆盖的内置规则，修复线 F61：两种模式都接，compact.md §2）；
/// `max_output_tokens` 是入口读一次的 `ZCODE_MAX_OUTPUT_TOKENS`（F58）。配置的 `compact.autoThresholdTokens` 由入口放进
/// 返回值的 `at`（compact.md §2.3）。
pub(crate) fn compact(
    snapshot: &EnvSnapshot,
    max_output_tokens: Option<u32>,
    limits: Arc<dyn ModelLimits>,
) -> CompactConfig {
    CompactConfig {
        auto: !snapshot.flag(DISABLE_COMPACT)
            && !snapshot.flag(rust_cli_base::names::env::DISABLE_AUTO_COMPACT),
        // `DISABLE_COMPACT` 设了时“上下文快满”的提示不接“Run /compact”（compact.md §2.1）。
        compact_command: !snapshot.flag(DISABLE_COMPACT),
        thresholds: CompactThresholds {
            pct_override: snapshot
                .text(rust_cli_base::names::env::ZCODE_AUTOCOMPACT_PCT_OVERRIDE)
                .and_then(|value| value.parse().ok()),
            window_override: snapshot
                .text(rust_cli_base::names::env::ZCODE_AUTO_COMPACT_WINDOW)
                .and_then(window),
            // 摘要的输出预留也看输出上限（compact.md §2，F42）。
            max_output_tokens: max_output_tokens.map(u64::from),
            at: None,
        },
        at: AutoCompactAt::default(),
        limits: Some(limits),
        blocking: true,
    }
}

/// 只给测试用的声明（`_ZCODE_ASSUME_*`，model.md §6）是否生效：入口显式传入，单元测试两种都传。
///
/// 工作线 F52b（用户决定 2026-10-22）：只在 debug 构建读，release 构建完全不读、设了也没有作用。以前发布版也读，
/// `_ZCODE_ASSUME_TOOL_SEARCH` 能在任何端点上强制打开 ToolSearch，违背“只在 z.ai / bigmodel 的端点开”。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestDeclarations {
    Accepted,
    Ignored,
}

impl TestDeclarations {
    /// 本次构建的取值：debug 构建接受（本地对照测试跑 `target/debug/zcode-rs`），release 构建忽略。
    pub(crate) const BUILD: Self = if cfg!(debug_assertions) {
        Self::Accepted
    } else {
        Self::Ignored
    };
}

/// 两个只给测试用的声明的取值（只对显式覆盖的端点生效，平台层的端点照常查方案表）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Assumptions {
    /// `_ZCODE_ASSUME_FIRST_PARTY_BASE_URL`：按 Anthropic 官方
    /// 端点查方案表与能力规则。测试连本地 fixture 时用它发第一方形状。
    pub first_party: bool,
    /// `_ZCODE_ASSUME_TOOL_SEARCH`（工作线 F52）：当作支持延迟加载工具（`tool_reference`）的端点，用原生 ToolSearch。
    /// 工作线 F89 起产品路径一律本地（tools-more.md §3.2.2），这是选到原生的唯一途径，原生的实现靠它保留测试；不声明时
    /// 是本地 ToolSearch（F84 时原生只给 z.ai / bigmodel 的端点；F84 以前不声明是不开）。不是给用户的开关。
    pub tool_search: bool,
    /// `_ZCODE_ASSUME_MONITOR_OFF`（工作线 F83）：关掉 Monitor 与它带动的文字，等于对齐基准的开关关着
    /// （tools-more.md §19.1）。不是给用户的开关。
    pub monitor_off: bool,
    /// `_ZCODE_ASSUME_LOOPBACK_EXECUTOR`（远端执行 R1，remote-exec.md §18.6）：本机的执行端口经 loopback 走子进程
    /// `zcode executor --stdio`，验证远端实现与本机结果相同。不是给用户的开关。
    pub loopback: bool,
    /// `_ZCODE_ASSUME_LOOPBACK_MACHINES`（远端执行 R3，remote-exec.md §20.10）：`machines.json` 里连着的机器经 loopback
    /// 连接（每台一个执行器子进程，工作目录是那台机器的工作目录），`-p` 也连。不是给用户的开关。
    pub loopback_machines: bool,
    /// `_ZCODE_ASSUME_RULE_MODEL=<模型 ID>`（工作线 F121，model.md §11.1）：显式覆盖的能力与上限按这个模型 ID 查内置规则，
    /// 请求里的模型仍是选择的模型。轨迹比对的本工程一侧用它让 GLM 拿到对齐基准里 opus 的能力。不是给用户的开关。
    pub rule_model: Option<String>,
    /// `_ZCODE_ASSUME_SSH_MACHINES`（远端执行 R3，remote-exec.md §20.10）：`-p` 也经 SSH 连 `machines.json` 里连着的机器
    /// （同步连完再开始），`_ZCODE_ASSUME_SSH_CONFIG` / `_ZCODE_ASSUME_SSH_ARTIFACT` 用于这些机器。不是给用户的开关。
    pub ssh_machines: bool,
}

/// 机器清单里的机器经 SSH 时，只给测试的 ssh 配置文件与上传用的产物（R3，remote-exec.md §20.10；只在 debug 构建读）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MachineSsh {
    /// `_ZCODE_ASSUME_SSH_CONFIG`。
    pub config: Option<String>,
    /// `_ZCODE_ASSUME_SSH_ARTIFACT`。
    pub artifact: Option<String>,
    /// `_ZCODE_ASSUME_NPM_REGISTRY`（F100，remote-exec.md §26.7）：执行器的 npm 来源换成这个假注册表的根（debug 构建的版本
    /// npm 上没有，不给就不下载）。不是给用户的开关。
    pub npm_registry: Option<String>,
}

/// 测试声明的取值：原值（不去空白），只有空白时当没设。
fn declared_text(env: &EnvSnapshot, name: &str) -> Option<String> {
    env.get(name)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

/// 读 [`MachineSsh`]；`Ignored` 时什么都不读。
pub(crate) fn machine_ssh(declarations: TestDeclarations, env: &EnvSnapshot) -> MachineSsh {
    if declarations == TestDeclarations::Ignored {
        return MachineSsh::default();
    }
    let value = |name: &str| declared_text(env, name);
    MachineSsh {
        config: value(rust_cli_base::names::env::_ZCODE_ASSUME_SSH_CONFIG),
        artifact: value(rust_cli_base::names::env::_ZCODE_ASSUME_SSH_ARTIFACT),
        npm_registry: value(rust_cli_base::names::env::_ZCODE_ASSUME_NPM_REGISTRY),
    }
}

/// `_ZCODE_ASSUME_BASE_URL`（修复线 F113，docs/specs/rust-cli/provider-errors.md D13）：查请求方案与厂商的错误码表时
/// 把端点当成这个地址，请求仍发到真实地址（本地夹具走到智谱的方案与码表）。不是给用户的开关；`Ignored` 时不读。
pub(crate) fn assumed_base_url(
    declarations: TestDeclarations,
    env: &EnvSnapshot,
) -> Option<String> {
    if declarations == TestDeclarations::Ignored {
        return None;
    }
    declared_text(env, rust_cli_base::names::env::_ZCODE_ASSUME_BASE_URL)
}

/// 只给测试的 SSH 入口（远端执行 R2，remote-exec.md §19.11）：本机的执行端口换成经 SSH 连到 `destination` 的远端环境。
/// 只在 debug 构建读（同 `_ZCODE_ASSUME_*`）；不是给用户的开关（机器清单与 `/machines` 在 R3 / R4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SshAssumption {
    /// `_ZCODE_ASSUME_SSH_EXECUTOR`：SSH 目标。
    pub destination: String,
    /// `_ZCODE_ASSUME_SSH_CONFIG`：给 ssh 的 `-F <文件>`。
    pub config: Option<String>,
    /// `_ZCODE_ASSUME_SSH_ARTIFACT`：上传用的 Linux 产物（架构从 ELF 头读）。
    pub artifact: Option<String>,
}

/// 读 SSH 测试入口；没设目标或 `Ignored` 时 None。
pub(crate) fn ssh_assumption(
    declarations: TestDeclarations,
    env: &EnvSnapshot,
) -> Option<SshAssumption> {
    if declarations == TestDeclarations::Ignored {
        return None;
    }
    let value = |name: &str| declared_text(env, name);
    Some(SshAssumption {
        destination: value(rust_cli_base::names::env::_ZCODE_ASSUME_SSH_EXECUTOR)?,
        config: value(rust_cli_base::names::env::_ZCODE_ASSUME_SSH_CONFIG),
        artifact: value(rust_cli_base::names::env::_ZCODE_ASSUME_SSH_ARTIFACT),
    })
}

/// Monitor 开不开（工作线 F83，用户决定 2026-10-24 产品缺省开）：同 Bash 的条件——Windows 上要找到 Git Bash；只给测试用的
/// 声明关掉。
pub(crate) fn monitor(assume: &Assumptions, bash_found: bool) -> bool {
    !assume.monitor_off && (!cfg!(windows) || bash_found)
}

/// 读测试声明（取值是 `1` / `true` / `yes` / `on`，不区分大小写）。`Ignored` 时什么都不读。
pub(crate) fn assumptions(declarations: TestDeclarations, env: &EnvSnapshot) -> Assumptions {
    let declared = |name: &str| env.flag(name);
    match declarations {
        TestDeclarations::Ignored => Assumptions::default(),
        TestDeclarations::Accepted => Assumptions {
            first_party: declared(rust_cli_base::names::env::_ZCODE_ASSUME_FIRST_PARTY_BASE_URL),
            tool_search: declared(rust_cli_base::names::env::_ZCODE_ASSUME_TOOL_SEARCH),
            monitor_off: declared(rust_cli_base::names::env::_ZCODE_ASSUME_MONITOR_OFF),
            loopback: declared(rust_cli_base::names::env::_ZCODE_ASSUME_LOOPBACK_EXECUTOR),
            loopback_machines: declared(rust_cli_base::names::env::_ZCODE_ASSUME_LOOPBACK_MACHINES),
            ssh_machines: declared(rust_cli_base::names::env::_ZCODE_ASSUME_SSH_MACHINES),
            rule_model: env
                .text(rust_cli_base::names::env::_ZCODE_ASSUME_RULE_MODEL)
                .map(str::to_owned),
        },
    }
}

/// Node `Number(text)` for the forms an environment variable can carry: decimal and exponent text, and the `0x`, `0o`
/// and `0b` prefixes. Rust's `f64` parser also accepts `inf` and `nan` (rejected later as non-finite) and rejects the
/// prefixed forms, which is the one difference this covers.
fn js_number(text: &str) -> Option<f64> {
    let text = text.trim();
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix)
                .ok()
                .map(|value| value as f64);
        }
    }
    text.parse::<f64>().ok()
}

/// Node `parseNonNegativeInteger`: unset or blank is unset; a finite number at or above 0 is floored; anything else is
/// ignored.
fn non_negative_integer(snapshot: &EnvSnapshot, name: &str) -> Option<f64> {
    js_number(snapshot.text(name)?)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(f64::floor)
}

/// Node `parsePositiveNumber`: a finite number above 0, fraction kept.
fn positive_number(snapshot: &EnvSnapshot, name: &str) -> Option<f64> {
    js_number(snapshot.text(name)?).filter(|value| value.is_finite() && *value > 0.0)
}

/// Fork: the model retry policy from Node's four `ZCODE_MODEL_RETRY_*` variables (`retry-policy.ts`;
/// specs/fork-rust-model-retry-env.md). Each variable is read on its own: unset, blank or invalid keeps that default and
/// leaves the others alone.
pub(crate) fn model_retry(snapshot: &EnvSnapshot) -> RetryPolicy {
    use rust_cli_base::names::env;
    let default = RetryPolicy::default();
    let millis = |value: f64| std::time::Duration::from_millis(value.min(u64::MAX as f64) as u64);
    let max_backoff = non_negative_integer(snapshot, env::ZCODE_MODEL_RETRY_MAX_DELAY_MS)
        .map_or(default.max_backoff, millis);
    RetryPolicy {
        max_retries: non_negative_integer(snapshot, env::ZCODE_MODEL_RETRY_MAX_RETRIES)
            .map_or(default.max_retries, |value| {
                value.min(f64::from(u32::MAX)) as u32
            }),
        base_delay: non_negative_integer(snapshot, env::ZCODE_MODEL_RETRY_BASE_DELAY_MS)
            .map_or(default.base_delay, millis),
        backoff_factor: positive_number(snapshot, env::ZCODE_MODEL_RETRY_BACKOFF_FACTOR)
            .unwrap_or(default.backoff_factor),
        max_backoff,
        ..default
    }
}

/// 流空闲看门狗（docs/specs/rust-cli/stall-visibility.md §2.2）：
/// 事件级上限只能调大到不少于 300 s；字节级可单独设，夹在 [10 s, 30 min]，没设时按端点。
pub(crate) fn stream_idle(snapshot: &EnvSnapshot) -> StreamIdle {
    let requested = snapshot.millis(rust_cli_base::names::env::ZCODE_STREAM_IDLE_TIMEOUT_MS);
    let event_limit = requested.map_or(EVENT_IDLE_FLOOR, |limit| limit.max(EVENT_IDLE_FLOOR));
    let bytes = match snapshot.millis(rust_cli_base::names::env::ZCODE_BYTE_STREAM_IDLE_TIMEOUT_MS)
    {
        Some(limit) => ByteIdle::Fixed(limit),
        None if requested.is_some() => ByteIdle::Fixed(event_limit),
        None => ByteIdle::Endpoint,
    };
    let bytes = match bytes {
        ByteIdle::Fixed(limit) => ByteIdle::Fixed(limit.clamp(BYTE_IDLE_MIN, BYTE_IDLE_MAX)),
        ByteIdle::Endpoint => ByteIdle::Endpoint,
    };
    StreamIdle {
        // 开关：`0` / `false` / `no` / `off` 关闭，其余（含没设）开启。
        events: (!snapshot.off(rust_cli_base::names::env::ZCODE_ENABLE_STREAM_WATCHDOG))
            .then_some(event_limit),
        bytes: (!snapshot.off(rust_cli_base::names::env::ZCODE_ENABLE_BYTE_WATCHDOG))
            .then_some(bytes),
        stall_notice: STALL_NOTICE,
    }
}

#[cfg(test)]
#[path = "options_tests.rs"]
mod tests;
