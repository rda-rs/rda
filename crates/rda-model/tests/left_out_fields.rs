//! Fields Discord's documentation calls optional while its API description
//! calls them required, and payloads that carry one object RDA cannot read
//! in a list: neither may cost the rest of the payload.

use rda_model::automod::{AutoModerationAction, AutoModerationRule};
use rda_model::component::{
    ContainerChild, MessageComponent, MessageComponentSeparatorSpacingSize,
};
use rda_model::decode::{DecodeReport, Degradation};
use rda_model::gateway::{AvailableGuild, DispatchEvent, EventKind, GuildCreate};
use rda_model::guild::Integration;
use rda_model::json::{DeserializeOwned, FromJson};
use rda_model::message::{BaseTheme, Message};
use serde_json::{Value, json};

const GUILD: &str = include_str!("fixtures/guild_create.json");
const MESSAGE: &str = include_str!("fixtures/message.json");

fn dropped(type_name: &'static str) -> Degradation {
    Degradation::dropped_element(type_name)
}

fn read<T: DeserializeOwned>(value: Value) -> T {
    let text = value.to_string();
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{error}: {text}"))
}

/// The fixture guild with `element` added to its list `key`, and what the
/// parse tolerated.
fn guild_with(key: &str, element: Value) -> (AvailableGuild, DecodeReport) {
    let mut guild: Value = serde_json::from_str(GUILD).unwrap();
    guild[key].as_array_mut().unwrap().push(element);
    let bytes = serde_json::to_vec(&guild).unwrap();
    let mut report = DecodeReport::new();
    let event = DispatchEvent::from_json_reported(EventKind::GuildCreate, &bytes, &mut report)
        .unwrap_or_else(|error| panic!("{key}: {error}"));
    let DispatchEvent::GuildCreate(guild) = event else {
        panic!("expected GUILD_CREATE");
    };
    let GuildCreate::Available(guild) = *guild else {
        panic!("expected an available guild");
    };
    (*guild, report)
}

fn message_with(key: &str, value: Value) -> Message {
    let mut message: Value = serde_json::from_str(MESSAGE).unwrap();
    message[key] = value;
    read(message)
}

fn scheduled_event() -> Value {
    // discord: developers/resources/guild-scheduled-event.mdx, "Guild
    // Scheduled Event Structure": exactly the documented fields.
    json!({"id": "7", "guild_id": "8", "channel_id": null, "creator_id": "9", "name": "Party",
        "description": null, "scheduled_start_time": "2026-01-01T00:00:00+00:00",
        "scheduled_end_time": "2026-01-01T01:00:00+00:00", "privacy_level": 2, "status": 1,
        "entity_type": 3, "entity_id": null, "entity_metadata": {"location": "Park"},
        "user_count": 3, "image": null, "recurrence_rule": null})
}

#[test]
fn one_unreadable_object_does_not_cost_the_guild() {
    let odd = [
        ("voice_states", "VoiceState"),
        ("presences", "Presence"),
        ("stage_instances", "StageInstance"),
        ("guild_scheduled_events", "AnyScheduledEvent"),
        ("soundboard_sounds", "SoundboardSound"),
    ];
    for (key, type_name) in odd {
        let (guild, report) = guild_with(key, json!({"entity_type": 3, "unexpected": true}));
        assert_eq!(report.count(dropped(type_name)), 1, "{key}: {report:?}");
        assert_eq!(guild.members.len(), 1, "{key}");
        assert_eq!(guild.voice_states.len(), 1, "{key}");
        assert_eq!(guild.presences.len(), 1, "{key}");
    }
}

#[test]
fn one_unreadable_activity_costs_only_itself() {
    let presence = json!({"user": {"id": "5"}, "status": "online", "client_status": {}, "activities": [
        {"name": "A", "type": 0, "created_at": "soon"}, {"name": "B", "type": 0, "created_at": 1}]});
    let (guild, report) = guild_with("presences", presence.clone());
    assert_eq!(report.count(dropped("Activity")), 1, "{report:?}");
    let activities = guild.presences[1].activities.as_deref().unwrap();
    assert_eq!((activities.len(), &*activities[0].name), (1, "B"));

    let chunk = json!({"guild_id": "1", "members": [], "chunk_index": 0, "chunk_count": 1,
        "presences": [presence, {"user": 5}]});
    let mut report = DecodeReport::new();
    let bytes = serde_json::to_vec(&chunk).unwrap();
    let event =
        DispatchEvent::from_json_reported(EventKind::GuildMembersChunk, &bytes, &mut report);
    let DispatchEvent::GuildMembersChunk(chunk) = event.unwrap() else {
        panic!("expected a members chunk");
    };
    assert_eq!(chunk.presences.as_deref().unwrap().len(), 1);
    assert_eq!(report.count(dropped("Presence")), 1);
}

#[test]
fn an_activity_with_a_zero_application_id_has_none() {
    let activity = |id: Value| -> rda_model::gateway::Activity {
        read(json!({"name": "A", "type": 0, "created_at": 1, "application_id": id}))
    };
    for none in [json!("0"), json!(0), Value::Null] {
        assert_eq!(activity(none).application_id, None);
    }
    assert_eq!(
        activity(json!("7")).application_id.map(|id| id.get()),
        Some(7)
    );
}

#[test]
fn a_scheduled_event_reads_with_the_documented_fields() {
    let (guild, report) = guild_with("guild_scheduled_events", scheduled_event());
    let [rda_model::scheduled_event::AnyScheduledEvent::External(event)] =
        guild.guild_scheduled_events.as_slice()
    else {
        panic!("expected the event: {report:?}");
    };
    assert!(event.guild_scheduled_event_exceptions.is_empty());
    let event: rda_model::scheduled_event::ScheduledEvent = read(scheduled_event());
    assert!(event.guild_scheduled_event_exceptions.is_empty());
}

#[test]
fn components_read_without_their_optional_fields() {
    // discord: developers/components/reference.mdx: `id`, `min_values`,
    // `max_values`, `divider`, `spacing` and `spoiler` are optional, with
    // these defaults.
    let media = json!({"id": "1", "url": "https://example.com/a.png"});
    let message = message_with(
        "components",
        json!([
            {"type": 1, "components": [{"type": 3, "custom_id": "pick", "options": []}]},
            {"type": 1, "components": [{"type": 5, "custom_id": "who", "min_values": null}]},
            {"type": 14},
            {"type": 12, "items": [{"media": media}]},
            {"type": 17, "components": [
                {"type": 10, "content": "hi"},
                {"type": 9, "components": [{"type": 10, "content": "a"}],
                    "accessory": {"type": 11, "media": media}}]}
        ]),
    );
    let [
        MessageComponent::ActionRow(options),
        MessageComponent::ActionRow(users),
        MessageComponent::Separator(separator),
        MessageComponent::MediaGallery(gallery),
        MessageComponent::Container(container),
    ] = message.components.as_slice()
    else {
        panic!("unexpected components: {:?}", message.components);
    };
    let written = serde_json::to_value(options).unwrap();
    assert_eq!(written["id"], 0);
    assert_eq!(written["components"][0]["min_values"], 1);
    assert_eq!(written["components"][0]["max_values"], 1);
    let written = serde_json::to_value(users).unwrap();
    assert_eq!(written["components"][0]["min_values"], 1);
    assert!(separator.divider);
    assert_eq!(
        separator.spacing,
        MessageComponentSeparatorSpacingSize::Small
    );
    assert!(!gallery.items[0].spoiler && !container.spoiler);
    assert_eq!(container.components.len(), 2);
}

#[test]
fn an_unreadable_component_does_not_cost_the_message() {
    let mut message: Value = serde_json::from_str(MESSAGE).unwrap();
    // Media without the address that all media have.
    let media = json!({"id": "1"});
    message["components"] = json!([
        {"type": 10, "id": 1, "content": "hi"},
        {"type": 13, "id": 2, "file": media, "name": "a", "size": 1, "spoiler": false},
        {"type": 12, "id": 3, "items": [{"media": media, "spoiler": false},
            {"media": {"url": "https://example.com/a.png"}, "spoiler": true}]},
        {"type": 17, "id": 4, "spoiler": false, "components": [
            {"type": 13, "id": 5, "file": media, "name": "a", "size": 1, "spoiler": false},
            {"type": 10, "id": 6, "content": "in"}]}
    ]);
    let mut report = DecodeReport::new();
    let bytes = serde_json::to_vec(&message).unwrap();
    let message = Message::from_json_reported(&bytes, &mut report).unwrap();
    let [
        MessageComponent::TextDisplay(_),
        MessageComponent::MediaGallery(gallery),
        MessageComponent::Container(container),
    ] = message.components.as_slice()
    else {
        panic!("unexpected components: {:?}", message.components);
    };
    // The `id` of a media item is only in the API description.
    assert_eq!(gallery.items.len(), 1);
    assert_eq!(gallery.items[0].media.id, None);
    assert!(matches!(
        container.components.as_slice(),
        [ContainerChild::TextDisplay(_)]
    ));
    assert_eq!(report.count(dropped("MessageComponent")), 1, "{report:?}");
    assert_eq!(report.count(dropped("MediaGalleryItem")), 1, "{report:?}");
    assert_eq!(report.count(dropped("ContainerChild")), 1, "{report:?}");
}

#[test]
fn an_unreadable_part_of_a_message_costs_only_itself() {
    let parts = [
        ("embeds", "MessageEmbed", json!({"title": "kept"})),
        (
            "attachments",
            "Attachment",
            // discord: developers/resources/message.mdx, "Attachment Structure".
            json!({"id": "1", "filename": "a.png", "size": 3,
                "url": "https://example.com/a.png", "proxy_url": "https://example.com/a.png"}),
        ),
        (
            "reactions",
            "MessageReaction",
            // discord: developers/resources/message.mdx, "Reaction Structure".
            json!({"count": 1, "count_details": {"burst": 0, "normal": 1}, "me": false,
                "me_burst": false, "emoji": {"id": null, "name": "a"}, "burst_colors": []}),
        ),
        (
            "sticker_items",
            "MessageStickerItem",
            // discord: developers/resources/sticker.mdx, "Sticker Item Structure".
            json!({"id": "1", "name": "a", "format_type": 1}),
        ),
    ];
    for (key, name, readable) in parts {
        let mut message: Value = serde_json::from_str(MESSAGE).unwrap();
        message[key] = json!([readable, "not an object"]);
        let bytes = serde_json::to_vec(&message).unwrap();
        let mut report = DecodeReport::new();
        let message = Message::from_json_reported(&bytes, &mut report)
            .unwrap_or_else(|error| panic!("{key}: {error}"));
        let kept = match key {
            "embeds" => message.embeds.len(),
            "attachments" => message.attachments.len(),
            "reactions" => message.reactions.map_or(0, |reactions| reactions.len()),
            _ => message.sticker_items.map_or(0, |items| items.len()),
        };
        assert_eq!(kept, 1, "{key}");
        assert_eq!(report.count(dropped(name)), 1, "{key}: {report:?}");
    }
}

#[test]
fn a_shared_theme_reads_without_a_base() {
    // discord: developers/resources/message.mdx, "Shared Client Theme
    // Object": `base_theme?` is `?base theme`.
    let theme = json!({"colors": ["5865F2"], "gradient_angle": 0, "base_mix": 58});
    let mut null = theme.clone();
    null["base_theme"] = Value::Null;
    for theme in [theme, null] {
        let message = message_with("shared_client_theme", theme);
        assert_eq!(
            message.shared_client_theme.unwrap().base_theme,
            BaseTheme::Unset
        );
    }
}

#[test]
fn a_forward_reads_without_flags_and_components() {
    // discord: developers/resources/message.mdx, "Message Structure":
    // `flags?` and `components?`.
    let snapshot = json!([{"message": {"type": 0, "content": "hi", "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [],
        "timestamp": "2026-01-01T00:00:00+00:00", "edited_timestamp": null}}]);
    let message = message_with("message_snapshots", snapshot);
    let forwarded = &message.message_snapshots.unwrap()[0].message;
    assert_eq!(&*forwarded.content, "hi");
    assert!(forwarded.flags.is_empty() && forwarded.components.is_empty());
}

#[test]
fn auto_moderation_actions_read_without_metadata() {
    // discord: developers/resources/auto-moderation.mdx, "Auto Moderation
    // Action Structure": `metadata?` "can be omitted based on `type`".
    let rule: AutoModerationRule = read(json!({"id": "7", "guild_id": "8", "name": "Links",
        "creator_id": "9", "event_type": 1, "trigger_type": 1, "trigger_metadata":
        {"keyword_filter": [], "regex_patterns": [], "allow_list": []},
        "actions": [{"type": 1}, {"type": 4}, {"type": 1, "metadata": null}],
        "enabled": true, "exempt_roles": [], "exempt_channels": []}));
    let AutoModerationAction::BlockMessage(action) = &rule.actions().unwrap()[0] else {
        panic!("unexpected action: {:?}", rule.actions());
    };
    assert_eq!(action.metadata.custom_message, None);
    assert_eq!(rule.actions().unwrap().len(), 3);
}

#[test]
fn an_integration_without_a_user_is_kept() {
    // discord: developers/resources/guild.mdx, "Integration Object": "Some
    // older integrations may not have an attached user."
    let old = json!({"id": "1", "name": "stream", "type": "twitch", "enabled": true,
        "account": {"id": "a", "name": "b"}, "syncing": true});
    let bot = json!({"id": "2", "name": "bot", "type": "discord", "enabled": true,
        "account": {"id": "2", "name": "bot"},
        "application": {"id": "2", "name": "bot", "description": ""}, "scopes": ["bot"]});
    let mut new = old.clone();
    new["user"] = json!({"id": "5", "username": "x", "discriminator": "0"});
    let list: Vec<Integration> = read(json!([old, bot, new]));
    let Integration::ExternalConnection(twitch) = &list[0] else {
        panic!("unexpected integration: {:?}", list[0]);
    };
    assert_eq!(twitch.id.get(), 1);
    assert_eq!(twitch.user, None);
    assert_eq!(serde_json::to_value(&list[0]).unwrap(), old);
    assert!(matches!(list[1], Integration::Discord(_)));
    assert!(matches!(list[2], Integration::ExternalConnection(_)));
}

#[test]
fn counts_and_flags_discord_does_not_document_as_required_read_as_zero() {
    // discord: developers/resources/lobby.mdx, "Example Lobby Object".
    let lobby: rda_model::lobby::Lobby = read(json!({"id": "96008815106887111",
        "application_id": "41771983429993937", "metadata": {"topic": "we need more redstone"},
        "members": [{"id": "41771983429993000", "metadata": null, "flags": 1}]}));
    assert_eq!(lobby.flags, 0);

    // discord: developers/resources/channel.mdx, "Channel Structure":
    // `message_count?`, `member_count?`, `total_message_sent?`, `flags?`.
    let thread: rda_model::channel::Thread = read(json!({"id": "1", "type": 11,
        "guild_id": "2", "name": "t", "owner_id": "3", "parent_id": "4", "thread_metadata":
        {"archived": false, "auto_archive_duration": 1440, "locked": false,
            "archive_timestamp": "2026-01-01T00:00:00+00:00"}}));
    assert!(thread.flags.is_empty());
    assert_eq!(thread.message_count, 0);

    // discord: developers/interactions/application-commands.mdx, "Example
    // Interaction" of user commands: a resolved member without `flags`.
    let member: rda_model::guild::BasicGuildMember = read(json!({"avatar": null, "nick": null,
        "joined_at": "2021-02-12T18:25:07.972000+00:00", "pending": false,
        "premium_since": null, "roles": []}));
    assert!(member.flags.is_empty());
}

#[test]
fn an_onboarding_option_may_have_no_emoji() {
    // discord: developers/resources/guild.mdx, "Prompt Option Structure":
    // `emoji?`.
    let onboarding: rda_model::guild::GuildOnboarding = read(json!({"guild_id": "1",
        "prompts": [{"id": "2", "title": "Games?", "single_select": false, "required": false,
            "in_onboarding": true, "type": 0, "options": [{"id": "3", "title": "Chess",
                "description": null, "role_ids": ["4"], "channel_ids": []}]}],
        "default_channel_ids": [], "enabled": true, "mode": 0}));
    assert_eq!(onboarding.prompts[0].options[0].emoji, None);
}
