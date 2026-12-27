//! Premium apps: checking, listing and consuming entitlements, listing
//! SKUs and creating test entitlements.
//!
//! An **entitlement** says that a user or a guild has a premium offering
//! (a **SKU**) of the app: a subscription, a durable item or a consumable
//! item. Discord sends the invoking user's (and, in a server, the
//! server's) entitlements with every interaction, so most checks need no
//! request:
//!
//! - gate a whole command with `#[command(requires_sku = ..)]`, which
//!   answers users without the SKU with a premium button;
//! - read the entitlements of the current interaction with
//!   [`Ctx::entitlements`] and check one with
//!   [`EntitlementExt::is_active`];
//! - offer the SKU with a premium button,
//!   [`Button::premium`](rda_http::builders::component::Button::premium).
//!
//! Outside an interaction, [`ApplicationIdExt`] lists the application's
//! entitlements ([`Entitlements`], a pager with filters) and SKUs, and
//! creates and deletes test entitlements. Entitlement changes arrive as
//! the `EntitlementCreate`, `EntitlementUpdate` and `EntitlementDelete`
//! gateway events (and as webhook events with the `webhook-events`
//! feature); [`EntitlementEvents`] merges both into one stream that
//! delivers each change once.
//!
//! [`ApplicationIdExt`] also manages the application's own emojis, which
//! the bot can use anywhere, for example on buttons.
//!
//! # Consumables
//!
//! A consumable SKU (a pack of coins, a potion) can be bought again only
//! after the app has consumed the entitlement with
//! [`EntitlementExt::consume`]. Grant what was bought first, then
//! consume. Consuming twice is harmless, as Discord ignores the second
//! call, but granting twice is not: a purchase can be seen more than once
//! (an `EntitlementCreate` event and an interaction payload, a gateway
//! event and a webhook event, a retried handler). A [`ConsumableLedger`]
//! on the bot's [`Store`](crate::store::Store) records which entitlements
//! were credited and runs the credit for the first sighting only, across
//! processes and restarts, then consumes the entitlement.

mod events;
mod ledger;
mod reconcile;

pub use self::events::{
    DELIVERY_CLAIM, EntitlementChange, EntitlementEvent, EntitlementEvents, EntitlementSource,
    REST_CLIENT_WAIT,
};
pub use self::ledger::{
    ConsumableLedger, DEFAULT_CLAIM_TTL, FinishedPending, LedgerStatus, Redemption,
};
pub use self::reconcile::{DEFAULT_RECONCILE_INTERVAL, Reconciled};

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_model::guild::Emoji;
use rda_model::id::{ApplicationId, EmojiId, EntitlementId, SkuId};
use rda_model::timestamp::Timestamp;

use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::ext::emojis::{create_application_emoji, rename_application_emoji};
use crate::interaction::ctx::Ctx;

pub use rda_http::monetization::EntitlementOwner;
pub use rda_http::paginate::{Entitlements, Subscriptions};
pub use rda_model::monetization::{Entitlement, EntitlementType, Sku, SkuFlags, SkuKind};

/// Whether an entitlement with these fields grants its SKU at `now`: not
/// deleted, not consumed, started (or without a start) and not ended
/// (or without an end). The one rule behind [`EntitlementExt::is_active`]
/// and the `requires_sku` gate.
pub(crate) fn in_force(
    deleted: bool,
    consumed: bool,
    starts_at: Option<Timestamp>,
    ends_at: Option<Timestamp>,
    now: Wall,
) -> bool {
    // discord: developers/resources/entitlement.mdx, "Entitlement
    // Structure": `deleted`, `consumed`, `starts_at`, `ends_at` (both
    // null for test entitlements, which are valid until deleted).
    let now = now.as_unix_millis();
    !deleted
        && !consumed
        && starts_at.is_none_or(|start| start.as_unix_millis() <= now)
        && ends_at.is_none_or(|end| now < end.as_unix_millis())
}

/// Checks and actions on an [`Entitlement`]. The
/// [prelude](crate::prelude) brings it into scope.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, coins: rda::model::id::SkuId) -> rda::Result {
/// use rda::prelude::*;
///
/// let now = ctx.http().clock().wall();
/// for entitlement in ctx.entitlements() {
///     if entitlement.sku_id == coins && entitlement.is_active(now) {
///         // Grant the coins first (once per entitlement ID), then:
///         entitlement.consume(&ctx).await?;
///     }
/// }
/// # Ok(()) }
/// ```
///
/// Only RDA implements this trait.
pub trait EntitlementExt: crate::sealed::Sealed {
    /// Whether the entitlement grants its SKU at `now`: it is not
    /// deleted, not consumed, has started and has not ended. An
    /// entitlement without a start or end date (a test entitlement, a
    /// durable purchase) has no limit on that side.
    ///
    /// This is the rule the `requires_sku` gate uses. Take `now` from the
    /// client's clock (`ctx.http().clock().wall()`) so tests with a test
    /// clock see the same answer.
    ///
    /// Only meaningful for a complete entitlement: one from an
    /// interaction, a gateway event or a REST request. A webhook event
    /// carries neither `starts_at` nor `ends_at`, so an entitlement read
    /// from one looks unlimited even after its subscription ended. For
    /// the changes of an [`EntitlementEvents`] stream use
    /// [`EntitlementEvent::is_active`], which knows the difference.
    fn is_active(&self, now: impl Into<Wall>) -> bool;

    /// Whether this is a test entitlement: its type is
    /// `TEST_MODE_PURCHASE` (4).
    ///
    /// Discord uses that type for items bought by a team member in
    /// application test mode, and its webhook event examples show a test
    /// entitlement with that type. The type is the only signal that
    /// survives every source: a missing start date is not one, because
    /// webhook events carry no dates for any entitlement. Discord does
    /// not document the type of the entitlements
    /// [`ApplicationIdExt::create_test_entitlement`] creates; should it
    /// give them another type, they are not reported as tests here.
    fn is_test(&self) -> bool;

    /// Whether the entitlement belongs to a guild (a guild subscription:
    /// every member gets the benefits) rather than to one user: it has a
    /// `guild_id` and no `user_id`.
    ///
    /// A user's entitlement may carry a `guild_id` as well (the guild it
    /// was bought in), so the guild alone does not make a guild
    /// subscription.
    fn is_guild_subscription(&self) -> bool;

    /// Marks a consumable entitlement as consumed, so the user can buy
    /// the SKU again; it then counts as inactive.
    ///
    /// Grant what was bought **before** consuming, and only once per
    /// entitlement ID: Discord accepts a second consume without effect,
    /// but the purchase may reach the bot more than once (see the
    /// [module docs](self)).
    ///
    /// # Errors
    ///
    /// When Discord refuses, for example for an entitlement that is not
    /// for a consumable SKU or belongs to another application.
    fn consume(&self, via: &impl AsHttp) -> BoxFuture<'static, Result>;
}

impl EntitlementExt for Entitlement {
    fn is_active(&self, now: impl Into<Wall>) -> bool {
        in_force(
            self.deleted,
            self.consumed == Some(true),
            self.starts_at,
            self.ends_at,
            now.into(),
        )
    }

    fn is_test(&self) -> bool {
        // discord: developers/resources/entitlement.mdx, "Entitlement
        // Types": TEST_MODE_PURCHASE; developers/events/webhook-events.mdx,
        // "Entitlement Create Example": a payload without dates for any
        // entitlement, so a missing `starts_at` says nothing.
        self.kind == EntitlementType::TestModePurchase
    }

    fn is_guild_subscription(&self) -> bool {
        // discord: developers/resources/entitlement.mdx, "Entitlement
        // Example": a user's entitlement with both `user_id` and
        // `guild_id`.
        self.user_id.is_none() && self.guild_id.is_some()
    }

    fn consume(&self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let (http, application, id) = (via.as_http().clone(), self.application_id, self.id);
        Box::pin(async move {
            // discord: developers/resources/entitlement.mdx, "Consume an
            // Entitlement" (204 No Content).
            Ok(http.api().consume_entitlement(application, id).await?)
        })
    }
}

/// Requests of an application: its entitlements, its SKUs and test
/// entitlements, and its own emojis. The [prelude](crate::prelude) brings
/// it into scope.
///
/// In a handler, the application ID is
/// [`Ctx::application_id`](crate::interaction::ctx::Ctx::application_id);
/// elsewhere it is in
/// [`Capabilities::application_id`](crate::capabilities::Capabilities::application_id).
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::monetization::{ApplicationIdExt, SkuKind};
///
/// let app = ctx.application_id().await?;
/// let subscriptions: Vec<_> = app
///     .fetch_skus(&ctx)
///     .await?
///     .into_iter()
///     .filter(|sku| sku.kind == SkuKind::Subscription)
///     .collect();
///
/// let mut owned = app.entitlements(&ctx).user(ctx.user_id()).exclude_ended(true);
/// while let Some(entitlement) = owned.next().await {
///     println!("owns SKU {}", entitlement?.sku_id);
/// }
/// # let _ = subscriptions;
/// # Ok(()) }
/// ```
///
/// Only RDA implements this trait.
pub trait ApplicationIdExt: crate::sealed::Sealed {
    /// The application's entitlements, oldest first, as a lazy
    /// [`Entitlements`] pager: narrow it to a user, a guild or some SKUs,
    /// leave out ended ones, then read it with `next` or `collect`.
    /// Deleted entitlements are left out unless asked for.
    fn entitlements(self, via: &impl AsHttp) -> Entitlements;

    /// Every SKU of the application. Each subscription appears twice:
    /// use the [`SkuKind::Subscription`] one, not the
    /// [`SkuKind::SubscriptionGroup`] Discord creates next to it.
    ///
    /// # Errors
    ///
    /// When Discord refuses the request.
    fn fetch_skus(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Sku>>>;

    /// Creates a test entitlement to `sku` for `owner` (a [`GuildId`] or
    /// [`UserId`], see [`EntitlementOwner`]): Discord acts as if it was
    /// bought, without payment, until
    /// [`delete_test_entitlement`](Self::delete_test_entitlement). The
    /// owner's Discord client must be reloaded to show it.
    ///
    /// [`GuildId`]: rda_model::id::GuildId
    /// [`UserId`]: rda_model::id::UserId
    ///
    /// # Errors
    ///
    /// When Discord refuses, for example for an unknown SKU.
    fn create_test_entitlement(
        self,
        via: &impl AsHttp,
        sku: SkuId,
        owner: impl Into<EntitlementOwner>,
    ) -> BoxFuture<'static, Result<Entitlement>>;

    /// Deletes the test entitlement `entitlement`. Only test entitlements
    /// can be deleted.
    ///
    /// # Errors
    ///
    /// When Discord refuses, for example for an entitlement that is not a
    /// test one.
    fn delete_test_entitlement(
        self,
        via: &impl AsHttp,
        entitlement: EntitlementId,
    ) -> BoxFuture<'static, Result>;

    /// Fetches the application's own emojis. An application emoji can be
    /// used by the bot everywhere (in messages, reactions and on buttons)
    /// without the Use External Emojis permission, but by nobody else.
    ///
    /// Low-level equivalent: [`Api::list_application_emojis`](rda_http::client::Api::list_application_emojis).
    ///
    /// # Errors
    ///
    /// When Discord refuses the request.
    // discord: developers/resources/emoji.mdx, "Application-Owned Emoji"
    // and "List Application Emojis".
    fn fetch_emojis(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Emoji>>>;

    /// Fetches one of the application's own emojis.
    ///
    /// Low-level equivalent: [`Api::get_application_emoji`](rda_http::client::Api::get_application_emoji).
    ///
    /// # Errors
    ///
    /// When Discord refuses the request, such as for an emoji the
    /// application does not have (`404`).
    // discord: developers/resources/emoji.mdx, "Get Application Emoji".
    fn fetch_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> BoxFuture<'static, Result<Emoji>>;

    /// Uploads `image`, the bytes of a PNG, JPEG, GIF, WebP or AVIF file
    /// of at most 256 KiB (128x128 pixels shows best; a GIF makes an
    /// animated emoji), as an application emoji named `name` (2 to 32
    /// characters). An application has up to 2000 emojis. Application
    /// emojis need no audit log reason and no permission.
    ///
    /// Low-level equivalent: [`Api::create_application_emoji`](rda_http::client::Api::create_application_emoji).
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 32
    /// characters, an image larger than 256 KiB or one that is not a PNG,
    /// JPEG, GIF, WebP or AVIF file; otherwise when Discord refuses it,
    /// for example for a name already in use or at the emoji limit.
    ///
    /// # Examples
    ///
    /// An emoji for a button, uploaded once at start-up:
    ///
    /// ```no_run
    /// # async fn run(http: rda::prelude::Http, app: rda::model::id::ApplicationId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let emojis = app.fetch_emojis(&http).await?;
    /// let check = match emojis.into_iter().find(|emoji| &*emoji.name == "check") {
    ///     Some(emoji) => emoji,
    ///     None => app.create_emoji(&http, "check", std::fs::read("assets/check.png")?).await?,
    /// };
    /// # let _ = check;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Create Application Emoji".
    fn create_emoji(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        image: impl Into<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Emoji>>;

    /// Renames the application emoji `emoji` to `name` (2 to 32
    /// characters). The image cannot be changed.
    ///
    /// Low-level equivalent: [`Api::update_application_emoji`](rda_http::client::Api::update_application_emoji).
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 32
    /// characters; otherwise when Discord refuses it, for example for an
    /// unknown emoji.
    // discord: developers/resources/emoji.mdx, "Modify Application Emoji".
    fn rename_emoji(
        self,
        via: &impl AsHttp,
        emoji: EmojiId,
        name: impl Into<String>,
    ) -> BoxFuture<'static, Result<Emoji>>;

    /// Deletes the application emoji `emoji`.
    ///
    /// Low-level equivalent: [`Api::delete_application_emoji`](rda_http::client::Api::delete_application_emoji).
    ///
    /// # Errors
    ///
    /// When Discord refuses it, for example for an unknown emoji.
    // discord: developers/resources/emoji.mdx, "Delete Application Emoji".
    fn delete_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> BoxFuture<'static, Result>;
}

impl ApplicationIdExt for ApplicationId {
    fn entitlements(self, via: &impl AsHttp) -> Entitlements {
        via.as_http().entitlements(self)
    }

    fn fetch_skus(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Sku>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_skus(self).await?) })
    }

    fn create_test_entitlement(
        self,
        via: &impl AsHttp,
        sku: SkuId,
        owner: impl Into<EntitlementOwner>,
    ) -> BoxFuture<'static, Result<Entitlement>> {
        let (http, owner) = (via.as_http().clone(), owner.into());
        Box::pin(async move { Ok(http.create_test_entitlement(self, sku, owner).await?) })
    }

    fn delete_test_entitlement(
        self,
        via: &impl AsHttp,
        entitlement: EntitlementId,
    ) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.delete_test_entitlement(self, entitlement).await?) })
    }

    fn fetch_emojis(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Emoji>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_application_emojis(self).await?.items) })
    }

    fn fetch_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> BoxFuture<'static, Result<Emoji>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_application_emoji(self, emoji).await?) })
    }

    fn create_emoji(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        image: impl Into<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Emoji>> {
        let http = via.as_http().clone();
        Box::pin(create_application_emoji(
            http,
            self,
            name.into(),
            image.into(),
        ))
    }

    fn rename_emoji(
        self,
        via: &impl AsHttp,
        emoji: EmojiId,
        name: impl Into<String>,
    ) -> BoxFuture<'static, Result<Emoji>> {
        let http = via.as_http().clone();
        Box::pin(rename_application_emoji(http, self, emoji, name.into()))
    }

    fn delete_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move {
            http.api().delete_application_emoji(self, emoji).await?;
            Ok(())
        })
    }
}

/// Checks a SKU lock file (such as `skus::LOCK` from
/// [`include_skus!`](crate::include_skus)) against the SKUs Discord lists
/// for `application` now. Call it at start-up, so a SKU deleted or
/// changed in the Developer Portal stops the bot with a clear message
/// instead of failing for customers. SKUs Discord lists that the lock does
/// not name are fine.
///
/// # Errors
///
/// A lock file that does not parse, Discord's error when listing, or an
/// error naming every locked SKU that no longer exists or changed kind.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda::prelude::Http, app: rda::model::id::ApplicationId) -> rda::Result {
/// let lock = "PRO = 1200000000000000001 subscription\n"; // usually skus::LOCK
/// rda::monetization::verify_skus(&http, app, lock).await?;
/// # Ok(()) }
/// ```
pub async fn verify_skus(via: &impl AsHttp, application: ApplicationId, lock: &str) -> Result {
    let lock =
        rda_model::sku_lock::parse(lock).map_err(|error| Error::internal(error.to_string()))?;
    let current = via.as_http().api().list_skus(application).await?;
    let problems = rda_model::sku_lock::check(&lock, &current);
    if problems.is_empty() {
        return Ok(());
    }
    Err(Error::internal(format!(
        "skus.lock does not match the application's SKUs: {}; update the file from Discord's SKU \
         list",
        problems.join("; ")
    )))
}

impl Ctx {
    /// Whether the user, or the server, has bought `sku` and it is in force:
    /// for a command that does more for those who pay. Component and modal
    /// contexts have it too.
    ///
    /// Reads what Discord sent with the interaction, so it costs no request.
    /// Always `false` for a prefix command, whose message says nothing about
    /// purchases. To keep a whole command for buyers, use `requires_sku`,
    /// which also shows the others how to buy it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::model::id::SkuId;
    /// use rda::prelude::*;
    ///
    /// const PRO: SkuId = SkuId::new(1088510058284990888).unwrap();
    ///
    /// /// Exports your data
    /// #[command]
    /// async fn export(ctx: Ctx) -> Result {
    ///     let rows = if ctx.has_sku(PRO) { 10_000 } else { 100 };
    ///     ctx.reply(format!("Exporting up to {rows} rows.")).await?;
    ///     Ok(())
    /// }
    /// # let _ = export;
    /// ```
    pub fn has_sku(&self, sku: SkuId) -> bool {
        self.origin().interaction().is_some_and(|interaction| {
            let now = self.http().clock().wall();
            crate::interaction::command::has_entitlement(&interaction.payload, sku, now)
        })
    }

    /// The entitlements Discord sent with the interaction: the invoking
    /// user's and, in a server, the server's, including ended or consumed
    /// ones; check each with [`EntitlementExt::is_active`]. Component
    /// and modal contexts have it too.
    ///
    /// Empty for a prefix command (a message carries no entitlements)
    /// and for an app that sells nothing. An entry that does not parse is
    /// skipped with a warning; the `requires_sku` gate reads the payload
    /// directly and is not affected.
    pub fn entitlements(&self) -> Vec<Entitlement> {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Object": `entitlements`, an array of entitlement
        // objects.
        let Some(interaction) = self.origin().interaction() else {
            return Vec::new();
        };
        let Some(rda_model::raw::RawValue::Array(entries)) =
            interaction.payload.get("entitlements")
        else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|entry| match entry.clone().into_typed::<Entitlement>() {
                Ok(entitlement) => Some(entitlement),
                Err(error) => {
                    tracing::warn!(%error, "skipped an interaction entitlement that does not parse");
                    None
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson as _;

    use super::*;

    fn entitlement(fields: &str) -> Entitlement {
        let mut json = format!(
            r#"{{"id": "1", "sku_id": "9", "application_id": "7", "type": 8,
            "deleted": false{fields}}}"#
        )
        .into_bytes();
        Entitlement::from_json(&mut json).unwrap()
    }

    #[test]
    fn activity_follows_dates_deletion_and_consumption() {
        let now = Wall::from_unix_millis(1_780_000_000_000);
        let ended = r#","starts_at": "2026-01-01T00:00:00Z", "ends_at": "2026-02-01T00:00:00Z""#;
        let running = r#","starts_at": "2026-01-01T00:00:00Z", "ends_at": "2027-01-01T00:00:00Z""#;
        assert!(entitlement(running).is_active(now));
        assert!(!entitlement(ended).is_active(now));
        assert!(!entitlement(r#","starts_at": "2027-01-01T00:00:00Z""#).is_active(now));
        assert!(entitlement("").is_active(now), "no dates: no limit");
        assert!(!entitlement(r#","consumed": true"#).is_active(now));
        let mut deleted = entitlement("");
        deleted.deleted = true;
        assert!(!deleted.is_active(now));
    }

    #[test]
    fn an_entitlement_names_its_subscription() {
        let of_subscription = entitlement(r#","subscription_id": "1019653835926409216""#);
        let id = of_subscription.subscription_id.unwrap();
        assert_eq!(id.get(), 1_019_653_835_926_409_216);
        assert_eq!(entitlement("").subscription_id, None);
    }

    #[test]
    fn test_and_guild_entitlements_are_told_apart() {
        let bought = entitlement(r#","user_id": "2", "starts_at": "2026-01-01T00:00:00Z""#);
        assert!(!bought.is_test() && !bought.is_guild_subscription());
        let guild = entitlement(r#","guild_id": "3""#);
        assert!(guild.is_guild_subscription());
        let mut test_mode = bought.clone();
        test_mode.kind = EntitlementType::TestModePurchase;
        assert!(test_mode.is_test());
    }

    #[test]
    fn a_webhook_entitlement_without_dates_is_not_a_test() {
        // discord: developers/events/webhook-events.mdx, "Entitlement
        // Create Example", with the type of a real subscription.
        let mut json = br#"{"application_id": "1234560123453231555", "consumed": false,
            "deleted": false, "gift_code_flags": 0, "id": "1234505980407808808",
            "promotion_id": null, "sku_id": "123489045643835123", "type": 8,
            "user_id": "111178765189277770"}"#
            .to_vec();
        let webhook = Entitlement::from_json(&mut json).unwrap();
        assert!(!webhook.is_test());
    }

    #[test]
    fn a_user_entitlement_bought_in_a_guild_is_not_a_guild_subscription() {
        // discord: developers/resources/entitlement.mdx, "Entitlement
        // Example": `user_id` and `guild_id` both set.
        let user =
            entitlement(r#","user_id": "771129655544643584", "guild_id": "1015034326372454400""#);
        assert!(!user.is_guild_subscription());
    }
}
