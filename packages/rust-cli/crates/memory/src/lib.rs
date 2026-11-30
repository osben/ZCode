//! 记忆（docs/specs/rust-cli/memory.md）。
//!
//! 自动记忆目录所在的项目根（[`project_root`]）、`MEMORY.md` 索引的截断
//! （[`entrypoint`]）。目录在本机存储里，由入口经 `rust-cli-fs` 创建，本 crate 不做 IO。
//!
//! Fork (specs/fork-rust-project-memory.md, slice 4): the project profile's extraction. [`Scheduler`] is the per-session state
//! machine (running slot, latest pending slot, cursor), [`evaluate`] its gate, [`build_extraction_prompt`] and [`scan_manifest`] the
//! prompt, and [`run_agent_loop`] the loop that `/dream` reuses. Only the manifest scan reads files.
//!
//! 未覆盖：MEMORY.md 作为 AutoMem 规则文件宣布（交给 context）、相关记忆召回、整理、子代理记忆（memory.md §1）。

mod agent_loop;
mod blocks;
#[cfg(test)]
mod dream_golden;
mod dream_journal;
mod dream_lock;
mod dream_sessions;
mod dream_text;
pub mod entrypoint;
mod extraction_gate;
#[cfg(test)]
mod extraction_golden;
mod extraction_prompt;
mod extraction_scheduler;
mod ids;
mod index;
mod js;
mod manifest;
mod overrides;
mod project;
mod project_root;

pub use agent_loop::{
    AgentCall, AgentHost, Ending, Executed, MISSING_RESULT, Reply, run_agent_loop,
    run_agent_loop_in_place,
};
pub use dream_journal::{
    Action as JournalAction, DIRECTORY_NAME as JOURNAL_DIRECTORY, Item as JournalItem,
    Outcome as JournalOutcome, Run as JournalRun, RunHandle as JournalHandle,
    Status as JournalStatus, Trigger as JournalTrigger, begin as begin_journal,
    list_runs as list_journal_runs, record_skip as record_journal_skip,
};
pub use dream_lock::{
    acquire as acquire_dream_lock, last_consolidated_at, restore_after_failure,
    write_consolidated_at,
};
pub use dream_sessions::select_dream_sessions;
pub use dream_text::{
    DreamCommand, TASK_DESCRIPTION as DREAM_TASK_DESCRIPTION, activity_label, build_dream_prompt,
    completed_description, final_assistant_text, format_memory_update, notification_text,
    notification_title, parse_dream_command, request_label, skip_reply, started_reply,
    update_summary, usage_reply,
};
pub use extraction_gate::{Decision, PathScope, SkipReason, evaluate};
pub use extraction_prompt::{ManifestEntry, build_extraction_prompt, format_manifest};
pub use extraction_scheduler::{Run, Scheduler, Snapshot, Status};
pub use ids::IdSource;
pub use index::format_project_memory_index;
pub use manifest::scan_manifest;
pub use overrides::{MemoryOverrides, load_memory_overrides, load_system_prompt_overrides};
pub use project::project_root;
pub use project_root::ProjectMemoryRoot;
