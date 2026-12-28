//! Which requests go first.

use std::time::Duration;

use crate::route::{Route, RouteKind};

/// How urgent a request is, which decides who goes first when requests
/// compete for the global rate limit.
///
/// While the global limit has room, every request passes at once whatever its
/// priority. When requests have to wait for it, [`Interaction`](Self::Interaction)
/// goes strictly first and the rest share each window by weight:
/// [`Realtime`](Self::Realtime) 60, [`Background`](Self::Background) 30,
/// [`Bulk`](Self::Bulk) 10, so bulk work cannot starve replies to users and
/// still makes progress. The invalid-request brake also uses it: near the
/// limit (at [`BrakeLevel::Warning`]), `Bulk` requests are refused and
/// `Background` requests are paced to half the global limit, while
/// `Interaction` and `Realtime` requests are not held back.
///
/// Requests on interaction-token routes default to `Interaction`, all others
/// to the priority of the [`scope`](Self::scope) they are sent in, or
/// `Realtime` outside of one; set another for one request with
/// [`Request::priority`](crate::request::Request::priority).
///
/// [`BrakeLevel::Warning`]: super::BrakeLevel::Warning
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Priority {
    /// Interaction callbacks and follow-ups: a user is waiting on a deadline.
    Interaction,
    /// Requests made while handling an event, such as replying to a message.
    Realtime,
    /// Jobs and periodic work that nobody is waiting on.
    Background,
    /// Mass operations such as bulk bans or migrations.
    Bulk,
}

impl Priority {
    /// The share of a contended global window (`Interaction` has none: it
    /// always goes first).
    pub const fn weight(self) -> u32 {
        match self {
            Self::Interaction => 0,
            Self::Realtime => 60,
            Self::Background => 30,
            Self::Bulk => 10,
        }
    }

    /// How long a request of this priority waits for the rate limit unless
    /// told otherwise: interactions and realtime work 10 s, background and
    /// bulk work 60 s.
    ///
    /// The first response to an interaction is the exception and never
    /// waits, see [`default_max_wait_on`](Self::default_max_wait_on).
    pub const fn default_max_wait(self) -> Duration {
        match self {
            Self::Interaction | Self::Realtime => Duration::from_secs(10),
            Self::Background | Self::Bulk => Duration::from_secs(60),
        }
    }

    /// Like [`default_max_wait`](Self::default_max_wait), for a request on
    /// `route`: zero for the first response to an interaction, which is
    /// worth nothing after three seconds. Follow-ups and edits with the
    /// interaction's token wait, since it works for 15 minutes.
    // discord: discord-api-docs interactions/receiving-and-responding.mdx,
    // "Followup Messages".
    pub fn default_max_wait_on(self, route: &Route) -> Duration {
        if route.is_interaction_callback() {
            Duration::ZERO
        } else {
            self.default_max_wait()
        }
    }

    /// The priority's name in the REST proxy's priority header
    /// ([`PRIORITY_HEADER`]): `interaction`,
    /// `realtime`, `background` or `bulk`.
    ///
    /// [`PRIORITY_HEADER`]: crate::proxy::PRIORITY_HEADER
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interaction => "interaction",
            Self::Realtime => "realtime",
            Self::Background => "background",
            Self::Bulk => "bulk",
        }
    }

    /// Reads a priority name as written by [`as_str`](Self::as_str);
    /// `None` for an unknown one.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "interaction" => Self::Interaction,
            "realtime" => Self::Realtime,
            "background" => Self::Background,
            "bulk" => Self::Bulk,
            _ => return None,
        })
    }

    /// The default priority of a request on `route` sent from the calling
    /// code: `Interaction` on an interaction-token route, otherwise the
    /// priority of the innermost [`scope`](Self::scope), or `Realtime`
    /// outside of any.
    pub fn of(route: &Route) -> Self {
        if route.kind() == RouteKind::Interaction {
            Self::Interaction
        } else {
            Self::current().unwrap_or(Self::Realtime)
        }
    }
}
