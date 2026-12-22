//! Runtime reports of deprecated Discord API use.
//!
//! When Discord announces that it will remove an endpoint or a request
//! field, the generated method or setter is marked `#[deprecated]`, which
//! warns at compile time. Code built with `#[allow(deprecated)]`, or a
//! dependency's code, gets no such warning, so the generated code also
//! reports each use to the client at runtime: [`Http::deprecated_use`]
//! logs a warning the first time a client uses an item and counts every
//! use in the [`DEPRECATED_USAGE_TOTAL`] metric.
//!
//! Only deprecated items carry the call, so the API Discord keeps costs
//! nothing.
//!
//! [`Http::deprecated_use`]: crate::client::Http::deprecated_use
//! [`DEPRECATED_USAGE_TOTAL`]: rda_base::metrics::DEPRECATED_USAGE_TOTAL

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

/// An item Discord announced to remove, as the generated code describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Deprecated {
    /// The operation ID (`create_message`) or the request body field
    /// (`MessageCreateRequest.sticker_ids`).
    pub(crate) item: &'static str,
    /// When Discord announced the removal (`YYYY-MM-DD`), if known.
    pub(crate) since: Option<&'static str>,
    /// When Discord removes the item (`YYYY-MM-DD`), if it has said so.
    pub(crate) removal: Option<&'static str>,
    /// What to use instead, if anything.
    pub(crate) replacement: Option<&'static str>,
    /// Discord's announcement.
    pub(crate) link: &'static str,
}

impl Deprecated {
    /// The warning logged at the first use: what is deprecated, since
    /// when, when it goes away and what replaces it.
    pub(crate) fn warning(&self) -> String {
        let instead = match self.replacement {
            Some(replacement) => format!("use `{replacement}` instead"),
            None => "Discord names no replacement".to_owned(),
        };
        let since = self
            .since
            .map_or_else(String::new, |since| format!(" since {since}"));
        let removal = match self.removal {
            Some(removal) => {
                format!("will be removed on {removal}, after which requests that use it fail")
            }
            None => "may be removed in a later API version".to_owned(),
        };
        format!(
            "`{}` is deprecated by Discord{since} and {removal}; {instead} (see {}). This is \
             logged once per client; `rda_deprecated_usage_total` counts every use.",
            self.item, self.link
        )
    }
}

/// The deprecated items a client has warned about; one per client, so each
/// client (and its clones, which share it) warns once per item.
#[derive(Debug, Default)]
pub(crate) struct Warned(Mutex<HashSet<&'static str>>);

impl Warned {
    /// Whether this is the first use of `item` on the client.
    pub(crate) fn first_use(&self, item: &'static str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(item)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bytes::Bytes;
    use rda_base::metrics::{self, Registry};
    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_model::secret::Token;
    use rda_rt::test::TestClock;
    use rda_rt::tokio::{TaskTracker, TokioRuntime};

    use super::*;
    use crate::client::Http;
    use crate::transport::{Transport, TransportError, TransportErrorKind};

    /// A transport the test never reaches: reporting a use sends nothing.
    struct Unreachable;

    impl Transport for Unreachable {
        fn send(
            &self,
            _: http::Request<Bytes>,
        ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
            Box::pin(async { Err(TransportError::new(TransportErrorKind::Connect, None)) })
        }
    }

    const ENDPOINT: Deprecated = Deprecated {
        item: "get_thing",
        since: Some("2026-11-01"),
        removal: Some("2027-03-01"),
        replacement: Some("get_other_thing"),
        link: "https://example.com/change",
    };

    const FIELD: Deprecated = Deprecated {
        item: "ThingRequest.color",
        since: None,
        removal: None,
        replacement: None,
        link: "https://example.com/other",
    };

    fn client(registry: &Arc<Registry>) -> Http {
        let runtime = TokioRuntime::new(TaskTracker::new());
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
            .transport(Arc::new(Unreachable))
            .metrics(registry.clone())
            .build(&runtime, Arc::new(clock))
            .unwrap();
        http
    }

    #[tokio::test]
    async fn warns_once_per_item_and_client_and_counts_every_use() {
        let registry = Arc::new(Registry::new());
        let http = client(&registry);
        assert!(http.deprecated_use(&ENDPOINT), "the first use warns");
        assert!(!http.deprecated_use(&ENDPOINT), "later uses do not");
        assert!(
            !http.clone().deprecated_use(&ENDPOINT),
            "clones share the client"
        );
        assert!(http.deprecated_use(&FIELD), "another item warns too");

        let count = |item| {
            registry
                .value(metrics::DEPRECATED_USAGE_TOTAL, &[item])
                .unwrap_or(0.0)
        };
        assert_eq!(count("get_thing"), 3.0);
        assert_eq!(count("ThingRequest.color"), 1.0);

        // Another client warns again: the record lives in the client.
        let other = client(&Arc::new(Registry::new()));
        assert!(other.deprecated_use(&ENDPOINT));
    }

    #[test]
    fn the_warning_names_the_dates_and_the_replacement() {
        let warning = ENDPOINT.warning();
        for part in [
            "`get_thing`",
            "since 2026-11-01",
            "removed on 2027-03-01",
            "use `get_other_thing` instead",
            "https://example.com/change",
        ] {
            assert!(warning.contains(part), "{part} in {warning}");
        }
        assert!(FIELD.warning().contains("Discord names no replacement"));
    }
}
