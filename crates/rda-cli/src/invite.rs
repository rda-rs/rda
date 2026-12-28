//! `rda invite`: prints the bot's invite link.
//!
//! With `--from-commands` the link asks for exactly the permissions the
//! bot's commands declare with `bot_permissions` (read from the bot's
//! command manifest), so the bot is added with the least privilege its
//! commands need. A command's `default_member_permissions` is not added:
//! it says which members may see the command, not what the bot needs,
//! and adding it would hand the bot moderation rights just because a
//! command is meant for moderators.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use rda_http::client::Http;
use rda_http::oauth::AuthorizationUrl;
use rda_model::id::{ApplicationId, GuildId};
use rda_model::permissions::Permissions;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

use crate::args::Args;
use crate::commands::manifest::Commands;
use crate::config::{self, Settings};
use crate::perms;
use crate::{EXIT_FAILED, EXIT_OK, Streams, usage_error};

/// The help text of `rda invite`.
pub(crate) const USAGE: &str = "\
Usage: rda invite [OPTIONS]

Prints the link that adds the bot to a server: the bot scope, which
includes applications.commands, and the permissions to ask for.

Options:
  --from-commands        Ask for the permissions the bot's commands declare
                         (bot_permissions); the bot is built and run to read
                         them, or see --from
  --permissions <LIST>   Also ask for these: names (BAN_MEMBERS,
                         \"Manage Roles\") separated by commas, or a value
  --guild <ID>           Preselect this server
  --client-id <ID>       The application ID [default: RDA_APPLICATION_ID,
                         else asked from Discord with the bot token]
  --from <FILE>          Read the commands from a saved manifest; implies
                         --from-commands
  --exec <PATH>          Read the commands from this bot binary instead of
                         building one; implies --from-commands
  --bin <NAME>           The bot's binary, if the package has several
  --package <NAME>       The bot's package, in a workspace
  --release              Build the bot in release mode
  -h, --help             Show this help

Exit codes: 0 when the link was printed, 1 when the commands or the
application cannot be read, 2 for a wrong command line.";

/// Runs `rda invite <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let args = match Args::parse(
        args,
        &["--from-commands", "--release"],
        &[
            "--permissions",
            "--guild",
            "--client-id",
            "--from",
            "--exec",
            "--bin",
            "--package",
        ],
    ) {
        Ok(args) => args,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    if args.help {
        let _ = writeln!(streams.out, "{USAGE}");
        return EXIT_OK;
    }
    if let Err(message) = args.at_most(0) {
        return usage_error(streams, USAGE, &message);
    }
    let options = match parse(&args) {
        Ok(options) => options,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    match link(&options) {
        Ok(text) => {
            let _ = write!(streams.out, "{text}");
            EXIT_OK
        }
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            EXIT_FAILED
        }
    }
}

/// The parsed options.
struct Options {
    permissions: Permissions,
    guild: Option<GuildId>,
    client_id: Option<ApplicationId>,
    /// Where to read the commands whose permissions the link asks for.
    commands: Option<Commands>,
}

/// Reads the options.
fn parse(args: &Args) -> Result<Options, String> {
    let commands = Commands::from_args(args)?;
    let id = |option: &str| {
        let id = args.value(option).map(|id| config::parse_id(option, id));
        id.transpose()
    };
    Ok(Options {
        permissions: args
            .value("--permissions")
            .map(parse_permissions)
            .transpose()?
            .unwrap_or_else(Permissions::empty),
        guild: id("--guild")?.and_then(GuildId::new),
        client_id: match id("--client-id")? {
            Some(id) => Some(ApplicationId::new(id).ok_or("--client-id: not an ID")?),
            None => None,
        },
        commands: (args.flag("--from-commands")
            || args.value("--from").is_some()
            || args.value("--exec").is_some())
        .then_some(commands),
    })
}

/// Builds the link and its explanation.
fn link(options: &Options) -> Result<String, String> {
    let settings = Settings::load(Path::new("."))?;
    let declared = match &options.commands {
        Some(commands) => Some(commands.load(settings.file_vars())?.bot_permissions.ok_or(
            "a commands.lock file does not record bot permissions; use the bot's manifest \
             (leave out --from to read it from the bot)",
        )?),
        None => None,
    };
    let client_id = match options.client_id {
        Some(id) => id,
        None => match settings.application_id()? {
            Some(id) => id,
            None => fetch_application_id(&settings)?,
        },
    };
    let permissions = declared.unwrap_or_else(Permissions::empty) | options.permissions;
    render(client_id, permissions, declared.is_some(), options.guild)
}

/// Parses `--permissions`: a value, or names separated by commas.
fn parse_permissions(text: &str) -> Result<Permissions, String> {
    if text.trim().starts_with(|c: char| c.is_ascii_digit()) {
        return perms::parse_value(text);
    }
    text.split(',')
        .filter(|name| !name.trim().is_empty())
        .try_fold(Permissions::empty(), |all, name| {
            Ok(all | perms::lookup(name)?)
        })
}

/// The link and a list of what it asks for.
fn render(
    client_id: ApplicationId,
    permissions: Permissions,
    from_commands: bool,
    guild: Option<GuildId>,
) -> Result<String, String> {
    let mut url = AuthorizationUrl::bot(client_id).permissions(permissions);
    if let Some(guild) = guild {
        url = url.guild(guild);
    }
    let url = url.build().map_err(|error| error.to_string())?;
    let mut out = format!("{url}\n");
    if permissions.is_empty() {
        out.push_str(if from_commands {
            "\nThe commands declare no bot permissions, so the link asks for none.\n"
        } else {
            "\nThe link asks for no permissions; add --from-commands or --permissions.\n"
        });
    } else {
        out.push_str("\nIt asks for:\n");
        out.push_str(&perms::describe(permissions));
    }
    Ok(out)
}

/// Asks Discord for the application ID with the bot token.
fn fetch_application_id(settings: &Settings) -> Result<ApplicationId, String> {
    let token = settings.token().map_err(|message| {
        format!("{message}; or give the application ID with --client-id or RDA_APPLICATION_ID")
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the async runtime: {error}"))?;
    runtime.block_on(async {
        let tasks = TaskTracker::new();
        let (http, _limiter) = Http::builder(token)
            .build(
                &TokioRuntime::new(tasks.clone()),
                Arc::new(RealClock::new()),
            )
            .map_err(|error| format!("cannot create the HTTP client: {error}"))?;
        let application =
            http.api().get_my_application().await.map_err(|error| {
                format!("cannot read the application (is the token right?): {error}")
            });
        tasks.cancellation().cancel();
        Ok(application?.id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_lists_and_values() {
        assert_eq!(
            parse_permissions("BAN_MEMBERS, Manage Roles").unwrap(),
            Permissions::BAN_MEMBERS | Permissions::MANAGE_ROLES
        );
        assert_eq!(parse_permissions("8").unwrap(), Permissions::ADMINISTRATOR);
        assert!(
            parse_permissions("ban")
                .unwrap_err()
                .contains("did you mean BAN_MEMBERS")
        );
    }

    #[test]
    fn the_link_and_its_explanation() {
        let client = ApplicationId::new(157730590492196864).unwrap();
        let text = render(
            client,
            Permissions::BAN_MEMBERS | Permissions::SEND_MESSAGES,
            true,
            GuildId::new(5),
        )
        .unwrap();
        let (url, rest) = text.split_once('\n').unwrap();
        assert!(
            url.starts_with("https://discord.com/oauth2/authorize?client_id=157730590492196864"),
            "{url}"
        );
        assert!(url.contains("scope=bot"), "{url}");
        let bits = (Permissions::BAN_MEMBERS | Permissions::SEND_MESSAGES).bits();
        assert!(url.contains(&format!("permissions={bits}")), "{url}");
        assert!(url.contains("guild_id=5"), "{url}");
        assert!(
            rest.contains("BAN_MEMBERS") && rest.contains("Send Messages"),
            "{rest}"
        );

        let none = render(client, Permissions::empty(), true, None).unwrap();
        assert!(none.contains("declare no bot permissions"), "{none}");
        let plain = render(client, Permissions::empty(), false, None).unwrap();
        assert!(plain.contains("add --from-commands"), "{plain}");
    }
}
