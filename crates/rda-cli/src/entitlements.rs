//! `rda entitlements test`: creates and deletes test entitlements, so a
//! developer can try premium features without buying the SKU.
//!
//! A test entitlement makes Discord act as though a user or guild owns
//! the SKU, without an end date, until it is deleted. Only test
//! entitlements can be deleted this way.

use std::ffi::OsString;

use rda_http::api::CreateEntitlementRequestData;
use rda_http::client::Http;
use rda_model::id::{ApplicationId, Id, UserId};
use rda_model::monetization::EntitlementOwnerType;

use crate::args::Args;
use crate::config::parse_id;
use crate::{EXIT_FAILED, EXIT_OK, Streams, rest, usage_error};

/// The help text of `rda entitlements`.
pub(crate) const USAGE: &str = "\
Usage: rda entitlements test --sku <ID> (--user <ID|@me> | --guild <ID>)
       rda entitlements test --delete <ENTITLEMENT_ID>

Create a test entitlement: Discord acts as though the user or guild owns
the SKU, with no end date, until the entitlement is deleted. Reload the
Discord client to see the change. --user @me is the application's owner
(the team owner for a team application). --delete removes a test
entitlement; others cannot be deleted.

The token comes from RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN, in the
environment or .env; the application from RDA_APPLICATION_ID or the token.

Options:
  --sku <ID>        The SKU to grant
  --user <ID|@me>   Grant it to this user
  --guild <ID>      Grant it to this guild
  --delete <ID>     Delete this test entitlement instead
  -h, --help        Show this help

Exit codes: 0 on success, 1 when the request failed, 2 for usage
or setup errors.";

/// What to do.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    /// Grant `sku` to `owner`.
    Create { sku: u64, owner: Owner },
    /// Delete the test entitlement with this ID.
    Delete(u64),
}

/// Who gets a test entitlement.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Owner {
    /// The application's owner.
    Me,
    /// This user.
    User(u64),
    /// This guild.
    Guild(u64),
}

/// Runs `rda entitlements <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let action = match parse(args) {
        Ok(Some(action)) => action,
        Ok(None) => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    rest::run(streams, async |http, application, streams| {
        execute(&http, application, &action, streams).await
    })
}

/// Parses the command line; `None` for `--help`.
fn parse(args: &[OsString]) -> Result<Option<Action>, String> {
    let args = Args::parse(args, &[], &["--sku", "--user", "--guild", "--delete"])?;
    if args.help {
        return Ok(None);
    }
    args.at_most(1)?;
    match args.positionals.first().and_then(|arg| arg.to_str()) {
        Some("test") => {}
        Some(other) => return Err(format!("unknown entitlements command `{other}`")),
        None => return Err("missing the entitlements command: test".to_owned()),
    }
    let (sku, user, guild) = (
        args.value("--sku"),
        args.value("--user"),
        args.value("--guild"),
    );
    if let Some(id) = args.value("--delete") {
        if sku.is_some() || user.is_some() || guild.is_some() {
            return Err("--delete takes no --sku, --user or --guild".to_owned());
        }
        return Ok(Some(Action::Delete(parse_id("--delete", id)?)));
    }
    let sku = parse_id("--sku", sku.ok_or("missing --sku <ID>")?)?;
    let owner = match (user, guild) {
        (Some(_), Some(_)) => return Err("give either --user or --guild, not both".to_owned()),
        (Some("@me"), None) => Owner::Me,
        (Some(id), None) => Owner::User(parse_id("--user", id)?),
        (None, Some(id)) => Owner::Guild(parse_id("--guild", id)?),
        (None, None) => return Err("missing --user <ID|@me> or --guild <ID>".to_owned()),
    };
    Ok(Some(Action::Create { sku, owner }))
}

/// Sends the request for `action`.
async fn execute(
    http: &Http,
    application: ApplicationId,
    action: &Action,
    streams: &mut Streams<'_>,
) -> u8 {
    let result = match action {
        Action::Delete(id) => {
            let Some(id) = Id::new(*id) else {
                let _ = writeln!(streams.err, "error: --delete: not an ID");
                return EXIT_FAILED;
            };
            http.api()
                .delete_entitlement(application, id)
                .await
                .map(|()| format!("Deleted the test entitlement {id}."))
        }
        Action::Create { sku, owner } => {
            let (owner_id, owner_type) = match owner {
                Owner::Me => match application_owner(http).await {
                    Ok(user) => (user.get(), EntitlementOwnerType::User),
                    Err(message) => {
                        let _ = writeln!(streams.err, "error: {message}");
                        return EXIT_FAILED;
                    }
                },
                Owner::User(id) => (*id, EntitlementOwnerType::User),
                Owner::Guild(id) => (*id, EntitlementOwnerType::Guild),
            };
            let (Some(owner_id), Some(sku_id)) = (Id::new(owner_id), Id::new(*sku)) else {
                let _ = writeln!(streams.err, "error: an ID is zero");
                return EXIT_FAILED;
            };
            // discord: resources/entitlement.mdx, "Create Test
            // Entitlement": owner_type 1 is a guild, 2 a user; a guild ID
            // goes in owner_id too.
            let body = CreateEntitlementRequestData::new(owner_id, owner_type, sku_id);
            http.api()
                .create_entitlement(application, body)
                .await
                .map(|entitlement| {
                    format!(
                        "Created the test entitlement {} for SKU {sku}. Delete it with \
                         `rda entitlements test --delete {}`.",
                        entitlement.id, entitlement.id
                    )
                })
        }
    };
    match result {
        Ok(message) => {
            let _ = writeln!(streams.out, "{message}");
            EXIT_OK
        }
        Err(error) => {
            let _ = writeln!(streams.err, "{}", rest::failure("the request", &error));
            EXIT_FAILED
        }
    }
}

/// The application's owner: the team owner for a team application.
async fn application_owner(http: &Http) -> Result<UserId, String> {
    let application = http
        .api()
        .get_my_application()
        .await
        .map_err(|error| format!("cannot read the application's owner: {error}"))?;
    match (application.team, application.owner) {
        (Some(team), _) => Ok(team.owner_user_id),
        (None, Some(owner)) => Ok(owner.id),
        (None, None) => Err(
            "Discord did not say who owns the application; name the user with --user".to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rda_http::route::Method;
    use rda_http::transport::TransportErrorKind;
    use rda_model::secret::Token;
    use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
    use rda_test::mock::{MockDiscord, MockResponse};

    use super::*;

    const ENTITLEMENTS: &str = "/applications/{application_id}/entitlements";
    const ENTITLEMENT: &str = "/applications/{application_id}/entitlements/{entitlement_id}";
    // discord: resources/entitlement.mdx, "Entitlement Object" (a test
    // entitlement is type 4, TEST_MODE_PURCHASE, without dates).
    const CREATED: &str = r#"{"id": "55", "sku_id": "20", "application_id": "1",
        "user_id": "7", "type": 4, "deleted": false}"#;
    const APPLICATION: &str = r#"{"id": "1", "name": "Bot", "description": "", "flags": 0,
        "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
        "owner": {"id": "7", "username": "o", "discriminator": "0"},
        "approximate_guild_count": 1, "approximate_user_install_count": 0,
        "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
        "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
        "event_webhooks_status": 1}"#;

    fn action(args: &[&str]) -> Result<Option<Action>, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&args)
    }

    fn execute_against(discord: &MockDiscord, action: &Action) -> (u8, String, String) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = runtime.block_on(async {
            let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
                .transport(discord.transport())
                .build(
                    &TokioRuntime::new(TaskTracker::new()),
                    Arc::new(RealClock::new()),
                )
                .unwrap();
            let mut streams = Streams {
                out: &mut out,
                err: &mut err,
            };
            execute(&http, ApplicationId::new(1).unwrap(), action, &mut streams).await
        });
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn a_failed_connection_is_not_a_refusal() {
        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Delete,
            ENTITLEMENT,
            MockResponse::transport_error(TransportErrorKind::Connect),
        );
        let (code, _, err) = execute_against(&discord, &Action::Delete(55));
        assert_eq!(code, EXIT_FAILED);
        assert!(!err.contains("refused"), "{err}");
        assert!(err.contains("could not reach Discord"), "{err}");
    }

    #[test]
    fn the_command_line_is_parsed() {
        assert_eq!(
            action(&["test", "--sku", "20", "--user", "@me"]).unwrap(),
            Some(Action::Create {
                sku: 20,
                owner: Owner::Me
            })
        );
        assert_eq!(
            action(&["test", "--sku", "20", "--guild", "9"]).unwrap(),
            Some(Action::Create {
                sku: 20,
                owner: Owner::Guild(9)
            })
        );
        assert_eq!(
            action(&["test", "--delete", "55"]).unwrap(),
            Some(Action::Delete(55))
        );
        assert_eq!(action(&["--help"]).unwrap(), None);
        for wrong in [
            &[][..],
            &["grant"],
            &["test"],
            &["test", "--sku", "20"],
            &["test", "--sku", "20", "--user", "1", "--guild", "2"],
            &["test", "--delete", "55", "--sku", "20"],
            &["test", "--sku", "pro", "--user", "@me"],
        ] {
            assert!(action(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_test_entitlement_for_the_owner_is_created() {
        let discord = MockDiscord::new();
        discord.respond(
            Method::Get,
            "/applications/@me",
            MockResponse::json(200, APPLICATION),
        );
        discord.respond(Method::Post, ENTITLEMENTS, MockResponse::json(200, CREATED));
        let create = Action::Create {
            sku: 20,
            owner: Owner::Me,
        };
        let (code, out, err) = execute_against(&discord, &create);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("test entitlement 55"), "{out}");
        let posts = discord.calls_to(Method::Post, ENTITLEMENTS);
        let body: serde_json::Value = serde_json::from_slice(&posts[0].body).unwrap();
        assert_eq!(body["owner_id"], "7");
        assert_eq!(body["owner_type"], 2);
        assert_eq!(body["sku_id"], "20");
    }

    #[test]
    fn a_guild_entitlement_and_a_delete() {
        let discord = MockDiscord::new();
        discord.respond(Method::Post, ENTITLEMENTS, MockResponse::json(200, CREATED));
        discord.respond(Method::Delete, ENTITLEMENT, MockResponse::no_content());
        let guild = Action::Create {
            sku: 20,
            owner: Owner::Guild(9),
        };
        assert_eq!(execute_against(&discord, &guild).0, EXIT_OK);
        let body: serde_json::Value =
            serde_json::from_slice(&discord.calls_to(Method::Post, ENTITLEMENTS)[0].body).unwrap();
        assert_eq!(body["owner_type"], 1);
        assert_eq!(body["owner_id"], "9");
        let (code, out, _) = execute_against(&discord, &Action::Delete(55));
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("Deleted the test entitlement 55"), "{out}");
    }

    #[test]
    fn a_refusal_is_reported() {
        let discord = MockDiscord::new();
        // discord: topics/opcodes-and-status-codes.mdx, "JSON Error
        // Codes" (10029 is an unknown entitlement).
        discord.respond(
            Method::Delete,
            ENTITLEMENT,
            MockResponse::error(404, 10_029, "Unknown entitlement"),
        );
        let (code, _, err) = execute_against(&discord, &Action::Delete(55));
        assert_eq!(code, EXIT_FAILED);
        assert!(err.contains("refused"), "{err}");
    }
}
