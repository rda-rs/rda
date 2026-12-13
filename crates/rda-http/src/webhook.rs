//! Webhooks used without a bot token: [`WebhookCredentials`], the ID and
//! token read from a webhook URL.
//!
//! A webhook's URL holds its ID and its token, and the token alone is enough
//! to send, edit, read and delete the webhook's messages.
//!
//! The token is a permanent secret: anyone who has it can post in the
//! channel. It is never sent as an `Authorization` header, never shown by
//! `Debug`, and never appears in logs or errors, which name routes by their
//! template only.

use std::fmt;
use std::str::FromStr;

use rda_model::id::WebhookId;
use rda_model::secret::Secret;

/// The ID and token of a webhook: everything needed to use it.
///
/// Parse one from a webhook URL with [`from_url`](Self::from_url) (or
/// `str::parse`), or build one from parts with [`new`](Self::new). `Debug`
/// shows the ID only; the token is redacted and wiped from memory on drop.
///
/// # Examples
///
/// ```
/// use rda_http::webhook::WebhookCredentials;
///
/// let credentials: WebhookCredentials =
///     "https://discord.com/api/webhooks/223704706495545344/3d89bb7572e0fb30d8128367b3b1b44fecd1726de135cbe28a41f8b2f777c372ba2939e72279b94526ff5d1bd4358d65cf11"
///         .parse()?;
/// assert_eq!(credentials.id().get(), 223704706495545344);
/// assert!(!format!("{credentials:?}").contains("3d89bb"));
/// # Ok::<(), rda_http::webhook::InvalidWebhookUrl>(())
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookCredentials {
    id: WebhookId,
    token: Secret<String>,
}

impl WebhookCredentials {
    /// Credentials from a webhook's `id` and `token`, as found in the
    /// [`Webhook`](rda_model::webhook::Webhook) object Discord returns when
    /// the webhook is created.
    pub fn new(id: WebhookId, token: impl Into<String>) -> Self {
        Self {
            id,
            token: Secret::new(token.into()),
        }
    }

    // discord: developers/resources/webhook.mdx, "Execute Webhook": the
    // route is /webhooks/{webhook.id}/{webhook.token} under the API base URL
    // (developers/reference.mdx, "Base URL", with an optional version).
    /// Reads the ID and token from a webhook URL, as Discord shows it in the
    /// webhook's settings: `https://discord.com/api/webhooks/{id}/{token}`.
    ///
    /// Also accepted: the `discordapp.com` host, the `canary.` and `ptb.`
    /// subdomains, a version segment (`/api/v10/webhooks/...`), a trailing
    /// slash, an upper-case scheme or host, and surrounding whitespace.
    /// Requests always go to the client's own base URL, never to the host in
    /// the URL.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidWebhookUrl`] when the text is not such a URL: another
    /// host or scheme, a missing or non-numeric ID, a missing token, or
    /// anything after the token, including a query string (set options such
    /// as the thread on the request instead). The error never contains the
    /// URL, so it is safe to log.
    pub fn from_url(url: &str) -> Result<Self, InvalidWebhookUrl> {
        let invalid = |reason| Err(InvalidWebhookUrl { reason });
        let url = url.trim();
        let Some(rest) = ["https://", "http://"].iter().find_map(|scheme| {
            url.get(..scheme.len())
                .filter(|start| start.eq_ignore_ascii_case(scheme))
                .map(|_| &url[scheme.len()..])
        }) else {
            return invalid("it does not start with `https://`");
        };
        if rest.contains(['?', '#']) {
            return invalid("it has a query string or fragment; remove it");
        }
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.to_ascii_lowercase();
        let domain = ["canary.", "ptb."]
            .iter()
            .find_map(|sub| host.strip_prefix(sub))
            .unwrap_or(&host);
        if domain != "discord.com" && domain != "discordapp.com" {
            return invalid("its host is not `discord.com`");
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        let mut segments = path.split('/').peekable();
        if !segments
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("api"))
        {
            return invalid("its path does not start with `/api/webhooks/`");
        }
        let is_version = |s: &&str| {
            s.strip_prefix(['v', 'V'])
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        segments.next_if(is_version);
        if segments.next() != Some("webhooks") {
            return invalid("its path does not start with `/api/webhooks/`");
        }
        let id = segments
            .next()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse().ok())
            .and_then(WebhookId::new);
        let Some(id) = id else {
            return invalid("the webhook ID after `/webhooks/` is missing or not a number");
        };
        let Some(token) = segments.next().filter(|s| !s.is_empty()) else {
            return invalid("the token after the webhook ID is missing");
        };
        let token_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
        if !token.bytes().all(token_char) {
            return invalid("the token has characters a webhook token never has");
        }
        if segments.next().is_some() {
            return invalid("it has more path after the token; remove it");
        }
        Ok(Self::new(id, token))
    }

    /// The webhook's ID.
    pub fn id(&self) -> WebhookId {
        self.id
    }

    /// The token, in clear. It is a permanent secret that lets anyone post
    /// as the webhook: use it only to store the credentials somewhere safe,
    /// never in logs.
    pub fn expose_token(&self) -> &str {
        self.token.expose_secret()
    }
}

impl FromStr for WebhookCredentials {
    type Err = InvalidWebhookUrl;

    /// Same as [`WebhookCredentials::from_url`].
    fn from_str(url: &str) -> Result<Self, Self::Err> {
        Self::from_url(url)
    }
}

impl fmt::Debug for WebhookCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookCredentials")
            .field("id", &self.id)
            .field("token", &self.token)
            .finish()
    }
}

/// A text was not a webhook URL; returned by
/// [`WebhookCredentials::from_url`].
///
/// It says what is wrong but never repeats the URL, which holds the token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidWebhookUrl {
    reason: &'static str,
}

impl InvalidWebhookUrl {
    /// What is wrong with the URL, such as "the token after the webhook ID
    /// is missing".
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for InvalidWebhookUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid webhook URL: {}; copy the URL from the webhook's settings in Discord \
             (https://discord.com/api/webhooks/<id>/<token>)",
            self.reason
        )
    }
}

impl std::error::Error for InvalidWebhookUrl {}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "3d89bb7572e0fb30d8128367b3b1b44fecd1726de135cbe28a41f8b2f777c372ba2939e72279b94526ff5d1bd4358d65cf11";

    fn parse(url: &str) -> Result<(u64, String), &'static str> {
        WebhookCredentials::from_url(url)
            .map(|c| (c.id().get(), c.expose_token().to_owned()))
            .map_err(|error| error.reason())
    }

    #[test]
    fn accepted_url_forms() {
        let expected = Ok((223704706495545344, TOKEN.to_owned()));
        for url in [
            format!("https://discord.com/api/webhooks/223704706495545344/{TOKEN}"),
            format!("https://discordapp.com/api/webhooks/223704706495545344/{TOKEN}"),
            format!("https://canary.discord.com/api/webhooks/223704706495545344/{TOKEN}"),
            format!("https://ptb.discordapp.com/api/v10/webhooks/223704706495545344/{TOKEN}/"),
            format!("  HTTPS://Discord.COM/api/v9/webhooks/223704706495545344/{TOKEN}\n"),
            format!("http://discord.com/api/webhooks/223704706495545344/{TOKEN}"),
        ] {
            assert_eq!(parse(&url), expected, "{url}");
        }
    }

    #[test]
    fn rejected_urls_say_why_without_the_token() {
        for url in [
            "discord.com/api/webhooks/1/abc",
            "ftp://discord.com/api/webhooks/1/abc",
            "https://discord.com.evil.example/api/webhooks/1/abc",
            "https://evil.example/api/webhooks/1/abc",
            "https://discord.com/webhooks/1/abc",
            "https://discord.com/api/channels/1/abc",
            "https://discord.com/api/webhooks/",
            "https://discord.com/api/webhooks/0/abc",
            "https://discord.com/api/webhooks/+1/abc",
            "https://discord.com/api/webhooks/abc/abc",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/1/",
            "https://discord.com/api/webhooks/1/a%2Fb",
            "https://discord.com/api/webhooks/1/abc/github",
            "https://discord.com/api/webhooks/1/abc?wait=true",
            "https://discord.com/api/webhooks/1/abc#top",
            "",
        ] {
            let error = WebhookCredentials::from_url(url).unwrap_err();
            let text = error.to_string();
            assert!(text.starts_with("invalid webhook URL: "), "{url}: {text}");
            assert!(!text.contains("abc"), "{url}: {text}");
        }
    }

    #[test]
    fn credentials_hide_the_token() {
        let credentials = WebhookCredentials::new(WebhookId::new(5).unwrap(), "very-secret");
        let debug = format!("{credentials:?}");
        assert!(
            debug.contains('5') && !debug.contains("very-secret"),
            "{debug}"
        );
        assert_eq!(credentials.expose_token(), "very-secret");
    }
}
