//! Prefix parameters that name Discord objects: users, server members
//! (or either) and roles, read from a mention, an ID or a name.

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::guild::{GuildMember, GuildRole};
use rda_model::id::{GuildId, RoleId, UserId};
use rda_model::user::User;
use rda_model::utils::args::{Args, FromArg as _};

use super::param::{ObjectMarker, PrefixParam, arg_error, argument_number};
use crate::error::{Error, Result};
use crate::interaction::ctx::Ctx;
use crate::interaction::resolved::{Member, UserOrMember};
use crate::texts::{self, Value};

/// How many members one name search asks Discord for. The search matches
/// the start of names, so a short name can match many members; the exact
/// matches are picked from these.
// discord: developers/resources/guild.mdx, "Search Guild Members":
// `limit` is 1 to 1000.
const SEARCH_LIMIT: u64 = 100;

/// An object a prefix parameter can name.
trait Object: Sized + MaybeSend + 'static {
    /// The object's noun, for error messages.
    const NOUN: &'static str;
    /// What the argument should look like, for error messages.
    const EXPECTED: &'static str;
    /// Whether the object exists only in a server.
    const IN_GUILD: bool;

    /// The ID in a mention or a raw ID.
    fn id(text: &str) -> Option<u64>;

    /// The object with the ID `id`; `None` when there is none.
    fn by_id(ctx: &Ctx, id: u64) -> BoxFuture<'_, Result<Option<Self>>>;

    /// The objects named exactly `name`, ignoring case.
    fn by_name<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Vec<Self>>>;
}

/// Reads the next argument as a `T`: by ID for a mention or an ID, else
/// by name. An optional parameter reads as `None` when nothing is left,
/// outside a server for server objects, and when no object has the name
/// (the argument is then left for the next parameter).
async fn read<T: Object>(ctx: &Ctx, args: &mut Args<'_>, optional: bool) -> Result<Option<T>> {
    if T::IN_GUILD && ctx.origin().message().is_some_and(|m| m.guild_id.is_none()) {
        return if optional {
            Ok(None)
        } else {
            ctx.guild_id().map(|_| None)
        };
    }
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
    if let Some(id) = T::id(&text) {
        return match T::by_id(ctx, id).await? {
            Some(found) => Ok(Some(found)),
            None => Err(Error::user_text_with(
                texts::ARGUMENT_NOT_FOUND,
                &format!(
                    "Argument {number}: there is no {} with the ID `{id}` here.",
                    T::NOUN
                ),
                vec![
                    ("number", argument_number(number)),
                    ("input", Value::Text(id.to_string())),
                ],
            )),
        };
    }
    let mut found = T::by_name(ctx, &text).await?;
    // Shown inside backticks: a backtick in the name would end them.
    let shown = text.replace('`', "'");
    match found.len() {
        1 => Ok(found.pop()),
        0 if optional => {
            *args = saved;
            Ok(None)
        }
        0 => Err(Error::user_text_with(
            texts::ARGUMENT_NOT_FOUND,
            &format!(
                "Argument {number}: expected {}, got `{shown}`, and no {} has that name.",
                T::EXPECTED,
                T::NOUN
            ),
            vec![
                ("number", argument_number(number)),
                ("input", Value::Text(shown.to_string())),
            ],
        )),
        many => Err(Error::user_text_with(
            texts::ARGUMENT_AMBIGUOUS,
            &format!(
                "Argument {number}: {many} {}s are named `{shown}`; use a mention or an ID.",
                T::NOUN
            ),
            vec![
                ("number", argument_number(number)),
                ("input", Value::Text(shown.to_string())),
                ("count", argument_number(many)),
            ],
        )),
    }
}

/// The name in `text`, which can be written like a mention: `@alex` stays
/// text when the user did not pick the name from the list.
fn without_at(text: &str) -> &str {
    text.strip_prefix('@').unwrap_or(text)
}

/// Whether `text` names something called `name`, ignoring case. A name can
/// start with an `@` of its own, as that of the `@everyone` role does.
fn is_name(name: &str, text: &str) -> bool {
    let name = name.to_lowercase();
    name == text.to_lowercase() || name == without_at(text).to_lowercase()
}

/// Whether `user`, whose nickname in the server is `nick`, is named
/// `text`: their username, display name or nickname, ignoring case.
fn named(user: &User, nick: Option<&str>, text: &str) -> bool {
    [
        Some(user.username.as_str()),
        user.global_name.as_deref(),
        nick,
    ]
    .into_iter()
    .flatten()
    .any(|candidate| is_name(candidate, text))
}

/// The members of `guild` named `name`, from Discord's member search.
async fn search(ctx: &Ctx, guild: GuildId, name: &str) -> Result<Vec<GuildMember>> {
    let query = without_at(name);
    if query.is_empty() {
        return Ok(Vec::new());
    }
    // discord: developers/resources/guild.mdx, "Search Guild Members":
    // matches usernames and nicknames that start with the query.
    let found = ctx
        .http()
        .api()
        .search_guild_members(guild, query)
        .limit(SEARCH_LIMIT)
        .await?;
    Ok(found
        .into_iter()
        .filter(|member| named(&member.user, member.nick.as_deref(), name))
        .collect())
}

/// `None` for a 404, the error for anything else.
fn found<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.is_not_found() => Ok(None),
        Err(error) => Err(error),
    }
}

/// A fetched member of `guild_id` as the [`Member`] an interaction carries:
/// the same membership fields, without permissions.
fn to_member(guild_id: GuildId, found: GuildMember) -> Result<Member> {
    let mut json = rda_model::json::to_vec(&found)
        .map_err(|error| Error::internal(format!("a member could not be copied: {error}")))?;
    let member = rda_model::json::from_slice(&mut json)
        .map_err(|error| Error::internal(format!("a member could not be copied: {error}")))?;
    Ok(Member {
        guild_id,
        user: found.user,
        member,
        permissions: None,
    })
}

impl Object for User {
    const NOUN: &'static str = "user";
    const EXPECTED: &'static str = "a user mention, ID or name";
    const IN_GUILD: bool = false;

    fn id(text: &str) -> Option<u64> {
        UserId::from_arg(text).ok().map(UserId::get)
    }

    fn by_id(ctx: &Ctx, id: u64) -> BoxFuture<'_, Result<Option<Self>>> {
        Box::pin(async move {
            let Some(id) = UserId::new(id) else {
                return Ok(None);
            };
            if id == ctx.user_id() {
                return Ok(Some(ctx.user().clone()));
            }
            let cache = crate::interaction::ctx::cache_from(ctx.states()).ok();
            if let Some(user) = cache.and_then(|cache| cache.user(id)) {
                return Ok(Some((*user).clone()));
            }
            found(ctx.http().api().get_user(id).await.map_err(Error::from))
        })
    }

    /// In a server, its members with the name; in a DM, the author if
    /// they have it.
    fn by_name<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Vec<Self>>> {
        Box::pin(async move {
            match ctx.guild_id() {
                Ok(guild) => Ok(search(ctx, guild, name)
                    .await?
                    .into_iter()
                    .map(|member| member.user)
                    .collect()),
                Err(_) => Ok(named(ctx.user(), None, name)
                    .then(|| ctx.user().clone())
                    .into_iter()
                    .collect()),
            }
        })
    }
}

impl Object for Member {
    const NOUN: &'static str = "member";
    const EXPECTED: &'static str = "a member mention, ID or name";
    const IN_GUILD: bool = true;

    fn id(text: &str) -> Option<u64> {
        User::id(text)
    }

    fn by_id(ctx: &Ctx, id: u64) -> BoxFuture<'_, Result<Option<Self>>> {
        Box::pin(async move {
            let guild = ctx.guild_id()?;
            let Some(id) = UserId::new(id) else {
                return Ok(None);
            };
            if id == ctx.user_id()
                && let Ok(member) = ctx.member()
            {
                return Ok(Some(member.clone()));
            }
            let fetched = ctx.http().api().get_guild_member(guild, id).await;
            found(fetched.map_err(Error::from))?
                .map(|member| to_member(guild, member))
                .transpose()
        })
    }

    fn by_name<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Vec<Self>>> {
        Box::pin(async move {
            let guild = ctx.guild_id()?;
            search(ctx, guild, name)
                .await?
                .into_iter()
                .map(|member| to_member(guild, member))
                .collect()
        })
    }
}

impl Object for UserOrMember {
    const NOUN: &'static str = User::NOUN;
    const EXPECTED: &'static str = User::EXPECTED;
    const IN_GUILD: bool = false;

    fn id(text: &str) -> Option<u64> {
        User::id(text)
    }

    fn by_id(ctx: &Ctx, id: u64) -> BoxFuture<'_, Result<Option<Self>>> {
        Box::pin(async move {
            if ctx.guild_id().is_ok()
                && let Some(member) = Member::by_id(ctx, id).await?
            {
                return Ok(Some(member.into()));
            }
            Ok(User::by_id(ctx, id).await?.map(Self::user))
        })
    }

    fn by_name<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Vec<Self>>> {
        Box::pin(async move {
            if ctx.guild_id().is_ok() {
                let members = Member::by_name(ctx, name).await?;
                return Ok(members.into_iter().map(Self::from).collect());
            }
            let users = User::by_name(ctx, name).await?;
            Ok(users.into_iter().map(Self::user).collect())
        })
    }
}

impl Object for GuildRole {
    const NOUN: &'static str = "role";
    const EXPECTED: &'static str = "a role mention, ID or name";
    const IN_GUILD: bool = true;

    fn id(text: &str) -> Option<u64> {
        RoleId::from_arg(text).ok().map(RoleId::get)
    }

    fn by_id(ctx: &Ctx, id: u64) -> BoxFuture<'_, Result<Option<Self>>> {
        Box::pin(async move {
            let guild = ctx.guild_id()?;
            let Some(id) = RoleId::new(id) else {
                return Ok(None);
            };
            Ok(found(ctx.resolve().role(guild, id).await)?.map(|role| (*role).clone()))
        })
    }

    /// From the cache when it has the server, else from Discord.
    fn by_name<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Vec<Self>>> {
        Box::pin(async move {
            let guild = ctx.guild_id()?;
            // A guild that waits to be loaded again has no roles, or old ones.
            let cached = crate::interaction::ctx::cache_from(ctx.states())
                .ok()
                .and_then(|cache| cache.guild(guild))
                .filter(|cached| cached.state().has_structure());
            let roles: Vec<GuildRole> = match cached {
                Some(cached) => cached
                    .structure()
                    .roles()
                    .map(|role| (**role).clone())
                    .collect(),
                None => ctx.http().api().list_guild_roles(guild).await?,
            };
            Ok(roles
                .into_iter()
                .filter(|role| is_name(&role.name, name))
                .collect())
        })
    }
}

macro_rules! objects {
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

objects!(User, Member, UserOrMember, GuildRole);

#[cfg(test)]
mod tests {
    use super::*;

    fn user(username: &str, global_name: Option<&str>) -> User {
        let global = global_name.map_or("null".to_owned(), |name| format!("\"{name}\""));
        let mut json = format!(
            r#"{{"id": "80351110224678912", "username": "{username}", "discriminator": "0",
                "avatar": null, "global_name": {global}}}"#
        )
        .into_bytes();
        rda_model::json::from_slice(&mut json).unwrap()
    }

    #[test]
    fn names_match_any_name_ignoring_case() {
        let alex = user("alex", Some("Älex Müller"));
        assert!(named(&alex, None, "ALEX"));
        assert!(named(&alex, None, "älex müller"));
        assert!(named(&alex, Some("Mod Alex"), "mod alex"));
        assert!(!named(&alex, None, "ale"));
        assert!(!named(&alex, Some("Mod"), "alex2"));
    }

    #[test]
    fn a_name_can_be_written_like_a_mention() {
        let alex = user("alex", None);
        assert!(named(&alex, None, "@Alex"));
        assert!(named(&alex, Some("@boss"), "@boss"));
        assert!(!named(&alex, None, "@"));
        assert!(!named(&alex, None, "@@alex"));
        assert!(is_name("@everyone", "@everyone"));
        assert!(is_name("Moderator", "@moderator"));
        assert!(!is_name("@everyone", "everyone"));
    }
}
