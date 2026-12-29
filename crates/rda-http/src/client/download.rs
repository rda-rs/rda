//! Downloading files from Discord's CDN: [`Http::download`].

use bytes::Bytes;
use http::header::USER_AGENT;

use super::Http;
use crate::circuit::CircuitClass;
use crate::error::HttpError;
use crate::transport::{
    RequestTimeout, ResponseLimit, TransportError, TransportErrorKind, is_upload,
};

/// The hosts [`Http::download`] fetches from.
// discord: developers/reference.mdx, "Image Formatting" (the CDN base URL
// `https://cdn.discordapp.com/`, sticker GIFs on
// `https://media.discordapp.net/`) and "Signed Attachment CDN URLs";
// developers/resources/message.mdx, "Attachment Object" (`url`, and the
// media proxy's `proxy_url`).
const CDN_HOSTS: [&str; 2] = ["cdn.discordapp.com", "media.discordapp.net"];

impl Http {
    /// Downloads the file at `url`, a link to Discord's CDN
    /// (`https://cdn.discordapp.com/...` or the media proxy
    /// `https://media.discordapp.net/...`), such as an attachment's `url`,
    /// and returns its bytes, at most `max_size` of them.
    ///
    /// The request goes through the client's transport (its connection
    /// pool and TLS settings) but not through the rate limiter or the REST
    /// proxy, which are for Discord's API: the CDN is a different service.
    /// It carries no `Authorization` header, so the bot token never
    /// reaches the CDN, and redirects are not followed.
    ///
    /// Downloads have a [circuit breaker](crate::circuit) of their own,
    /// [`CircuitClass::CdnHost`], under the same rules as the API's: when
    /// at least half of 20 or more downloads within 30 seconds fail on the
    /// CDN's side (`5xx`, connection errors, timeouts), further downloads
    /// fail at once until a probe gets through. The API's breakers never
    /// stop a download and the CDN's never stops an API request. A client
    /// built with [`without_circuit_breakers`](crate::client::HttpBuilder::without_circuit_breakers)
    /// has none.
    ///
    /// Attachment links are signed and expire; a link from a payload the
    /// bot has just received is valid, an old stored one may answer
    /// `404`. Fetch the message again for a fresh link.
    ///
    /// The whole file is in memory at once, so choose `max_size` with that
    /// in mind: people with Nitro can send very large files. It
    /// takes the place of the transport's own body limit, as a
    /// [`ResponseLimit`]. A download that may be large has the time of an
    /// [upload](crate::client::HttpBuilder::upload_timeout).
    ///
    /// Lower-level equivalent: a request of your own through the
    /// [`Transport`](crate::transport::Transport) given to the builder.
    ///
    /// # Errors
    ///
    /// - [`HttpError::InvalidRequest`], with nothing sent, when `url` is
    ///   not an `https` link to one of the hosts above.
    /// - [`HttpError::Transport`] when the exchange fails, with
    ///   [`TransportErrorKind::BodyTooLarge`] when the file is larger than
    ///   `max_size`.
    /// - [`HttpError::Status`] when the CDN answers with anything but
    ///   `200 OK`, such as `404` for an expired or deleted file.
    /// - [`HttpError::CircuitOpen`], with nothing sent, while the CDN's
    ///   breaker is open; try again after its `retry_after`.
    pub async fn download(&self, url: &str, max_size: u64) -> Result<Bytes, HttpError> {
        let route = "GET cdn".to_owned();
        let refuse = |message: &str| HttpError::InvalidRequest {
            route: route.clone(),
            message: message.to_owned(),
        };
        let uri: http::Uri = url
            .parse()
            .map_err(|_| refuse("the download URL is not a valid URL"))?;
        if uri.scheme_str() != Some("https") {
            return Err(refuse(
                "only https links to Discord's CDN can be downloaded",
            ));
        }
        if !uri.host().is_some_and(|host| CDN_HOSTS.contains(&host)) || uri.port().is_some() {
            return Err(refuse(
                "only links to Discord's CDN (cdn.discordapp.com, media.discordapp.net) \
                 can be downloaded",
            ));
        }
        let mut request = http::Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .header(USER_AGENT, self.0.user_agent.clone())
            .body(Bytes::new())
            .map_err(|_| refuse("the download request could not be built"))?;
        request
            .extensions_mut()
            .insert(ResponseLimit::new(max_size));
        let large = is_upload("", usize::try_from(max_size).unwrap_or(usize::MAX));
        let timeout = self.0.time_for(large, None);
        if timeout != RequestTimeout::default() {
            request.extensions_mut().insert(timeout);
        }
        let ticket = self.0.pass(&[CircuitClass::CdnHost], || route.clone())?;
        let sent = self.0.transport.send(request).await;
        if let Err(error) = &sent {
            self.0.metrics.exchange_failed(error);
        }
        // Only the CDN's own failures count: a 4xx is an answer from a
        // working CDN, and a file over the size limit says nothing about
        // its health.
        ticket.settle(match &sent {
            Ok(response) => response.status().is_server_error(),
            Err(error) => error.kind() != TransportErrorKind::BodyTooLarge,
        });
        let response = sent.map_err(|source| HttpError::Transport {
            route: route.clone(),
            source,
        })?;
        let status = response.status().as_u16();
        let body = response.into_body();
        if status != 200 {
            return Err(HttpError::Status {
                route,
                status,
                error: None,
                body,
            });
        }
        if u64::try_from(body.len()).unwrap_or(u64::MAX) > max_size {
            return Err(HttpError::Transport {
                route,
                source: TransportError::new(TransportErrorKind::BodyTooLarge, None),
            });
        }
        Ok(body)
    }
}
