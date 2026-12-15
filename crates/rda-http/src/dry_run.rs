//! [`DryRun`]: a REST client that reads but does not change anything.
//!
//! In a dry run the client sends every `GET` as usual and refuses every
//! request that would change something on Discord (`POST`, `PUT`, `PATCH`,
//! `DELETE`): the request is logged at `INFO` with its method and route
//! template, counted in `rda_rest_dry_run_blocked_total`, and fails with
//! [`HttpError::DryRun`](crate::error::HttpError::DryRun) without
//! reaching the rate limiter or the network. Code that sends a message
//! sees an error, not a fake success, so a dry run never pretends that
//! something happened.
//!
//! Interaction responses (the callback and follow-ups with the
//! interaction token) are sent by default: they only reach the user who
//! used the command, and without them every command would show "The
//! application did not respond". Block them too with
//! [`block_interaction_responses`](DryRun::block_interaction_responses),
//! for example when another (live) process answers the same interactions.

use crate::route::{Method, Route, RouteKind};

/// The dry-run settings of a REST client; see the [module](self)
/// documentation. Give it to
/// [`HttpBuilder::dry_run`](crate::client::HttpBuilder::dry_run).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DryRun {
    interaction_responses: bool,
}

impl Default for DryRun {
    fn default() -> Self {
        Self::new()
    }
}

impl DryRun {
    /// Refuses every changing request except interaction responses.
    pub const fn new() -> Self {
        Self {
            interaction_responses: true,
        }
    }

    /// Refuses interaction responses as well.
    #[must_use]
    pub const fn block_interaction_responses(self) -> Self {
        self.block_interaction_responses_if(true)
    }

    /// Refuses interaction responses as well if `condition` is true and
    /// lets them through if it is false, undoing an earlier
    /// [`block_interaction_responses`](Self::block_interaction_responses).
    #[must_use]
    pub const fn block_interaction_responses_if(mut self, condition: bool) -> Self {
        self.interaction_responses = !condition;
        self
    }

    /// Whether interaction responses are still sent.
    pub const fn sends_interaction_responses(self) -> bool {
        self.interaction_responses
    }

    /// Whether a request on `route` is refused.
    pub fn blocks(self, route: &Route) -> bool {
        if route.method() == Method::Get {
            return false;
        }
        !(self.interaction_responses && route.kind() == RouteKind::Interaction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::Major;

    fn route(method: Method, template: &'static str, kind: RouteKind) -> Route {
        Route::new(method, template, Major::None, kind, "/x".to_owned())
    }

    #[test]
    fn blocking_with_a_condition_matches_the_plain_setter() {
        assert_eq!(
            DryRun::new().block_interaction_responses_if(true),
            DryRun::new().block_interaction_responses()
        );
        assert_eq!(
            DryRun::new()
                .block_interaction_responses()
                .block_interaction_responses_if(false),
            DryRun::new()
        );
    }

    #[test]
    fn reads_pass_and_changes_are_refused() {
        let dry_run = DryRun::new();
        let get = route(Method::Get, "/channels/{channel_id}", RouteKind::Standard);
        assert!(!dry_run.blocks(&get));
        for method in [Method::Post, Method::Put, Method::Patch, Method::Delete] {
            let change = route(method, "/channels/{channel_id}", RouteKind::Standard);
            assert!(dry_run.blocks(&change), "{method}");
        }
        let webhook = route(
            Method::Post,
            "/webhooks/{webhook_id}/{webhook_token}",
            RouteKind::Webhook,
        );
        assert!(dry_run.blocks(&webhook), "a webhook is not an interaction");
    }

    #[test]
    fn interaction_responses_pass_unless_blocked() {
        let callback = route(
            Method::Post,
            "/interactions/{interaction_id}/{interaction_token}/callback",
            RouteKind::Interaction,
        );
        assert!(!DryRun::new().blocks(&callback));
        let strict = DryRun::new().block_interaction_responses();
        assert!(strict.blocks(&callback));
        assert!(!strict.sends_interaction_responses());
    }
}
