//! The checks: one walk over representative REST endpoints and gateway
//! flows in the test guild.
//!
//! Each check uses RDA's public API the way a bot would (the generated
//! endpoints, the builders and the `rda::ext` helpers), times the call,
//! scans what Discord sent for drift, lists the unknown fields of the REST
//! responses its requests got ([`crate::unknown`]) and records the rate
//! limit buckets of its requests. A check that needs the result of an earlier one is
//! skipped when that one failed. To add a check, add a step to
//! [`Walker::walk`] with [`Walk::check`].

use std::sync::Arc;
use std::time::Duration;

use rda::ext::{ChannelIdExt, GuildIdExt, MessageExt};
use rda_base::time::Clock;
use rda_http::api::RichEmbed;
use rda_http::builders::Reply;
use rda_http::builders::component::{
    Collapsible, CollapsibleItem, Component, Container, MenuItem, OverflowMenu,
};
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::commands::CommandSync;
use rda_model::channel::Channel;
use rda_model::command::CommandSpec;
use rda_model::component::MessageComponent;
use rda_model::id::{ApplicationId, ChannelId, GuildId};
use rda_model::message::Message;

use crate::drift::{Drift, scan};
use crate::gateway::{EVENT_WAIT, Session};
use crate::recorder::{BucketSnapshot, Exchange, Records, add_to_snapshot};
use crate::report::{CheckResult, Outcome, WalkReport, format_wall};
use crate::resume::{self, ResumeCheck};
use crate::unknown::{UnknownField, scan_response};

/// The name of the guild command the command checks overwrite.
pub const COMMAND_NAME: &str = "contract-check";
/// The name of the guild sticker the sticker check uploads and deletes.
const STICKER_NAME: &str = "contract check";
/// Its file: a circle of 320 x 320 pixels.
const STICKER: &[u8] = include_bytes!("sticker.png");

/// Where the checks run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    /// The test guild.
    pub guild: GuildId,
    /// A text channel in the test guild.
    pub channel: ChannelId,
}

/// Runs walks with one REST client.
pub struct Walker {
    http: Http,
    records: Records,
    clock: Arc<dyn Clock>,
    target: Target,
    walks: u64,
    identity: Option<(u64, u64)>,
    /// How long gateway checks wait for an event.
    pub event_wait: Duration,
    /// The resume check, run by the next walk and then cleared: it starts
    /// two extra sessions, so a run does it once.
    pub resume: Option<ResumeCheck>,
}

impl std::fmt::Debug for Walker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Walker")
            .field("target", &self.target)
            .field("walks", &self.walks)
            .finish_non_exhaustive()
    }
}

/// Why a check failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    /// What went wrong.
    pub error: String,
    /// The drift in what Discord had sent by then: often the reason.
    pub drift: Vec<Drift>,
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Self {
            error,
            drift: Vec::new(),
        }
    }
}

/// How a check ends: with its value and the drift it found, or as failed.
pub type Checked<T> = Result<(T, Vec<Drift>), Failure>;

/// The end of a check that has read `value` and found `drift`, and whose
/// expectations came to `verdict`.
fn judged<T>(value: T, drift: Vec<Drift>, verdict: Result<(), String>) -> Checked<T> {
    match verdict {
        Ok(()) => Ok((value, drift)),
        Err(error) => Err(Failure { error, drift }),
    }
}

/// `verdict`, after `remove` has taken away what the check created if it
/// failed: the checks that would do so later are skipped then.
async fn removed_unless<T, E: std::fmt::Display>(
    verdict: Result<(), String>,
    remove: impl IntoFuture<Output = Result<T, E>>,
) -> Result<(), String> {
    let Err(error) = verdict else {
        return Ok(());
    };
    match remove.await {
        Ok(_) => Err(error),
        Err(left) => Err(format!("{error}; and it could not be deleted: {left}")),
    }
}

/// One walk in progress: the results so far.
pub struct Walk {
    clock: Arc<dyn Clock>,
    records: Records,
    results: Vec<CheckResult>,
    buckets: BucketSnapshot,
}

impl std::fmt::Debug for Walk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Walk")
            .field("results", &self.results.len())
            .finish_non_exhaustive()
    }
}

impl Walk {
    /// Runs the check `name`: times `check`, records its requests, lists
    /// the unknown fields of their responses, and keeps its result and its
    /// drift. Returns the check's value when it passed.
    ///
    /// Requests the gateway client sends on its own between checks (such as
    /// `GET /gateway/bot`) are counted in the next check that ends.
    pub async fn check<T>(
        &mut self,
        name: &str,
        check: impl Future<Output = Checked<T>>,
    ) -> Option<T> {
        let start = self.clock.mono();
        let result = check.await;
        let latency_ms = self
            .clock
            .mono()
            .checked_duration_since(start)
            .map_or(0, |latency| {
                u64::try_from(latency.as_millis()).unwrap_or(u64::MAX)
            });
        let exchanges = self.records.drain();
        add_to_snapshot(&mut self.buckets, &exchanges);
        let unknown_fields = unknown_fields(&exchanges);
        let (outcome, error, drift, value) = match result {
            Ok((value, drift)) => (Outcome::Pass, None, drift, Some(value)),
            Err(Failure { error, drift }) => (Outcome::Fail, Some(error), drift, None),
        };
        self.results.push(CheckResult {
            name: name.to_owned(),
            outcome,
            latency_ms,
            error,
            drift,
            unknown_fields,
        });
        value
    }

    /// Records the check `name` as skipped because of `reason`.
    pub fn skip(&mut self, name: &str, reason: &str) {
        self.results.push(CheckResult {
            name: name.to_owned(),
            outcome: Outcome::Skip,
            latency_ms: 0,
            error: Some(reason.to_owned()),
            drift: Vec::new(),
            unknown_fields: Vec::new(),
        });
    }
}

/// The unknown fields of the successful responses among `exchanges`.
///
/// A body that does not parse as its route's model is passed over: the
/// typed call that read it failed as well, and its check says why.
fn unknown_fields(exchanges: &[Exchange]) -> Vec<UnknownField> {
    exchanges
        .iter()
        .filter_map(|exchange| {
            let body = exchange.body.as_ref()?;
            scan_response(&exchange.route, body)?.ok()
        })
        .flatten()
        .collect()
}

/// `value` with the drift found in it.
fn observed<T: std::fmt::Debug>(source: &str, value: T) -> (T, Vec<Drift>) {
    let drift = scan(source, &value);
    (value, drift)
}

/// The ID of a channel in a channel list.
fn channel_id(channel: &Channel) -> Option<ChannelId> {
    match channel {
        Channel::Guild(channel) => Some(channel.id),
        Channel::Thread(thread) => Some(thread.id),
        _ => None,
    }
}

/// Fails with `message` unless `condition` holds.
fn ensure(condition: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if condition { Ok(()) } else { Err(message()) }
}

impl Walker {
    /// A walker for `target` that sends with `http`, whose transport
    /// records into `records`.
    pub fn new(http: Http, records: Records, clock: Arc<dyn Clock>, target: Target) -> Self {
        Self {
            http,
            records,
            clock,
            target,
            walks: 0,
            identity: None,
            event_wait: EVENT_WAIT,
            resume: None,
        }
    }

    /// The bot user's and the application's IDs, once a walk read them;
    /// the report keeps these IDs unredacted.
    pub fn identity(&self) -> Option<(u64, u64)> {
        self.identity
    }

    /// Walks every check once. `session` is the gateway client, if one
    /// runs; without it the gateway checks are skipped.
    pub async fn walk(&mut self, mut session: Option<&mut Session>) -> WalkReport {
        self.walks += 1;
        let index = self.walks;
        let started_wall = self.clock.wall();
        let started = self.clock.mono();
        let mut walk = Walk {
            clock: Arc::clone(&self.clock),
            records: self.records.clone(),
            results: Vec::new(),
            buckets: BucketSnapshot::new(),
        };
        let http = self.http.clone();
        let target = self.target;
        let wait = self.event_wait;

        // Gateway: the session is up, READY and the test guild arrived.
        let mut gateway_up = false;
        match session.as_deref_mut() {
            None => {
                walk.skip("gateway.ready", "no gateway session");
                walk.skip("gateway.guild_create", "no gateway session");
            }
            Some(session) => {
                if let Some(reason) = session.stopped().await {
                    walk.skip("gateway.ready", &reason);
                    walk.skip("gateway.guild_create", &reason);
                } else {
                    gateway_up = walk
                        .check("gateway.ready", async {
                            if session.ready_seen {
                                return Ok(((), Vec::new()));
                            }
                            let waited = session.wait_ready(wait).await;
                            if !waited.found {
                                let reason = session.stopped().await.unwrap_or_else(|| {
                                    format!("no READY within {} s", wait.as_secs())
                                });
                                return Err(reason.into());
                            }
                            Ok(((), waited.drift))
                        })
                        .await
                        .is_some();
                    if gateway_up {
                        walk.check("gateway.guild_create", async {
                            if session.guild_seen {
                                return Ok(((), Vec::new()));
                            }
                            let waited = session.wait_guild(target.guild, wait).await;
                            let verdict = ensure(waited.found, || {
                                format!(
                                    "no GUILD_CREATE for the test guild within {} s",
                                    wait.as_secs()
                                )
                            });
                            judged((), waited.drift, verdict)
                        })
                        .await;
                    } else {
                        walk.skip("gateway.guild_create", "no READY");
                    }
                }
            }
        }

        // REST: who we are and where we are.
        let user = walk
            .check("rest.user.get", async {
                let user = http.api().get_my_user().await.map_err(|e| e.to_string())?;
                Ok(observed("GET /users/@me", user))
            })
            .await;
        let application = walk
            .check("rest.application.get", async {
                let application = http
                    .api()
                    .get_my_application()
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(observed("GET /applications/@me", application))
            })
            .await;
        if let (Some(user), Some(application)) = (&user, &application) {
            self.identity = Some((user.id.get(), application.id.get()));
        }
        walk.check("rest.guild.get", async {
            let guild = http
                .api()
                .get_guild(target.guild)
                .with_counts(true)
                .await
                .map_err(|e| e.to_string())?;
            let verdict = ensure(guild.id == target.guild, || {
                "Discord returned another guild".to_owned()
            });
            judged((), scan("GET /guilds/{guild_id}", &guild), verdict)
        })
        .await;
        walk.check("rest.guild.channels", async {
            let channels = http
                .api()
                .list_guild_channels(target.guild)
                .await
                .map_err(|e| e.to_string())?;
            let verdict = ensure(
                channels
                    .iter()
                    .any(|channel| channel_id(channel) == Some(target.channel)),
                || "the test channel is not in the guild's channel list".to_owned(),
            );
            let drift = scan("GET /guilds/{guild_id}/channels", &channels);
            judged((), drift, verdict)
        })
        .await;

        // REST: a message with an embed, then everything done to it.
        let marker = format!("RDA contract check, walk {index}");
        let message: Option<Message> = walk
            .check("rest.message.create", async {
                let reply = Reply::new().content(marker.clone()).embed(
                    RichEmbed::new()
                        .title("RDA contract check")
                        .description("An embed sent by the contract bot."),
                );
                let message = target
                    .channel
                    .send(&http, reply)
                    .await
                    .map_err(|e| e.to_string())?;
                let drift = scan("POST /channels/{channel_id}/messages", &message);
                let verdict = ensure(message.content.as_str() == marker, || {
                    "the message content came back changed".to_owned()
                })
                .and_then(|()| {
                    ensure(message.embeds.len() == 1, || {
                        format!("expected 1 embed, got {}", message.embeds.len())
                    })
                });
                let verdict = removed_unless(verdict, message.delete(&http)).await;
                judged(message, drift, verdict)
            })
            .await;

        match (&message, session.as_deref_mut()) {
            (Some(message), Some(session)) if gateway_up => {
                walk.check("gateway.message_create", async {
                    let waited = session.wait_message(message.id, wait).await;
                    let verdict = ensure(waited.found, || {
                        format!(
                            "no MESSAGE_CREATE for the test message within {} s",
                            wait.as_secs()
                        )
                    });
                    judged((), waited.drift, verdict)
                })
                .await;
            }
            (None, _) => walk.skip("gateway.message_create", "no test message"),
            _ => walk.skip("gateway.message_create", "no gateway session"),
        }

        const NEEDS_MESSAGE: &[&str] = &[
            "rest.message.edit",
            "rest.reaction.add",
            "rest.reaction.remove",
            "rest.pin.add",
            "rest.pin.list",
            "rest.pin.remove",
            "rest.thread.create",
            "rest.thread.delete",
            "rest.message.delete",
        ];
        if let Some(message) = &message {
            self.message_checks(&mut walk, message).await;
        } else {
            for name in NEEDS_MESSAGE {
                walk.skip(name, "no test message");
            }
        }

        // REST: a file upload and a Components V2 message.
        walk.check("rest.message.file", async {
            let reply = Reply::new()
                .content("RDA contract check: file upload")
                .file(Upload::bytes("contract.txt", "contract check payload\n"));
            let message = target
                .channel
                .send(&http, reply)
                .await
                .map_err(|e| e.to_string())?;
            let drift = scan("POST /channels/{channel_id}/messages (file)", &message);
            let attached = message.attachments.len();
            let deleted = message.delete(&http).await.map_err(|e| e.to_string());
            let verdict = deleted.and_then(|()| {
                ensure(attached == 1, || {
                    format!("expected 1 attachment, got {attached}")
                })
            });
            judged((), drift, verdict)
        })
        .await;
        walk.check("rest.message.components_v2", async {
            let reply = Reply::new().component(Container::new([Component::text(
                "RDA contract check: Components V2",
            )]));
            let message = target
                .channel
                .send(&http, reply)
                .await
                .map_err(|e| e.to_string())?;
            let drift = scan("POST /channels/{channel_id}/messages (V2)", &message);
            let flagged = message
                .flags
                .contains(rda::model::message::MessageFlags::IS_COMPONENTS_V2);
            let components = message.components.len();
            let deleted = message.delete(&http).await.map_err(|e| e.to_string());
            let verdict = deleted.and_then(|()| {
                ensure(flagged, || {
                    "the message lacks the IS_COMPONENTS_V2 flag".to_owned()
                })?;
                ensure(components == 1, || {
                    format!("expected 1 top-level component, got {components}")
                })
            });
            judged((), drift, verdict)
        })
        .await;
        walk.check("rest.message.menus", async {
            let menu = OverflowMenu::new([
                MenuItem::new("First", "contract:first").description("A description"),
                MenuItem::danger("Second", "contract:second"),
            ])
            .group("More", [MenuItem::link("Site", "https://rda.rs")]);
            let details = Collapsible::new([CollapsibleItem::new(
                "Details",
                [Component::text("RDA contract check: collapsible")],
            )
            .expanded()]);
            let reply = Reply::new()
                .component(details)
                .component(Component::row([menu]));
            let message = target
                .channel
                .send(&http, reply)
                .await
                .map_err(|e| e.to_string())?;
            let drift = scan("POST /channels/{channel_id}/messages (menus)", &message);
            let deleted = message.delete(&http).await.map_err(|e| e.to_string());
            let verdict = deleted.and_then(|()| {
                let [
                    MessageComponent::Collapsible(details),
                    MessageComponent::ActionRow(row),
                ] = message.components.as_slice()
                else {
                    return Err(format!(
                        "expected a collapsible and an action row, got {:?}",
                        message.components
                    ));
                };
                ensure(details.items.len() == 1, || {
                    format!("the collapsible came back as {details:?}")
                })?;
                ensure(row.components.len() == 1, || {
                    format!("the menu's row came back as {row:?}")
                })
            });
            judged((), drift, verdict)
        })
        .await;

        // REST: the message search; the first one ever makes Discord build
        // the guild's index, which the helper waits for.
        walk.check("rest.message.search", async {
            let found = target
                .guild
                .search_messages(&http)
                .channels([target.channel])
                .limit(5)
                .await
                .map_err(|e| e.to_string())?;
            Ok(((), scan("GET /guilds/{guild_id}/messages/search", &found)))
        })
        .await;

        // REST: a guild sticker, from a file to its deletion.
        walk.check("rest.sticker", async {
            let sticker = target
                .guild
                .create_sticker(&http, STICKER_NAME, "wave", STICKER)
                .description("An RDA contract check")
                .await
                .map_err(|e| e.to_string())?;
            let mut drift = scan("POST /guilds/{guild_id}/stickers", &sticker);
            let edited = target
                .guild
                .edit_sticker(&http, sticker.id)
                .description("An RDA contract check, edited")
                .await
                .map_err(|e| e.to_string());
            let listed = target
                .guild
                .fetch_stickers(&http)
                .await
                .map_err(|e| e.to_string());
            // Whatever failed: it takes one of the guild's few places.
            let deleted = target
                .guild
                .delete_sticker(&http, sticker.id)
                .await
                .map_err(|e| e.to_string());
            if let Ok(edited) = &edited {
                drift.extend(scan(
                    "PATCH /guilds/{guild_id}/stickers/{sticker_id}",
                    edited,
                ));
            }
            if let Ok(listed) = &listed {
                drift.extend(scan("GET /guilds/{guild_id}/stickers", listed));
            }
            let verdict = deleted.and(edited).and(listed).and_then(|listed| {
                ensure(sticker.name.as_str() == STICKER_NAME, || {
                    format!("the sticker came back as {sticker:?}")
                })?;
                ensure(listed.iter().any(|one| one.id == sticker.id), || {
                    "the sticker is not in the guild's list".to_owned()
                })
            });
            judged((), drift, verdict)
        })
        .await;

        // REST: bulk overwrite the guild's commands and read them back.
        match &application {
            Some(application) => self.command_checks(&mut walk, application.id).await,
            None => {
                for name in [
                    "rest.commands.list",
                    "rest.commands.overwrite",
                    "rest.commands.read_back",
                ] {
                    walk.skip(name, "no application");
                }
            }
        }

        // Gateway: whatever else arrived, such as unknown events.
        if let Some(session) = session {
            walk.check("gateway.events", async { Ok(((), session.drain())) })
                .await;
        }

        // Gateway: a restarted client resumes its saved session.
        if let Some(check) = self.resume.take() {
            let clock = Arc::clone(&self.clock);
            walk.check(resume::CHECK_NAME, async {
                resume::run(&check, &http, &*clock, target, wait)
                    .await
                    .map_err(Failure::from)
            })
            .await;
        }

        let duration_ms = self
            .clock
            .mono()
            .checked_duration_since(started)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        WalkReport {
            index,
            started: format_wall(started_wall),
            duration_ms,
            checks: walk.results,
            buckets: walk.buckets,
        }
    }

    /// The checks on the test message: edit, reactions, pins, a thread,
    /// and finally deleting it.
    async fn message_checks(&self, walk: &mut Walk, message: &Message) {
        let http = &self.http;
        let channel = self.target.channel;
        walk.check("rest.message.edit", async {
            let edited = message
                .edit(http, Reply::new().content("RDA contract check, edited"))
                .await
                .map_err(|e| e.to_string())?;
            let verdict = ensure(
                edited.content.as_str() == "RDA contract check, edited",
                || "the edit did not change the content".to_owned(),
            )
            .and_then(|()| {
                ensure(edited.edited_timestamp.is_some(), || {
                    "the edited message has no edited_timestamp".to_owned()
                })
            });
            let source = "PATCH /channels/{channel_id}/messages/{message_id}";
            judged((), scan(source, &edited), verdict)
        })
        .await;
        // discord: developers/resources/message.mdx, "Create Reaction": a
        // Unicode emoji is sent as itself (URL-encoded by the client).
        let emoji = "\u{2705}";
        let reacted = walk
            .check("rest.reaction.add", async {
                message
                    .react(http, emoji)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(((), Vec::new()))
            })
            .await;
        if reacted.is_some() {
            walk.check("rest.reaction.remove", async {
                message
                    .unreact(http, emoji)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(((), Vec::new()))
            })
            .await;
        } else {
            walk.skip("rest.reaction.remove", "the reaction was not added");
        }
        let pinned = walk
            .check("rest.pin.add", async {
                message.pin(http).await.map_err(|e| e.to_string())?;
                Ok(((), Vec::new()))
            })
            .await;
        if pinned.is_some() {
            walk.check("rest.pin.list", async {
                let pins = http
                    .api()
                    .list_pins(channel)
                    .await
                    .map_err(|e| e.to_string())?;
                let verdict = ensure(
                    pins.items.iter().any(|pin| pin.message.id == message.id),
                    || "the pinned message is not in the pin list".to_owned(),
                );
                let drift = scan("GET /channels/{channel_id}/messages/pins", &pins);
                judged((), drift, verdict)
            })
            .await;
            walk.check("rest.pin.remove", async {
                message.unpin(http).await.map_err(|e| e.to_string())?;
                Ok(((), Vec::new()))
            })
            .await;
        } else {
            walk.skip("rest.pin.list", "the message was not pinned");
            walk.skip("rest.pin.remove", "the message was not pinned");
        }
        let thread = walk
            .check("rest.thread.create", async {
                let thread = message
                    .create_thread(http, "rda-contract-check")
                    .await
                    .map_err(|e| e.to_string())?;
                // discord: developers/resources/channel.mdx, "Start Thread
                // from Message": the thread's ID is the message's ID.
                let verdict = ensure(thread.id.get() == message.id.get(), || {
                    "the thread ID differs from the message ID".to_owned()
                });
                let verdict = removed_unless(verdict, http.api().delete_channel(thread.id)).await;
                let source = "POST /channels/{channel_id}/messages/{message_id}/threads";
                let drift = scan(source, &thread);
                judged(thread, drift, verdict)
            })
            .await;
        match thread {
            Some(thread) => {
                walk.check("rest.thread.delete", async {
                    let deleted = http
                        .api()
                        .delete_channel(thread.id)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(((), scan("DELETE /channels/{channel_id}", &deleted)))
                })
                .await;
            }
            None => walk.skip("rest.thread.delete", "no thread"),
        }
        walk.check("rest.message.delete", async {
            message.delete(http).await.map_err(|e| e.to_string())?;
            Ok(((), Vec::new()))
        })
        .await;
    }

    /// The command checks: list, bulk overwrite with a changed
    /// description (so a PUT is always sent), and read back.
    async fn command_checks(&self, walk: &mut Walk, application: ApplicationId) {
        let http = &self.http;
        let guild = self.target.guild;
        let current = walk
            .check("rest.commands.list", async {
                let commands = http
                    .api()
                    .list_guild_application_commands(application, guild)
                    .await
                    .map_err(|e| e.to_string())?;
                let drift = scan(
                    "GET /applications/{application_id}/guilds/{guild_id}/commands",
                    &commands,
                );
                let description = commands
                    .iter()
                    .find(|command| command.name.as_str() == COMMAND_NAME)
                    .map(|command| command.description.as_str().to_owned());
                Ok((description, drift))
            })
            .await;
        let Some(current) = current else {
            walk.skip(
                "rest.commands.overwrite",
                "the commands could not be listed",
            );
            walk.skip(
                "rest.commands.read_back",
                "the commands could not be listed",
            );
            return;
        };
        // Alternate between two descriptions so every walk changes the
        // command and the sync has to send its bulk overwrite.
        let description = if current.as_deref() == Some("Contract check A") {
            "Contract check B"
        } else {
            "Contract check A"
        };
        let overwritten = walk
            .check("rest.commands.overwrite", async {
                let spec = CommandSpec::slash(COMMAND_NAME, description);
                // Forced: the guild may hold other commands, which the
                // overwrite replaces without tripping the deletion guard.
                let report = http
                    .sync_commands(application, &CommandSync::guild(guild).force(), &[spec])
                    .await
                    .map_err(|e| e.to_string())?;
                ensure(report.changed, || {
                    "the sync sent no bulk overwrite".to_owned()
                })?;
                ensure(
                    report
                        .commands
                        .iter()
                        .any(|command| command.name == COMMAND_NAME),
                    || "the overwrite's answer lacks the command".to_owned(),
                )?;
                Ok(((), Vec::new()))
            })
            .await;
        if overwritten.is_none() {
            walk.skip("rest.commands.read_back", "the overwrite failed");
            return;
        }
        walk.check("rest.commands.read_back", async {
            let commands = http
                .api()
                .list_guild_application_commands(application, guild)
                .await
                .map_err(|e| e.to_string())?;
            let found = commands
                .iter()
                .find(|command| command.name.as_str() == COMMAND_NAME)
                .map(|command| command.description.as_str() == description);
            let verdict = ensure(found == Some(true), || {
                format!("the command does not read back with the description `{description}`")
            });
            let source = "GET /applications/{application_id}/guilds/{guild_id}/commands";
            judged((), scan(source, &commands), verdict)
        })
        .await;
    }
}
