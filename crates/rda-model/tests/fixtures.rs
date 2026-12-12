//! The fixture corpus: realistic payloads in the shapes Discord's docs show
//! (developers/resources/*.mdx), parsed through `FromJson` with the selected
//! backend. Each must parse, keep its key facts, and survive a round trip.
//!
//! Timestamps arrive with microseconds and are written back with
//! milliseconds, so round trips compare parsed values, not text.

use rda_model::channel::{Channel, ChannelType};
use rda_model::component::{ActionRowChild, MessageComponent};
use rda_model::gateway::GatewayBot;
use rda_model::guild::GuildRole;
use rda_model::json::FromJson;
use rda_model::message::{Message, MessageType, Nonce};
use rda_model::permissions::Permissions;

/// Reads a fixture, parses it, and checks that writing and re-reading the
/// value gives the same value.
fn load<T>(name: &str) -> T
where
    T: FromJson + serde_core::Serialize + PartialEq + std::fmt::Debug,
{
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let mut json = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let value = T::from_json(&mut json).unwrap_or_else(|e| panic!("{name}: {e}"));
    let mut written = serde_json::to_vec(&value).unwrap();
    let again = T::from_json(&mut written).unwrap_or_else(|e| panic!("{name} (written back): {e}"));
    assert_eq!(again, value, "{name}: the round trip changed the value");
    value
}

#[test]
fn message() {
    let message: Message = load("message.json");
    assert_eq!(message.kind, MessageType::Default);
    assert_eq!(message.id.get(), 334_385_199_974_967_042);
    assert_eq!(message.edited_timestamp, None);
    assert_eq!(message.timestamp.as_unix_millis(), 1_499_794_027_299);
    assert_eq!(message.author.id.get(), 53_908_099_506_183_680);
    assert_eq!(message.attachments[0].size, 1024);
    assert_eq!(message.embeds[0].title.as_deref(), Some("Release notes"));
    let [MessageComponent::ActionRow(row)] = message.components.as_slice() else {
        panic!("expected one action row, got {:?}", message.components);
    };
    assert!(matches!(
        row.components.as_slice(),
        [ActionRowChild::Button(_), ActionRowChild::Button(_)]
    ));
    // A string nonce stays a string.
    assert_eq!(
        message.nonce,
        Some(Nonce::String("334385199974967041".into()))
    );
}

#[test]
fn channels_of_every_shape() {
    let Channel::Guild(text) = load("channel_text.json") else {
        panic!("expected a guild channel");
    };
    assert_eq!(text.kind, ChannelType::GuildText);
    assert_eq!(
        text.topic.as_deref(),
        Some("24/7 chat about how to gank Mike #2")
    );

    let Channel::Thread(thread) = load("channel_thread.json") else {
        panic!("expected a thread");
    };
    assert!(!thread.thread_metadata.archived);
    assert_eq!(thread.member_count, 5);

    let Channel::Dm(dm) = load("channel_dm.json") else {
        panic!("expected a DM");
    };
    assert_eq!(dm.recipients.len(), 1);

    // GUILD_MEDIA (16) is missing from the schema but is a guild channel.
    let Channel::Guild(media) = load("channel_media.json") else {
        panic!("expected a guild channel");
    };
    assert_eq!(media.kind, ChannelType::GuildMedia);
}

#[test]
fn roles_with_flag_tags() {
    let roles: Vec<GuildRole> = load("roles.json");
    let booster = roles[0].tags.as_ref().expect("the booster role has tags");
    // `"premium_subscriber": null` means "this is the Booster role".
    assert!(booster.premium_subscriber);
    assert!(!booster.guild_connections);
    assert!(roles[1].permissions.contains(Permissions::ADMINISTRATOR));
    assert!(roles[1].tags.is_none());
}

#[test]
fn gateway_bot() {
    let gateway: GatewayBot = load("gateway_bot.json");
    assert_eq!(&*gateway.url, "wss://gateway.discord.gg");
    assert_eq!(gateway.session_start_limit.max_concurrency, 1);
}
