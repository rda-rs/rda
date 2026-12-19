//! [`content_safe`]: mentions in text replaced with names from the cache.

use rda_cache::Cache;
use rda_model::format::{ContentSafe, MentionNames};
use rda_model::guild::MemberData as _;
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};

/// `text` with user, role and channel mentions written as `@name` and
/// `#name`, and `@everyone` and `@here` neutralised, with names from
/// `cache`: [`rda_model::format::content_safe`] over the cache. For
/// repeating user text (an echo, a log line, a quote) without pinging
/// anyone.
///
/// Names are looked up as the client shows them:
///
/// - a user: their nickname in `guild` when the member is cached, else
///   their display name (global name, else username) from any cached
///   membership;
/// - a role: its name in `guild` (roles need the guild; with `None`
///   every role is unknown);
/// - a channel or thread: its name in whichever cached guild has it.
///
/// What the cache does not hold becomes `@unknown-user`,
/// `@unknown-role` or `#unknown-channel`. Which members are cached is up
/// to the [`MemberPolicy`](rda_cache::MemberPolicy): with the default,
/// only the bot, so other users show as `@unknown-user` unless members
/// are cached. `options` switches the kinds of mentions on and off.
///
/// # Examples
///
/// ```
/// use rda::cache::Cache;
/// use rda::helpers::content_safe;
/// use rda::model::format::ContentSafe;
/// use rda::model::id::GuildId;
///
/// /// The text a user asked the bot to repeat, safe to send back.
/// fn echo(cache: &Cache, guild: GuildId, text: &str) -> String {
///     content_safe(cache, Some(guild), text, &ContentSafe::new())
/// }
///
/// assert_eq!(echo(&Cache::new(), GuildId::new(1).unwrap(), "@everyone"), "@\u{200b}everyone");
/// ```
pub fn content_safe(
    cache: &Cache,
    guild: Option<GuildId>,
    text: &str,
    options: &ContentSafe,
) -> String {
    rda_model::format::content_safe(text, options, &CacheNames { cache, guild })
}

/// Names from the cache, preferring guild `guild`'s.
pub(crate) struct CacheNames<'a> {
    pub(crate) cache: &'a Cache,
    pub(crate) guild: Option<GuildId>,
}

impl MentionNames for CacheNames<'_> {
    fn user_name(&self, user: UserId) -> Option<String> {
        if let Some(member) = self.guild.and_then(|guild| self.cache.member(guild, user)) {
            return Some(member.display_name().into_owned());
        }
        self.cache
            .user(user)
            .map(|user| user.display_name().to_owned())
    }

    fn role_name(&self, role: RoleId) -> Option<String> {
        let guild = self.cache.guild(self.guild?)?;
        let structure = guild.structure();
        structure.role(role).map(|role| role.name.to_string())
    }

    fn channel_name(&self, channel: ChannelId) -> Option<String> {
        if let Some(cached) = self.cache.channel(channel) {
            return cached.visible().map(|data| data.name.to_string());
        }
        let guild = self.cache.guild(self.cache.guild_of_channel(channel)?)?;
        guild.thread(channel).map(|thread| thread.name.to_string())
    }
}

#[cfg(test)]
mod tests {
    use rda_cache::{CachePolicy, MemberPolicy};
    use rda_model::gateway::{DispatchEvent, EventKind};

    use super::*;

    const GUILD: u64 = 197_038_439_483_310_086;

    fn apply(cache: &Cache, kind: EventKind, json: &str) {
        cache.apply(&DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap());
    }

    #[test]
    fn names_come_from_the_guild_first() {
        let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
        let role = r#"{"id":"10","name":"Mods","color":0,"colors":{"primary_color":0,"secondary_color":null,"tertiary_color":null},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}"#;
        apply(
            &cache,
            EventKind::GuildCreate,
            &include_str!("../../../rda-model/tests/fixtures/guild_create.json").replacen(
                "\n  \"roles\": [],",
                &format!("\n  \"roles\": [{role}],"),
                1,
            ),
        );
        apply(
            &cache,
            EventKind::GuildMemberAdd,
            &format!(
                r#"{{"guild_id":"{GUILD}","roles":[],"user":{{"id":"5","username":"ana","discriminator":"0","global_name":"Ana","avatar":null}},"nick":"Boss","avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#
            ),
        );
        let guild = GuildId::new(GUILD);
        let all = ContentSafe::new();
        assert_eq!(
            content_safe(
                &cache,
                guild,
                "<@5> <@&10> <#41771983423143937> @here",
                &all
            ),
            "@Boss @Mods #general @\u{200b}here"
        );
        // Without the guild: the user's display name, no roles.
        assert_eq!(
            content_safe(&cache, None, "<@5> <@&10> <@6>", &all),
            "@Ana @unknown-role @unknown-user"
        );
    }
}
