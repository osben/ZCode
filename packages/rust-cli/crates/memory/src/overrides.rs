//! The persisted prompt overrides of the memory sections (specs/fork-rust-project-memory.md section 7, decision 1).
//!
//! Node's loader (`bootstrap/src/system-prompt.ts`) reads `<home>/.zcode/system-prompt/<key>.md` for each of eight keys when a
//! session's runtime is created: a present file with text left after `trim` replaces that section's built-in body. The three
//! memory keys are read by [`load_memory_overrides`], the five system prompt keys of the desktop by
//! [`load_system_prompt_overrides`] (specs/fork-rust-system-prompt-keys.md).

use std::path::Path;

use rust_cli_kernel_api::prompt_overrides::SystemPromptOverrides;

use crate::js::trim_js;

const DIRECTORY: &str = "system-prompt";

/// The overrides of the memory prompts. A key without a usable file is None and keeps the built-in text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryOverrides {
    /// `memory-guidance`: the `# Memory` section body (`{{memoryRoot}}` is substituted).
    pub guidance: Option<String>,
    /// `memory-extraction`: the extraction prompt body.
    pub extraction: Option<String>,
    /// `memory-dream`: the dream prompt body; its tail is never replaceable.
    pub dream: Option<String>,
}

/// Reads the three memory override files below `home` (the user's home, `HOME` first as in Node). A missing file is the
/// normal case; any other read failure is logged and keeps the built-in text.
pub async fn load_memory_overrides(home: &Path) -> MemoryOverrides {
    let directory = home.join(".zcode").join(DIRECTORY);
    let (guidance, extraction, dream) = tokio::join!(
        read(&directory, "memory-guidance"),
        read(&directory, "memory-extraction"),
        read(&directory, "memory-dream"),
    );
    MemoryOverrides {
        guidance,
        extraction,
        dream,
    }
}

/// Fork (specs/fork-rust-communication-prompt.md, specs/fork-rust-system-prompt-keys.md): the five keys of the desktop's
/// system prompt (`cli-prefix`, `identity-intro`, `harness`, `communication`, `context-management`), read the same way as the
/// memory keys. They have their own reader because they are not memory prompts and must work with memory off.
pub async fn load_system_prompt_overrides(home: &Path) -> SystemPromptOverrides {
    let directory = home.join(".zcode").join(DIRECTORY);
    let (cli_prefix, identity_intro, harness, communication, context_management) = tokio::join!(
        read(&directory, "cli-prefix"),
        read(&directory, "identity-intro"),
        read(&directory, "harness"),
        read(&directory, "communication"),
        read(&directory, "context-management"),
    );
    SystemPromptOverrides {
        cli_prefix,
        identity_intro,
        harness,
        communication,
        context_management,
    }
}

async fn read(directory: &Path, key: &str) -> Option<String> {
    let path = directory.join(format!("{key}.md"));
    match rust_cli_fs::read_optional(&path).await {
        Ok(Some(bytes)) => {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = trim_js(&text);
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                event = "memory.prompt_override.unreadable",
                file = %format!("{key}.md"),
                error = %error,
                "failed to read a system prompt override file"
            );
            None
        }
    }
}

#[cfg(test)]
#[path = "overrides_tests.rs"]
mod tests;
