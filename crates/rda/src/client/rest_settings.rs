//! The settings of the REST client that [`ClientBuilder::rest`] can change.
//!
//! [`ClientBuilder::rest`]: super::ClientBuilder::rest

use std::time::Duration;

use rda_http::client::HttpBuilder;

/// Settings of the REST client a bot runs with, changed in
/// [`ClientBuilder::rest`](super::ClientBuilder::rest).
///
/// It has the settings of [`HttpBuilder`] that are safe to change on their
/// own. What the bot depends on elsewhere is not here, so it cannot be
/// changed by accident:
///
/// - The token and the clock are those of the client, always.
/// - [`rest_proxy`](super::ClientBuilder::rest_proxy),
///   [`network_proxy`](super::ClientBuilder::network_proxy),
///   [`dry_run`](super::ClientBuilder::dry_run),
///   [`without_message_nonces`](super::ClientBuilder::without_message_nonces),
///   [`strict_accessibility`](super::ClientBuilder::strict_accessibility) and
///   [`metrics_sink`](super::ClientBuilder::metrics_sink) are methods of the
///   client's builder.
/// - For another transport or base URL, build the REST client yourself and
///   use [`Client::run_with_http`](super::Client::run_with_http).
///
/// What is not set keeps the default of [`HttpBuilder`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use = "return it from the closure given to `rest`"]
pub struct RestSettings {
    timeout: Option<Duration>,
    upload_timeout: Option<Duration>,
    circuit_breakers: Option<bool>,
    coalesce_gets: Option<bool>,
    global_limit: Option<u32>,
    global_limit_split: Option<u32>,
    invalid_request_limit: Option<u32>,
    user_agent_suffix: Option<String>,
}

impl RestSettings {
    /// How long one attempt of a request may take once it is sent; 15
    /// seconds by default. Waiting for the rate limit does not count. See
    /// [`HttpBuilder::timeout`].
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// How long one attempt of an upload may take, 120 seconds by default.
    /// Raise it for a bot that sends large files over a slow connection. See
    /// [`HttpBuilder::upload_timeout`].
    pub fn upload_timeout(mut self, timeout: Duration) -> Self {
        self.upload_timeout = Some(timeout);
        self
    }

    /// Sends requests also while Discord keeps failing them. By default they
    /// fail at once for a while after many of the same kind failed on Discord's
    /// side, or after a guild answered `403 Forbidden` many times. Do it only
    /// when something else guards the bot. See
    /// [`HttpBuilder::without_circuit_breakers`].
    pub fn without_circuit_breakers(self) -> Self {
        self.without_circuit_breakers_if(true)
    }

    /// Turns the breakers off if `condition` is true and leaves them on (the
    /// default) if it is false.
    pub fn without_circuit_breakers_if(mut self, condition: bool) -> Self {
        self.circuit_breakers = Some(!condition);
        self
    }

    /// Sends every `GET` request on its own. By default identical ones in flight
    /// at the same time share one request to Discord. See
    /// [`HttpBuilder::without_shared_gets`].
    pub fn without_shared_gets(self) -> Self {
        self.without_shared_gets_if(true)
    }

    /// Sends every `GET` on its own if `condition` is true and lets identical
    /// ones share a request (the default) if it is false.
    pub fn without_shared_gets_if(mut self, condition: bool) -> Self {
        self.coalesce_gets = Some(!condition);
        self
    }

    /// The bot's global rate limit in requests per second: 50, unless
    /// Discord raised it for the bot. A higher number than Discord allows
    /// only leads to refused requests. A
    /// [REST proxy](super::ClientBuilder::rest_proxy) has a limit of its own,
    /// so this does not count for requests through one. See
    /// [`HttpBuilder::global_limit`].
    // discord: developers/topics/rate-limits.mdx, "Global Rate Limit".
    pub fn global_limit(mut self, per_second: u32) -> Self {
        self.global_limit = Some(per_second);
        self
    }

    /// Shares the [global limit](Self::global_limit) evenly between
    /// `processes` processes that run shards of the same bot without a
    /// [REST proxy](super::ClientBuilder::rest_proxy). Give every process the
    /// same number. See [`HttpBuilder::global_limit_split`].
    pub fn global_limit_split(mut self, processes: u32) -> Self {
        self.global_limit_split = Some(processes);
        self
    }

    /// Lowers the number of invalid requests (401, 403, 429) in ten minutes
    /// at which the bot stops sending, from Discord's 10,000: for several
    /// processes that share one IP address. See
    /// [`HttpBuilder::invalid_request_limit`].
    // discord: developers/topics/rate-limits.mdx, "Invalid Request Limit aka
    // Cloudflare bans".
    pub fn invalid_request_limit(mut self, limit: u32) -> Self {
        self.invalid_request_limit = Some(limit);
        self
    }

    /// Appends `suffix` to the `User-Agent` header, such as
    /// `my-bot/2.1`. [`Client::run`](super::Client::run) fails when it cannot
    /// be part of a header, for example because of a line break. See
    /// [`HttpBuilder::user_agent_suffix`].
    pub fn user_agent_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.user_agent_suffix = Some(suffix.into());
        self
    }

    /// Whether nothing was set.
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// `builder` with what was set.
    pub(super) fn apply(&self, mut builder: HttpBuilder) -> HttpBuilder {
        // Named one by one: a new setting must not be forgotten here.
        let Self {
            timeout,
            upload_timeout,
            circuit_breakers,
            coalesce_gets,
            global_limit,
            global_limit_split,
            invalid_request_limit,
            user_agent_suffix,
        } = self;
        if let Some(timeout) = *timeout {
            builder = builder.timeout(timeout);
        }
        if let Some(timeout) = *upload_timeout {
            builder = builder.upload_timeout(timeout);
        }
        if let Some(enabled) = *circuit_breakers {
            builder = builder.without_circuit_breakers_if(!enabled);
        }
        if let Some(enabled) = *coalesce_gets {
            builder = builder.without_shared_gets_if(!enabled);
        }
        if let Some(per_second) = *global_limit {
            builder = builder.global_limit(per_second);
        }
        if let Some(processes) = *global_limit_split {
            builder = builder.global_limit_split(processes);
        }
        if let Some(limit) = *invalid_request_limit {
            builder = builder.invalid_request_limit(limit);
        }
        if let Some(suffix) = user_agent_suffix {
            builder = builder.user_agent_suffix(suffix.as_str());
        }
        builder
    }
}
