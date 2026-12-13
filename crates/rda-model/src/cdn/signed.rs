//! Signed attachment URLs and their expiry time.

use rda_base::time::Wall;

/// A signed CDN URL of an attachment, read from its `ex`, `is` and `hm` query
/// parameters.
///
/// Discord signs the URLs of uploaded files (message attachments, for
/// example) and lets them expire. A URL from a fresh payload is valid; one kept
/// for later may not be. Use [`is_expired`](Self::is_expired) to check, and
/// fetch the message again (or store the attachment ID, not the URL) when it
/// has expired.
///
/// The standard image endpoints of [`CdnUrl`](super::CdnUrl) are not signed and
/// never expire.
///
/// The current time is a parameter, because `rda-model` never reads a clock:
/// pass the time from your clock (in a bot, the context's wall clock).
///
/// # Examples
///
/// ```
/// use rda_base::time::Wall;
/// use rda_model::cdn::SignedUrl;
///
/// let url = "https://cdn.discordapp.com/attachments/1012345678900020080/\
///            1234567891233211234/my_image.png?ex=65d903de&is=65c68ede&hm=2481f30d&";
/// let signed = SignedUrl::parse(url).unwrap();
/// assert_eq!(signed.expires_at(), Wall::from_unix_millis(0x65d9_03de * 1000));
/// assert_eq!(signed.issued_at(), Some(Wall::from_unix_millis(0x65c6_8ede * 1000)));
/// assert_eq!(signed.signature(), Some("2481f30d"));
/// assert!(signed.is_expired(Wall::from_unix_millis(0x65d9_03de * 1000)));
/// assert!(!signed.is_expired(Wall::from_unix_millis(0x65c6_8ede * 1000)));
/// assert!(signed.unsigned_url().ends_with("my_image.png"));
///
/// // Standard image URLs carry no signature.
/// assert!(SignedUrl::parse("https://cdn.discordapp.com/embed/avatars/0.png").is_none());
/// ```
// discord: developers/reference.mdx, "Signed Attachment CDN URLs"
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignedUrl<'a> {
    url: &'a str,
    expires_at: Wall,
    issued_at: Option<Wall>,
    signature: Option<&'a str>,
}

impl<'a> SignedUrl<'a> {
    /// Reads the signature parameters of `url`.
    ///
    /// Returns `None` when the URL has no `ex` parameter, or its value is not a
    /// hexadecimal Unix time: the URL is then not a signed URL (or not one
    /// RDA can read). An unreadable `is` parameter only leaves
    /// [`issued_at`](Self::issued_at) empty. When a parameter appears more than
    /// once, the first one counts.
    pub fn parse(url: &'a str) -> Option<Self> {
        let without_fragment = url.split_once('#').map_or(url, |(before, _)| before);
        let query = without_fragment.split_once('?')?.1;
        let mut expires_at = None;
        let mut issued_at = None;
        let mut signature = None;
        for pair in query.split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            // discord: developers/reference.mdx, "Attachment CDN URL Parameters"
            // (`ex`: expiry, `is`: issue time, both hex timestamps; `hm`: signature)
            match key {
                "ex" if expires_at.is_none() => expires_at = Some(parse_hex_time(value)),
                "is" if issued_at.is_none() => issued_at = Some(parse_hex_time(value)),
                "hm" if signature.is_none() && !value.is_empty() => signature = Some(value),
                _ => {}
            }
        }
        Some(Self {
            url,
            expires_at: expires_at??,
            issued_at: issued_at.flatten(),
            signature,
        })
    }

    /// The URL this was read from, unchanged.
    pub const fn url(&self) -> &'a str {
        self.url
    }

    /// The URL without its query string and fragment.
    ///
    /// Discord accepts such a URL in API fields (an embed image `url`, a
    /// webhook `avatar_url`) and refreshes it itself, so it is the form to
    /// store or send back.
    // discord: developers/reference.mdx, "Signed Attachment CDN URLs" (pass the
    // CDN URL without any parameters)
    pub fn unsigned_url(&self) -> &'a str {
        let end = self.url.find(['?', '#']).unwrap_or(self.url.len());
        &self.url[..end]
    }

    /// When the URL stops working (the `ex` parameter).
    pub const fn expires_at(&self) -> Wall {
        self.expires_at
    }

    /// When the URL was issued (the `is` parameter), if present and readable.
    pub const fn issued_at(&self) -> Option<Wall> {
        self.issued_at
    }

    /// The signature (the `hm` parameter), if present.
    pub const fn signature(&self) -> Option<&'a str> {
        self.signature
    }

    /// Whether the URL has expired at `now`. The expiry time itself already
    /// counts as expired.
    pub fn is_expired(&self, now: Wall) -> bool {
        now >= self.expires_at
    }
}

/// Reads a hexadecimal Unix time in seconds, as Discord writes `ex` and `is`.
fn parse_hex_time(value: &str) -> Option<Wall> {
    // `from_str_radix` also accepts a leading sign, which Discord never sends.
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let secs = i64::from_str_radix(value, 16).ok()?;
    Some(Wall::from_unix_millis(secs.checked_mul(1000)?))
}
