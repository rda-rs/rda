//! Synthetic gateway payloads for the instruction-count benchmarks.
//!
//! Every payload is generated, never recorded: names, texts and IDs are
//! made up, and the same call always returns the same bytes, so the
//! instruction counts only change when the code under test changes. The
//! shapes follow Discord's gateway events (dispatch envelope, `d` payloads)
//! with the fields Discord sends today.
//!
//! The benchmark targets include this file as a module, and the library's
//! tests include it too and check that every payload parses without
//! degradation and applies to the cache (`src/micro_fixtures_tests.rs`,
//! run by `cargo test -p rda-bench` on every platform).

use serde_json::{Value, json};

/// The guild most payloads belong to.
pub(crate) const GUILD_ID: u64 = 1_150_000_000_000_000_001;
/// A second guild, for users shared between guilds.
pub(crate) const OTHER_GUILD_ID: u64 = 1_150_000_000_000_000_002;
/// The text channel messages and interactions are sent in.
pub(crate) const CHANNEL_ID: u64 = 1_150_000_000_000_100_000;
/// The guild owner (who bypasses permission overwrites).
pub(crate) const OWNER_ID: u64 = 1_150_000_000_001_000_000;
/// The first member's user ID; member `n` has `FIRST_MEMBER_ID + n`.
pub(crate) const FIRST_MEMBER_ID: u64 = 1_150_000_000_002_000_000;
/// The first role ID; role `n` has `FIRST_ROLE_ID + n`.
pub(crate) const FIRST_ROLE_ID: u64 = 1_150_000_000_003_000_000;

const TIMESTAMP: &str = "2026-03-14T15:09:26.535000+00:00";

/// A guild's size in a `GUILD_CREATE`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GuildSize {
    /// Roles besides @everyone.
    pub(crate) roles: usize,
    /// Text channels (one category holds them).
    pub(crate) channels: usize,
    /// Members sent with the guild; the first half also gets a presence.
    pub(crate) members: usize,
    /// Custom emojis.
    pub(crate) emojis: usize,
    /// Permission overwrites per channel.
    pub(crate) overwrites: usize,
}

impl GuildSize {
    /// A small community server.
    pub(crate) const SMALL: Self = Self {
        roles: 5,
        channels: 10,
        members: 10,
        emojis: 5,
        overwrites: 1,
    };
    /// A mid-size server.
    pub(crate) const MEDIUM: Self = Self {
        roles: 50,
        channels: 50,
        members: 100,
        emojis: 30,
        overwrites: 4,
    };
    /// A large server: Discord sends at most 250 members (the online ones)
    /// with a large guild.
    pub(crate) const LARGE: Self = Self {
        roles: 250,
        channels: 300,
        members: 250,
        emojis: 100,
        overwrites: 8,
    };
    /// The guild of the permission benchmark: 50 roles and channels with 20
    /// overwrites each.
    pub(crate) const PERMISSIONS: Self = Self {
        roles: 50,
        channels: 20,
        members: 20,
        emojis: 0,
        overwrites: 20,
    };
}

/// A dispatch as Discord sends it: `t`, `s` and `op` before `d`, the order
/// the peek scanner's fast path expects.
pub(crate) fn dispatch(event: &str, seq: u64, data: &[u8]) -> Vec<u8> {
    let mut message = format!(r#"{{"t":"{event}","s":{seq},"op":0,"d":"#).into_bytes();
    message.extend_from_slice(data);
    message.push(b'}');
    message
}

/// Placeholder for [`splice`]: a string no payload contains.
const RAW: &str = "@raw@";

/// The JSON text of `value` with the placeholder string [`RAW`] replaced
/// by `raw`. `json!` sorts object keys, which puts `type` last in a
/// component; Discord sends it first, so parts whose key order matters
/// are written as text and spliced in.
fn splice(value: &Value, raw: &str) -> Vec<u8> {
    let text = value.to_string();
    let placeholder = format!("\"{RAW}\"");
    assert_eq!(text.matches(&placeholder).count(), 1, "one placeholder");
    text.replacen(&placeholder, raw, 1).into_bytes()
}

/// A dispatch with `d` first, which makes the peek scanner step over the
/// whole payload (its slow path).
pub(crate) fn dispatch_data_first(event: &str, seq: u64, data: &[u8]) -> Vec<u8> {
    let mut message = br#"{"op":0,"d":"#.to_vec();
    message.extend_from_slice(data);
    message.extend_from_slice(format!(r#","s":{seq},"t":"{event}"}}"#).as_bytes());
    message
}

/// The `d` payload `data` (a JSON object) with `field` set to `value`, a
/// value of the wrong type, so that the event no longer parses: what
/// Discord sends when it changes a field's type.
pub(crate) fn with_wrong_type(data: &[u8], field: &str, value: Value) -> Vec<u8> {
    let mut object: Value = serde_json::from_slice(data).expect("a fixture is JSON");
    object[field] = value;
    object.to_string().into_bytes()
}

/// A user object.
pub(crate) fn user(id: u64) -> Value {
    json!({
        "id": id.to_string(),
        "username": format!("member{id}"),
        "discriminator": "0",
        "global_name": format!("Member {}", id % 100_000),
        "avatar": "a1b2c3d4e5f60718293a4b5c6d7e8f90",
        "avatar_decoration_data": null,
        "public_flags": 64,
        "primary_guild": null,
    })
}

/// The role IDs of member `index`: up to 10 of the guild's `roles`.
fn member_roles(index: usize, roles: usize) -> Vec<String> {
    (0..roles.min(10))
        .map(|offset| (FIRST_ROLE_ID + ((index + offset * 7) % roles) as u64 + 1).to_string())
        .collect()
}

/// A guild member as `GUILD_CREATE` and `GUILD_MEMBER_ADD` carry it.
pub(crate) fn member(user_id: u64, roles: &[String], nick: Option<&str>) -> Value {
    json!({
        "user": user(user_id),
        "nick": nick,
        "avatar": null,
        "banner": null,
        "roles": roles,
        "joined_at": TIMESTAMP,
        "premium_since": null,
        "deaf": false,
        "mute": false,
        "pending": false,
        "flags": 0,
        "communication_disabled_until": null,
    })
}

fn role(id: u64, position: usize, permissions: u64) -> Value {
    json!({
        "id": id.to_string(),
        "name": format!("role-{position}"),
        "color": 3_447_003,
        "colors": {"primary_color": 3_447_003, "secondary_color": null, "tertiary_color": null},
        "hoist": position.is_multiple_of(5),
        "icon": null,
        "unicode_emoji": null,
        "position": position,
        "permissions": permissions.to_string(),
        "managed": false,
        "mentionable": position.is_multiple_of(3),
        "flags": 0,
    })
}

fn overwrites(channel: usize, count: usize, roles: usize) -> Vec<Value> {
    (0..count)
        .map(|index| {
            // Half role overwrites, half member overwrites.
            if index.is_multiple_of(2) && roles > 0 {
                json!({
                    "id": (FIRST_ROLE_ID + ((channel + index) % roles) as u64 + 1).to_string(),
                    "type": 0, "allow": "1024", "deny": "2048",
                })
            } else {
                json!({
                    "id": (FIRST_MEMBER_ID + (channel * 3 + index) as u64).to_string(),
                    "type": 1, "allow": "3072", "deny": "0",
                })
            }
        })
        .collect()
}

fn text_channel(index: usize, size: GuildSize, parent: u64) -> Value {
    json!({
        "id": (CHANNEL_ID + index as u64).to_string(),
        "type": 0,
        "name": format!("channel-{index}"),
        "position": index,
        "flags": 0,
        "parent_id": parent.to_string(),
        "topic": format!("Topic of channel {index}: announcements, questions and answers."),
        "nsfw": false,
        "rate_limit_per_user": 0,
        "last_message_id": (CHANNEL_ID + 5_000_000 + index as u64).to_string(),
        "permission_overwrites": overwrites(index, size.overwrites, size.roles),
    })
}

fn presence(user_id: u64, guild: Option<u64>) -> Value {
    let mut presence = json!({
        "user": {"id": user_id.to_string()},
        "status": "online",
        "activities": [
            {"name": "Custom Status", "type": 4, "created_at": 1_773_500_966_535_u64,
             "state": "Working on the release notes"},
            {"name": "Example Game", "type": 0, "created_at": 1_773_500_000_000_u64,
             "application_id": "1150000000009000000",
             "details": "Ranked match", "state": "In a group",
             "timestamps": {"start": 1_773_499_000_000_u64},
             "party": {"id": "party-1", "size": [2, 4]},
             "assets": {"large_image": "1150000000009000001", "large_text": "Map one"},
             "buttons": ["Watch", "Join"]}
        ],
        "client_status": {"desktop": "online", "mobile": "idle"},
    });
    if let Some(guild) = guild {
        presence["guild_id"] = json!(guild.to_string());
    }
    presence
}

/// The `d` payload of a `GUILD_CREATE` for guild `id`.
pub(crate) fn guild_create(id: u64, size: GuildSize) -> Vec<u8> {
    let category = CHANNEL_ID + 900_000;
    let mut channels = vec![json!({
        "id": category.to_string(), "type": 4, "name": "Text channels", "position": 0,
        "flags": 0, "parent_id": null, "permission_overwrites": [],
    })];
    channels.extend((0..size.channels).map(|index| text_channel(index, size, category)));
    // @everyone can view channels, send messages and read history.
    let mut roles = vec![role(id, 0, 0x0001_0000 | 0x0400 | 0x0800)];
    roles.extend((1..=size.roles).map(|index| {
        role(
            FIRST_ROLE_ID + index as u64,
            index,
            if index == size.roles {
                8
            } else {
                1 << (index % 40)
            },
        )
    }));
    let members: Vec<Value> = (0..size.members)
        .map(|index| {
            let nick = index.is_multiple_of(5).then(|| format!("nick-{index}"));
            member(
                FIRST_MEMBER_ID + index as u64,
                &member_roles(index, size.roles),
                nick.as_deref(),
            )
        })
        .collect();
    let presences: Vec<Value> = (0..size.members / 2)
        .map(|index| presence(FIRST_MEMBER_ID + index as u64, None))
        .collect();
    let emojis: Vec<Value> = (0..size.emojis)
        .map(|index| {
            json!({
                "id": (FIRST_ROLE_ID + 500_000 + index as u64).to_string(),
                "name": format!("emoji_{index}"), "roles": [], "require_colons": true,
                "managed": false, "animated": index.is_multiple_of(4), "available": true,
            })
        })
        .collect();
    let mut guild = json!({
        "id": id.to_string(),
        "name": format!("Benchmark guild {}", id % 1000),
        "icon": "0f1e2d3c4b5a69788796a5b4c3d2e1f0",
        "splash": null,
        "discovery_splash": null,
        "banner": null,
        "description": "A synthetic guild for benchmarks.",
        "owner_id": OWNER_ID.to_string(),
        "afk_channel_id": null,
        "afk_timeout": 300,
        "verification_level": 1,
        "default_message_notifications": 1,
        "explicit_content_filter": 2,
        "mfa_level": 0,
        "application_id": null,
        "system_channel_id": null,
        "system_channel_flags": 0,
        "rules_channel_id": null,
        "public_updates_channel_id": null,
        "safety_alerts_channel_id": null,
        "vanity_url_code": null,
        "premium_tier": 2,
        "premium_subscription_count": 9,
        "preferred_locale": "en-US",
        "nsfw": false,
        "nsfw_level": 0,
        "premium_progress_bar_enabled": false,
        "features": ["COMMUNITY", "NEWS", "ANIMATED_ICON", "INVITE_SPLASH"],
        "joined_at": TIMESTAMP,
        "large": size.members >= 250,
        "unavailable": false,
        "member_count": size.members * 20,
    });
    // Set one by one: one `json!` with every field is too deep a macro
    // expansion.
    let lists = [
        ("roles", Value::from(roles)),
        ("emojis", Value::from(emojis)),
        ("stickers", Value::Array(Vec::new())),
        ("channels", Value::from(channels)),
        ("threads", Value::Array(Vec::new())),
        ("members", Value::from(members)),
        ("presences", Value::from(presences)),
        ("voice_states", Value::Array(Vec::new())),
        ("stage_instances", Value::Array(Vec::new())),
        ("guild_scheduled_events", Value::Array(Vec::new())),
        ("soundboard_sounds", Value::Array(Vec::new())),
    ];
    for (key, list) in lists {
        guild[key] = list;
    }
    guild.to_string().into_bytes()
}

/// The `d` payload of a `MESSAGE_CREATE` in a guild, about 2.5 KB: an
/// author with member data, two mentions, an attachment, a rich embed and
/// a row of buttons.
pub(crate) fn message_create() -> Vec<u8> {
    rich_message(true)
}

/// The body of the REST response to creating the message of
/// [`message_create`]: the same message without the extra fields of the
/// gateway event (`guild_id`, the author's `member` and the mentions'
/// `member`).
// discord: developers/resources/message.mdx, "Create Message" returns a
// message object; developers/events/gateway-events.mdx, "Message Create
// Extra Fields".
pub(crate) fn rest_message() -> Vec<u8> {
    rich_message(false)
}

/// The message of [`message_create`], with the gateway event's extra
/// fields when `gateway` is set.
fn rich_message(gateway: bool) -> Vec<u8> {
    let author = FIRST_MEMBER_ID + 7;
    let mut mention = user(FIRST_MEMBER_ID + 8);
    mention["member"] = json!({
        "roles": [], "joined_at": TIMESTAMP, "deaf": false, "mute": false, "pending": false,
        "flags": 0,
    });
    let mut message = json!({
        "id": "1150000000123456789",
        "channel_id": CHANNEL_ID.to_string(),
        "guild_id": GUILD_ID.to_string(),
        "type": 0,
        "content": "Release 2.4 is out: faster startup, a new settings page and many \
                    fixes. Thanks to everyone who tested the preview builds!",
        "author": user(author),
        "member": {
            "roles": member_roles(7, 10), "nick": null, "avatar": null, "banner": null,
            "joined_at": TIMESTAMP, "premium_since": null, "deaf": false, "mute": false,
            "pending": false, "flags": 0, "communication_disabled_until": null,
        },
        "mentions": [mention],
        "mention_roles": [(FIRST_ROLE_ID + 3).to_string()],
        "mention_everyone": false,
        "attachments": [{
            "id": "1150000000123456790",
            "filename": "release-notes.txt",
            "size": 18_432,
            "url": "https://cdn.discordapp.com/attachments/1150000000000100000/1150000000123456790/release-notes.txt",
            "proxy_url": "https://media.discordapp.net/attachments/1150000000000100000/1150000000123456790/release-notes.txt",
            "content_type": "text/plain; charset=utf-8",
        }],
        "embeds": [{
            "type": "rich",
            "title": "Release 2.4",
            "description": "Startup is twice as fast, settings moved to their own page and \
                            the search remembers your last filters.",
            "url": "https://example.com/releases/2.4",
            "color": 5_814_783,
            "timestamp": TIMESTAMP,
            "footer": {"text": "Release bot"},
            "author": {"name": "Release bot", "url": "https://example.com"},
            "fields": [
                {"name": "Version", "value": "2.4.0", "inline": true},
                {"name": "Downloads", "value": "Windows, macOS, Linux", "inline": true},
                {"name": "Upgrade", "value": "Restart the app to update.", "inline": false},
            ],
        }],
        "reactions": [
            {"count": 3, "count_details": {"burst": 0, "normal": 3}, "me": false,
             "me_burst": false, "burst_colors": [], "emoji": {"id": null, "name": "\u{1F389}"}},
        ],
        // With `type` first, as Discord sends components.
        // discord: developers/components/reference.mdx, "Action Row", "Message Example".
        "components": RAW,
        "timestamp": TIMESTAMP,
        "edited_timestamp": null,
        "tts": false,
        "pinned": false,
        "flags": 0,
        "nonce": "1150000000123456788",
    });
    if !gateway {
        let fields = message.as_object_mut().expect("an object");
        fields.remove("guild_id");
        fields.remove("member");
        message["mentions"][0]
            .as_object_mut()
            .expect("an object")
            .remove("member");
    }
    splice(
        &message,
        r#"[{"type":1,"id":1,"components":[{"type":2,"id":2,"style":1,"custom_id":"release:notes","label":"Notes"},{"type":2,"id":3,"style":2,"custom_id":"release:subscribe","label":"Subscribe"},{"type":2,"id":4,"style":5,"label":"Download","url":"https://example.com/download"}]}]"#,
    )
}

/// The `d` payload of a typical `MESSAGE_CREATE`: a short text message in
/// a guild channel, with its author and member and no mentions, embeds,
/// attachments, reactions or components. Written as text in the key order
/// of Discord's example message, with the extra fields of the gateway
/// event (`guild_id`, `member`) and today's user fields.
// discord: developers/resources/message.mdx, "Example Message";
// developers/events/gateway-events.mdx, "Message Create Extra Fields".
pub(crate) fn typical_message_create() -> Vec<u8> {
    typical_message(1_150_000_000_123_456_831, CHANNEL_ID, FIRST_MEMBER_ID + 13)
}

/// [`typical_message_create`] with message ID `id` (its nonce is `id - 1`)
/// in text channel `channel` of [`GUILD_ID`], sent by member `author`.
pub(crate) fn typical_message(id: u64, channel: u64, author: u64) -> Vec<u8> {
    format!(
        concat!(
            r#"{{"attachments":[],"tts":false,"embeds":[],"timestamp":"{timestamp}","#,
            r#""mention_everyone":false,"id":"{id}","pinned":false,"#,
            r#""edited_timestamp":null,"author":{{"username":"member{name}","#,
            r#""discriminator":"0","id":"{author}","avatar":"a1b2c3d4e5f60718293a4b5c6d7e8f90","#,
            r#""global_name":"Member {name}","public_flags":0,"avatar_decoration_data":null,"#,
            r#""primary_guild":null}},"mention_roles":[],"content":"See you at the meeting!","#,
            r#""channel_id":"{channel}","mentions":[],"type":0,"flags":0,"components":[],"#,
            r#""nonce":"{nonce}","guild_id":"{guild}","channel_type":0,"#,
            r#""member":{{"roles":["{role}"],"premium_since":null,"pending":false,"nick":null,"#,
            r#""mute":false,"joined_at":"{timestamp}","flags":0,"deaf":false,"#,
            r#""communication_disabled_until":null,"banner":null,"avatar":null}}}}"#,
        ),
        timestamp = TIMESTAMP,
        id = id,
        nonce = id - 1,
        author = author,
        channel = channel,
        guild = GUILD_ID,
        role = FIRST_ROLE_ID + 4,
        name = author % 100_000,
    )
    .into_bytes()
}

/// The `d` payload of a `MESSAGE_CREATE` of a short message, about 1 KB.
pub(crate) fn small_message_create() -> Vec<u8> {
    json!({
        "id": "1150000000123456800",
        "channel_id": CHANNEL_ID.to_string(),
        "guild_id": GUILD_ID.to_string(),
        "type": 0,
        "content": "Good morning everyone!",
        "author": user(FIRST_MEMBER_ID + 9),
        "member": {
            "roles": member_roles(9, 10), "nick": null, "avatar": null, "joined_at": TIMESTAMP,
            "premium_since": null, "deaf": false, "mute": false, "pending": false, "flags": 0,
        },
        "mentions": [], "mention_roles": [], "mention_everyone": false,
        "attachments": [], "embeds": [], "components": [],
        "timestamp": TIMESTAMP, "edited_timestamp": null, "tts": false, "pinned": false,
        "flags": 0,
    })
    .to_string()
    .into_bytes()
}

/// An unfurled media item as Discord sends it back: the URL the sender
/// set and what Discord resolved.
fn media(id: u64, file: &str) -> Value {
    json!({
        "id": (1_150_000_000_008_000_000 + id).to_string(),
        "url": format!("https://example.com/{file}"),
        "proxy_url": format!("https://images-ext-1.discordapp.net/external/example/{file}"),
        "width": 1280, "height": 720, "content_type": "image/png", "flags": 0,
        "placeholder": "3OcRJYB4d3h/iIeHeEh3eIhw+j2w", "placeholder_version": 1,
    })
}

/// The `d` payload of a `MESSAGE_CREATE` whose content is built from
/// components (the `IS_COMPONENTS_V2` flag): a container with text, a
/// section with a thumbnail, a media gallery, a separator, buttons and a
/// select menu.
pub(crate) fn components_message_create() -> Vec<u8> {
    let options: Vec<Value> = (0..10)
        .map(|index| {
            json!({"label": format!("Option {index}"), "value": format!("option-{index}"),
                   "description": format!("Choose option {index}"), "default": index == 0})
        })
        .collect();
    // Built apart from the message: one `json!` this deep is too deep a
    // macro expansion.
    let children = json!([
        {"type": 10, "id": 2, "content": "# Weekly update\nEverything that changed this week."},
        {"type": 9, "id": 3,
         "components": [
             {"type": 10, "id": 4, "content": "**New:** a settings page"},
             {"type": 10, "id": 5, "content": "Find it in the menu at the top right."},
         ],
         "accessory": {"type": 11, "id": 6, "media": media(1, "settings.png"),
                       "description": "The settings page", "spoiler": false}},
        {"type": 12, "id": 7, "items": [
            {"media": media(2, "one.png"), "description": "First screenshot", "spoiler": false},
            {"media": media(3, "two.png"), "description": "Second screenshot", "spoiler": false},
            {"media": media(4, "three.png"), "spoiler": true},
        ]},
        {"type": 14, "id": 8, "divider": true, "spacing": 1},
        {"type": 1, "id": 9, "components": [
            {"type": 2, "id": 10, "style": 1, "custom_id": "update:like", "label": "Like"},
            {"type": 2, "id": 11, "style": 2, "custom_id": "update:more", "label": "More",
             "emoji": {"id": null, "name": "\u{2795}"}},
            {"type": 2, "id": 12, "style": 5, "label": "Open", "url": "https://example.com/update"},
        ]},
        {"type": 1, "id": 13, "components": [
            {"type": 3, "id": 14, "custom_id": "update:topic", "placeholder": "Pick a topic",
             "min_values": 1, "max_values": 3, "options": options},
        ]},
    ]);
    json!({
        "id": "1150000000123456810",
        "channel_id": CHANNEL_ID.to_string(),
        "guild_id": GUILD_ID.to_string(),
        "type": 0,
        "content": "",
        "author": user(FIRST_MEMBER_ID + 10),
        "mentions": [], "mention_roles": [], "mention_everyone": false,
        "attachments": [], "embeds": [],
        "timestamp": TIMESTAMP, "edited_timestamp": null, "tts": false, "pinned": false,
        // IS_COMPONENTS_V2
        "flags": 1 << 15,
        "components": [{
            "type": 17, "id": 1, "accent_color": 5_814_783, "spoiler": false,
            "components": children,
        }],
    })
    .to_string()
    .into_bytes()
}

/// The `d` payload of a `PRESENCE_UPDATE` with a custom status and a game.
pub(crate) fn presence_update() -> Vec<u8> {
    presence(FIRST_MEMBER_ID + 3, Some(GUILD_ID))
        .to_string()
        .into_bytes()
}

/// The `d` payload of an `INTERACTION_CREATE` of a slash command used in a
/// guild, with a subcommand, options and resolved user data.
pub(crate) fn interaction_create() -> Vec<u8> {
    let target = FIRST_MEMBER_ID + 12;
    let invoker = FIRST_MEMBER_ID + 11;
    json!({
        "id": "1150000000123456820",
        "application_id": "1150000000009000000",
        "type": 2,
        "token": "aW50ZXJhY3Rpb246MTE1MDAwMDAwMDEyMzQ1NjgyMDpzeW50aGV0aWMtdG9rZW4tZm9yLWJlbmNobWFya3M",
        "version": 1,
        "guild_id": GUILD_ID.to_string(),
        "guild": {"id": GUILD_ID.to_string(), "locale": "en-US", "features": ["COMMUNITY"]},
        "channel_id": CHANNEL_ID.to_string(),
        "channel": {
            "id": CHANNEL_ID.to_string(), "type": 0, "guild_id": GUILD_ID.to_string(),
            "name": "general", "position": 1, "flags": 0, "parent_id": null, "nsfw": false,
            "topic": null, "rate_limit_per_user": 0, "last_message_id": null,
            "permissions": "2251799813685247",
        },
        "member": {
            "user": user(invoker), "roles": member_roles(11, 10), "nick": null, "avatar": null,
            "joined_at": TIMESTAMP, "premium_since": null, "deaf": false, "mute": false,
            "pending": false, "flags": 0, "permissions": "2251799813685247",
            "communication_disabled_until": null,
        },
        "data": {
            "id": "1150000000009000100",
            "name": "moderation",
            "type": 1,
            "guild_id": GUILD_ID.to_string(),
            "options": [{
                "name": "warn", "type": 1, "options": [
                    {"name": "member", "type": 6, "value": target.to_string()},
                    {"name": "reason", "type": 3, "value": "Please keep the discussion on topic."},
                    {"name": "days", "type": 4, "value": 7},
                    {"name": "notify", "type": 5, "value": true},
                ],
            }],
            "resolved": {
                "users": {target.to_string(): user(target)},
                "members": {target.to_string(): {
                    "roles": member_roles(12, 10), "nick": null, "avatar": null,
                    "joined_at": TIMESTAMP, "premium_since": null, "pending": false,
                    "flags": 0, "permissions": "1071698529857",
                    "communication_disabled_until": null,
                }},
            },
        },
        "app_permissions": "2251799813685247",
        "locale": "en-US",
        "guild_locale": "en-US",
        "entitlements": [],
        "authorizing_integration_owners": {"0": GUILD_ID.to_string()},
        "context": 0,
        "attachment_size_limit": 10_485_760,
    })
    .to_string()
    .into_bytes()
}

/// The `d` payload of a `GUILD_MEMBER_ADD` of user `user_id` to `guild`.
pub(crate) fn member_add(guild: u64, user_id: u64) -> Vec<u8> {
    let mut member = member(user_id, &member_roles(3, 10), None);
    member["guild_id"] = json!(guild.to_string());
    member.to_string().into_bytes()
}

/// The `d` payload of a `GUILD_MEMBER_UPDATE` giving user `user_id` a
/// nickname and other roles.
pub(crate) fn member_update(guild: u64, user_id: u64) -> Vec<u8> {
    json!({
        "guild_id": guild.to_string(),
        "user": user(user_id),
        "roles": member_roles(5, 10),
        "nick": "renamed",
        "avatar": null,
        "banner": null,
        "joined_at": TIMESTAMP,
        "premium_since": null,
        "deaf": false,
        "mute": false,
        "pending": false,
        "flags": 0,
        "communication_disabled_until": null,
    })
    .to_string()
    .into_bytes()
}

/// The `d` payload of a `GUILD_MEMBER_REMOVE` of user `user_id`.
pub(crate) fn member_remove(guild: u64, user_id: u64) -> Vec<u8> {
    json!({"guild_id": guild.to_string(), "user": user(user_id)})
        .to_string()
        .into_bytes()
}

/// The `d` payload of a `GUILD_ROLE_UPDATE` changing the permissions of
/// role `index` of `guild`.
pub(crate) fn role_update(guild: u64, index: usize) -> Vec<u8> {
    json!({
        "guild_id": guild.to_string(),
        "role": role(FIRST_ROLE_ID + index as u64, index, 0x0400 | 0x0800 | 0x4000),
    })
    .to_string()
    .into_bytes()
}

/// The role IDs member `index` of a guild of `size` has.
pub(crate) fn roles_of_member(index: usize, size: GuildSize) -> Vec<u64> {
    member_roles(index, size.roles)
        .iter()
        .map(|id| id.parse().unwrap_or_default())
        .collect()
}

/// The first guild of a bot's guild list ([`numbered_guild_create`]);
/// guild `n` has `FIRST_NUMBERED_GUILD_ID + n`.
pub(crate) const FIRST_NUMBERED_GUILD_ID: u64 = 1_150_000_000_000_010_000;

/// The gap between the channel IDs of two numbered guilds, and between the
/// member user IDs of two numbered guilds' member chunks.
const NUMBERED_STRIDE: u64 = 10_000_000;

/// The `d` payload of a `GUILD_CREATE` for guild number `index` of a bot
/// in many guilds: [`guild_create`] with the guild's own ID and channel
/// IDs (channel IDs are unique across guilds, as Discord's snowflakes
/// are; the cache indexes channels across guilds). Its members are the
/// same users in every guild, so leave them out (`size.members` 0) and
/// add them with [`members_chunk`].
pub(crate) fn numbered_guild_create(index: usize, size: GuildSize) -> Vec<u8> {
    let offset = index as u64 * NUMBERED_STRIDE;
    let id = FIRST_NUMBERED_GUILD_ID + index as u64;
    let mut guild: Value = serde_json::from_slice(&guild_create(id, size)).expect("JSON");
    let shift = |value: &mut Value| {
        if let Some(text) = value.as_str() {
            let id: u64 = text.parse().expect("a snowflake");
            *value = Value::from((id + offset).to_string());
        }
    };
    for channel in guild["channels"].as_array_mut().expect("a list") {
        shift(&mut channel["id"]);
        shift(&mut channel["parent_id"]);
        if channel.get("last_message_id").is_some() {
            shift(&mut channel["last_message_id"]);
        }
    }
    guild.to_string().into_bytes()
}

/// The channel ID of text channel `channel` of numbered guild `index`.
pub(crate) fn numbered_channel_id(index: usize, channel: usize) -> u64 {
    CHANNEL_ID + index as u64 * NUMBERED_STRIDE + channel as u64
}

/// The `d` payload of a `GUILD_MEMBERS_CHUNK` of numbered guild `index`
/// with `count` members (at most 1,000 per chunk), the answer to a
/// `REQUEST_GUILD_MEMBERS` without presences. Each guild's members are
/// other users; member `n` has up to 10 of the guild's `size.roles` roles,
/// and every fifth one a nickname, as in [`guild_create`].
// discord: developers/events/gateway-events.mdx, "Guild Members Chunk"
// (fields; "up to 1000 members per chunk" under "Request Guild Members").
pub(crate) fn members_chunk(index: usize, size: GuildSize, count: usize) -> Vec<u8> {
    assert!(
        count <= 1_000,
        "Discord sends at most 1,000 members per chunk"
    );
    let first_user = FIRST_MEMBER_ID + index as u64 * NUMBERED_STRIDE;
    let members: Vec<Value> = (0..count)
        .map(|n| {
            let nick = n.is_multiple_of(5).then(|| format!("nick-{n}"));
            member(
                first_user + n as u64,
                &member_roles(n, size.roles),
                nick.as_deref(),
            )
        })
        .collect();
    json!({
        "guild_id": (FIRST_NUMBERED_GUILD_ID + index as u64).to_string(),
        "members": members,
        "chunk_index": 0,
        "chunk_count": 1,
    })
    .to_string()
    .into_bytes()
}

/// The bot's own user ID.
pub(crate) const BOT_ID: u64 = 1_150_000_000_000_900_000;

/// The `d` payload of the `READY` of a bot in numbered guilds `0..guilds`
/// (all unavailable until their `GUILD_CREATE`), on shard 0 of 1.
// discord: developers/events/gateway-events.mdx, "Ready Event Fields";
// developers/resources/guild.mdx, "Example Unavailable Guild".
pub(crate) fn ready(guilds: usize) -> Vec<u8> {
    let guilds: Vec<Value> = (0..guilds)
        .map(|index| {
            json!({
                "id": (FIRST_NUMBERED_GUILD_ID + index as u64).to_string(),
                "unavailable": true,
            })
        })
        .collect();
    json!({
        "v": 10,
        "user": {
            "id": BOT_ID.to_string(),
            "username": "benchmark-bot",
            "discriminator": "0",
            "global_name": null,
            "avatar": null,
            "bot": true,
            "verified": true,
            "mfa_enabled": true,
            "flags": 0,
        },
        "guilds": guilds,
        "session_id": "0f1e2d3c4b5a69788796a5b4c3d2e1f0",
        "resume_gateway_url": "wss://gateway-us-east1-b.discord.gg",
        "shard": [0, 1],
        "application": {"id": BOT_ID.to_string(), "flags": 0},
    })
    .to_string()
    .into_bytes()
}
