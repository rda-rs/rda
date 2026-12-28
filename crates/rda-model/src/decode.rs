//! What a parse had to tolerate: [`DecodeReport`] and [`Degradation`].
//!
//! Discord changes its payloads without notice. The model's parsers keep
//! going where they can instead of failing a whole payload:
//!
//! - a field that frequently received types (messages, guilds, channels,
//!   members, users, roles, emojis, stickers) are expected to have but that
//!   did not arrive reads as its default (empty text, zero, `false`, an
//!   empty list);
//! - an element of a list of such types that does not parse is left out,
//!   and the rest of the payload is kept; so is an unreadable presence,
//!   activity, voice state, stage instance, scheduled event, soundboard
//!   sound, message component, embed, attachment, reaction or sticker;
//! - an enum value or object shape this version of RDA does not know is
//!   kept as `Unknown`.
//!
//! Each of these is a [`Degradation`]. Parse with
//! [`FromJson::from_json_reported`](crate::json::FromJson::from_json_reported)
//! (or `DispatchEvent::from_json_reported` of the `gateway` module for
//! gateway events) to have them counted in a [`DecodeReport`], and
//! [`record`](DecodeReport::record) the report to a metrics sink so that
//! drift shows up on a dashboard instead of as silently missing data. The
//! RDA clients do this for every gateway event and REST response they
//! parse, under [`MODEL_MISSING_FIELD_TOTAL`] and
//! [`MODEL_ELEMENTS_DEGRADED_TOTAL`].
//!
//! Nothing here is global: a report belongs to the caller that passed it
//! in, so two clients in one process never mix their counts.
//!
//! The model types written by hand report the same way: a `Sku` or OAuth2
//! `TokenResponse` without a documented field it can do without, a
//! `SkuKind` this version does not know, and an `ActivityButton` or
//! `RateLimitMetadata` of an unknown shape are counted like their
//! generated counterparts. The second-stage reading of incoming
//! interactions (`InteractionData::parse_reported`,
//! `InteractionDetails::parse_reported` and
//! `ResolvedData::from_raw_reported` in the `interaction` module) counts
//! a field it cannot read as a missing field and an option, component or
//! resolved entry it cannot read as a dropped element. Code outside this
//! crate that reads payloads by hand adds its own with
//! [`note`](DecodeReport::note).
//!
//! [`MODEL_MISSING_FIELD_TOTAL`]: rda_base::metrics::MODEL_MISSING_FIELD_TOTAL
//! [`MODEL_ELEMENTS_DEGRADED_TOTAL`]: rda_base::metrics::MODEL_ELEMENTS_DEGRADED_TOTAL
//!
//! # Examples
//!
//! ```
//! use rda_model::decode::{DecodeReport, Degradation};
//! use rda_model::json::FromJson;
//! use rda_model::user::User;
//!
//! // `username` is missing: the user is kept, with an empty name.
//! let body = br#"{"id": "80351110224678912", "discriminator": "0"}"#;
//! let mut report = DecodeReport::new();
//! let user = User::from_json_reported(body, &mut report)?;
//! assert_eq!(&*user.username, "");
//! let missing = Degradation::missing_field("User", "username");
//! assert_eq!(report.count(missing), 1);
//! # Ok::<(), rda_model::json::JsonError>(())
//! ```

use std::fmt;

use rda_base::metrics::{self, MetricsSink};

/// One thing a parse tolerated instead of failing, with the static names
/// of the type and field involved (from the generated model, so their
/// number is bounded and they are safe as metric labels).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Degradation {
    /// An object of `type_name` lacked `field`, which RDA expects; the
    /// field was read as its default.
    #[non_exhaustive]
    MissingField {
        /// The Rust name of the object's type, such as `Message`.
        type_name: &'static str,
        /// The JSON name of the missing field, such as `content`.
        field: &'static str,
    },
    /// An element of a list of `type_name` did not parse and was left
    /// out; the rest of the list and of the payload was kept.
    #[non_exhaustive]
    DroppedElement {
        /// The Rust name of the element type, such as `Channel`.
        type_name: &'static str,
    },
    /// A value of the enum `type_name` that this version of RDA does not
    /// know; it was kept as the enum's `Unknown` variant.
    #[non_exhaustive]
    UnknownValue {
        /// The Rust name of the enum, such as `ChannelType`.
        type_name: &'static str,
    },
    /// An object shape of the union `type_name` that this version of RDA
    /// does not know; it was kept as the union's `Unknown` variant.
    #[non_exhaustive]
    UnknownVariant {
        /// The Rust name of the union, such as `Channel`.
        type_name: &'static str,
    },
}

impl Degradation {
    /// A [`MissingField`](Self::MissingField): `field` of `type_name`.
    pub const fn missing_field(type_name: &'static str, field: &'static str) -> Self {
        Self::MissingField { type_name, field }
    }

    /// A [`DroppedElement`](Self::DroppedElement) of a list of `type_name`.
    pub const fn dropped_element(type_name: &'static str) -> Self {
        Self::DroppedElement { type_name }
    }

    /// An [`UnknownValue`](Self::UnknownValue) of the enum `type_name`.
    pub const fn unknown_value(type_name: &'static str) -> Self {
        Self::UnknownValue { type_name }
    }

    /// An [`UnknownVariant`](Self::UnknownVariant) of the union `type_name`.
    pub const fn unknown_variant(type_name: &'static str) -> Self {
        Self::UnknownVariant { type_name }
    }

    /// The Rust name of the type involved.
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::MissingField { type_name, .. }
            | Self::DroppedElement { type_name }
            | Self::UnknownValue { type_name }
            | Self::UnknownVariant { type_name } => type_name,
        }
    }

    /// A short, stable name of the kind of degradation: `missing_field`,
    /// `dropped`, `unknown_value` or `unknown_variant`. The last three are
    /// the `reason` label of
    /// [`MODEL_ELEMENTS_DEGRADED_TOTAL`](rda_base::metrics::MODEL_ELEMENTS_DEGRADED_TOTAL).
    pub const fn reason(self) -> &'static str {
        match self {
            Self::MissingField { .. } => "missing_field",
            Self::DroppedElement { .. } => "dropped",
            Self::UnknownValue { .. } => "unknown_value",
            Self::UnknownVariant { .. } => "unknown_variant",
        }
    }
}

impl fmt::Display for Degradation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingField { type_name, field } => {
                write!(f, "`{type_name}` lacked `{field}`, read as its default")
            }
            Self::DroppedElement { type_name } => {
                write!(
                    f,
                    "an element of a list of `{type_name}` did not parse and was left out"
                )
            }
            Self::UnknownValue { type_name } => write!(f, "unknown `{type_name}` value"),
            Self::UnknownVariant { type_name } => write!(f, "unknown `{type_name}` shape"),
        }
    }
}

/// Counts of the [`Degradation`]s of one or more parses.
///
/// Create one, pass it to the `*_reported` parse functions (which add to
/// it), then read it or [`record`](Self::record) it. An empty report does
/// not allocate; parsing a payload that matches the model exactly leaves it
/// empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodeReport {
    /// Each distinct degradation once, with how often it happened.
    entries: Vec<(Degradation, u64)>,
}

impl DecodeReport {
    /// An empty report.
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Whether nothing was tolerated.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The number of times `degradation` happened.
    pub fn count(&self, degradation: Degradation) -> u64 {
        self.entries
            .iter()
            .find(|(entry, _)| *entry == degradation)
            .map_or(0, |(_, count)| *count)
    }

    /// The number of degradations of every kind together.
    pub fn total(&self) -> u64 {
        self.entries.iter().map(|(_, count)| count).sum()
    }

    /// Each distinct degradation with how often it happened, in the order
    /// they first happened.
    pub fn iter(&self) -> impl Iterator<Item = (Degradation, u64)> + '_ {
        self.entries.iter().copied()
    }

    /// Counts `degradation` once more.
    ///
    /// The parsers of this crate do this themselves. It is for code that
    /// reads Discord payloads by hand and tolerates drift of its own, so
    /// that it is counted and [recorded](Self::record) with the rest; use
    /// the static Rust names of the types and the JSON names of the
    /// fields involved, so the metric labels stay bounded.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::decode::{DecodeReport, Degradation};
    ///
    /// let mut report = DecodeReport::new();
    /// let dropped = Degradation::dropped_element("Entitlement");
    /// report.note(dropped);
    /// assert_eq!(report.count(dropped), 1);
    /// ```
    pub fn note(&mut self, degradation: Degradation) {
        self.add(degradation, 1);
    }

    /// Adds the counts of `other` to this report.
    pub fn merge(&mut self, other: &Self) {
        for &(degradation, count) in &other.entries {
            self.add(degradation, count);
        }
    }

    /// Forgets every count, keeping the allocation.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Adds the counts to `sink`: missing fields to
    /// [`MODEL_MISSING_FIELD_TOTAL`](metrics::MODEL_MISSING_FIELD_TOTAL)
    /// `{type, field}`, everything else to
    /// [`MODEL_ELEMENTS_DEGRADED_TOTAL`](metrics::MODEL_ELEMENTS_DEGRADED_TOTAL)
    /// `{type, reason}`. Does nothing for an empty report; does not clear
    /// the report.
    pub fn record(&self, sink: &dyn MetricsSink) {
        for &(degradation, count) in &self.entries {
            match degradation {
                Degradation::MissingField { type_name, field } => {
                    sink.add(
                        metrics::MODEL_MISSING_FIELD_TOTAL,
                        &[type_name, field],
                        count,
                    );
                }
                other => sink.add(
                    metrics::MODEL_ELEMENTS_DEGRADED_TOTAL,
                    &[other.type_name(), other.reason()],
                    count,
                ),
            }
        }
    }

    /// Counts `degradation` `count` more times.
    fn add(&mut self, degradation: Degradation, count: u64) {
        match self
            .entries
            .iter_mut()
            .find(|(entry, _)| *entry == degradation)
        {
            Some((_, total)) => *total = total.saturating_add(count),
            None => self.entries.push((degradation, count)),
        }
    }
}

/// The state the generated parsers carry through one parse: the counts so
/// far, and whether failing elements of tolerant lists are dropped.
#[derive(Debug, Default)]
pub(crate) struct Context {
    report: DecodeReport,
    /// Set on the second attempt at a payload whose first, strict attempt
    /// failed: elements of tolerant lists are then buffered and dropped if
    /// they do not parse. The first attempt parses straight through, so a
    /// payload that matches pays nothing for the fallback.
    salvage: bool,
}

impl Context {
    /// A context for a strict (`false`) or salvaging (`true`) attempt.
    pub(crate) fn new(salvage: bool) -> Self {
        Self {
            report: DecodeReport::new(),
            salvage,
        }
    }

    /// Whether failing elements of tolerant lists are dropped.
    pub(crate) fn salvage(&self) -> bool {
        self.salvage
    }

    /// Counts one `degradation`.
    pub(crate) fn note(&mut self, degradation: Degradation) {
        self.report.add(degradation, 1);
    }

    /// Adds the counts of a nested context.
    pub(crate) fn absorb(&mut self, other: Self) {
        self.report.merge(&other.report);
    }

    /// The counts.
    pub(crate) fn into_report(self) -> DecodeReport {
        self.report
    }
}

#[cfg(test)]
mod tests {
    use rda_base::metrics::Registry;

    use super::*;

    #[test]
    fn counts_merge_and_record() {
        let missing = Degradation::MissingField {
            type_name: "Message",
            field: "content",
        };
        let dropped = Degradation::DroppedElement {
            type_name: "Channel",
        };
        let mut report = DecodeReport::new();
        assert!(report.is_empty());
        report.add(missing, 1);
        report.add(missing, 2);
        let mut other = DecodeReport::new();
        other.add(dropped, 1);
        report.merge(&other);
        assert_eq!(report.count(missing), 3);
        assert_eq!(report.count(dropped), 1);
        assert_eq!(report.total(), 4);
        assert_eq!(report.iter().count(), 2);

        let registry = Registry::new();
        report.record(&registry);
        let text = registry.render();
        assert!(
            text.contains(r#"rda_model_missing_field_total{type="Message",field="content"} 3"#),
            "{text}"
        );
        assert!(
            text.contains(
                r#"rda_model_elements_degraded_total{type="Channel",reason="dropped"} 1"#
            ),
            "{text}"
        );
        report.clear();
        assert!(report.is_empty());
    }

    #[test]
    fn degradations_name_their_type_and_reason() {
        let unknown = Degradation::UnknownValue {
            type_name: "ChannelType",
        };
        assert_eq!(unknown.type_name(), "ChannelType");
        assert_eq!(unknown.reason(), "unknown_value");
        assert_eq!(unknown.to_string(), "unknown `ChannelType` value");
    }
}
