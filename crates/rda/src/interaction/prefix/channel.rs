//! Prefix parameters that name a channel, by mention, ID or name.
//!
//! A slash command offers only the channels of its server that the user
//! can see. Text can name anything, so the same limits are enforced here:
//! a channel must belong to the server the command was used in, and one
//! the cache knows the user cannot see counts as not there.

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::channel::ChannelType;
use rda_model::id::{ChannelId, GuildId};
use rda_model::permissions::{MemberView, Permissions};
use rda_model::utils::args::{Args, FromArg as _};

use super::param::{ObjectMarker, PrefixParam, arg_error, argument_number};
use crate::error::{Error, Result};
use crate::interaction::ctx::{Ctx, cache_from};
use crate::interaction::resolved::{
    CategoryChannel, ForumChannel, ResolvedChannel, TextChannel, Thread, VoiceChannel,
};
use crate::texts::{self, Value};

/// A channel type a prefix parameter can name.
trait ChannelKind: Sized + MaybeSend + 'static {
    /// The channel types it accepts; `None` for any.
    const TYPES: Option<&'static [ChannelType]>;
    /// What the argument should look like, for error messages.
    const EXPECTED: &'static str;

    fn wrap(channel: ResolvedChannel) -> Self;
}

impl ChannelKind for ResolvedChannel {
    const TYPES: Option<&'static [ChannelType]> = None;
    const EXPECTED: &'static str = "a channel mention, ID or name";

    fn wrap(channel: ResolvedChannel) -> Self {
        channel
    }
}

macro_rules! kinds {
    ($($ty:ident: $expected:literal),*) => {$(
        impl ChannelKind for $ty {
            const TYPES: Option<&'static [ChannelType]> = Some($ty::TYPES);
            const EXPECTED: &'static str = $expected;

            fn wrap(channel: ResolvedChannel) -> Self {
                $ty(channel)
            }
        }
    )*};
}

kinds!(
    TextChannel: "a text channel mention, ID or name",
    VoiceChannel: "a voice channel mention, ID or name",
    Thread: "a thread mention, ID or name",
    ForumChannel: "a forum mention, ID or name",
    CategoryChannel: "a category mention, ID or name"
);

/// The invoking member's permissions in `channel`, when the cache knows
/// them.
fn user_permissions(ctx: &Ctx, guild: GuildId, channel: ChannelId) -> Option<Permissions> {
    let message = ctx.origin().message()?;
    let member = message.member.as_ref()?;
    let cache = cache_from(ctx.states()).ok()?;
    let view = MemberView::new(message.author.id, &member.roles)
        .timed_out_until(member.communication_disabled_until);
    cache
        .permissions_in(guild, &view, channel, ctx.http().clock().wall())
        .known()
}

/// `channel` with the permissions the cache knows, or `None` when the
/// user cannot see it (an administrator sees everything).
///
/// With a cache that cannot tell the user's permissions (roles or
/// overwrites not cached yet, a message without its member), the channel
/// counts as hidden: a channel ID typed by a member must not reveal a
/// staff-only channel. Without a cache at all nothing can be checked and
/// the channel is resolved as Discord returns it.
fn visible(ctx: &Ctx, guild: GuildId, mut channel: ResolvedChannel) -> Option<ResolvedChannel> {
    channel.permissions = user_permissions(ctx, guild, channel.id);
    match channel.permissions {
        Some(granted)
            if !granted.contains(Permissions::ADMINISTRATOR)
                && !granted.contains(Permissions::VIEW_CHANNEL) =>
        {
            return None;
        }
        None if cache_from(ctx.states()).is_ok() => return None,
        _ => {}
    }
    channel.app_permissions = cache_from(ctx.states()).ok().and_then(|cache| {
        cache
            .current_permissions_in(guild, channel.id, ctx.http().clock().wall())
            .known()
    });
    Some(channel)
}

/// Channel or thread `id` of `guild`: from the cache, else from Discord.
/// `None` when it does not exist, is in another server or the bot cannot
/// see it.
pub(super) async fn by_id(
    ctx: &Ctx,
    guild: GuildId,
    id: ChannelId,
) -> Result<Option<ResolvedChannel>> {
    let cached = cache_from(ctx.states())
        .ok()
        .and_then(|cache| cache.guild(guild))
        .and_then(|cached| {
            match cached.structure().channel(id) {
                Some(rda_cache::CachedChannel::Visible(found)) => {
                    return Some(ResolvedChannel::from_guild_channel(found));
                }
                Some(_) => return None,
                None => {}
            }
            cached
                .thread(id)
                .map(|thread| ResolvedChannel::from_thread(&thread))
        });
    let found = match cached {
        Some(found) => Some(found),
        None => fetch(ctx, id).await?,
    };
    Ok(found
        .filter(|channel| channel.guild_id == Some(guild))
        .and_then(|channel| visible(ctx, guild, channel)))
}

/// Channel or thread `id` from Discord; `None` for one that does not
/// exist or that the bot cannot see.
async fn fetch(ctx: &Ctx, id: ChannelId) -> Result<Option<ResolvedChannel>> {
    let resolver = ctx.resolve();
    match resolver.channel(id).await {
        Ok(channel) => return Ok(Some(ResolvedChannel::from_guild_channel(&channel))),
        Err(error) if hidden(&error) => return Ok(None),
        // Not a guild channel: perhaps a thread (the answer is
        // remembered, so this costs no second request).
        Err(_) => {}
    }
    match resolver.thread(id).await {
        Ok(thread) => Ok(Some(ResolvedChannel::from_thread(&thread))),
        // Hidden, or neither a guild channel nor a thread (a DM).
        Err(error) if hidden(&error) || *error.kind() == crate::error::ErrorKind::Internal => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Whether Discord answered that the channel does not exist (404) or is
/// out of the bot's reach (403).
fn hidden(error: &Error) -> bool {
    error.is_not_found() || error.http_status() == Some(403)
}

/// The channels and threads of `guild` named `name` (without a leading
/// `#`), ignoring case: from the cache when it has the server, else
/// the channels from Discord (threads then only by mention or ID).
async fn by_name(ctx: &Ctx, guild: GuildId, name: &str) -> Result<Vec<ResolvedChannel>> {
    let name = name.strip_prefix('#').unwrap_or(name).to_lowercase();
    let cached = cache_from(ctx.states())
        .ok()
        .and_then(|cache| cache.guild(guild))
        .filter(|cached| cached.state().has_structure());
    let channels: Vec<ResolvedChannel> = match cached {
        Some(cached) => cached
            .structure()
            .channels()
            .filter_map(|channel| match channel {
                rda_cache::CachedChannel::Visible(found) => {
                    Some(ResolvedChannel::from_guild_channel(found))
                }
                _ => None,
            })
            .chain(
                cached
                    .threads()
                    .iter()
                    .map(|thread| ResolvedChannel::from_thread(thread)),
            )
            .collect(),
        None => ctx
            .http()
            .api()
            .list_guild_channels(guild)
            .await?
            .iter()
            .filter_map(|channel| match channel {
                rda_model::channel::Channel::Guild(found) => {
                    Some(ResolvedChannel::from_guild_channel(found))
                }
                _ => None,
            })
            .collect(),
    };
    Ok(channels
        .into_iter()
        .filter(|channel| channel.name.to_lowercase() == name)
        .filter_map(|channel| visible(ctx, guild, channel))
        .collect())
}

/// Whether `channel` is one of `T`'s types.
fn fits<T: ChannelKind>(channel: &ResolvedChannel) -> bool {
    T::TYPES.is_none_or(|types| types.contains(&channel.kind))
}

/// Reads the next argument as a channel of kind `T`. Optional parameters
/// read as `None` when nothing is left, in a DM, and when no channel has
/// the name (the argument is then left for the next parameter).
async fn read<T: ChannelKind>(ctx: &Ctx, args: &mut Args<'_>, optional: bool) -> Result<Option<T>> {
    let Some(guild) = ctx.origin().message().and_then(|message| message.guild_id) else {
        return if optional {
            Ok(None)
        } else {
            ctx.guild_id().map(|_| None)
        };
    };
    let saved = args.clone();
    let number = args.arguments_read() + 1;
    // For an optional one, a quote that is never closed starts other text.
    let token = if optional {
        args.token_if_closed()
    } else {
        args.token()
    };
    let Some(token) = token.map_err(arg_error)? else {
        if optional {
            return Ok(None);
        }
        return Err(Error::user_text_with(
            texts::ARGUMENT_MISSING,
            &format!("Argument {number}: missing {}.", T::EXPECTED),
            vec![
                ("number", argument_number(number)),
                ("expected", Value::Text(T::EXPECTED.to_owned())),
            ],
        ));
    };
    let text = token.text().to_owned();
    if let Ok(id) = ChannelId::from_arg(&text) {
        let Some(channel) = by_id(ctx, guild, id).await? else {
            return Err(Error::user_text_with(
                texts::ARGUMENT_NOT_FOUND,
                &format!("Argument {number}: there is no channel with the ID `{id}` here."),
                vec![
                    ("number", argument_number(number)),
                    ("input", Value::Text(id.to_string())),
                ],
            ));
        };
        if !fits::<T>(&channel) {
            let expected = T::EXPECTED.split(" mention").next().unwrap_or(T::EXPECTED);
            return Err(Error::user_text_with(
                texts::ARGUMENT_WRONG_CHANNEL,
                &format!("Argument {number}: <#{id}> is not {expected}."),
                vec![
                    ("number", argument_number(number)),
                    ("channel", Value::Text(format!("<#{id}>"))),
                    ("expected", Value::Text(expected.to_owned())),
                ],
            ));
        }
        return Ok(Some(T::wrap(channel)));
    }
    let mut found: Vec<ResolvedChannel> = by_name(ctx, guild, &text)
        .await?
        .into_iter()
        .filter(fits::<T>)
        .collect();
    let shown = text.replace('`', "'");
    match found.len() {
        1 => Ok(found.pop().map(T::wrap)),
        0 if optional => {
            *args = saved;
            Ok(None)
        }
        0 => Err(Error::user_text_with(
            texts::ARGUMENT_NOT_FOUND,
            &format!(
                "Argument {number}: expected {}, got `{shown}`, and no such channel has that name.",
                T::EXPECTED
            ),
            vec![
                ("number", argument_number(number)),
                ("input", Value::Text(shown)),
            ],
        )),
        many => Err(Error::user_text_with(
            texts::ARGUMENT_AMBIGUOUS,
            &format!(
                "Argument {number}: {many} channels are named `{shown}`; use a mention or an ID."
            ),
            vec![
                ("number", argument_number(number)),
                ("input", Value::Text(shown)),
                ("count", argument_number(many)),
            ],
        )),
    }
}

macro_rules! channels {
    ($($ty:ty),*) => {$(
        impl PrefixParam<ObjectMarker> for $ty {
            fn prefix_read<'a>(
                ctx: &'a Ctx,
                args: &'a mut Args<'_>,
            ) -> BoxFuture<'a, Result<Self>> {
                Box::pin(async move {
                    read::<$ty>(ctx, args, false)
                        .await?
                        .ok_or_else(|| Error::internal("a required argument read as absent"))
                })
            }
        }

        impl PrefixParam<ObjectMarker> for Option<$ty> {
            fn prefix_read<'a>(
                ctx: &'a Ctx,
                args: &'a mut Args<'_>,
            ) -> BoxFuture<'a, Result<Self>> {
                Box::pin(read::<$ty>(ctx, args, true))
            }
        }
    )*};
}

channels!(
    ResolvedChannel,
    TextChannel,
    VoiceChannel,
    Thread,
    ForumChannel,
    CategoryChannel
);
