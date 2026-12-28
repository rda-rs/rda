//! [`InviteCode`]: an invite code, read from a code or an invite link.

use std::fmt;

use super::ArgErrorKind;
use super::value::FromArg;
use crate::str::Str;

/// The code of an invite, such as `rda` in `https://discord.gg/rda`: what
/// the invite endpoints take.
///
/// [`parse`](Self::parse) accepts a bare code or an invite link:
///
/// - `discord.gg/{code}` or `discord.gg/invite/{code}`,
/// - `discord.com/invite/{code}` (also on `www.`, `canary.` and `ptb.`),
/// - `discordapp.com/invite/{code}`, the old domain.
///
/// with or without `https://` or `http://`, wrapped in `<..>` or not
/// (the form that suppresses Discord's link preview), with a trailing `/`,
/// a query (`?event=..`) or a fragment, and with surrounding whitespace.
/// The host is compared without regard to ASCII case; the code is kept as
/// written, since codes are case-sensitive.
///
/// A code is 1 to 100 ASCII letters, digits, `-` or `_`. A link to any
/// other host, a link without a code and text with other characters give
/// `None`. Whether the invite exists shows only when it is looked up.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::InviteCode;
///
/// let code = InviteCode::parse("https://discord.gg/discord-developers").unwrap();
/// assert_eq!(code.as_str(), "discord-developers");
/// assert_eq!(code.url(), "https://discord.gg/discord-developers");
/// assert_eq!(InviteCode::parse("discord.com/invite/rjEeUJq/").unwrap().as_str(), "rjEeUJq");
/// assert_eq!(InviteCode::parse("rjEeUJq").unwrap().as_str(), "rjEeUJq");
/// assert!(InviteCode::parse("https://example.com/invite/abc").is_none());
/// assert!(InviteCode::parse("https://discord.gg/").is_none());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InviteCode(Str);

// discord: developers/developer-tools/game-sdk.mdx ("the full invite being
// `discord.gg/rjEeUJq`"), developers/change-log.mdx (`/invite/<code>/` and
// the `discord.com/invite/discord-developers` link). The `discordapp.com`
// domain is not in the docs; discord.py's `resolve_invite` accepts it, and
// old links still use it. The character set is discord.py's as well
// (`[a-zA-Z0-9\-_]+`); the docs give none. `discord.gg/invite/{code}` is from
// discord.js (`InvitesPattern`). The length cap only rejects text that cannot
// be a code.
const SHORT_HOSTS: [&str; 2] = ["discord.gg", "www.discord.gg"];
const INVITE_HOSTS: [&str; 5] = [
    "discord.com",
    "www.discord.com",
    "canary.discord.com",
    "ptb.discord.com",
    "discordapp.com",
];
const MAX_LEN: usize = 100;

impl InviteCode {
    /// Parses an invite code or link; `None` for anything else (see the
    /// [type docs](Self) for the accepted forms).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text
            .strip_prefix('<')
            .and_then(|inner| inner.strip_suffix('>'))
            .unwrap_or(text);
        let text = text.split(['?', '#']).next().unwrap_or_default();
        let rest = text
            .strip_prefix("https://")
            .or_else(|| text.strip_prefix("http://"))
            .unwrap_or(text);
        let code = match rest.split_once('/') {
            Some((host, path)) => {
                let path = path.strip_suffix('/').unwrap_or(path);
                if SHORT_HOSTS
                    .iter()
                    .any(|known| host.eq_ignore_ascii_case(known))
                {
                    path.strip_prefix("invite/").unwrap_or(path)
                } else if INVITE_HOSTS
                    .iter()
                    .any(|known| host.eq_ignore_ascii_case(known))
                {
                    path.strip_prefix("invite/")?
                } else {
                    return None;
                }
            }
            // A scheme without a path is a link, not a code.
            None if rest.len() != text.len() => return None,
            None => rest,
        };
        let valid = (1..=MAX_LEN).contains(&code.len())
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        valid.then(|| Self(Str::new(code)))
    }

    /// The code, such as `rda`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The invite's link, `https://discord.gg/{code}`.
    pub fn url(&self) -> String {
        format!("https://discord.gg/{}", self.0)
    }
}

/// The bare code, as the invite endpoints take it.
impl fmt::Display for InviteCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for InviteCode {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<InviteCode> for String {
    fn from(code: InviteCode) -> Self {
        code.0.into()
    }
}

impl FromArg for InviteCode {
    const EXPECTED: &'static str = "an invite code or link";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::parse(text).ok_or(ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_links_on_every_host_are_accepted() {
        for text in [
            "abc",
            " abc ",
            "https://discord.gg/abc",
            "http://discord.gg/abc/",
            "discord.gg/abc#top",
            "<https://discord.gg/abc>",
            "https://Discord.GG/abc?event=1",
            "https://www.discord.gg/abc",
            "https://discord.gg/invite/abc",
            "https://discord.com/invite/abc/?event=1",
            "https://canary.discord.com/invite/abc",
            "https://ptb.discord.com/invite/abc",
            "https://www.discord.com/invite/abc",
            "https://discordapp.com/invite/abc",
        ] {
            assert_eq!(InviteCode::parse(text).unwrap().as_str(), "abc", "{text:?}");
        }
        let vanity = InviteCode::parse("discord.gg/Some_Name-2").unwrap();
        assert_eq!(vanity.to_string(), "Some_Name-2");
        assert_eq!(String::from(vanity), "Some_Name-2");
    }

    #[test]
    fn other_text_is_refused() {
        for text in [
            "",
            "   ",
            "https://discord.gg/",
            "https://discord.gg",
            "https://discord.com/abc",
            "https://discord.com/invite/",
            "https://discord.com/channels/1/2/3",
            "https://example.com/invite/abc",
            "https://evil.com/discord.gg/abc",
            "https://discord.gg/abc/def",
            "https://discord.gg/invite/abc/def",
            "two words",
            "<@80351110224678912>",
            &"a".repeat(101),
        ] {
            assert_eq!(InviteCode::parse(text), None, "{text:?}");
        }
        assert_eq!(
            InviteCode::from_arg("no way").unwrap_err(),
            ArgErrorKind::Invalid {
                expected: "an invite code or link"
            }
        );
    }
}
