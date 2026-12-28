//! Prefix parameters that name a message, by link or ID, and the
//! message option of slash commands, which reads the same text.
//!
//! A message command only targets messages the user sees. Text can name
//! any message, so the same limits are enforced here: the message must be
//! in the server (or DM) the command was used in, and in a channel the
//! user can read.

use rda_base::rt::BoxFuture;
use rda_model::id::{ChannelId, GuildId, MessageId};
use rda_model::message::Message;
use rda_model::permissions::Permissions;
use rda_model::utils::args::{Args, FromArg as _, MessageLink};

use super::channel::by_id;
use super::param::{ObjectMarker, PrefixParam, arg_error, argument_number};
use crate::error::{Error, Result};
use crate::interaction::ctx::Ctx;
use crate::texts::{self, Value};

/// Where a message argument points: a message link, `channel-message`
/// (the client's "Copy ID" on a message with Shift held) or a message ID
/// in the invoking channel.
// The `channel-message` form is not in Discord's docs; discord.py's
// MessageConverter accepts it as the desktop client's Shift + "Copy ID".
fn message_target(
    text: &str,
    here: ChannelId,
) -> Option<(Option<Option<GuildId>>, ChannelId, MessageId)> {
    if let Some(link) = MessageLink::parse(text) {
        return Some((Some(link.guild_id()), link.channel_id(), link.message_id()));
    }
    if let Some((channel, message)) = text.split_once('-') {
        let channel = ChannelId::from_arg(channel).ok()?;
        let message = MessageId::from_arg(message).ok()?;
        return Some((None, channel, message));
    }
    Some((None, here, MessageId::from_arg(text).ok()?))
}

/// Reads the message `text` names, for the use `ctx`. Only messages of
/// the server (or DM) the command was used in, in a channel the user can
/// read, are found.
pub(crate) async fn read_message(ctx: &Ctx, text: &str, label: &str) -> Result<Option<Message>> {
    let here = ctx.channel_id();
    let Some((linked_guild, channel, id)) = message_target(text, here) else {
        return Ok(None);
    };
    let guild = ctx.guild_id().ok();
    // The reasons name what was given (`label`: an option or argument).
    let refused = |key, english: String| {
        Error::user_text_with(
            key,
            &format!("{label}: {english}"),
            vec![
                ("label", Value::Text(label.to_owned())),
                ("channel", Value::Text(format!("<#{channel}>"))),
                ("input", Value::Text(id.to_string())),
            ],
        )
    };
    let elsewhere = || {
        refused(
            texts::MESSAGE_ELSEWHERE,
            "that message is not in this server; link a message from here.".to_owned(),
        )
    };
    if linked_guild.is_some_and(|linked| linked != guild) {
        return Err(elsewhere());
    }
    let readable = Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY;
    match guild {
        Some(guild) if channel != here => {
            // Another channel: it must be this server's, and the user must
            // be able to read it. When the cache cannot tell, it is not
            // read: the user may not be allowed to see it.
            let Some(target) = by_id(ctx, guild, channel).await? else {
                return Err(elsewhere());
            };
            let granted = target.permissions.ok_or_else(|| {
                refused(
                    texts::MESSAGE_UNCHECKED,
                    format!(
                        "I can't check that you may read <#{channel}> right now; try a message \
                         from this channel."
                    ),
                )
            })?;
            if !granted.contains(Permissions::ADMINISTRATOR) && !granted.contains(readable) {
                return Err(refused(
                    texts::MESSAGE_UNREADABLE,
                    format!("you can't read messages in <#{channel}>."),
                ));
            }
        }
        None if channel != here => return Err(elsewhere()),
        _ => {}
    }
    match ctx.http().api().get_message(channel, id).await {
        Ok(message) => Ok(Some(message)),
        Err(error) => {
            let error = Error::from(error);
            if error.is_not_found() {
                Err(refused(
                    texts::MESSAGE_UNKNOWN,
                    format!("there is no message with the ID `{id}` in <#{channel}>."),
                ))
            } else if error.http_status() == Some(403) {
                Err(refused(
                    texts::MESSAGE_FORBIDDEN,
                    format!(
                        "I can't read messages in <#{channel}>; I need the View Channel and Read \
                         Message History permissions there."
                    ),
                ))
            } else {
                Err(error)
            }
        }
    }
}

/// Reads the next argument as a message; `optional` leaves an argument
/// that names no message for the next parameter.
async fn read_message_arg(
    ctx: &Ctx,
    args: &mut Args<'_>,
    optional: bool,
) -> Result<Option<Message>> {
    const EXPECTED: &str = "a message link or ID";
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
            &format!("Argument {number}: missing {EXPECTED}."),
            vec![
                ("number", argument_number(number)),
                ("expected", Value::Text(EXPECTED.to_owned())),
            ],
        ));
    };
    let text = token.text().to_owned();
    match read_message(ctx, &text, &format!("Argument {number}")).await? {
        Some(message) => Ok(Some(message)),
        None if optional => {
            *args = saved;
            Ok(None)
        }
        None => {
            let shown = text.replace('`', "'");
            Err(Error::user_text_with(
                texts::ARGUMENT_INVALID,
                &format!("Argument {number}: expected {EXPECTED}, got `{shown}`."),
                vec![
                    ("number", argument_number(number)),
                    ("expected", Value::Text(EXPECTED.to_owned())),
                    ("input", Value::Text(shown)),
                ],
            ))
        }
    }
}

impl PrefixParam<ObjectMarker> for Message {
    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        Box::pin(async move {
            read_message_arg(ctx, args, false)
                .await?
                .ok_or_else(|| Error::internal("a required argument read as absent"))
        })
    }
}

impl PrefixParam<ObjectMarker> for Option<Message> {
    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        Box::pin(read_message_arg(ctx, args, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_named_by_link_pair_or_id() {
        let here = ChannelId::new(7).unwrap();
        const GUILD: u64 = 197_038_439_483_310_086;
        const CHANNEL: u64 = 41_771_983_423_143_937;
        const MESSAGE: u64 = 80_351_110_224_678_912;
        let link = format!("https://discord.com/channels/{GUILD}/{CHANNEL}/{MESSAGE}");
        let (guild, channel, message) = message_target(&link, here).unwrap();
        assert_eq!(guild, Some(GuildId::new(GUILD)));
        assert_eq!((channel.get(), message.get()), (CHANNEL, MESSAGE));
        let pair = format!("{CHANNEL}-{MESSAGE}");
        let (guild, channel, message) = message_target(&pair, here).unwrap();
        assert_eq!(
            (guild, channel.get(), message.get()),
            (None, CHANNEL, MESSAGE)
        );
        let (_, channel, message) = message_target(&MESSAGE.to_string(), here).unwrap();
        assert_eq!((channel, message.get()), (here, MESSAGE));
        assert!(message_target("hello", here).is_none());
        assert!(message_target(&format!("a-{MESSAGE}"), here).is_none());
    }
}
