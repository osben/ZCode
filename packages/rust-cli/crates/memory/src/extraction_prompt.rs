//! Fork (specs/fork-rust-project-memory.md, slice 4): Node's extraction prompt (`core/src/memory/extraction.ts`
//! `buildMemoryExtractionPrompt`) and the manifest line (`core/src/memory/recall/manifest.ts` `formatMemoryManifest`).
//!
//! The prompt body and the existing-memories block are written by `scripts/rust-cli/project-memory-extraction-goldens.ts` from
//! Node's constant, so the dash in them is Node's own and nothing here types it.

use rust_cli_prompts::texts::{self, render_words};

use crate::js::trim_js;

/// One memory file as the extraction prompt lists it (Node `MemoryManifestEntry`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Relative to the memory root, `/` separated.
    pub filename: String,
    pub mtime_ms: i64,
    pub description: Option<String>,
    /// One of `user`, `feedback`, `project`, `reference`.
    pub kind: Option<String>,
}

/// Node `new Date(ms).toISOString()`.
pub(crate) fn iso_timestamp(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let in_day = ms.rem_euclid(86_400_000);
    // Howard Hinnant's civil-from-days, proleptic Gregorian as JS.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("+{year:06}")
    };
    format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000
    )
}

/// Node `formatMemoryManifest`: one line per entry.
pub fn format_manifest(manifest: &[ManifestEntry]) -> String {
    manifest
        .iter()
        .map(|entry| {
            let kind = entry
                .kind
                .as_deref()
                .map(|kind| format!("[{kind}] "))
                .unwrap_or_default();
            let base = format!(
                "- {kind}{} ({})",
                entry.filename,
                iso_timestamp(entry.mtime_ms)
            );
            match entry.description.as_deref().filter(|text| !text.is_empty()) {
                Some(description) => format!("{base}: {description}"),
                None => base,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Node `buildMemoryExtractionPrompt`. `override_body` is the `memory-extraction` override; a blank one keeps the default
/// body. Placeholders are Node's `renderSystemPromptTemplate`: one pass over the template, so a value is never expanded again.
pub fn build_extraction_prompt(
    manifest: &[ManifestEntry],
    message_count: usize,
    override_body: Option<&str>,
) -> String {
    let existing = if manifest.is_empty() {
        String::new()
    } else {
        render_words(
            texts::project_memory_extraction_existing(),
            &[("manifest", &format_manifest(manifest))],
        )
    };
    let body: &str = match override_body.map(trim_js) {
        Some(body) if !body.is_empty() => body,
        _ => texts::project_memory_extraction(),
    };
    render_words(
        body,
        &[
            ("existingMemories", &existing),
            ("messageCount", &message_count.to_string()),
        ],
    )
}

#[cfg(test)]
#[path = "extraction_prompt_tests.rs"]
mod tests;
