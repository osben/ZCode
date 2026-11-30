//! The desktop's first block, identity block and context management against the output of Node's own builders
//! (`tests/golden/system-prompt-keys.json` and the text files, written by `scripts/rust-cli/system-prompt-keys-goldens.ts`).

use rust_cli_base::js::string::trim;
use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_prompts::texts;
use serde_json::Value;

use super::{Identity, KeyOverrides, cli_prefix, usable};

fn golden() -> Value {
    serde_json::from_str(include_str!("../tests/golden/system-prompt-keys.json")).unwrap()
}

/// The handed text of a file as the port gives it: trimmed, None when nothing is left.
fn handed(text: &Value) -> Option<String> {
    let text = trim(text.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

#[test]
fn the_text_files_are_nodes_constants() {
    let golden = golden();
    assert_eq!(texts::cli_prefix(), golden["cliPrefix"]["default"]);
    assert_eq!(
        texts::cli_prefix(),
        "You are ZCode, an interactive coding agent"
    );
    assert!(texts::identity_intro().contains("interactive ZCode agent"));
    assert!(texts::identity_intro_output_style().starts_with("You respond to the user"));
    assert_eq!(
        golden["confirmation"].as_str().unwrap(),
        texts::communication_confirmation()
    );
    // The default context management text is the two lean files joined, as Node's one constant.
    assert_eq!(
        format!(
            "{}\n\n{}",
            texts::context_management(),
            texts::act_dont_rederive()
        ),
        golden["contextManagement"]["default"].as_str().unwrap()
    );
    // The harness block of the workflow actor is Node's default; the reminder variant swaps one sentence of it.
    let default = texts::workflow_actor_harness();
    let reminders = texts::harness_block_reminders();
    assert_ne!(default, reminders);
    assert!(default.contains("mid-conversation system turns"));
    assert!(reminders.contains("`<system-reminder>` tags in messages and tool results"));
    assert!(default.starts_with("# Harness\n- "));
}

#[test]
fn the_first_block_is_nodes_builder_output() {
    let golden = golden();
    let cases = golden["cliPrefix"]["cases"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = handed(&case["override"]);
        let keys = KeyOverrides {
            cli_prefix: text.as_deref(),
            ..KeyOverrides::default()
        };
        assert_eq!(
            cli_prefix(&keys),
            case["content"].as_str().unwrap(),
            "{name}"
        );
    }
    assert_eq!(
        cli_prefix(&KeyOverrides::default()),
        golden["cliPrefix"]["default"].as_str().unwrap()
    );
}

/// Each golden case is what Node's `buildIdentitySection` rendered for the same inputs.
#[test]
fn the_identity_block_is_nodes_builder_output() {
    let golden = golden();
    let cases = golden["identity"]["cases"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let intro = handed(&case["intro"]);
        let harness = handed(&case["harness"]);
        let identity = Identity {
            keys: KeyOverrides {
                identity_intro: intro.as_deref(),
                harness: harness.as_deref(),
                ..KeyOverrides::default()
            },
            output_style: case["outputStyle"].as_bool().unwrap(),
            system_turns: case["mcs"].as_bool().unwrap(),
            intro: case["includeIntro"].as_bool().unwrap(),
            harness: case["includeHarness"].as_bool().unwrap(),
        };
        assert_eq!(
            identity.render(),
            case["content"].as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn the_incognito_toggles_pick_the_parts() {
    let off = IncognitoProfile::LOCKDOWN;
    let identity = Identity::new(KeyOverrides::default(), false, true, Some(&off));
    assert!(!identity.intro && !identity.harness);
    let keeps = IncognitoProfile {
        identity: true,
        harness: true,
        ..off
    };
    let identity = Identity::new(KeyOverrides::default(), false, true, Some(&keeps));
    assert!(identity.intro && identity.harness);
    let identity = Identity::new(KeyOverrides::default(), false, true, None);
    assert!(identity.intro && identity.harness);
}

/// Only an override this render uses makes the block specific to the session.
#[test]
fn only_a_used_intro_or_harness_override_is_per_session() {
    let render = |keys: KeyOverrides<'_>, intro: bool, harness: bool| {
        Identity {
            keys,
            output_style: false,
            system_turns: true,
            intro,
            harness,
        }
        .is_per_session()
    };
    let intro = KeyOverrides {
        identity_intro: Some("Intro."),
        ..KeyOverrides::default()
    };
    let harness = KeyOverrides {
        harness: Some("# Harness\n- one"),
        ..KeyOverrides::default()
    };
    let others = KeyOverrides {
        cli_prefix: Some("Prefix"),
        context_management: Some("Context"),
        ..KeyOverrides::default()
    };
    assert!(!render(KeyOverrides::default(), true, true));
    assert!(!render(others, true, true));
    assert!(render(intro, true, true));
    assert!(render(harness, true, true));
    // An override that is not rendered changes nothing.
    assert!(!render(intro, false, true));
    assert!(!render(harness, true, false));
    assert!(!render(
        KeyOverrides {
            identity_intro: Some("  "),
            harness: Some("\n"),
            ..KeyOverrides::default()
        },
        true,
        true
    ));
}

#[test]
fn a_blank_text_is_no_override() {
    assert_eq!(usable(None), None);
    assert_eq!(usable(Some(" \n\u{FEFF}\t")), None);
    assert_eq!(usable(Some(" a ")), Some("a"));
}
