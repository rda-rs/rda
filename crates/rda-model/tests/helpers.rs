//! The small helpers on the types of Discord's objects: links, texts,
//! pauses and what is read from an interaction.

use std::num::NonZeroU64;

use rda_base::time::Wall;
use rda_model::cdn::{CdnAsset, ImageFormat};
use rda_model::command::{CommandKind, localization_key, localization_prefix};
use rda_model::format::{self, TimestampStyle};
use rda_model::gateway::Activity;
use rda_model::guild::{Guild, GuildChannel, GuildPreview, GuildRole, RoleColors};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::interaction::{InteractionData, InteractionType, ResolvedChannel};
use rda_model::invite::InviteGuild;
use rda_model::raw::RawValue;
use rda_model::secret::Secret;
use rda_model::utils::args::{AnyEmoji, Args};
use serde_json::{Value, json};

const HASH: &str = "0123456789abcdef0123456789abcdef";

fn guild(changes: &Value) -> Guild {
    let mut guild = json!({
        "id": "10", "name": "Garden", "icon": null, "splash": null, "discovery_splash": null,
        "owner_id": "3", "region": null, "afk_channel_id": null, "afk_timeout": 300,
        "verification_level": 0, "default_message_notifications": 0, "explicit_content_filter": 0,
        "roles": [], "emojis": [], "features": [], "mfa_level": 0, "application_id": null,
        "system_channel_id": null, "system_channel_flags": 0, "rules_channel_id": null,
        "vanity_url_code": null, "description": null, "banner": null, "premium_tier": 0,
        "preferred_locale": "en-US", "public_updates_channel_id": null, "nsfw_level": 0,
        "premium_progress_bar_enabled": false, "safety_alerts_channel_id": null, "stickers": [],
        "home_header": null, "incidents_data": null, "nsfw": false, "hub_type": null,
        "latest_onboarding_question_id": null, "max_members": 500_000, "max_presences": null,
        "max_video_channel_users": 25, "max_stage_video_channel_users": 50,
        "widget_enabled": false, "widget_channel_id": null
    });
    for (key, value) in changes.as_object().unwrap() {
        guild[key] = value.clone();
    }
    serde_json::from_value(guild).unwrap()
}

fn channel(changes: &Value) -> GuildChannel {
    let mut channel = json!({
        "id": "20", "guild_id": "10", "type": 0, "name": "general", "position": 4, "flags": 0,
        "parent_id": "21", "topic": "Anything", "nsfw": true, "rate_limit_per_user": 5,
        "last_message_id": "22", "permission_overwrites": []
    });
    for (key, value) in changes.as_object().unwrap() {
        channel[key] = value.clone();
    }
    serde_json::from_value(channel).unwrap()
}

#[test]
fn links_name_the_server_or_the_direct_messages() {
    let (guild, channel) = (GuildId::new(10).unwrap(), ChannelId::new(20).unwrap());
    assert_eq!(
        format::channel_link(Some(guild), channel),
        "https://discord.com/channels/10/20"
    );
    assert_eq!(
        format::channel_link(None, channel),
        "https://discord.com/channels/@me/20"
    );
    assert_eq!(format::invite_link("garden"), "https://discord.gg/garden");
}

#[test]
fn text_is_wrapped_in_the_marks_of_its_style() {
    assert_eq!(format::italic("rain"), "*rain*");
    assert_eq!(format::underline("rain"), "__rain__");
    assert_eq!(format::strikethrough("rain"), "~~rain~~");
    assert_eq!(format::subtext("rain"), "-# rain");
}

#[test]
fn every_timestamp_style_is_found_by_its_letter() {
    for letter in "tTdDfFsSR".chars() {
        let style = TimestampStyle::from_letter(letter).unwrap();
        assert_eq!(style.letter(), letter);
    }
    assert_eq!(TimestampStyle::from_letter('x'), None);
}

#[test]
fn translation_keys_of_commands_are_plain_ascii() {
    assert_eq!(localization_key("Report user"), "report-user");
    assert_eq!(localization_key("Über_uns-2"), "_ber_uns-2");
    let mut prefixes = [
        CommandKind::Slash,
        CommandKind::User,
        CommandKind::Message,
        CommandKind::EntryPoint,
    ]
    .map(localization_prefix)
    .to_vec();
    assert_eq!(prefixes[0], "cmd-");
    prefixes.sort_unstable();
    prefixes.dedup();
    assert_eq!(prefixes.len(), 4, "no two kinds share their keys");
}

#[test]
fn cdn_assets_know_their_formats() {
    assert_eq!(
        CdnAsset::DefaultUserAvatar.supported_formats(),
        [ImageFormat::Png]
    );
    assert!(
        CdnAsset::GuildIcon
            .supported_formats()
            .contains(&ImageFormat::Gif)
    );
    assert!(
        !CdnAsset::RoleIcon
            .supported_formats()
            .contains(&ImageFormat::Gif)
    );
    // discord: developers/reference.mdx, "CDN Endpoints": the size parameter
    // is ignored for default avatars and stickers.
    assert!(!CdnAsset::DefaultUserAvatar.supports_size());
    assert!(!CdnAsset::Sticker.supports_size());
    assert!(CdnAsset::GuildIcon.supports_size());
}

#[test]
fn servers_link_their_splash_images() {
    let images = json!({"splash": HASH, "discovery_splash": HASH});
    let whole = guild(&images);
    let splash = format!("https://cdn.discordapp.com/splashes/10/{HASH}.webp");
    let discovery = format!("https://cdn.discordapp.com/discovery-splashes/10/{HASH}.webp");
    assert_eq!(whole.splash_url().unwrap().to_string(), splash);
    assert_eq!(whole.discovery_splash_url().unwrap().to_string(), discovery);
    let plain = guild(&json!({}));
    assert!(plain.splash_url().is_none() && plain.discovery_splash_url().is_none());

    let preview: GuildPreview = serde_json::from_value(json!({
        "id": "10", "name": "Garden", "icon": null, "splash": HASH, "discovery_splash": HASH,
        "emojis": [], "features": [], "approximate_member_count": 5,
        "approximate_presence_count": 2, "description": null, "stickers": [], "home_header": null
    }))
    .unwrap();
    assert_eq!(preview.splash_url().unwrap().to_string(), splash);
    assert_eq!(
        preview.discovery_splash_url().unwrap().to_string(),
        discovery
    );

    let invited: InviteGuild = serde_json::from_value(json!({
        "id": "10", "name": "Garden", "icon": null, "splash": HASH, "banner": null,
        "description": null, "features": []
    }))
    .unwrap();
    assert_eq!(invited.splash_url().unwrap().to_string(), splash);
}

#[test]
fn a_pause_of_direct_messages_ends_by_itself() {
    let paused = guild(&json!({"incidents_data": {
        "invites_disabled_until": null, "dms_disabled_until": "2026-01-01T12:00:00+00:00",
        "dm_spam_detected_at": null, "raid_detected_at": null
    }}));
    let until = Wall::from_unix_millis(1_767_268_800_000);
    let before = Wall::from_unix_millis(until.as_unix_millis() - 1);
    assert!(paused.dms_paused(before));
    assert!(
        !paused.dms_paused(until),
        "the time stays, the pause is over"
    );
    assert!(!paused.invites_paused(before), "each has its own time");
    assert!(!guild(&json!({})).dms_paused(before));
}

#[test]
fn a_role_gives_its_colors_with_the_gradient() {
    let role = |colors: Value| -> GuildRole {
        serde_json::from_value(json!({
            "id": "30", "name": "Gardeners", "color": 0, "colors": colors, "hoist": false,
            "icon": null, "unicode_emoji": null, "position": 1, "permissions": "0",
            "managed": false, "mentionable": false, "flags": 0
        }))
        .unwrap()
    };
    let plain = role(json!({
        "primary_color": 0, "secondary_color": null, "tertiary_color": null
    }));
    assert!(!plain.role_colors().is_enhanced());
    // discord: developers/topics/permissions.mdx, "Role Colors Object".
    let holographic = role(json!({
        "primary_color": 11_127_295, "secondary_color": 16_759_788, "tertiary_color": 16_761_760
    }));
    assert_eq!(holographic.role_colors(), RoleColors::HOLOGRAPHIC);
    assert_eq!(
        holographic.role_colors().tertiary().unwrap().get(),
        16_761_760
    );
}

#[test]
fn overwrites_are_the_same_in_any_order_and_without_empty_ones() {
    let one = json!({"id": "1", "type": 0, "allow": "1024", "deny": "0"});
    let two = json!({"id": "2", "type": 1, "allow": "0", "deny": "2048"});
    let empty = json!({"id": "3", "type": 0, "allow": "0", "deny": "0"});
    let of = |list: &[&Value]| channel(&json!({"permission_overwrites": list}));
    let category = of(&[&one, &two]);
    assert!(of(&[&two, &one]).has_same_overwrites(&category));
    assert!(of(&[&two, &empty, &one]).has_same_overwrites(&category));
    assert!(!of(&[&one]).has_same_overwrites(&category));
    assert!(!category.has_same_overwrites(&of(&[&one])));
    let changed = json!({"id": "2", "type": 1, "allow": "0", "deny": "2049"});
    assert!(!of(&[&one, &changed]).has_same_overwrites(&category));
}

#[test]
fn a_hidden_channel_is_marked() {
    use rda_model::flags::ChannelFlags;

    assert!(!channel(&json!({})).is_obfuscated());
    let hidden = json!({"flags": ChannelFlags::CHANNEL_OBFUSCATED.bits()});
    assert!(channel(&hidden).is_obfuscated());
}

#[test]
fn a_channel_reads_like_one_of_an_interaction() {
    let read = ResolvedChannel::from_guild_channel(&channel(&json!({})));
    assert_eq!((read.id.get(), read.guild_id.unwrap().get()), (20, 10));
    assert_eq!(read.parent_id.unwrap().get(), 21);
    assert_eq!(read.topic.as_deref(), Some("Anything"));
    assert_eq!((read.position, read.nsfw), (Some(4), true));
    assert!(read.thread_metadata.is_none());
    assert!(read.permissions.is_none(), "only Discord knows them");

    let thread = serde_json::from_value(json!({
        "id": "40", "guild_id": "10", "type": 11, "name": "Seeds", "parent_id": "20",
        "owner_id": "3", "last_message_id": "41", "rate_limit_per_user": 0, "flags": 0,
        "message_count": 1, "member_count": 1, "total_message_sent": 1,
        "thread_metadata": {
            "archived": false, "auto_archive_duration": 60, "locked": false,
            "archive_timestamp": "2026-01-01T00:00:00+00:00"
        }
    }))
    .unwrap();
    let read = ResolvedChannel::from_thread(&thread);
    assert_eq!((read.id.get(), read.parent_id.unwrap().get()), (40, 20));
    assert_eq!(read.position, None);
    assert!(!read.thread_metadata.unwrap().archived);
}

#[test]
fn an_activity_links_its_small_image() {
    let activity: Activity = serde_json::from_value(json!({
        "name": "Chess", "type": 0, "created_at": 1, "application_id": "50",
        "assets": {"small_image": "60"}
    }))
    .unwrap();
    assert_eq!(
        activity.small_image_url().unwrap(),
        "https://cdn.discordapp.com/app-assets/50/60.webp"
    );
    assert_eq!(activity.large_image_url(), None);
}

fn read(kind: InteractionType, data: &Value) -> InteractionData {
    let raw: RawValue = serde_json::from_value(data.clone()).unwrap();
    InteractionData::parse(kind, Some(raw))
}

#[test]
fn the_parts_of_a_form_are_listed_depth_first() {
    let form = json!({"custom_id": "feedback", "components": [
        {"type": 1, "id": 1, "components": [
            {"type": 4, "id": 2, "custom_id": "title", "value": "Rain"}
        ]},
        {"type": 18, "id": 3, "component": {
            "type": 4, "id": 4, "custom_id": "text", "value": "A lot"
        }}
    ]});
    let InteractionData::ModalSubmit(form) = read(InteractionType::ModalSubmit, &form) else {
        panic!("a form");
    };
    assert_eq!(
        form.all_components().len(),
        4,
        "the row, the label and both inputs"
    );
    assert!(form.component("title").is_some() && form.component("text").is_some());
}

#[test]
fn a_subcommand_is_told_from_an_option() {
    let command = json!({"id": "70", "name": "config", "type": 1, "options": [
        {"type": 1, "name": "show", "options": [{"type": 3, "name": "topic", "value": "roles"}]}
    ]});
    let data = read(InteractionType::ApplicationCommand, &command);
    let guild = GuildId::new(10);
    let InteractionData::Command(command) = data.with_guild_id(guild) else {
        panic!("a command");
    };
    assert_eq!(command.resolved.guild_id, guild);
    let show = command.options[0].value().unwrap();
    assert!(show.is_subcommand());
    assert!(!show.options[0].value().unwrap().is_subcommand());
    assert_eq!(
        command.options[0].clone().into_value().unwrap().name,
        "show"
    );
}

#[test]
fn an_id_and_its_number_never_get_lost_on_the_way() {
    let number = NonZeroU64::new(80).unwrap();
    assert_eq!(UserId::from_nonzero(number).into_nonzero(), number);
}

#[test]
fn an_argument_borrows_its_text_unless_an_escape_was_removed() {
    use std::borrow::Cow;

    let mut args = Args::new(r#""two words" a\"b"#).unwrap();
    let quoted = args.token().unwrap().unwrap();
    assert!(matches!(quoted.into_text(), Cow::Borrowed("two words")));
    let escaped = args.token().unwrap().unwrap().into_text();
    assert!(matches!(&escaped, Cow::Owned(text) if text == "a\"b"));
}

#[test]
fn only_a_custom_emoji_has_an_id() {
    let mut args = Args::new("<:sprout:392938283556143104> 🌱").unwrap();
    let custom: AnyEmoji = args.parse().unwrap();
    assert_eq!(custom.as_custom().unwrap().id().get(), 392938283556143104);
    let unicode: AnyEmoji = args.parse().unwrap();
    assert!(unicode.as_custom().is_none());
}

#[test]
fn a_missing_secret_is_nothing_and_not_an_error() {
    assert!(
        Secret::optional_from_env("RDA_MODEL_HELPERS_NOT_SET")
            .unwrap()
            .is_none()
    );
}
