//! Discord's webhook events: app authorizations, entitlements, lobby and
//! game messages, which Discord delivers to a public URL over HTTP instead
//! of over the gateway.
//!
//! [`WebhookEvent`] is one event as Discord sent it; the typed events
//! ([`ApplicationAuthorized`], [`ApplicationDeauthorized`],
//! [`EntitlementCreate`], [`EntitlementUpdate`], [`EntitlementDelete`]) are
//! read from it with [`FromWebhookEvent`]. Types without a typed form
//! (`LOBBY_MESSAGE_*`, `GAME_DIRECT_MESSAGE_*`, `QUEST_USER_ENROLLMENT`)
//! are handled as [`WebhookEvent`]s.

use rda_model::application::ApplicationIntegrationType;
use rda_model::id::{ApplicationId, GuildId};
use rda_model::monetization::Entitlement;
use rda_model::raw::{RawError, RawValue};
use rda_model::user::User;

use crate::error::{Error, Result};

/// One webhook event as Discord sent it: the `event` object of the
/// envelope. Every event can be handled in this form; the typed events
/// ([`ApplicationAuthorized`], [`EntitlementCreate`] and the others) are
/// read from it.
///
/// A handler that takes `WebhookEvent` receives every event, including
/// types RDA has no typed form for (`LOBBY_MESSAGE_*`,
/// `GAME_DIRECT_MESSAGE_*`, `QUEST_USER_ENROLLMENT`, and types Discord adds
/// later); read their [`data`](Self::data) yourself.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct WebhookEvent {
    /// The app the event is for.
    pub application_id: ApplicationId,
    /// The event type, such as `APPLICATION_AUTHORIZED`.
    pub kind: String,
    /// When the event happened, as Discord wrote it (ISO 8601, without a
    /// time zone in Discord's examples).
    pub timestamp: String,
    /// The event's data, whose shape depends on [`kind`](Self::kind);
    /// `None` for events without data.
    pub data: Option<RawValue>,
}

impl WebhookEvent {
    // discord: developers/events/webhook-events.mdx, "Payload Structure"
    // and "Event Body Object": {version, application_id, type, event?} with
    // event = {type, timestamp, data?}.
    /// Reads the event from a parsed request body (the envelope): its
    /// `application_id` and its `event` object. `None` when a required
    /// field is missing, which is also the case for a `PING` (it has no
    /// event).
    ///
    /// Useful to handle events in a server of your own; verify the
    /// request's signature before parsing its body.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::webhook_events::{ApplicationDeauthorized, FromWebhookEvent, WebhookEvent};
    /// use rda_model::json::FromJson;
    /// use rda_model::raw::RawValue;
    ///
    /// let mut body = br#"{"version": 1, "application_id": "1234560123453231555", "type": 1,
    ///     "event": {"type": "APPLICATION_DEAUTHORIZED", "timestamp": "2024-10-18T14:42:53",
    ///     "data": {"user": {"id": "80351110224678912", "username": "Nelly",
    ///     "discriminator": "0"}}}}"#.to_vec();
    /// let envelope = RawValue::from_json(&mut body).expect("JSON");
    /// let event = WebhookEvent::from_envelope(&envelope).expect("an event");
    /// assert_eq!(event.kind, "APPLICATION_DEAUTHORIZED");
    /// let typed = ApplicationDeauthorized::from_webhook_event(&event)
    ///     .expect("a deauthorization")
    ///     .expect("its expected shape");
    /// assert_eq!(typed.user.id.get(), 80351110224678912);
    /// ```
    #[must_use]
    pub fn from_envelope(envelope: &RawValue) -> Option<Self> {
        let event = envelope.get("event")?;
        Some(Self {
            application_id: envelope.get("application_id")?.as_str()?.parse().ok()?,
            kind: event.get("type")?.as_str()?.to_owned(),
            timestamp: event
                .get("timestamp")
                .and_then(RawValue::as_str)
                .unwrap_or_default()
                .to_owned(),
            data: event.get("data").filter(|data| !data.is_null()).cloned(),
        })
    }

    /// The data, or `null` when there is none.
    fn data(&self) -> RawValue {
        self.data.clone().unwrap_or_default()
    }

    /// The field `key` of the data, or `null` when it is missing.
    fn field(&self, key: &str) -> RawValue {
        self.data
            .as_ref()
            .and_then(|data| data.get(key))
            .cloned()
            .unwrap_or_default()
    }

    /// `read`, the data (or its field `key`) read as a model type, with an
    /// error that names the event and the field.
    fn shaped<T>(&self, key: Option<&str>, read: std::result::Result<T, RawError>) -> Result<T> {
        read.map_err(|error| {
            let what = key.map_or_else(String::new, |key| format!("the `{key}` field of "));
            Error::internal(format!(
                "{what}the {} webhook event does not have the expected shape: {error}",
                self.kind
            ))
        })
    }
}

/// An event type a [`WebhookEvents`] handler can take as its parameter.
///
/// Implemented for [`WebhookEvent`] (every event) and the typed events of
/// this module.
pub trait FromWebhookEvent: Sized + Send + 'static {
    /// Reads the typed event: `None` when `event` is of another type,
    /// `Some(Err(..))` when it is of this type but its data has an
    /// unexpected shape.
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>>;
}

impl FromWebhookEvent for WebhookEvent {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        Some(Ok(event.clone()))
    }
}

/// The app was authorized by a user, to a server or to their account
/// (`APPLICATION_AUTHORIZED`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ApplicationAuthorized {
    /// The user who authorized the app.
    pub user: User,
    /// The OAuth2 scopes the user granted, such as `applications.commands`.
    pub scopes: Vec<String>,
    /// Where the app was installed: to a server (guild install) or to the
    /// user's account (user install); `None` if Discord did not say.
    pub integration_type: Option<ApplicationIntegrationType>,
    /// The server the app was added to, for a guild install.
    pub guild_id: Option<GuildId>,
    /// The whole guild object Discord sent, for a guild install.
    pub guild: Option<RawValue>,
    /// When it happened (see [`WebhookEvent::timestamp`]).
    pub timestamp: String,
}

// discord: developers/events/webhook-events.mdx, "Application Authorized
// Structure": integration_type?, user, scopes, guild? (for guild installs).
impl FromWebhookEvent for ApplicationAuthorized {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        (event.kind == "APPLICATION_AUTHORIZED").then(|| {
            let guild = event
                .data
                .as_ref()
                .and_then(|data| data.get("guild"))
                .filter(|guild| !guild.is_null())
                .cloned();
            Ok(Self {
                user: event.shaped(Some("user"), event.field("user").into_typed())?,
                scopes: event
                    .shaped::<Option<Vec<String>>>(
                        Some("scopes"),
                        event.field("scopes").into_typed(),
                    )?
                    .unwrap_or_default(),
                integration_type: event.shaped(
                    Some("integration_type"),
                    event.field("integration_type").into_typed(),
                )?,
                guild_id: guild
                    .as_ref()
                    .and_then(|guild| guild.get("id")?.as_str()?.parse().ok()),
                guild,
                timestamp: event.timestamp.clone(),
            })
        })
    }
}

/// The app was deauthorized by a user (`APPLICATION_DEAUTHORIZED`): the
/// user removed it, or its OAuth2 tokens for the user were revoked.
///
/// A good place to delete what the app stores about the user.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ApplicationDeauthorized {
    /// The user who deauthorized the app.
    pub user: User,
    /// When it happened (see [`WebhookEvent::timestamp`]).
    pub timestamp: String,
}

// discord: developers/events/webhook-events.mdx, "Application
// Deauthorized Structure": user.
impl FromWebhookEvent for ApplicationDeauthorized {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        (event.kind == "APPLICATION_DEAUTHORIZED").then(|| {
            Ok(Self {
                user: event.shaped(Some("user"), event.field("user").into_typed())?,
                timestamp: event.timestamp.clone(),
            })
        })
    }
}

macro_rules! entitlement_events {
    ($($(#[$doc:meta])* $name:ident = $kind:literal;)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            /// The entitlement.
            pub entitlement: Entitlement,
            /// When it happened (see [`WebhookEvent::timestamp`]).
            pub timestamp: String,
        }

        // discord: developers/events/webhook-events.mdx, "Entitlement
        // Create/Update/Delete Structure": the data is an entitlement.
        impl FromWebhookEvent for $name {
            fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
                (event.kind == $kind).then(|| {
                    Ok(Self {
                        entitlement: event.shaped(None, event.data().into_typed())?,
                        timestamp: event.timestamp.clone(),
                    })
                })
            }
        }
    )*};
}

entitlement_events! {
    /// A user or guild was granted one of the app's SKUs, by buying it or
    /// otherwise (`ENTITLEMENT_CREATE`).
    EntitlementCreate = "ENTITLEMENT_CREATE";
    /// An entitlement changed, for example its subscription renewed or
    /// ended (`ENTITLEMENT_UPDATE`).
    EntitlementUpdate = "ENTITLEMENT_UPDATE";
    /// An entitlement was deleted (`ENTITLEMENT_DELETE`).
    EntitlementDelete = "ENTITLEMENT_DELETE";
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson;

    use super::*;

    fn event(json: &str) -> WebhookEvent {
        let envelope = RawValue::from_json(&mut json.as_bytes().to_vec()).unwrap();
        WebhookEvent::from_envelope(&envelope).unwrap()
    }

    // discord: developers/events/webhook-events.mdx, the examples of each
    // event type.
    const AUTHORIZED: &str = r#"{"version":1,"application_id":"1234560123453231555","type":1,
        "event":{"type":"APPLICATION_AUTHORIZED","timestamp":"2024-10-18T14:42:53.064834",
        "data":{"integration_type":0,"scopes":["applications.commands","bot"],
        "user":{"id":"80351110224678912","username":"Nelly","discriminator":"0"},
        "guild":{"id":"41771983423143937","name":"Test"}}}}"#;

    const ENTITLEMENT: &str = r#"{"version":1,"application_id":"1234560123453231555","type":1,
        "event":{"type":"ENTITLEMENT_CREATE","timestamp":"2024-10-18T18:41:21.109604",
        "data":{"application_id":"1234560123453231555","consumed":false,"deleted":false,
        "gift_code_flags":0,"id":"1234505980407808808","promotion_id":null,
        "sku_id":"123489045643835123","type":4,"user_id":"111178765189277770"}}}"#;

    #[test]
    fn an_authorization_is_read_with_its_guild() {
        let event = event(AUTHORIZED);
        assert_eq!(event.application_id.get(), 1_234_560_123_453_231_555);
        let typed = ApplicationAuthorized::from_webhook_event(&event)
            .unwrap()
            .unwrap();
        assert_eq!(typed.user.id.get(), 80_351_110_224_678_912);
        assert_eq!(typed.scopes, ["applications.commands", "bot"]);
        assert_eq!(
            typed.integration_type,
            Some(ApplicationIntegrationType::GuildInstall)
        );
        assert_eq!(
            typed.guild_id.map(|id| id.get()),
            Some(41_771_983_423_143_937)
        );
        assert!(ApplicationDeauthorized::from_webhook_event(&event).is_none());
        assert!(EntitlementCreate::from_webhook_event(&event).is_none());
    }

    #[test]
    fn an_entitlement_event_carries_the_entitlement() {
        let event = event(ENTITLEMENT);
        let typed = EntitlementCreate::from_webhook_event(&event)
            .unwrap()
            .unwrap();
        assert_eq!(typed.entitlement.sku_id.get(), 123_489_045_643_835_123);
        assert!(!typed.entitlement.deleted);
        assert!(EntitlementDelete::from_webhook_event(&event).is_none());
    }

    #[test]
    fn a_malformed_event_of_a_type_is_an_error() {
        let event = event(
            r#"{"application_id":"1","type":1,"event":{"type":"APPLICATION_DEAUTHORIZED",
            "timestamp":"t","data":{"user":"nobody"}}}"#,
        );
        let error = ApplicationDeauthorized::from_webhook_event(&event)
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("`user`"), "{error}");
    }
}
