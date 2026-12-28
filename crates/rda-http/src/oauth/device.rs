//! The device authorization grant: a login for programs without a browser
//! or a redirect address of their own.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::error::RetryClass;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock as _, Wall};
use rda_model::application::{ApplicationIdentityProviderAuthType, OAuth2Scope};
use rda_model::oauth::DeviceAuthorizationResponse;
use rda_model::secret::Secret;
use rda_model::timestamp::Timestamp;

use super::client::{DEVICE, ExternalAuth, Form, TOKEN, TokenRequest};
use super::{OAuth, ScopeSet, TokenError, TokenGrant};
use crate::client::RawResponse;
use crate::error::HttpError;
use crate::request::{FromResponse, Request, parse_json};
use crate::route::Route;

/// The grant type of the token request.
// discord: developers/discord-social-sdk/development-guides/
// account-linking-on-consoles.mdx, "Step 4: Exchange Device Code for Access
// Token"
const GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// How much longer to wait between two requests after `slow_down` (RFC 8628,
/// section 3.5).
const SLOW_DOWN: Duration = Duration::from_secs(5);

/// The longest wait between two requests after failures.
const MAX_WAIT: Duration = Duration::from_secs(60);

impl FromResponse for DeviceAuthorizationResponse {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        parse_json(route, response)
    }
}

/// What a user needs to log in on another device: a code and the page to
/// enter it on; from [`OAuth::device_code`].
///
/// Show [`user_code`](Self::user_code) and
/// [`verification_uri`](Self::verification_uri), or
/// [`verification_uri_complete`](Self::verification_uri_complete) as a link
/// or QR code, then wait with [`OAuth::wait_for_device`]. `Debug` hides the
/// codes.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceCode {
    device_code: Secret<String>,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_at: Wall,
    interval: Duration,
    external: Option<ExternalAuth>,
}

impl DeviceCode {
    /// Merges a provisional account into the account of the user who logs
    /// in with this code: `kind` and `token` are the identity the
    /// provisional account was made with. Call it before
    /// [`OAuth::wait_for_device`]; see also
    /// [`ExchangeCode::external_auth`](super::ExchangeCode::external_auth).
    #[must_use]
    pub fn external_auth(
        mut self,
        kind: ApplicationIdentityProviderAuthType,
        token: impl Into<String>,
    ) -> Self {
        self.external = Some(ExternalAuth {
            kind,
            token: Secret::new(token.into()),
        });
        self
    }

    /// The short code the user enters on the
    /// [page](Self::verification_uri).
    pub fn user_code(&self) -> &str {
        &self.user_code
    }

    /// The page the user opens on a phone or computer to enter the code,
    /// `https://discord.com/activate`.
    pub fn verification_uri(&self) -> &str {
        &self.verification_uri
    }

    /// The page with the code filled in, for a link or a QR code; `None` if
    /// Discord sent none.
    pub fn verification_uri_complete(&self) -> Option<&str> {
        self.verification_uri_complete.as_deref()
    }

    /// When the code stops working (after 5 minutes in Discord's example).
    /// Get a new one then.
    pub fn expires_at(&self) -> Timestamp {
        Timestamp::saturating_from_wall(self.expires_at)
    }

    /// How long to wait between two questions whether the user is done.
    /// [`OAuth::wait_for_device`] keeps to it.
    pub fn interval(&self) -> Duration {
        self.interval
    }
}

impl fmt::Debug for DeviceCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCode")
            .field("verification_uri", &self.verification_uri)
            .field("expires_at", &self.expires_at)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

/// A request for a [`DeviceCode`], sent when awaited; from
/// [`OAuth::device_code`].
#[must_use = "a request does nothing until it is awaited"]
pub struct DeviceCodeRequest<'a> {
    oauth: &'a OAuth,
    request: Request<'a, DeviceAuthorizationResponse>,
}

impl<'a> IntoFuture for DeviceCodeRequest<'a> {
    type Output = Result<DeviceCode, HttpError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            // Before sending, so the code is never used past its end.
            let requested_at = self.oauth.http().clock().wall();
            let response = self.request.await?;
            let lifetime = Duration::from_secs(response.expires_in);
            Ok(DeviceCode {
                device_code: response.device_code,
                user_code: response.user_code.to_string(),
                verification_uri: response.verification_uri.to_string(),
                verification_uri_complete: response
                    .verification_uri_complete
                    .map(|uri| uri.to_string()),
                expires_at: requested_at.saturating_add(lifetime),
                interval: Duration::from_secs(response.interval.max(1)),
                external: None,
            })
        })
    }
}

impl fmt::Debug for DeviceCodeRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCodeRequest")
            .field("route", self.request.route())
            .finish_non_exhaustive()
    }
}

/// Why a login on another device did not give a token.
#[derive(Debug)]
#[non_exhaustive]
pub enum DeviceLoginError {
    /// The user refused.
    Denied,
    /// The code expired before the user was done. Get a new one with
    /// [`OAuth::device_code`] and show it.
    Expired,
    /// Discord rejected the request, for example because of a wrong client
    /// secret.
    Http(HttpError),
}

impl fmt::Display for DeviceLoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("the user refused the login"),
            Self::Expired => f.write_str(
                "the login code expired before the user entered it; request a new one with \
                 `OAuth::device_code`",
            ),
            Self::Http(_) => f.write_str("the login on another device failed"),
        }
    }
}

impl std::error::Error for DeviceLoginError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            Self::Denied | Self::Expired => None,
        }
    }
}

impl OAuth {
    /// `POST /oauth2/device/authorize`: starts a login for a program that
    /// cannot open a browser or receive a redirect, such as a command line
    /// tool or a game on a console. The user enters the returned code on a
    /// phone or computer, while the program waits with
    /// [`wait_for_device`](Self::wait_for_device).
    ///
    /// Needs no redirect URI. Without a client secret, the application must
    /// be set as a public client in the Developer Portal.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(oauth: rda_http::oauth::OAuth) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_model::application::OAuth2Scope;
    ///
    /// let code = oauth.device_code([OAuth2Scope::Identify]).await?;
    /// println!("Open {} and enter {}", code.verification_uri(), code.user_code());
    /// let grant = oauth.wait_for_device(&code).await?;
    /// # let _ = grant; Ok(()) }
    /// ```
    // discord: developers/discord-social-sdk/development-guides/
    // account-linking-on-consoles.mdx, "Step 1: Request a Device Code from
    // Discord"
    pub fn device_code(
        &self,
        scopes: impl IntoIterator<Item = OAuth2Scope>,
    ) -> DeviceCodeRequest<'_> {
        let scopes: ScopeSet = scopes.into_iter().collect();
        let mut form = Form::default();
        form.push("scope", &scopes.to_string());
        DeviceCodeRequest {
            oauth: self,
            request: self.token_request(DEVICE, form),
        }
    }

    /// Waits until the user entered `code` and accepted, and returns the
    /// token. Asks Discord every [`interval`](DeviceCode::interval), and
    /// less often when Discord wants that or cannot be reached; dropping the
    /// future stops it.
    ///
    /// # Errors
    ///
    /// [`Denied`](DeviceLoginError::Denied) when the user refuses,
    /// [`Expired`](DeviceLoginError::Expired) when the code runs out first,
    /// and [`Http`](DeviceLoginError::Http) when Discord rejects the request
    /// for another reason.
    // discord: developers/discord-social-sdk/development-guides/
    // account-linking-on-consoles.mdx, "Step 3: Poll for User's
    // Authorization"
    pub async fn wait_for_device(&self, code: &DeviceCode) -> Result<TokenGrant, DeviceLoginError> {
        let clock = self.http().clock();
        let mut interval = code.interval;
        let mut wait = interval;
        loop {
            let left = code.expires_at.checked_duration_since(clock.wall());
            clock.sleep(wait.min(left.unwrap_or_default())).await;
            if clock.wall() >= code.expires_at {
                return Err(DeviceLoginError::Expired);
            }
            let mut form = Form::default();
            form.push("grant_type", GRANT);
            form.push("device_code", code.device_code.expose_secret());
            if let Some(external) = &code.external {
                external.push_to(&mut form);
            }
            let request = TokenRequest::new(self, self.token_request(TOKEN, form));
            let error = match request.await {
                Ok(grant) => return Ok(grant),
                Err(error) => error,
            };
            wait = match error.retry_class() {
                RetryClass::Never => {
                    match pending(error)? {
                        Pending::Waiting => {}
                        Pending::SlowDown => interval += SLOW_DOWN,
                    }
                    interval
                }
                RetryClass::After(after) => after.max(interval),
                // Asking again is harmless: no token was handed out yet, or
                // the next answer says that the code is used up.
                _ => (wait * 2).min(MAX_WAIT).max(interval),
            };
        }
    }
}

enum Pending {
    Waiting,
    SlowDown,
}

/// Whether `error` only says that the user is not done yet.
fn pending(error: HttpError) -> Result<Pending, DeviceLoginError> {
    let code = TokenError::from_http_error(&error);
    // RFC 8628, section 3.5, and RFC 6749, section 5.2.
    match code.as_ref().map(TokenError::error) {
        Some("slow_down") => Ok(Pending::SlowDown),
        Some("access_denied") => Err(DeviceLoginError::Denied),
        Some("expired_token") => Err(DeviceLoginError::Expired),
        Some(
            "invalid_request"
            | "invalid_client"
            | "invalid_grant"
            | "invalid_scope"
            | "unauthorized_client"
            | "unsupported_grant_type",
        ) => Err(DeviceLoginError::Http(error)),
        // `authorization_pending`. Discord's guide takes any other 400 for
        // it as well.
        _ if error.status() == Some(400) => Ok(Pending::Waiting),
        _ => Err(DeviceLoginError::Http(error)),
    }
}
