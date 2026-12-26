//! Monetization endpoints the generator does not cover or types loosely:
//! listing an application's SKUs ([`Api::list_skus`](crate::client::Api::list_skus)) and creating and
//! deleting test entitlements with typed owners and IDs
//! ([`Http::create_test_entitlement`], [`Http::delete_test_entitlement`]).
//!
//! An application's entitlements, a page at a time, come from
//! [`Http::entitlements`] (an [`Entitlements`](crate::paginate::Entitlements)
//! pager); consuming one is the generated
//! [`Api::consume_entitlement`](crate::client::Api::consume_entitlement).

use rda_model::id::{ApplicationId, EntitlementId, GuildId, SkuId, UserId};
use rda_model::monetization::{Entitlement, EntitlementOwnerType, Sku};

use crate::api::CreateEntitlementRequestData;
use crate::client::RawResponse;
use crate::client::{Api, Http};
use crate::error::HttpError;
use crate::request::{FromResponse, Request, join, parse_json};
use crate::route::{Major, Method, Route, RouteKind};

/// Routes written by hand that are missing from Discord's OpenAPI
/// description, so that [`Route::recognize`] knows them too.
pub(crate) static ROUTES: &[crate::route::Template] = &[(
    Method::Get,
    "/applications/{application_id}/skus",
    &["applications", "{application_id}", "skus"],
)];

impl CreateEntitlementRequestData {
    /// A test entitlement to `sku` for the server `guild`.
    pub fn for_guild(guild: GuildId, sku: SkuId) -> Self {
        Self::new(guild.cast(), EntitlementOwnerType::Guild, sku)
    }

    /// A test entitlement to `sku` for `user`.
    pub fn for_user(user: UserId, sku: SkuId) -> Self {
        Self::new(user.cast(), EntitlementOwnerType::User, sku)
    }
}

impl FromResponse for Vec<Sku> {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        parse_json(route, response)
    }
}

/// Who a test entitlement is for: a guild (a guild subscription) or a user.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EntitlementOwner {
    /// Every member of the guild gets the SKU's benefits.
    Guild(GuildId),
    /// The user gets the SKU's benefits everywhere.
    User(UserId),
}

impl From<GuildId> for EntitlementOwner {
    fn from(guild: GuildId) -> Self {
        Self::Guild(guild)
    }
}

impl From<UserId> for EntitlementOwner {
    fn from(user: UserId) -> Self {
        Self::User(user)
    }
}

impl<'a> Api<'a> {
    /// `GET /applications/{application_id}/skus`: every SKU of the
    /// application, as [`Sku`]s.
    ///
    /// Each subscription shows up twice: as a
    /// [`Subscription`](rda_model::monetization::SkuKind::Subscription) SKU
    /// and as a system-generated
    /// [`SubscriptionGroup`](rda_model::monetization::SkuKind::SubscriptionGroup).
    /// Use the `Subscription` one everywhere a SKU ID is asked for.
    ///
    /// # Errors
    ///
    /// When awaited: the [`HttpError`] of a failed
    /// request, such as an application ID that is not the bot's.
    pub fn list_skus(self, application_id: ApplicationId) -> Request<'a, Vec<Sku>> {
        // discord: developers/resources/sku.mdx, "List SKUs" (the route
        // is not in the OpenAPI description).
        Request::new(
            self.http,
            Route::new(
                Method::Get,
                "/applications/{application_id}/skus",
                Major::None,
                RouteKind::Standard,
                join(&[&"/applications/", &application_id.get(), &"/skus"]),
            ),
        )
    }
}

impl Http {
    /// Creates a test entitlement to `sku` for `owner`
    /// ([`create_entitlement`](Api::create_entitlement)): Discord then
    /// acts as if the user or guild had bought the SKU, so premium paths
    /// can be tried without paying. The user's Discord client must be
    /// reloaded to see it.
    ///
    /// A test entitlement has no start or end date (it is valid until
    /// deleted), so Discord returns it without `starts_at`, `ends_at` and
    /// `subscription_id`. Remove it with
    /// [`delete_test_entitlement`](Self::delete_test_entitlement).
    ///
    /// # Errors
    ///
    /// When awaited: the [`HttpError`] of a
    /// failed request, such as an unknown SKU.
    pub fn create_test_entitlement(
        &self,
        application_id: ApplicationId,
        sku: SkuId,
        owner: impl Into<EntitlementOwner>,
    ) -> Request<'_, Entitlement> {
        // discord: developers/resources/entitlement.mdx, "Create Test
        // Entitlement": `owner_type` 1 is a guild, 2 a user.
        let body = match owner.into() {
            EntitlementOwner::Guild(guild) => CreateEntitlementRequestData::for_guild(guild, sku),
            EntitlementOwner::User(user) => CreateEntitlementRequestData::for_user(user, sku),
        };
        self.api().create_entitlement(application_id, body)
    }

    /// Deletes the test entitlement `entitlement`
    /// ([`delete_entitlement`](Api::delete_entitlement)): Discord acts as
    /// if the user or guild no longer had the SKU. Only test entitlements
    /// can be deleted.
    ///
    /// # Errors
    ///
    /// When awaited: the [`HttpError`] of a
    /// failed request, such as an entitlement that is not a test one.
    pub fn delete_test_entitlement(
        &self,
        application_id: ApplicationId,
        entitlement: EntitlementId,
    ) -> Request<'_, ()> {
        // discord: developers/resources/entitlement.mdx, "Delete Test
        // Entitlement" (204 No Content).
        self.api().delete_entitlement(application_id, entitlement)
    }
}
