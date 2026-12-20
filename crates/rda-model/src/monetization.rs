//! Monetization: SKUs, entitlements, subscriptions and purchases.
//!
//! Most types here are generated from Discord's OpenAPI schema. The SKU
//! object and its list endpoint are not in the schema, so [`Sku`],
//! [`SkuKind`] and [`SkuFlags`] are written by hand from Discord's SKU
//! documentation.

use std::fmt;

use crate::id::{ApplicationId, SkuId};
use crate::str::Str;
use crate::unknown::UnknownValue;

pub use crate::generated::monetization::*;

/// A premium offering of an application (a stock-keeping unit): a
/// subscription, a durable item or a consumable item that users or guilds
/// can buy. Read an application's SKUs with `GET
/// /applications/{application_id}/skus`.
///
/// Discord creates two SKUs for each subscription: one of kind
/// [`SkuKind::Subscription`] and a system-generated
/// [`SkuKind::SubscriptionGroup`]. Use the `Subscription` one for
/// entitlement checks, premium buttons and test entitlements.
// discord: developers/resources/sku.mdx, "SKU Structure" and "List SKUs"
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Sku {
    /// The SKU's ID: what entitlements, premium buttons and `requires_sku`
    /// gates refer to.
    pub id: SkuId,
    /// What kind of offering it is.
    pub kind: SkuKind,
    /// The application that sells it.
    pub application_id: ApplicationId,
    /// The name customers see.
    pub name: Str,
    /// The URL slug Discord generated from the name.
    pub slug: Str,
    /// Availability and, for subscriptions, who the subscription is for.
    pub flags: SkuFlags,
}

impl Sku {
    /// Whether the SKU can be bought right now
    /// ([`SkuFlags::AVAILABLE`]).
    pub fn is_available(&self) -> bool {
        self.flags.contains(SkuFlags::AVAILABLE)
    }
}

/// The kind of a [`Sku`].
///
/// Values this version of RDA does not know are kept in
/// [`Unknown`](Self::Unknown), so new Discord values never fail to parse.
// discord: developers/resources/sku.mdx, "SKU Types"
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SkuKind {
    /// A durable one-time purchase: bought once, kept for good.
    ///
    /// Discord value: `2`.
    Durable,
    /// A consumable one-time purchase: the user can buy it again only
    /// after the app has consumed the entitlement.
    ///
    /// Discord value: `3`.
    Consumable,
    /// A recurring subscription.
    ///
    /// Discord value: `5`.
    Subscription,
    /// The group Discord creates for each subscription SKU; not used
    /// for anything at this time.
    ///
    /// Discord value: `6`.
    SubscriptionGroup,
    /// A value this version of RDA does not know.
    Unknown(UnknownValue<i64>),
}

impl SkuKind {
    /// The raw value Discord uses for this variant.
    pub const fn value(self) -> i64 {
        match self {
            Self::Durable => 2,
            Self::Consumable => 3,
            Self::Subscription => 5,
            Self::SubscriptionGroup => 6,
            Self::Unknown(value) => *value.get(),
        }
    }

    /// The variant for a raw value; unknown values become
    /// [`Unknown`](Self::Unknown).
    pub fn from_value(value: i64) -> Self {
        match value {
            2 => Self::Durable,
            3 => Self::Consumable,
            5 => Self::Subscription,
            6 => Self::SubscriptionGroup,
            other => Self::Unknown(UnknownValue::new(other)),
        }
    }
}

impl serde_core::Serialize for SkuKind {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.value())
    }
}

impl<'de> serde_core::Deserialize<'de> for SkuKind {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::de::int(deserializer).map(Self::from_value)
    }
}

bitflags::bitflags! {
    /// The flags of a [`Sku`]. Bits RDA does not know are kept.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::monetization::SkuFlags;
    ///
    /// let flags = SkuFlags::from_bits_retain(132);
    /// assert!(flags.contains(SkuFlags::AVAILABLE | SkuFlags::GUILD_SUBSCRIPTION));
    /// ```
    // discord: developers/resources/sku.mdx, "SKU Flags"
    #[derive(Copy, Clone, PartialEq, Eq, Hash, Default)]
    pub struct SkuFlags: u64 {
        /// The SKU is available for purchase.
        const AVAILABLE = 1 << 2;
        /// A subscription a user buys for one server: everyone in that
        /// server gets the benefits.
        const GUILD_SUBSCRIPTION = 1 << 7;
        /// A subscription a user buys for themselves: they get the
        /// benefits in every server.
        const USER_SUBSCRIPTION = 1 << 8;
    }
}

impl fmt::Debug for SkuFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SkuFlags(")?;
        if self.is_empty() {
            f.write_str("empty")?;
        } else {
            bitflags::parser::to_writer(self, &mut *f)?;
        }
        f.write_str(")")
    }
}

impl serde_core::Serialize for SkuFlags {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.bits())
    }
}

impl<'de> serde_core::Deserialize<'de> for SkuFlags {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde_core::de::Error as _;
        let bits = crate::de::int(deserializer)?;
        u64::try_from(bits)
            .map(Self::from_bits_retain)
            .map_err(|_| D::Error::custom(format_args!("`{bits}` is not a set of SKU flags")))
    }
}

crate::de::plain!(SkuFlags);
crate::de::plain_or_unknown!(SkuKind => UnknownValue);
crate::de::from_json!(Sku => "Sku", Vec<Sku> => "Vec<Sku>");

impl serde_core::Serialize for Sku {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(Some(6))?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("type", &self.kind)?;
        map.serialize_entry("application_id", &self.application_id)?;
        map.serialize_entry("name", &self.name)?;
        map.serialize_entry("slug", &self.slug)?;
        map.serialize_entry("flags", &self.flags)?;
        map.end()
    }
}

crate::de::deserialize_via_decode!(Sku);

impl<'de> crate::de::Decode<'de> for Sku {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut crate::decode::Context,
    ) -> Result<Self, D::Error> {
        deserializer.deserialize_map(SkuVisitor(cx))
    }
}

struct SkuVisitor<'c>(&'c mut crate::decode::Context);

impl<'de> serde_core::de::Visitor<'de> for SkuVisitor<'_> {
    type Value = Sku;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a Discord SKU object")
    }

    fn visit_map<A: serde_core::de::MapAccess<'de>>(self, mut map: A) -> Result<Sku, A::Error> {
        use serde_core::de::Error as _;

        use crate::de::{next, or_default};

        let cx = self.0;
        let (mut id, mut kind, mut application_id) = (None, None, None);
        let (mut name, mut slug, mut flags) = (None, None, None);
        while let Some(key) = map.next_key::<Str>()? {
            match &*key {
                "id" => id = Some(next(&mut map, cx)?),
                "type" => kind = Some(next(&mut map, cx)?),
                "application_id" => application_id = Some(next(&mut map, cx)?),
                "name" => name = Some(next(&mut map, cx)?),
                "slug" => slug = Some(next(&mut map, cx)?),
                "flags" => flags = Some(next(&mut map, cx)?),
                // Discord sends more keys than it documents
                // (`dependent_sku_id`, `access_type`, `features`, ...).
                _ => {
                    map.next_value::<serde_core::de::IgnoredAny>()?;
                }
            }
        }
        Ok(Sku {
            id: id.ok_or_else(|| A::Error::missing_field("id"))?,
            kind: kind.ok_or_else(|| A::Error::missing_field("type"))?,
            application_id: application_id
                .ok_or_else(|| A::Error::missing_field("application_id"))?,
            // discord: developers/resources/sku.mdx, "SKU Object": `name`,
            // `slug` and `flags` are documented on every SKU; their absence
            // reads as empty and is counted as a missing field.
            name: or_default(name, cx, "Sku", "name"),
            slug: or_default(slug, cx, "Sku", "slug"),
            flags: or_default(flags, cx, "Sku", "flags"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::FromJson as _;

    #[test]
    fn skus_parse_with_undocumented_keys_and_unknown_kinds() {
        // discord: developers/resources/sku.mdx, "List SKUs" example.
        let mut body = br#"[{"id": "1088510053843210999", "type": 6, "dependent_sku_id": null,
            "application_id": "788708323867885999", "manifest_labels": null, "access_type": 1,
            "name": "Test Premium", "features": [], "release_date": null, "premium": false,
            "slug": "test-premium", "flags": 128, "show_age_gate": false},
            {"id": "1088510058284990888", "type": 9, "application_id": "788708323867885999",
            "name": "Coins", "slug": "coins", "flags": 4}]"#
            .to_vec();
        let skus = Vec::<Sku>::from_json(&mut body).unwrap();
        assert_eq!(skus[0].kind, SkuKind::SubscriptionGroup);
        assert_eq!(skus[0].flags, SkuFlags::GUILD_SUBSCRIPTION);
        assert!(!skus[0].is_available());
        assert_eq!(&*skus[1].name, "Coins");
        assert_eq!(skus[1].kind.value(), 9);
        assert!(skus[1].is_available());
    }

    #[test]
    fn skus_round_trip_and_flags_keep_unknown_bits() {
        let mut body = br#"{"id": "5", "type": 3, "application_id": "7", "name": "Potion",
            "slug": "potion", "flags": 1028}"#
            .to_vec();
        let sku = Sku::from_json(&mut body).unwrap();
        assert_eq!(sku.kind, SkuKind::Consumable);
        assert_eq!(sku.flags.bits(), 1028);
        let mut written = serde_json::to_vec(&sku).unwrap();
        assert_eq!(Sku::from_json(&mut written).unwrap(), sku);
        assert_eq!(format!("{:?}", SkuFlags::empty()), "SkuFlags(empty)");
    }
}
