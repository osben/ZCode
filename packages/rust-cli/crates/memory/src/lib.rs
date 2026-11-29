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
pub mod entrypoint;
mod extraction_gate;
#[cfg(test)]
mod extraction_golden;
mod extraction_prompt;
mod extraction_scheduler;
mod index;
mod js;
mod manifest;
mod overrides;
mod project;
mod project_root;

pub use agent_loop::{
    AgentCall, AgentHost, Ending, Executed, MISSING_RESULT, Reply, run_agent_loop,
};
pub use extraction_gate::{Decision, PathScope, SkipReason, evaluate};
pub use extraction_prompt::{ManifestEntry, build_extraction_prompt, format_manifest};
pub use extraction_scheduler::{Run, Scheduler, Snapshot, Status};
pub use index::format_project_memory_index;
pub use manifest::scan_manifest;
pub use overrides::{MemoryOverrides, load_memory_overrides};
pub use project::project_root;
pub use project_root::ProjectMemoryRoot;
