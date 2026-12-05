//! The desktop's system blocks with the four keys `cli-prefix`, `identity-intro`, `harness` and `context-management`
//! (specs/fork-rust-system-prompt-keys.md), through the assembler: which requests get an override, the incognito toggles,
//! `--system-prompt`, the cache scope, and the lean profile (TUI, `-p`). Expected texts come from Node's golden
//! (`tests/golden/system-prompt-keys.json`).

use std::sync::atomic::Ordering;

use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_kernel_api::model::{QuerySource, SystemBlock};
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::prompt_overrides::SystemPromptOverrides;
use rust_cli_kernel_api::provider::ModelCapabilities;
use rust_cli_kernel_api::side_request::SideSource;
use serde_json::Value;

use crate::communication_tests::{Overrides, assembler_with, human, request};
use crate::{CommunicationPrompt, ContextConfig, OutputStyle, Surface};

fn golden() -> Value {
    serde_json::from_str(include_str!("../tests/golden/system-prompt-keys.json")).unwrap()
}

/// What Node's `buildIdentitySection` rendered for the golden case of this name.
fn identity(name: &str) -> String {
    golden()["identity"]["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no golden case {name}"))["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn config(prompt: CommunicationPrompt) -> ContextConfig {
    let mut config = ContextConfig::new(Surface::Print);
    config.communication = prompt;
    config
}

fn all_keys() -> SystemPromptOverrides {
    SystemPromptOverrides {
        cli_prefix: Some("Mine, first.".to_owned()),
        identity_intro: Some("Mine, intro.".to_owned()),
        harness: Some("# Harness\n- Mine, harness.".to_owned()),
        communication: None,
        context_management: Some("# Mine, context\nKeep it short.".to_owned()),
    }
}

fn mcs(request: ContextRequest, on: bool) -> ContextRequest {
    ContextRequest {
        capabilities: Some(ModelCapabilities {
            supports_mid_conversation_system: on,
            ..ModelCapabilities::default()
        }),
        ..request
    }
}

async fn blocks(context: &crate::PromptAssembler, request: ContextRequest) -> Vec<SystemBlock> {
    context
        .step(request, &[human()])
        .await
        .expect("a request is built")
        .system
}

fn main_request() -> ContextRequest {
    mcs(request(QuerySource::MainThread), true)
}

fn scope(block: &SystemBlock) -> Option<&str> {
    block.cache_control.as_ref().unwrap().scope.as_deref()
}

#[tokio::test]
async fn the_default_blocks_are_nodes() {
    let context = assembler_with(config(CommunicationPrompt::Node), None, None);
    let system = blocks(&context, main_request()).await;
    assert_eq!(system.len(), 3);
    assert_eq!(system[0].text, golden()["cliPrefix"]["default"]);
    assert_eq!(system[0].cache_control, None);
    assert_eq!(system[1].text, identity("default"));
    assert_eq!(scope(&system[1]), Some("global"));
    assert!(system[2].text.contains("# Context management\n"));
    assert!(
        system[2]
            .text
            .contains(golden()["contextManagement"]["default"].as_str().unwrap())
    );
    // A model without mid-conversation system turns gets the reminder wording.
    let system = blocks(&context, mcs(request(QuerySource::MainThread), false)).await;
    assert_eq!(
        system[1].text,
        identity("default without mid-conversation system turns")
    );
}

#[tokio::test]
async fn an_output_style_uses_nodes_style_intro_and_an_intro_override_beats_it() {
    let mut styled = config(CommunicationPrompt::Node);
    styled.output_style = Some(OutputStyle {
        name: "Style".to_owned(),
        keep_coding_instructions: true,
    });
    let context = assembler_with(styled.clone(), None, None);
    let system = blocks(&context, main_request()).await;
    assert_eq!(system[1].text, identity("output style"));
    assert_eq!(scope(&system[1]), Some("global"));

    let overrides = Overrides::with(SystemPromptOverrides {
        identity_intro: Some("I am the intro.".to_owned()),
        ..SystemPromptOverrides::default()
    });
    let context = assembler_with(styled, Some(overrides), None);
    let system = blocks(&context, main_request()).await;
    assert_eq!(
        system[1].text,
        identity("intro override beats the output style")
    );
}

#[tokio::test]
async fn each_key_replaces_its_own_part() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(config(CommunicationPrompt::Node), Some(overrides), None);
    let system = blocks(&context, main_request()).await;
    assert_eq!(system.len(), 3);
    assert_eq!(system[0].text, "Mine, first.");
    assert_eq!(system[0].cache_control, None);
    let expected = format!(
        "\nMine, intro.\n\n{}\n\n# Harness\n- Mine, harness.",
        rust_cli_prompts::texts::security()
    );
    assert_eq!(system[1].text, expected);
    // Context management: one section with the override, no Working style paragraph.
    let session = &system[2].text;
    assert!(session.contains("# Mine, context\nKeep it short."));
    assert!(!session.contains("# Context management"));
    assert!(!session.contains("When you have enough information to act, act."));
    // The sections that no key owns stay.
    assert!(session.contains("# Communicating with the user"));
}

#[tokio::test]
async fn the_analysis_lists_one_context_management_row_with_an_override() {
    let overrides = Overrides::with(SystemPromptOverrides {
        context_management: Some("# Mine".to_owned()),
        ..SystemPromptOverrides::default()
    });
    let context = assembler_with(config(CommunicationPrompt::Node), Some(overrides), None);
    let analysis = context.analysis(&main_request(), &[human()]).await.unwrap();
    let names: Vec<&str> = analysis
        .sections
        .iter()
        .map(|section| section.name)
        .collect();
    assert_eq!(
        names,
        [
            "Core instructions",
            "Communication",
            "Context management",
            "Token budget"
        ]
    );
}

/// An override of `identity-intro` or `harness` makes the static block specific to the session: no scope. The other two
/// keys do not touch the static block.
#[tokio::test]
async fn the_cache_scope_drops_only_for_an_intro_or_harness_override() {
    let scope_of = |answer: SystemPromptOverrides| async move {
        let context = assembler_with(
            config(CommunicationPrompt::Node),
            Some(Overrides::with(answer)),
            None,
        );
        let system = blocks(&context, main_request()).await;
        scope(&system[1]).map(str::to_owned)
    };
    assert_eq!(
        scope_of(SystemPromptOverrides::default()).await.as_deref(),
        Some("global")
    );
    let only = |key: &str| {
        let text = Some("Mine.".to_owned());
        match key {
            "cli" => SystemPromptOverrides {
                cli_prefix: text,
                ..SystemPromptOverrides::default()
            },
            "intro" => SystemPromptOverrides {
                identity_intro: text,
                ..SystemPromptOverrides::default()
            },
            "harness" => SystemPromptOverrides {
                harness: text,
                ..SystemPromptOverrides::default()
            },
            "communication" => SystemPromptOverrides {
                communication: text,
                ..SystemPromptOverrides::default()
            },
            _ => SystemPromptOverrides {
                context_management: text,
                ..SystemPromptOverrides::default()
            },
        }
    };
    assert_eq!(scope_of(only("cli")).await.as_deref(), Some("global"));
    assert_eq!(
        scope_of(only("communication")).await.as_deref(),
        Some("global")
    );
    assert_eq!(scope_of(only("context")).await.as_deref(), Some("global"));
    assert_eq!(scope_of(only("intro")).await, None);
    assert_eq!(scope_of(only("harness")).await, None);
}

/// Only the main loop and its compaction get the files; a side request gets the defaults and never asks the port.
#[tokio::test]
async fn a_compaction_gets_the_overrides_and_a_side_request_the_defaults() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(
        config(CommunicationPrompt::Node),
        Some(overrides.clone()),
        None,
    );
    let compact = blocks(&context, mcs(request(QuerySource::Compact), true)).await;
    assert_eq!(compact[0].text, "Mine, first.");
    let asked = overrides.asked.load(Ordering::SeqCst);
    assert!(asked >= 1);
    let side = blocks(
        &context,
        mcs(request(QuerySource::Side(SideSource::SessionTitle)), true),
    )
    .await;
    assert_eq!(side[0].text, golden()["cliPrefix"]["default"]);
    assert_eq!(side[1].text, identity("default"));
    assert_eq!(scope(&side[1]), Some("global"));
    assert!(side[2].text.contains("# Context management"));
    assert!(!side.iter().any(|block| block.text.contains("Mine")));
    assert_eq!(overrides.asked.load(Ordering::SeqCst), asked);
}

/// A subagent request (an agent id on the request) is not a main request.
#[tokio::test]
async fn a_request_of_a_subagent_gets_the_defaults() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(
        config(CommunicationPrompt::Node),
        Some(overrides.clone()),
        None,
    );
    let mut child = main_request();
    child.agent = Some(rust_cli_kernel_api::ids::AgentId::new("child"));
    let system = blocks(&context, child).await;
    assert_eq!(system[0].text, golden()["cliPrefix"]["default"]);
    assert_eq!(system[1].text, identity("default"));
    assert_eq!(overrides.asked.load(Ordering::SeqCst), 0);
}

fn profile(identity: bool, harness: bool, overrides: bool) -> IncognitoProfile {
    IncognitoProfile {
        identity,
        harness,
        system_prompt_overrides: overrides,
        ..IncognitoProfile::LOCKDOWN
    }
}

#[tokio::test]
async fn incognito_without_overrides_ignores_every_file_and_does_not_ask() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(
        config(CommunicationPrompt::Node),
        Some(overrides.clone()),
        Some(profile(true, true, false)),
    );
    let system = blocks(&context, main_request()).await;
    assert_eq!(system[0].text, golden()["cliPrefix"]["default"]);
    assert_eq!(system[1].text, identity("default"));
    assert_eq!(scope(&system[1]), Some("global"));
    assert!(system[2].text.contains("# Context management"));
    assert!(!system.iter().any(|block| block.text.contains("Mine")));
    assert_eq!(overrides.asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn incognito_without_identity_drops_the_first_block_and_the_intro() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(
        config(CommunicationPrompt::Node),
        Some(overrides),
        Some(profile(false, true, true)),
    );
    let system = blocks(&context, main_request()).await;
    // No first block: the security notice starts the static block, then the harness override.
    assert_eq!(system.len(), 2);
    assert!(
        system[0]
            .text
            .starts_with(rust_cli_prompts::texts::security())
    );
    assert!(!system[0].text.contains("Mine, intro."));
    assert!(system[0].text.ends_with("# Harness\n- Mine, harness."));
    assert!(
        !system
            .iter()
            .any(|block| block.text.contains("Mine, first."))
    );
    // The intro override is not rendered, the harness override is: the block is still session specific.
    assert_eq!(scope(&system[0]), None);
    // `context-management` is not gated by `identity`.
    assert!(system[1].text.contains("# Mine, context"));
}

#[tokio::test]
async fn incognito_without_harness_puts_the_confirm_first_paragraph_in_the_static_block() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(
        config(CommunicationPrompt::Node),
        Some(overrides),
        Some(profile(true, false, true)),
    );
    let system = blocks(&context, main_request()).await;
    assert_eq!(system.len(), 3);
    assert_eq!(system[0].text, "Mine, first.");
    let confirmation = golden()["confirmation"].as_str().unwrap().to_owned();
    let expected = format!(
        "\nMine, intro.\n\n{}\n\n{confirmation}",
        rust_cli_prompts::texts::security()
    );
    assert_eq!(system[1].text, expected);
    // The harness override is ignored; the intro override still makes the block specific to the session.
    assert!(!system[1].text.contains("Mine, harness."));
    assert_eq!(scope(&system[1]), None);
    assert!(!system[2].text.contains(&confirmation));
    assert!(system[2].text.contains("# Mine, context"));
}

#[tokio::test]
async fn incognito_without_identity_and_harness_matches_the_golden_floor() {
    let context = assembler_with(
        config(CommunicationPrompt::Node),
        Some(Overrides::with(all_keys())),
        Some(profile(false, false, true)),
    );
    let system = blocks(&context, main_request()).await;
    assert_eq!(system[0].text, identity("identity and harness off"));
    // Neither override of the static block is rendered, so its scope stays global.
    assert_eq!(scope(&system[0]), Some("global"));
}

/// `--system-prompt` keeps the first block (with its override) and sends neither the static block nor context management.
#[tokio::test]
async fn a_custom_prompt_keeps_the_first_block_and_skips_the_rest() {
    let mut custom = config(CommunicationPrompt::Node);
    custom.custom_system_prompt = Some("You are terse.".to_owned());
    let context = assembler_with(custom.clone(), Some(Overrides::with(all_keys())), None);
    let system = blocks(&context, main_request()).await;
    assert_eq!(system.len(), 2);
    assert_eq!(system[0].text, "Mine, first.");
    assert_eq!(system[1].text, "You are terse.");

    let context = assembler_with(custom.clone(), None, None);
    let system = blocks(&context, main_request()).await;
    assert_eq!(system[0].text, golden()["cliPrefix"]["default"]);
    assert_eq!(system[1].text, "You are terse.");

    // Without `identity` there is no first block at all, override or not.
    let context = assembler_with(
        custom,
        Some(Overrides::with(all_keys())),
        Some(profile(false, true, true)),
    );
    let system = blocks(&context, main_request()).await;
    assert_eq!(system.len(), 1);
    assert_eq!(system[0].text, "You are terse.");
}

/// The TUI and `-p` keep the lean texts, with their final period, and never ask the port.
#[tokio::test]
async fn the_lean_profile_is_unchanged_and_reads_no_file() {
    let overrides = Overrides::with(all_keys());
    let context = assembler_with(
        config(CommunicationPrompt::Lean),
        Some(overrides.clone()),
        None,
    );
    let system = blocks(&context, main_request()).await;
    assert_eq!(system[0].text, rust_cli_prompts::texts::identity());
    assert_eq!(
        system[0].text,
        "You are ZCode, an interactive coding agent."
    );
    assert_eq!(scope(&system[1]), Some("global"));
    assert!(
        system[1]
            .text
            .contains("\n - Text you output outside of tool use")
    );
    assert!(
        system[1]
            .text
            .contains("You are an interactive agent that helps users")
    );
    assert!(system[2].text.contains("# Context management"));
    assert!(
        system[2]
            .text
            .contains("When you have enough information to act, act.")
    );
    assert!(!system.iter().any(|block| block.text.contains("Mine")));
    assert_eq!(overrides.asked.load(Ordering::SeqCst), 0);
}
