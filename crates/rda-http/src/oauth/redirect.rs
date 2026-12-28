//! [`Redirect`]: reading and checking what Discord sends back to the
//! redirect URI.

use std::fmt;

use rda_model::id::GuildId;
use rda_model::permissions::Permissions;
use rda_model::secret::Secret;

/// The issuer Discord names in every authorization response (the `iss`
/// parameter, RFC 9207).
// discord: developers/topics/oauth2.mdx, "Issuer Identification"
pub const ISSUER: &str = "https://discord.com";

/// The parameters of the request Discord redirects the user to after the
/// authorization page: the authorization code, or why there is none.
///
/// Parse the query string of the request your redirect URI received with
/// [`from_query`](Self::from_query), then call [`verify`](Self::verify) with
/// the `state` you stored when you sent the user to Discord. Only a
/// verified redirect yields the [`AuthorizationCode`] to exchange.
///
/// `Debug` hides the code.
///
/// # Examples
///
/// ```
/// use rda_http::oauth::Redirect;
///
/// let redirect = Redirect::from_query(
///     "code=NhhvTDYsFcdgNLnnLijcl7Ku7bEEeee&state=15773059ghq9183habn\
///      &iss=https%3A%2F%2Fdiscord.com",
/// );
/// let code = redirect.verify("15773059ghq9183habn")?;
/// assert_eq!(code.expose_secret(), "NhhvTDYsFcdgNLnnLijcl7Ku7bEEeee");
/// # Ok::<(), rda_http::oauth::RedirectError>(())
/// ```
#[derive(Clone, Default)]
pub struct Redirect {
    code: Option<Secret<String>>,
    state: Option<String>,
    issuer: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
    guild_id: Option<GuildId>,
    permissions: Option<Permissions>,
    /// Whether a redirect without `iss` passes [`verify`](Self::verify).
    issuer_optional: bool,
}

impl Redirect {
    /// Reads the parameters from a query string, with or without the
    /// leading `?`. A whole URL works too: everything up to the first `?`
    /// and from the first `#` is ignored.
    ///
    /// Values are percent-decoded and `+` reads as a space. Unknown
    /// parameters are ignored; when a parameter appears twice, the first
    /// one counts. Nothing is checked here; call [`verify`](Self::verify).
    pub fn from_query(query: &str) -> Self {
        let query = query.split_once('#').map_or(query, |(query, _)| query);
        let query = query.split_once('?').map_or(query, |(_, query)| query);
        let mut redirect = Self::default();
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = decode(value);
            match decode(name).as_str() {
                "code" if redirect.code.is_none() => redirect.code = Some(Secret::new(value)),
                "state" if redirect.state.is_none() => redirect.state = Some(value),
                "iss" if redirect.issuer.is_none() => redirect.issuer = Some(value),
                "error" if redirect.error.is_none() => redirect.error = Some(value),
                "error_description" if redirect.error_description.is_none() => {
                    redirect.error_description = Some(value);
                }
                // discord: developers/topics/oauth2.mdx, "Advanced Bot
                // Authorization" (guild_id and permissions on the redirect)
                "guild_id" if redirect.guild_id.is_none() => {
                    redirect.guild_id = value.parse().ok().and_then(GuildId::new);
                }
                "permissions" if redirect.permissions.is_none() => {
                    redirect.permissions = value.parse().ok().map(Permissions::from_bits_retain);
                }
                _ => {}
            }
        }
        redirect
    }

    /// The `state` Discord returned, if any.
    pub fn state(&self) -> Option<&str> {
        self.state.as_deref()
    }

    /// The issuer Discord named (`iss`), if any; [`ISSUER`] for Discord.
    pub fn issuer(&self) -> Option<&str> {
        self.issuer.as_deref()
    }

    /// Lets [`verify`](Self::verify) accept a redirect without an `iss`
    /// parameter. An `iss` that is present must still be [`ISSUER`].
    ///
    /// Discord names itself as the issuer in every authorization response,
    /// so by default a redirect without one is refused with
    /// [`RedirectError::MissingIssuer`]: the check is what protects an app
    /// that signs users in with several OAuth2 providers from a mix-up
    /// attack (RFC 9207). Use this only when something between Discord and
    /// your redirect handler, such as a proxy or a framework that rewrites
    /// the query string, drops the parameter, and only if Discord is the
    /// only provider the redirect URI serves.
    #[must_use]
    pub fn allow_missing_issuer(self) -> Self {
        self.allow_missing_issuer_if(true)
    }

    /// Accepts a redirect without `iss` like
    /// [`allow_missing_issuer`](Self::allow_missing_issuer) if `condition`
    /// is true and refuses it (the default) if it is false. Use it when a
    /// deployment setting decides whether the proxy in front of the app
    /// drops the parameter; the same caution applies.
    #[must_use]
    pub fn allow_missing_issuer_if(mut self, condition: bool) -> Self {
        self.issuer_optional = condition;
        self
    }

    /// The server the bot was added to, when the authorization included the
    /// `bot` scope. Only a hint: the user could have edited the URL. The
    /// token response of the code exchange is authoritative.
    pub fn guild_id(&self) -> Option<GuildId> {
        self.guild_id
    }

    /// The permissions the bot was granted, when the authorization included
    /// the `bot` scope. Only a hint, like [`guild_id`](Self::guild_id).
    pub fn permissions(&self) -> Option<Permissions> {
        self.permissions
    }

    /// Checks the redirect and returns its authorization code.
    ///
    /// In order: the `state` must be present, not empty, and equal to
    /// `expected_state` (compared in constant time); the issuer must be
    /// [`ISSUER`] (a missing one is refused unless
    /// [`allow_missing_issuer`](Self::allow_missing_issuer) was called);
    /// Discord must not report an error; and a code must be present.
    ///
    /// An empty `expected_state` never verifies: make a fresh, random
    /// `state` for every authorization (see
    /// [`state_from_random_bytes`](super::state_from_random_bytes)) and
    /// pass the one stored for this user.
    ///
    /// # Errors
    ///
    /// Returns a [`RedirectError`] naming the first check that failed. Do
    /// not exchange anything after an error; send the user back to the
    /// start.
    pub fn verify(self, expected_state: &str) -> Result<AuthorizationCode, RedirectError> {
        match self.state.as_deref() {
            // An empty state is no state: it binds the redirect to nothing.
            None | Some("") => return Err(RedirectError::MissingState),
            // A non-empty state never equals an empty expected one, so the
            // comparison also refuses a caller that stored no state.
            Some(state) if !constant_time_eq(state.as_bytes(), expected_state.as_bytes()) => {
                return Err(RedirectError::StateMismatch);
            }
            Some(_) => {}
        }
        // discord: developers/topics/oauth2.mdx, "Issuer Identification":
        // every authorization response carries `iss=https://discord.com`.
        match &self.issuer {
            Some(issuer) if issuer != ISSUER => {
                return Err(RedirectError::IssuerMismatch {
                    issuer: issuer.clone(),
                });
            }
            None if !self.issuer_optional => return Err(RedirectError::MissingIssuer),
            _ => {}
        }
        if let Some(error) = self.error {
            return Err(RedirectError::Denied {
                error,
                description: self.error_description,
            });
        }
        match self.code {
            Some(code) if !code.expose_secret().is_empty() => Ok(AuthorizationCode(code)),
            _ => Err(RedirectError::MissingCode),
        }
    }
}

impl fmt::Debug for Redirect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redirect")
            .field("code", &self.code.as_ref().map(|_| "***"))
            .field("state", &self.state.as_ref().map(|_| "***"))
            .field("issuer", &self.issuer)
            .field("error", &self.error)
            .field("guild_id", &self.guild_id)
            .finish_non_exhaustive()
    }
}

/// An authorization code from a verified [`Redirect`], to exchange for an
/// access token with [`OAuth::exchange`](super::OAuth::exchange).
///
/// Codes are single-use and short-lived. `Debug` hides the code and it is
/// wiped from memory on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthorizationCode(Secret<String>);

impl AuthorizationCode {
    /// Wraps a code obtained some other way, for example from the Embedded
    /// App SDK's `authorize` command. Exchange that one
    /// [without a redirect URI](super::ExchangeCode::without_redirect_uri).
    pub fn new(code: impl Into<String>) -> Self {
        Self(Secret::new(code.into()))
    }

    /// The code in clear. Keep it out of logs.
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for AuthorizationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthorizationCode(***)")
    }
}

/// Why a [`Redirect`] failed [`verify`](Redirect::verify).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RedirectError {
    /// The redirect has no `state`, or an empty one: the request did not
    /// come from an authorization this application started.
    MissingState,
    /// The `state` is not the one stored for this user (or no state was
    /// stored, and the expected one is empty): possibly a forged request
    /// (cross-site request forgery) or an old link.
    StateMismatch,
    /// The redirect has no `iss` parameter, although Discord names itself
    /// in every authorization response: the response may come from
    /// another authorization server (a mix-up attack, RFC 9207), or
    /// something on the way removed the parameter (see
    /// [`Redirect::allow_missing_issuer`]).
    MissingIssuer,
    /// The issuer is not Discord: the response comes from another
    /// authorization server (a mix-up attack, RFC 9207).
    #[non_exhaustive]
    IssuerMismatch {
        /// The issuer named in the redirect.
        issuer: String,
    },
    /// Discord reported an error instead of a code, for example
    /// `access_denied` when the user pressed Cancel.
    #[non_exhaustive]
    Denied {
        /// The OAuth2 error code (RFC 6749, section 4.1.2.1).
        error: String,
        /// Discord's description of the error, if it sent one.
        description: Option<String>,
    },
    /// The redirect has no authorization code.
    MissingCode,
}

impl fmt::Display for RedirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingState => f.write_str(
                "the OAuth2 redirect has no `state`; start the authorization again from your app",
            ),
            Self::StateMismatch => f.write_str(
                "the OAuth2 redirect's `state` does not match the stored one; the request may be \
                 forged or old, so start the authorization again",
            ),
            Self::MissingIssuer => write!(
                f,
                "the OAuth2 redirect has no `iss` parameter, though Discord always sends \
                 {ISSUER:?}; if a proxy strips it and Discord is your only provider, call \
                 `Redirect::allow_missing_issuer`"
            ),
            Self::IssuerMismatch { issuer } => write!(
                f,
                "the OAuth2 redirect names the issuer {issuer:?} instead of {ISSUER:?}; it did \
                 not come from Discord and was rejected"
            ),
            Self::Denied {
                error,
                description: Some(description),
            } => write!(f, "the authorization failed: {error} ({description})"),
            Self::Denied { error, .. } => write!(f, "the authorization failed: {error}"),
            Self::MissingCode => f.write_str("the OAuth2 redirect has no authorization code"),
        }
    }
}

impl std::error::Error for RedirectError {}

/// Whether `a` and `b` are equal, taking the same time for every pair of
/// equal-length inputs.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// Decodes a query component: `+` is a space and `%XX` a byte. Malformed
/// escapes are kept as they are; invalid UTF-8 becomes U+FFFD.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let escaped = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            // Two hex digits exactly: `from_str_radix` alone would also
            // take a sign (`%+1`).
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (byte, escaped) {
            (_, Some(decoded)) => {
                out.push(decoded);
                index += 3;
            }
            (b'+', None) => {
                out.push(b' ');
                index += 1;
            }
            (other, None) => {
                out.push(other);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowing_a_missing_issuer_with_a_condition_matches_the_plain_setter() {
        let redirect = || Redirect::from_query("code=c&state=s");
        assert!(redirect().allow_missing_issuer_if(true).verify("s").is_ok());
        assert!(redirect().allow_missing_issuer().verify("s").is_ok());
        assert!(
            redirect()
                .allow_missing_issuer()
                .allow_missing_issuer_if(false)
                .verify("s")
                .is_err()
        );
    }

    #[test]
    fn query_components_are_decoded() {
        assert_eq!(decode("a%20b+c"), "a b c");
        assert_eq!(decode("%E2%9C%93"), "\u{2713}");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
        assert_eq!(decode("%+1"), "% 1", "a sign is not a hex digit");
    }

    #[test]
    fn whole_urls_and_fragments_are_accepted() {
        let redirect = Redirect::from_query(
            "https://example.com/callback?state=s&code=c&state=other&iss=https://discord.com#code=ignored",
        );
        assert_eq!(redirect.state(), Some("s"));
        assert_eq!(redirect.verify("s").unwrap().expose_secret(), "c");
    }

    #[test]
    fn checks_run_in_order() {
        let verify = |query: &str| Redirect::from_query(query).verify("s");
        assert_eq!(verify("code=c"), Err(RedirectError::MissingState));
        assert_eq!(verify("code=c&state=x"), Err(RedirectError::StateMismatch));
        assert_eq!(verify("code=c&state=ss"), Err(RedirectError::StateMismatch));
        assert_eq!(verify("code=c&state=s"), Err(RedirectError::MissingIssuer));
        assert_eq!(
            verify("code=c&state=s&iss=https%3A%2F%2Fevil.example"),
            Err(RedirectError::IssuerMismatch {
                issuer: "https://evil.example".to_owned()
            })
        );
        assert_eq!(
            verify(
                "error=access_denied&error_description=The+user+cancelled&state=s&iss=https://discord.com"
            ),
            Err(RedirectError::Denied {
                error: "access_denied".to_owned(),
                description: Some("The user cancelled".to_owned()),
            })
        );
        let discord = "&iss=https%3A%2F%2Fdiscord.com";
        assert_eq!(
            verify(&format!("state=s{discord}")),
            Err(RedirectError::MissingCode)
        );
        assert_eq!(
            verify(&format!("state=s&code={discord}")),
            Err(RedirectError::MissingCode)
        );
        assert!(verify("code=c&state=s&iss=https://discord.com").is_ok());
    }

    #[test]
    fn empty_states_never_verify() {
        let iss = "&iss=https://discord.com";
        let verify = |query: &str, expected: &str| Redirect::from_query(query).verify(expected);
        // Nothing stored, nothing returned: no binding at all.
        assert_eq!(
            verify(&format!("code=c&state={iss}"), ""),
            Err(RedirectError::MissingState)
        );
        assert_eq!(
            verify(&format!("code=c{iss}"), ""),
            Err(RedirectError::MissingState)
        );
        assert_eq!(
            verify(&format!("code=c&state={iss}"), "s"),
            Err(RedirectError::MissingState)
        );
        assert_eq!(
            verify(&format!("code=c&state=s{iss}"), ""),
            Err(RedirectError::StateMismatch)
        );
    }

    #[test]
    fn a_missing_issuer_passes_only_when_allowed() {
        let redirect = || Redirect::from_query("code=c&state=s");
        assert_eq!(
            redirect().verify("s").unwrap_err(),
            RedirectError::MissingIssuer
        );
        let code = redirect().allow_missing_issuer().verify("s").unwrap();
        assert_eq!(code.expose_secret(), "c");
        // A wrong issuer is refused all the same.
        assert_eq!(
            Redirect::from_query("code=c&state=s&iss=https://evil.example")
                .allow_missing_issuer()
                .verify("s"),
            Err(RedirectError::IssuerMismatch {
                issuer: "https://evil.example".to_owned()
            })
        );
    }

    #[test]
    fn bot_redirects_carry_hints_and_debug_hides_the_code() {
        let redirect = Redirect::from_query(
            "?code=secret-code&state=s&guild_id=290926798626357250&permissions=2048\
             &iss=https%3A%2F%2Fdiscord.com",
        );
        assert_eq!(
            redirect.guild_id().map(GuildId::get),
            Some(290926798626357250)
        );
        assert_eq!(redirect.permissions(), Some(Permissions::SEND_MESSAGES));
        let debug = format!("{redirect:?}");
        assert!(!debug.contains("secret-code"), "{debug}");
        let code = redirect.verify("s").unwrap();
        assert_eq!(format!("{code:?}"), "AuthorizationCode(***)");
    }
}
