//! Fork (specs/fork-rust-system-prompt-keys.md): the desktop app-server's first system block, identity (static) block and
//! context management text, built from Node's own parts with the user's `cli-prefix`, `identity-intro`, `harness` and
//! `context-management` overrides. The TUI and `-p` keep the lean texts and never reach this module.

use rust_cli_base::js::string::trim;
use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_prompts::texts;

/// The usable override text of each key, for one main request. A blank text is no override (Node's builders test the trimmed
/// text), and an override that the request does not render is not passed in at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyOverrides<'a> {
    pub cli_prefix: Option<&'a str>,
    pub identity_intro: Option<&'a str>,
    pub harness: Option<&'a str>,
    pub context_management: Option<&'a str>,
}

/// Node `override?.trim() ? override.trim() : default`.
pub(crate) fn usable(text: Option<&str>) -> Option<&str> {
    text.map(trim).filter(|text| !text.is_empty())
}

/// The first system block (Node `buildCliPrefixSection`): the `cli-prefix` override, else Node's default (no final period).
pub(crate) fn cli_prefix<'a>(keys: &KeyOverrides<'a>) -> &'a str {
    usable(keys.cli_prefix).unwrap_or_else(|| texts::cli_prefix())
}

/// What [`Identity::render`] renders.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Identity<'a> {
    pub keys: KeyOverrides<'a>,
    /// An Output Style is active (and not excluded).
    pub output_style: bool,
    /// The model takes mid-conversation system turns: the harness block names them, else it names `<system-reminder>` tags.
    pub system_turns: bool,
    /// The incognito `identity` toggle: the intro sentence.
    pub intro: bool,
    /// The incognito `harness` toggle: the `# Harness` block. Off, the confirm-first paragraph takes its place.
    pub harness: bool,
}

impl<'a> Identity<'a> {
    pub(crate) fn new(
        keys: KeyOverrides<'a>,
        output_style: bool,
        system_turns: bool,
        incognito: Option<&IncognitoProfile>,
    ) -> Self {
        Self {
            keys,
            output_style,
            system_turns,
            intro: incognito.is_none_or(|profile| profile.identity),
            harness: incognito.is_none_or(|profile| profile.harness),
        }
    }

    /// Node `buildIdentityPrompt`: the intro sentence, the security notice and the harness block (or the confirm-first
    /// paragraph without `harness`). The intro line follows an empty line, so the block starts with a newline.
    pub(crate) fn render(&self) -> String {
        let security = texts::security();
        let head = if self.intro {
            let intro = usable(self.keys.identity_intro).unwrap_or_else(|| {
                if self.output_style {
                    texts::identity_intro_output_style()
                } else {
                    texts::identity_intro()
                }
            });
            format!("\n{intro}\n\n{security}")
        } else {
            security.to_owned()
        };
        let tail = if self.harness {
            self.harness_block()
        } else {
            texts::communication_confirmation()
        };
        format!("{head}\n\n{tail}")
    }

    /// Node `buildHarnessBlock`: the override verbatim, else the default whose delivery sentence names the channel the model
    /// really gets its dynamic context through.
    fn harness_block(&self) -> &'a str {
        usable(self.keys.harness).unwrap_or(if self.system_turns {
            texts::workflow_actor_harness()
        } else {
            texts::harness_block_reminders()
        })
    }

    /// An override that this render uses makes the block specific to the session, so it cannot be cached across sessions.
    pub(crate) fn is_per_session(&self) -> bool {
        (self.intro && usable(self.keys.identity_intro).is_some())
            || (self.harness && usable(self.keys.harness).is_some())
    }
}

#[cfg(test)]
#[path = "system_keys_tests.rs"]
mod tests;
