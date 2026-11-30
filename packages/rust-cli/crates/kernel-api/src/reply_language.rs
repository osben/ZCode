//! Fork (desktop App): the agent reply language as Node announces it (specs/fork-rust-reply-language.md).
//!
//! The Host owns the setting and answers `session/readReplyLanguage`; the kernel asks on every collection of the main
//! thread's input attachments ([`ReplyLanguageSource`]) and keeps nothing. What the model was told lives in the history
//! only: the `language` attachments. The text functions here are Node's (`runtime-reminders.ts`), shared by the context
//! assembler (writes the reminder), the session actor (reads it back for the title) and the protocol reader.

use async_trait::async_trait;

use crate::ids::SessionId;
use crate::message::Message;

/// The attachment source (Node `systemReminderAttachmentEntry("language", ...)`).
pub const SOURCE: &str = "language";

/// Node `LANGUAGE_CLEARED_REMINDER`.
pub const CLEARED: &str = "The language preference was cleared. Match the user's language.";

/// Where the Host's answer comes from. Only the desktop app-server installs one.
#[async_trait]
pub trait ReplyLanguageSource: Send + Sync {
    /// The Host's setting for `session`: `Ok(None)` is "not set", `Ok(Some(language))` is the trimmed value. `Err` is why the
    /// read failed (timeout, disconnect, any JSON-RPC error, an invalid answer): the caller skips the announcement and
    /// never reads a failure as "not set".
    async fn read(&self, session: &SessionId) -> Result<Option<String>, String>;
}

/// Node `LANGUAGE_REMINDER_HEAD`.
const HEAD: &str = "# Language\nAlways respond in ";

/// Node `languageReminderBody`: the template with the (already escaped) language in its three places.
fn template(language: &str) -> String {
    [
        format!("{HEAD}{language}. Use {language} for all explanations, comments, and communications with the user. Technical terms and code identifiers should remain in their original form."),
        format!("Maintain full orthographic correctness for {language}, including all required diacritical marks, accents, and special characters. Never substitute accented characters with their ASCII equivalents (e.g., never write \"nao\" for \"n\u{e3}o\", \"fur\" for \"f\u{fc}r\", or \"loeschen\" for \"l\u{f6}schen\")."),
    ]
    .join("\n")
}

/// Node `escapeLanguage`: `&`, `<` and `>` become named entities (the ampersand first, as Node replaces in that order), every
/// control character (`\p{Cc}`) and U+2028 and U+2029 become a numeric entity. Quotes stay.
fn escape(language: &str) -> String {
    let mut out = String::with_capacity(language.len());
    for c in language.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("&#{};", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

/// Node `buildLanguageReminderBody`: the reminder text for a (trimmed) language.
pub fn body(language: &str) -> String {
    template(&escape(language))
}

/// Node `languageOfReminderBody`: the (escaped) language a reminder body was built from; None when the text is not exactly
/// a body of the template. The language is in the body three times and the rest is fixed, so its length follows from the
/// body's (in UTF-16 units, as JavaScript counts); the body rebuilt from it must equal the original.
pub fn of_body(body: &str) -> Option<String> {
    let units: Vec<u16> = body.encode_utf16().collect();
    let fixed = template("").encode_utf16().count();
    let extra = units.len().checked_sub(fixed)?;
    if extra == 0 || extra % 3 != 0 {
        return None;
    }
    let length = extra / 3;
    let start = HEAD.encode_utf16().count();
    let language = String::from_utf16(units.get(start..start + length)?).ok()?;
    (template(&language) == body).then_some(language)
}

/// The unwrapped text of the latest `language` attachment the model can see (Node `lastAnnouncedAttachments(entries)`):
/// the active history, which is the part from the last compaction boundary plus the segment that boundary preserved. The
/// preserved segment sits before the boundary in the log, so a plain scan from the boundary would miss it and announce a
/// language again that the kept tail already holds. `log` is the whole log.
pub fn last_text(log: &[Message]) -> Option<String> {
    crate::history::active(log)
        .iter()
        .rev()
        .find_map(|message| match message.as_ref() {
            Message::Attachment(attachment) if attachment.source == SOURCE => {
                Some(rust_cli_base::reminder::unwrap(&attachment.text).to_owned())
            }
            _ => None,
        })
}

/// Node `latestAnnouncedLanguage`: the language of the latest `language` attachment in the active history, None when there
/// is none or the latest is the clear text (or does not round trip).
pub fn latest(log: &[Message]) -> Option<String> {
    last_text(log).and_then(|text| of_body(&text))
}

#[cfg(test)]
#[path = "reply_language_tests.rs"]
mod tests;
