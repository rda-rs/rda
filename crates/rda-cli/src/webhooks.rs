//! `rda webhooks`: turns the application's webhook events on and off and
//! shows their settings.
//!
//! Webhook events are Discord's outgoing HTTP events (app authorizations,
//! entitlements, lobby and game messages), sent to the application's
//! *Webhook Events URL*. The settings live on the application and are
//! changed with `PATCH /applications/@me`; `rda::webhook_events` serves
//! the endpoint. Arguments are checked here before anything is sent.

use std::ffi::OsString;

use rda_http::api::UpdateApplicationRequest;
use rda_http::client::Http;
use rda_model::application::{
    ApplicationEventWebhooksStatus, ApplicationWebhookEventType, PrivateApplication,
};

use crate::args::Args;
use crate::{EXIT_FAILED, EXIT_OK, EXIT_USAGE, Streams, rest, usage_error};

/// The help text of `rda webhooks`.
pub(crate) const USAGE: &str = "\
Usage: rda webhooks enable --url <URL> [--events <TYPES>]
       rda webhooks disable
       rda webhooks status

Turn the application's webhook events on (with the URL Discord sends them
to and the event types), turn them off, or show the settings. Discord
checks the URL when it is saved: it sends a signed PING that the endpoint
must answer, as rda::webhook_events does.

--events takes a comma-separated list; without it the types already
subscribed are kept. Types:
  APPLICATION_AUTHORIZED, APPLICATION_DEAUTHORIZED, ENTITLEMENT_CREATE,
  ENTITLEMENT_UPDATE, ENTITLEMENT_DELETE, QUEST_USER_ENROLLMENT,
  LOBBY_MESSAGE_CREATE, LOBBY_MESSAGE_UPDATE, LOBBY_MESSAGE_DELETE,
  GAME_DIRECT_MESSAGE_CREATE, GAME_DIRECT_MESSAGE_UPDATE,
  GAME_DIRECT_MESSAGE_DELETE

The token comes from RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN, in the
environment or .env.

Options:
  --url <URL>        The https:// URL of the endpoint (enable)
  --events <TYPES>   The event types to receive (enable)
  -h, --help         Show this help

Exit codes: 0 on success, 1 when it failed or events are disabled by Discord
(status), 2 for a wrong command line.";

// discord: developers/events/webhook-events.mdx, "Event Types".
/// The event types an application can receive as webhook events.
const EVENT_TYPES: [&str; 12] = [
    "APPLICATION_AUTHORIZED",
    "APPLICATION_DEAUTHORIZED",
    "ENTITLEMENT_CREATE",
    "ENTITLEMENT_UPDATE",
    "ENTITLEMENT_DELETE",
    "QUEST_USER_ENROLLMENT",
    "LOBBY_MESSAGE_CREATE",
    "LOBBY_MESSAGE_UPDATE",
    "LOBBY_MESSAGE_DELETE",
    "GAME_DIRECT_MESSAGE_CREATE",
    "GAME_DIRECT_MESSAGE_UPDATE",
    "GAME_DIRECT_MESSAGE_DELETE",
];

/// What to do.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    /// Turn events on for `url`; `events` replaces the subscribed types
    /// when given.
    Enable {
        url: String,
        events: Option<Vec<&'static str>>,
    },
    /// Turn events off, keeping the URL and the types.
    Disable,
    /// Print the settings.
    Status,
}

/// Runs `rda webhooks <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let action = match parse(args) {
        Ok(Some(action)) => action,
        Ok(None) => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    rest::run(streams, async |http, _, streams| {
        execute(&http, &action, streams).await
    })
}

/// Parses the command line; `None` for `--help`.
fn parse(args: &[OsString]) -> Result<Option<Action>, String> {
    let args = Args::parse(args, &[], &["--url", "--events"])?;
    if args.help {
        return Ok(None);
    }
    args.at_most(1)?;
    let command = args.positionals.first().and_then(|arg| arg.to_str());
    let (url, events) = (args.value("--url"), args.value("--events"));
    if command != Some("enable") && (url.is_some() || events.is_some()) {
        return Err("--url and --events are options of `rda webhooks enable`".to_owned());
    }
    match command {
        Some("enable") => {
            let url = check_url(url.ok_or("missing --url <URL>")?)?;
            let events = events.map(parse_events).transpose()?;
            Ok(Some(Action::Enable { url, events }))
        }
        Some("disable") => Ok(Some(Action::Disable)),
        Some("status") => Ok(Some(Action::Status)),
        Some(other) => Err(format!("unknown webhooks command `{other}`")),
        None => Err("missing the webhooks command: enable, disable or status".to_owned()),
    }
}

/// Checks that `url` is an absolute `https://` URL with a host and
/// nothing Discord could not call.
fn check_url(url: &str) -> Result<String, String> {
    // The events carry user data, so they must travel encrypted: a
    // plain-HTTP server belongs behind a proxy that terminates TLS.
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(format!(
            "`{url}` is not an https:// URL; serve the endpoint over HTTPS, for example \
             behind a reverse proxy"
        ));
    };
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    if host.is_empty() || host.contains('@') {
        return Err(format!("`{url}` has no host (or carries a user name)"));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) || url.contains('#') {
        return Err(format!("`{url}` contains spaces or a fragment (`#`)"));
    }
    Ok(url.to_owned())
}

/// Parses a comma-separated list of event types, in any case, with `-`
/// for `_`; drops repeats.
fn parse_events(list: &str) -> Result<Vec<&'static str>, String> {
    let mut events = Vec::new();
    for word in list
        .split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
    {
        let name = word.to_ascii_uppercase().replace('-', "_");
        let Some(known) = EVENT_TYPES.iter().find(|known| **known == name) else {
            return Err(format!(
                "`{word}` is not a webhook event type; use one of {}",
                EVENT_TYPES.join(", ")
            ));
        };
        if !events.contains(known) {
            events.push(*known);
        }
    }
    if events.is_empty() {
        return Err("--events is empty; name at least one event type".to_owned());
    }
    Ok(events)
}

/// Reads the settings, then applies `action`.
async fn execute(http: &Http, action: &Action, streams: &mut Streams<'_>) -> u8 {
    let application = match http.api().get_my_application().await {
        Ok(application) => application,
        Err(error) => {
            let why = rest::unread("the application", &error);
            let _ = writeln!(streams.err, "error: {why}");
            return EXIT_FAILED;
        }
    };
    let body = match action {
        Action::Status => return status(&application, streams),
        Action::Disable => UpdateApplicationRequest::new()
            .event_webhooks_status(ApplicationEventWebhooksStatus::Disabled),
        Action::Enable { url, events } => {
            let events: Vec<ApplicationWebhookEventType> = match events {
                Some(events) => events
                    .iter()
                    .map(|name| ApplicationWebhookEventType::from_value(name))
                    .collect(),
                None => application.event_webhooks_types.clone().unwrap_or_default(),
            };
            if events.is_empty() {
                let _ = writeln!(
                    streams.err,
                    "error: no event types are subscribed yet; choose them with --events, \
                     such as --events ENTITLEMENT_CREATE,ENTITLEMENT_UPDATE"
                );
                return EXIT_USAGE;
            }
            UpdateApplicationRequest::new()
                .event_webhooks_url(url.as_str())
                .event_webhooks_status(ApplicationEventWebhooksStatus::Enabled)
                .event_webhooks_types(events)
        }
    };
    match http.api().update_my_application(body).await {
        Ok(application) => {
            let _ = writeln!(
                streams.out,
                "{}",
                if matches!(action, Action::Disable) {
                    "Webhook events are off."
                } else {
                    "Webhook events are on."
                }
            );
            status(&application, streams);
            EXIT_OK
        }
        Err(error) => {
            let _ = writeln!(streams.err, "{}", rest::failure("the change", &error));
            if matches!(action, Action::Enable { .. })
                && !matches!(error, rda_http::error::HttpError::Transport { .. })
            {
                let _ = writeln!(
                    streams.err,
                    "Discord saves the URL only after the endpoint answered its signed PING: \
                     check that it is reachable, uses the application's public key and \
                     answers with 204."
                );
            }
            EXIT_FAILED
        }
    }
}

/// Prints the webhook event settings of `application`; fails when
/// Discord turned the events off.
fn status(application: &PrivateApplication, streams: &mut Streams<'_>) -> u8 {
    let url = application
        .event_webhooks_url
        .as_deref()
        .unwrap_or("(none)");
    let types = application
        .event_webhooks_types
        .iter()
        .flatten()
        .map(ApplicationWebhookEventType::value)
        .collect::<Vec<_>>();
    // discord: developers/resources/application.mdx, "Application Event
    // Webhook Status" (1 disabled, the default; 2 enabled; 3 disabled by
    // Discord).
    let (state, code) = match application.event_webhooks_status {
        Some(ApplicationEventWebhooksStatus::Enabled) => ("enabled", EXIT_OK),
        Some(ApplicationEventWebhooksStatus::DisabledByDiscord) => {
            ("disabled by Discord", EXIT_FAILED)
        }
        Some(ApplicationEventWebhooksStatus::Disabled) | None => ("disabled", EXIT_OK),
        Some(_) => ("unknown", EXIT_OK),
    };
    let _ = writeln!(
        streams.out,
        "Status: {state}\nURL:    {url}\nEvents: {}",
        if types.is_empty() {
            "(none)".to_owned()
        } else {
            types.join(", ")
        }
    );
    if code == EXIT_FAILED {
        let _ = writeln!(
            streams.out,
            "Discord turned the events off, usually after the endpoint failed to answer. \
             Fix the endpoint, then run `rda webhooks enable --url <URL>`."
        );
    }
    code
}

#[cfg(test)]
mod tests;
