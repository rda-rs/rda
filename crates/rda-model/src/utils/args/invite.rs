//! [`InviteCode`]: an invite code, read from a code or an invite link, or
//! found in a text.

use std::fmt;
use std::ops::Range;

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
/// The scheme and the host are compared without regard to ASCII case; the
/// code is kept as written, since codes are case-sensitive.
///
/// A code is 1 to 100 ASCII letters, digits, `-` or `_`. A link to any
/// other host, a link without a code and text with other characters give
/// `None`. Whether the invite exists shows only when it is looked up.
///
/// [`find_all`](Self::find_all) finds the invite links in a longer text.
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
const SCHEMES: [&str; 2] = ["https://", "http://"];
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
        let rest = SCHEMES
            .into_iter()
            .find_map(|scheme| {
                let (start, rest) = text.split_at_checked(scheme.len())?;
                start.eq_ignore_ascii_case(scheme).then_some(rest)
            })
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
        let valid = (1..=MAX_LEN).contains(&code.len()) && code.chars().all(is_code_char);
        valid.then(|| Self(Str::new(code)))
    }

    /// The invite links in `text`, in order, each with the bytes it takes:
    /// for a bot that removes invites, or allows only some of them.
    ///
    /// Finds the links that [`parse`](Self::parse) reads, wherever they are:
    /// without `https://` too, in `<..>`, as the target of a masked link or
    /// after another address. The bytes are those of the scheme, the host and
    /// the code; a query after them is left out. A bare code is not found, as
    /// any word could be one. A link that comes twice is given twice.
    ///
    /// Someone who wants to hide a link can still do so, for example behind
    /// an address that forwards to it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::utils::args::InviteCode;
    ///
    /// let text = "Join https://discord.gg/abc or [this](https://discord.com/invite/rda)!";
    /// let codes: Vec<_> = InviteCode::find_all(text).map(|(_, code)| code.to_string()).collect();
    /// assert_eq!(codes, ["abc", "rda"]);
    ///
    /// let (range, _) = InviteCode::find_all(text).next().unwrap();
    /// assert_eq!(&text[range], "https://discord.gg/abc");
    /// ```
    pub fn find_all(text: &str) -> FindInviteCodes<'_> {
        FindInviteCodes { text, from: 0 }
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

/// The invite links in a text, from [`InviteCode::find_all`].
#[derive(Clone, Debug)]
#[must_use = "an iterator does nothing until it is used"]
pub struct FindInviteCodes<'t> {
    text: &'t str,
    from: usize,
}

impl Iterator for FindInviteCodes<'_> {
    type Item = (Range<usize>, InviteCode);

    fn next(&mut self) -> Option<Self::Item> {
        let mut at = self.from;
        while let Some(offset) = self.text[at..].find('/') {
            let slash = at + offset;
            at = slash + 1;
            // From the end of the last link, so that two never overlap.
            let before = &self.text[self.from..slash];
            if let Some((start, prefix)) = link_start(before) {
                let after = &self.text[at..];
                let path = after.strip_prefix("invite/");
                let path = if prefix { path } else { path.or(Some(after)) };
                let found = path.and_then(|path| {
                    let code = path.split(|c: char| !is_code_char(c)).next()?;
                    let end = self.text.len() - path.len() + code.len();
                    Some((self.from + start..end, InviteCode::parse(code)?))
                });
                if let Some((range, _)) = &found {
                    self.from = range.end;
                    return found;
                }
            }
        }
        self.from = self.text.len();
        None
    }
}

impl std::iter::FusedIterator for FindInviteCodes<'_> {}

/// Where the link starts whose host `before` ends with, and whether its path
/// has to start with `invite/`; `None` when the host is not Discord's.
fn link_start(before: &str) -> Option<(usize, bool)> {
    let short = SHORT_HOSTS.into_iter().map(|host| (host, false));
    let hosts = short.chain(INVITE_HOSTS.into_iter().map(|host| (host, true)));
    // The longest one: `www.` belongs to the link.
    let (host, prefix) = hosts
        .filter(|(host, _)| ends_with(before, host))
        .max_by_key(|(host, _)| host.len())?;
    let rest = &before[..before.len() - host.len()];
    // Another name that only ends the same, such as `notdiscord.gg`.
    if rest.ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        return None;
    }
    let scheme = SCHEMES.into_iter().find(|scheme| ends_with(rest, scheme));
    Some((rest.len() - scheme.map_or(0, str::len), prefix))
}

/// Whether `text` ends with `end`, without regard to ASCII case.
fn ends_with(text: &str, end: &str) -> bool {
    let start = text.len().checked_sub(end.len());
    start
        .and_then(|start| text.get(start..))
        .is_some_and(|found| found.eq_ignore_ascii_case(end))
}

/// Whether `c` can be in an invite code.
fn is_code_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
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
            "HTTPS://discord.gg/abc",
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

    #[test]
    fn links_are_found_with_their_place() {
        let text = "\u{fc}discord.gg/abc, <HTTPS://www.Discord.gg/x-1?event=2> \
             [a](http://discord.com/invite/b) https://discordapp.com/invite/c/ \
             discord.gg/invite/d.\u{1f44b}";
        let found: Vec<_> = InviteCode::find_all(text)
            .map(|(range, code)| (&text[range], code.to_string()))
            .collect();
        let expected = [
            ("discord.gg/abc", "abc"),
            ("HTTPS://www.Discord.gg/x-1", "x-1"),
            ("http://discord.com/invite/b", "b"),
            ("https://discordapp.com/invite/c", "c"),
            ("discord.gg/invite/d", "d"),
        ];
        assert_eq!(found, expected.map(|(link, code)| (link, code.to_owned())));
    }

    #[test]
    fn what_is_no_invite_link_is_not_found() {
        for text in [
            "",
            "/",
            "abc",
            "discord.gg",
            "discord.gg/",
            "discord.gg/ abc",
            "https://discord.com/channels/1/2/3",
            "https://discord.com/invite/",
            "https://notdiscord.gg/abc",
            "https://my-discord.com/invite/abc",
            "\u{fc}/\u{fc}/",
        ] {
            assert_eq!(InviteCode::find_all(text).next(), None, "{text:?}");
        }
        // Two links never share a byte.
        let mut found = InviteCode::find_all("discord.gg/discord.gg/abc");
        assert_eq!(found.next().unwrap().1.as_str(), "discord");
        assert_eq!(found.next(), None);
        assert_eq!(found.next(), None);
    }
}
