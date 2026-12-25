//! [`MockWeb`]: the internet for a bot under test, for code that uses a
//! [`Fetcher`].
//!
//! A [`Fetcher`] opens only public `https` servers, so a test cannot point it
//! at a server on its own machine. A [`MockWeb`] makes a fetcher whose answers
//! come from the test instead:
//!
//! ```
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use rda_http::fetch::{FetchPolicy, WebResponse};
//! use rda_test::web::MockWeb;
//!
//! let web = MockWeb::new();
//! web.respond_always(
//!     "https://facts.example.com/random.json",
//!     WebResponse::new(200, r#"{"text": "Honey does not spoil."}"#),
//! );
//! // Give this to the bot, for example with `Router::state`.
//! let fetcher = web.fetcher(FetchPolicy::hosts(["facts.example.com"]));
//!
//! let fact = fetcher.get("https://facts.example.com/random.json").await?;
//! assert!(fact.starts_with(b"{\"text\""));
//! assert_eq!(web.requests().len(), 1);
//! # Ok(()) }
//! ```
//!
//! The fetcher's policy applies as in the real bot, so a test also shows when
//! a host was forgotten. Only host names are not looked up.

use std::sync::{Arc, Mutex, PoisonError};

use rda_http::fetch::{FetchPolicy, Fetcher, WebRequest, WebResponse};

/// Answers of websites for a test, and what was asked of them; see the
/// [module docs](self). Clones share both.
#[derive(Clone, Debug, Default)]
pub struct MockWeb(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    /// Links with their next answers, in order.
    queued: Vec<(String, WebResponse)>,
    /// Links with their lasting answers; the last one for a link counts.
    always: Vec<(String, WebResponse)>,
    requests: Vec<WebRequest>,
}

impl MockWeb {
    /// An internet without websites: every link is answered with 404.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues `response` for the next request to `url`, the whole link with
    /// its query. Queued responses are used once each, in order.
    ///
    /// The link may be written in any way that means the same address: see
    /// [`WebRequest::is_for`].
    pub fn respond(&self, url: &str, response: WebResponse) {
        self.lock().queued.push((url.to_owned(), response));
    }

    /// Answers every request to `url` with `response` once its queue is
    /// empty. Replaces an earlier one for the same link.
    pub fn respond_always(&self, url: &str, response: WebResponse) {
        self.lock().always.push((url.to_owned(), response));
    }

    /// A fetcher with `policy` that this answers.
    #[must_use]
    pub fn fetcher(&self, policy: FetchPolicy) -> Fetcher {
        let web = self.clone();
        Fetcher::answered_by(policy, move |request: &WebRequest| web.answer(request))
    }

    /// Every request so far, in order, those that redirects led to included.
    #[must_use]
    pub fn requests(&self) -> Vec<WebRequest> {
        self.lock().requests.clone()
    }

    fn answer(&self, request: &WebRequest) -> WebResponse {
        let mut state = self.lock();
        state.requests.push(request.clone());
        let is_meant = |(link, _): &(String, WebResponse)| request.is_for(link);
        if let Some(next) = state.queued.iter().position(is_meant) {
            return state.queued.remove(next).1;
        }
        let always = state.always.iter().rfind(|entry| is_meant(entry));
        always.map_or_else(
            || WebResponse::new(404, "MockWeb has no answer for this link"),
            |(_, response)| response.clone(),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use rda_http::fetch::FetchError;

    use super::*;

    #[tokio::test]
    async fn queued_answers_come_first_and_requests_are_recorded() {
        let web = MockWeb::new();
        let link = "https://example.com/feed?page=1";
        web.respond_always(link, WebResponse::new(200, "always"));
        web.respond(link, WebResponse::new(503, "busy"));
        let fetcher = web.fetcher(FetchPolicy::hosts(["example.com"]));
        assert!(matches!(
            fetcher.get(link).await,
            Err(FetchError::Status(503))
        ));
        let tagged = fetcher.request(link).if_none_match(Some("v1")).send();
        assert_eq!(&tagged.await.unwrap().into_body()[..], b"always");
        assert!(matches!(
            fetcher.get("https://example.com/other").await,
            Err(FetchError::Status(404))
        ));
        assert!(fetcher.get("https://elsewhere.test/").await.is_err());
        let requests = web.requests();
        assert_eq!(requests.len(), 3, "a refused link asks nobody");
        assert_eq!(requests[1].header("If-None-Match"), Some("v1"));
    }

    #[tokio::test]
    async fn a_link_is_found_however_it_is_written() {
        let web = MockWeb::new();
        web.respond("https://example.com", WebResponse::new(200, "first"));
        web.respond("https://EXAMPLE.com:443/", WebResponse::new(200, "second"));
        web.respond_always("https://example.com/a b", WebResponse::new(200, "old"));
        web.respond_always("https://example.com/a%20b", WebResponse::new(200, "new"));
        let fetcher = web.fetcher(FetchPolicy::hosts(["example.com"]));
        let mut seen = Vec::new();
        for link in [
            "https://example.com/",
            "https://example.com",
            "https://example.com/a b",
        ] {
            seen.push(fetcher.get(link).await.unwrap());
        }
        assert_eq!(seen, ["first", "second", "new"]);
    }
}
