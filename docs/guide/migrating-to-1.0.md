# Migrating to 1.0

RDA 1.0 freezes the API: from then on, code that compiles against a 1.x
release keeps compiling with every later 1.x release (see
[Versions and stability](stability.md)). Before the freeze, a round of
breaking changes cleaned up names, made types ready to grow and moved the
REST endpoints into their own namespace. This guide lists every change
that needs an edit in a bot written against the 0.x API, grouped by area,
with the code before and after.

Most of the work is mechanical: the compiler finds every place, and the
changes below say what to write instead. Behaviour changes that do not
show up as compile errors are listed in
[Behaviour changes](#behaviour-changes); read them before you deploy.

> This page collects the breaking changes made on the way to 1.0. The
> ones listed so far were made on the `main` branch before the 0.1
> release, for code written against an earlier state of it; code started
> on 0.1 needs none of them.

## Checklist

1. Workers on a source of your own: wrap it in `Broker::custom(..)`;
   `rda-redis`'s `broker` and `rda-gateway`'s `conformance` features are
   now `unstable-broker` and `unstable-conformance`
   ([Cargo features](#cargo-features)).
2. Update all RDA crates together: `cargo update -p rda` (every `rda-*`
   crate shares the version).
3. Add `.api()` before every REST endpoint call:
   `http.api().create_message(..)` ([REST endpoints](#rest-endpoints)).
4. Replace `Option<Message>` handling after `ctx.reply(..)` with the
   returned `ReplyHandle` ([Replies](#replies)).
5. Rename `rda::interaction::Interaction` to `IncomingInteraction`, and
   handle `Ctx::interaction()` returning an `Option`
   ([Contexts](#contexts-and-interactions)).
6. Port Views to the typed shape, best with `#[view]`
   ([Views](#views)).
7. Replace raw message flag numbers with `MessageFlags`, raw colors with
   `Color`, and `MessageAllowedMentionsRequest` with `AllowedMentions`
   ([Builders](#messages-and-builders)).
8. Use `plugin_fn` for closure plugins, and import `Config` from
   `rda::config` ([Client setup](#client-setup)).
9. Apply the [renames](#renamed-items).
10. Add `..` to patterns and use constructors for the types that became
    `#[non_exhaustive]` ([Non-exhaustive types](#non-exhaustive-types)).
11. Read [Behaviour changes](#behaviour-changes) and
    [Stored data](#stored-data-and-deployments), then deploy.

## Cargo features

The worker features of `rda`, `broker`, `nats` and `kafka`, keep their
names and are stable: `rda::broker` follows the semver promise. The
features of the lower-level crates that expose the gateway's event source
API carry the `unstable-` prefix, so it is visible in your `Cargo.toml`
that they are outside the promise:

| Crate | Before | After |
|---|---|---|
| `rda-redis` | `broker` | `unstable-broker` |
| `rda-gateway` | `conformance` | `unstable-conformance` |

`unstable-event-source` and `rda-test`'s `replay` keep their names.

`ClientBuilder::source` takes the sources of `rda::broker::Broker`
(`Broker::redis`, `Broker::nats`, `Broker::kafka`). An event source of
your own goes through `Broker::custom` (feature `unstable-event-source`):

```rust,ignore
// Before
Client::builder(token).source(my_source)
// After
Client::builder(token).source(Broker::custom(my_source))
```

`rda-nats` and `rda-kafka` no longer re-export the gateway's log types
(`LogBroker`, `LogConsumer`, `PartitionLog`, ...); import them from
`rda_gateway::source::log` (feature `unstable-event-source`).

`http-mode` no longer turns on `gateway`. The command and component
framework moved to a new `framework` feature, which `gateway`, `http-mode`
and the defaults all enable, so existing feature sets keep compiling. A bot
that only receives interactions over HTTP can now drop the gateway client:

```toml
rda = { version = "1", default-features = false, features = ["http-mode", "tls-aws-lc"] }
```

Without `gateway`, event handlers, prefix commands, tasks, jobs,
collectors and awaited modals are not compiled; add `gateway` back if the
bot uses them.

## REST endpoints

Every Discord REST operation moved from `Http` to the `Api` view returned
by `Http::api()`. Add `.api()` before the call:

```rust,ignore
// Before
let message = http
    .create_message(channel, MessageCreateRequest::new().content("Hello!"))
    .await?;

// After
let message = http
    .api()
    .create_message(channel, MessageCreateRequest::new().content("Hello!"))
    .await?;
```

This covers the generated and the hand-written operations, including
`create_interaction_response`, the original response and followup methods,
`list_skus`, `bulk_update_guild_roles`, `bulk_update_guild_channels` and
`update_application_role_connections_metadata`. `Http` keeps its
configuration, `request` and `raw`, and the helpers that make several
requests (the pagers such as `channel_messages`, `sync_commands`,
`create_test_entitlement`). `Api` borrows the client and costs nothing to
create; the requests it returns borrow the client, not the view, so they
can still be stored and awaited later.

## Replies

`Ctx::reply`, `Ctx::followup`, `ComponentCtx::update`, `ModalCtx::update`
and `ErrorCtx::reply` return a `ReplyBuilder`. Chain the reply's options on
it and await it; awaiting gives a `ReplyHandle` instead of
`Option<Message>` (and instead of `()` for `ErrorCtx::reply`). A `Reply`
value is still accepted, so code that only awaited a reply does not
change.

```rust,ignore
// Before
ctx.reply(Reply::new().content("Saved.").ephemeral()).await?;
let Some(message) = ctx.reply("Counting...").await? else {
    return Ok(());
};
// ... edit or delete it through `message` and the REST client

// After: the old form still works, the chained form is shorter
ctx.reply(Reply::new().content("Saved.").ephemeral()).await?;
ctx.reply("Saved.").ephemeral().await?;

let handle = ctx.reply("Counting...").await?;
handle.edit("Done.").await?;          // edits the original response
let message = handle.message().await?; // fetched if Discord did not send it
handle.followup("One more thing").await?;
handle.delete().await?;
```

The handle knows the 15 minute lifetime of the interaction token: after
it, a public reply is edited with the bot token, and an ephemeral one
fails with `ResponseError::TokenExpired`. `Responder::reply`,
`Responder::followup`, `Responder::update`, `Ctx::reply_view` and
`Ctx::reply_persistent_view` return a `ReplyHandle` too. Prefix commands
get the same handle.

`MessageCreate::reply` (from `MessageExt`) takes the same chained options:
`msg.reply("x").file(upload).await?`.

## Contexts and interactions

`rda::interaction::Interaction`, the received interaction with its
responder, is now `IncomingInteraction`, so it no longer shares its name
with the data type `rda::model::interaction::Interaction`:

```rust,ignore
// Before
use rda::interaction::Interaction;
fn log(interaction: &Interaction) { /* ... */ }

// After
use rda::interaction::IncomingInteraction;
fn log(interaction: &IncomingInteraction) { /* ... */ }
```

`Ctx::interaction` returns `Option<&IncomingInteraction>`: `None` when a
command with a prefix form runs from a message. It replaces
`Ctx::try_interaction`. `Ctx::into_interaction` returns
`Result<IncomingInteraction, Ctx>`. `ComponentCtx`, `ModalCtx` and
`AutocompleteCtx` always have an interaction and return it directly.

```rust,ignore
// Before
let id = ctx.interaction().core.id;

// After
let interaction = ctx.interaction().ok_or_else(Error::needs_interaction)?;
let id = interaction.core.id;
```

`Error::needs_interaction` answers the user if a slash-only command is
ever reached from a message.

Other context changes:

| Before | After |
|---|---|
| `ctx.check_cooldown(&cooldown)?` | `ctx.check_cooldown(&cooldown).await?` (it can count shared cooldowns in the store) |
| `ctx.locale()` returned the raw tag | returns `Option<&Locale>`; `Locale::value()` gives the tag, unknown tags are `Locale::Unknown` |
| `ctx.guild_locale()` | same as `locale()` |
| `ErrorCtx::interaction()`, `ErrorCtx::responder()` | return `Option` (`None` for a prefix command use); `ErrorCtx::reply` answers either kind, `ErrorCtx::message` gives the invoking message |
| `RequiredPermissions::sku` | `RequiredPermissions::skus()`, an iterator: a command can require its own SKU and its groups' |
| `Resolved::get` | typed lookups: `user`, `member`, `role`, `channel`, `message`, `attachment`; `Resolved::new` takes a `ResolvedData` |
| `ResolvedChannel::raw` | removed; `app_permissions` and `last_pin_timestamp` are fields now |

The new `rda::context` traits (`Context`, `InteractionContext`,
`CanOpenModal`) let one helper take any handler context; see their
documentation.

### Views

`View` and `PersistentView` share one shape: actions are typed, get a
`ComponentCtx` and return `Result`, and an error goes to the error
handlers. `PersistentView` now only adds `NAME`, `VERSION`,
`STATE_IN_KV`, `REMOVE_ON_EXPIRY` and `ttl` to a `View`. The shortest
port is `#[view]`; a hand-written View changes like this:

```rust,ignore
// Before
impl PersistentView for Counter {
    const NAME: &'static str = "counter";
    fn render(&self, ui: &mut Ui) {
        ui.buttons([("+1", "inc")]);
    }
    fn on_action<'a>(
        &'a mut self,
        action: &'a str,
        interaction: &'a IncomingInteraction,
    ) -> BoxFuture<'a, rda::Result> {
        if action == "inc" {
            self.count += 1;
        }
        Box::pin(async { Ok(()) })
    }
}

// After
#[derive(ViewAction)]
enum Action {
    Inc,
}

impl View for Counter {
    type Action = Action;
    fn render(&self, ui: &mut Ui<Self>) {
        ui.button("+1", Action::Inc);
    }
    async fn on_action(&mut self, ctx: ComponentCtx, action: Action) -> Result {
        match action {
            Action::Inc => self.count += 1,
        }
        Ok(())
    }
}

impl PersistentView for Counter {
    const NAME: &'static str = "counter";
}
```

`type Action = String` keeps string actions. `Views::open` and
`Ctx::open_view` return `Result`, and `Ui::custom_id` takes `&mut self`.
Old persistent messages keep working when the action texts stay the
same (`#[derive(ViewAction)]` uses the variant name in `snake_case`).

## Messages and builders

### Message flags

Flags are a typed bit set, `MessageFlags` (in the prelude and
`rda::model::message`), instead of `i64`. `Reply::flags`,
`ReplyBuilder::flags`, the `flags` fields of `Message` and the gateway
`MessageCreate` and the `flags` setters of the request bodies use it. The
constants `rda::builders::EPHEMERAL` and `IS_COMPONENTS_V2` are removed.

```rust,ignore
// Before
let reply = Reply::new().content("x").flags(4);
if message.flags & 32 != 0 { /* has a thread */ }

// After
let reply = Reply::new().content("x").flags(MessageFlags::SUPPRESS_EMBEDS);
if message.flags.contains(MessageFlags::HAS_THREAD) { /* has a thread */ }
```

`MessageFlags::from_bits_retain(raw)` and `.bits()` convert raw values.
Use `.ephemeral()` rather than the `EPHEMERAL` flag.

### Colors and allowed mentions

`Container::accent_color` and `Embed::color` (`RichEmbed::color`) take
`impl Into<Color>`: a `Color` constant or a `u32`. `Reply::mentions`,
`Reply::default_mentions` and `ClientBuilder::allowed_mentions` take an
`AllowedMentions` instead of the generated `MessageAllowedMentionsRequest`.

```rust,ignore
// Before
let embed = Embed::new().title("Status").color(0x5865F2_i64);
let reply = Reply::new()
    .content(text)
    .mentions(MessageAllowedMentionsRequest::new().parse(vec![]));

// After
use rda::builders::AllowedMentions;

let embed = Embed::new().title("Status").color(Color::BLURPLE);
let embed = Embed::new().title("Status").color(0x5865F2_u32); // also fine
let reply = Reply::new()
    .content(text)
    .mentions(AllowedMentions::none().users([user]));
```

### Select menus

The select menu constructors name the menu's kind, and the range has two
setters:

```rust,ignore
// Before
let menu = Select::strings("color", options).values(1, 2);

// After
let menu = Select::string("color").options(options).min(1).max(2);
```

`Select::users`, `Select::roles`, `Select::mentionables` and
`Select::channels` build the other kinds; `Select::option` adds one
choice.

### Typed request unions

Fields that Discord defines as one of several shapes are typed in the
generated request bodies instead of taking a `RawValue`. Component lists
take `rda::builders::component::Component`, modal components
`rda::builders::modal::ModalComponent`; command options use
`api::ApplicationCommandOptionRequest` and `api::SubcommandOptionRequest`,
auto moderation actions `api::AutoModerationActionRequest`. Each union has
a `Raw(RawValue)` variant for shapes RDA has no type for, and setters take
anything that converts into the union, so passing a `Component` or a
builder keeps working. Request `nonce` fields take
`rda::model::message::Nonce`.

### Switches without an argument

Settings that are off by default and can only be turned on take no
argument:

| Before | After |
|---|---|
| `HttpBuilder::strict_accessibility(true)` | `HttpBuilder::strict_accessibility()` |
| `SessionStartGate::allow_mass_identify(true)` | `SessionStartGate::allow_mass_identify()` |
| `NodeConfig::secure(true)` (`rda-lavalink`) | `NodeConfig::secure()` |
| `VoiceBuilder::receive(true)` (`rda-voice`) | `VoiceBuilder::receive()` |

Drop the call where you passed `false`. Where the value is decided at
runtime, use the `_if` variant that every such switch has:
`HttpBuilder::strict_accessibility_if(enabled)` turns it on when
`enabled` is true. Settings that are on by default keep their `bool`.

The permission preflight is now on by default: remove
`ClientBuilder::preflight()` / `preflight_if(..)` calls, and write
`.preflight(false)` where it should stay off.

## Client setup

Closures are no longer plugins through `plugin`; add them with
`plugin_fn` (on `ClientBuilder` and on `App` inside a plugin):

```rust,ignore
// Before
Client::builder(token).plugin(|app: &mut App| {
    app.intents(Intents::GUILD_MESSAGES);
    Ok(())
});

// After
Client::builder(token).plugin_fn(|app: &mut App| {
    app.intents(Intents::GUILD_MESSAGES);
    Ok(())
});
```

A type that implements `Plugin` needs only `build` (and optionally
`name`).

`ClientBuilder::jobs` and `ClientBuilder::tasks` (and the new `App::jobs`
and `App::tasks`) take `#[job]` and `#[task]` functions directly, alone or
in a tuple, as well as a registry. Later calls and plugins **add** to what
was given before instead of replacing it:

```rust,ignore
// Before
builder
    .jobs(Jobs::new(store.clone()).register(remind).register(cleanup))
    .tasks(Tasks::new().register(sweep).register(report));

// After
builder
    .store(store)
    .jobs((remind, cleanup))
    .tasks((sweep, report));
```

A `Jobs` or `Tasks` registry is still accepted. Jobs given as functions
are saved in the bot's store (`ClientBuilder::store`, before or after
`jobs`); `build()` reports a missing store. If you called `jobs` or
`tasks` twice on purpose to replace a registry, call it once.

Prelude changes:

- `Config` and `ConfigWatch` left the prelude, because the names clash with
  a bot's own configuration type: `use rda::config::{Config, ConfigWatch};`.
- `millis` is removed: use `ms`, which is the same function, also in
  duration expressions of macro attributes (`cooldown = ms(1500)`).
- New in the prelude: `ErrorCtx`, `TaskCtx`, `JobCtx`, `Job`, `Flow`
  (feature `flows`), `GuildConfig`, `GuildState`, `View`, `Ui`, `ViewAction`,
  `view`, `action`, `PersistentView` (feature `gateway`), `Embed`,
  `Upload`, `TextInput`, `Attachment`, `Channel`, `Guild`, `Emoji`,
  `Color`, `Timestamp`, `MessageFlags` and the `rda::context` traits. If a
  glob import of the prelude now clashes with a type of your own, import
  yours by name: a named import wins over a glob.

## Events

- `PresenceUpdate` is an update event like `GuildUpdate`: it has `old`
  (the cached presence, when presences are cached) and `new` instead of
  `payload()` and `into_payload()`. Fields still read through `Deref`.
- `Entitlement::user_id` is an `Option`: an entitlement granted to a guild
  may come without a user.

## Renamed items

| Before | After |
|---|---|
| `rda::interaction::Interaction` | `rda::interaction::IncomingInteraction` |
| `rda::model::guild::Permissions` (Discord's `PermissionsResponse`) | `rda::model::guild::PermissionsResponse` |
| `rda::model::utils::args::Token` | `rda::model::utils::args::ArgToken` |
| `rda_gateway::dispatch::EventParseError` | `rda_gateway::dispatch::DispatchParseError` |
| `rda::client::CommandError` (`rda_gateway::shard::outbound::CommandError`) | `rda::client::GatewayCommandError` |
| `rda::interaction::cooldown::Scope` | `rda::interaction::cooldown::CooldownScope` |
| `rda::tasks::Scope` | `rda::tasks::TaskScope` |
| `rda::tasks::Misfire` | `rda::tasks::TaskMisfire` |
| `Select::strings(id, options)` | `Select::string(id).options(options)` |
| `Select::values(min, max)` | `Select::min(min).max(max)` |
| `CheckboxGroup::values(min, max)` | `CheckboxGroup::min(min).max(max)` |
| `FileUpload::files(min, max)` | `FileUpload::min(min).max(max)` |
| `TextInput::length(min, max)` | `TextInput::min_length(min).max_length(max)` |
| `ClientBuilder::plugin(closure)` | `ClientBuilder::plugin_fn(closure)` |
| `Ctx::try_interaction()` | `Ctx::interaction()` |
| `RequiredPermissions::sku()` | `RequiredPermissions::skus()` |
| `rda_base::time::millis` (also in the prelude) | `rda_base::time::ms` (also in the prelude) |
| `FatalReason::ReconnectBudgetExhausted` | removed, see [Behaviour changes](#behaviour-changes) |
| `rda::builders::EPHEMERAL`, `IS_COMPONENTS_V2` | `MessageFlags::EPHEMERAL`, `MessageFlags::IS_COMPONENTS_V2` |

## Non-exhaustive types

More public types are `#[non_exhaustive]`, so later releases can add
fields and variants without breaking you. Outside RDA you can no longer
build them with a struct literal or match them without `..`:

```rust,ignore
// Before
let Suggestion { name, value } = suggestion;
match target {
    OverwriteTarget::Role(id) => {}
    OverwriteTarget::Member(id) => {}
}

// After
let Suggestion { name, value, .. } = suggestion;
match target {
    OverwriteTarget::Role(id) => {}
    OverwriteTarget::Member(id) => {}
    _ => {}
}
```

The affected types:

- `rda::event::{ChannelHidden, ChannelRevealed}`,
  `rda::interaction::autocomplete::Suggestion`,
  `rda::interaction::command::{Focused, OptionError}`,
  `rda::helpers::overwrites::OverwriteTarget`, `rda::plugin::Toggle`.
- `rda_base::time::ClockJump` (use `ClockJump::new`),
  `rda_cache::EventPosition`, `rda_gateway::pipeline::budget::BudgetFull`,
  `rda_rt::timer::Deadline`.
- `rda_http`: `commands::RegisteredCommand` (`RegisteredCommand::new`),
  `route::RouteKey` (`RouteKey::new`), `ratelimit::TooMany`
  (`TooMany::new`), `client::Body` (`Body::new`),
  `monetization::EntitlementOwner`.
- `rda_model`: `command::CommandError`, `sku_lock::SkuLockError`.
- `rda_lavalink::model::filters`: `Timescale`, `Oscillation`, `Rotation`,
  `ChannelMix`, `LowPass` and `Karaoke`, each with a `new` constructor
  (`Timescale::new(1.2, 1.2, 1.0)`); `Timescale` and `ChannelMix`
  implement `Default`.
- `rda_test::bot::Response` and
  `rda_gateway::source::conformance::TestConsumer` (`TestConsumer::new`).

**Store backend authors:** the records `rda_store` hands to and takes from
backends are `#[non_exhaustive]`: `KvEntry`, `Lease`, `NewJob`,
`ClaimedJob`, `JobInfo`, `DeadJob`, `Retry`, `AttemptError`, `JobPriority`,
`JobState` and `Enqueued`. Build them with `KvEntry::new`, `Lease::new`,
`ClaimedJob::new`, `JobInfo::new`, `DeadJob::new` and `AttemptError::new`
and their setters. `Expect` stays exhaustive.

## Sealed traits and hidden hooks

`rda::event::Event`, `rda::interaction::ctx::Entry` and
`rda::interaction::resolved::FileTypes` are sealed: they work as bounds
(`fn f<E: Event>()`), and `Event::KINDS` and `Event::from_dispatch` stay
public, but they cannot be implemented outside RDA.
`rda::event::ClientSignal` is no longer public. The context traits in
`rda::context` are sealed too.

Helpers that only the macros call (`subcommand_at`, `split_custom_id`,
`submitted_text`, `UserError`, `Client::serve`,
`rda_http::request::{parse_json, join, segment}` and similar) moved to
`rda::__private`, which is not part of the API. If you called one of them
by hand, use the public API it supports instead, or open an issue
describing what you need.

## Behaviour changes

These compile without changes but behave differently:

- **Reconnect budget.** A shard whose connection keeps failing the same
  way (the same failure five times in ten minutes, or an unknown close
  code three times) no longer stops for good. It logs an error, stays
  offline for 30 minutes and starts over with a new session. Watch the
  new `rda_gateway_reconnect_budget_exhausted_total{shard}` counter, the
  `ShardEvent::ReconnectBudgetExhausted { retry_after }` event or the
  `RdaReconnectBudgetExhausted` Prometheus rule instead of waiting for
  `Client::run` to fail. Close codes no retry can fix (4004, 4010 to 4014)
  and a used-up session start limit still stop the shard, and now end
  `Client::run` with an error whose `culprit` says whose fault it is.
- **Autocomplete runs the command's cheap checks** (required permissions,
  `owners_only`, `requires_sku`, `check` functions) before the completer;
  a user who may not run the command gets an empty list.
- **Prefix commands honour command permission overwrites** set in Server
  Settings > Integrations. `PrefixConfig::command_permissions(false)`
  turns this off.
- **Entitlement reconciliation** runs hourly by default for
  `EntitlementEvents` attached to a client; turn it off with
  `no_reconciliation`.
- **OAuth2 redirects** without an `iss` parameter are refused by
  `Redirect::verify` with `RedirectError::MissingIssuer`;
  `Redirect::allow_missing_issuer` accepts them, for apps behind a proxy
  that strips it.
- **Metrics:** the `queue` label of the job metrics is the job queue's
  name (`default`) instead of the store queue (`rda:jobs`). Update
  dashboards that filter on it.
- **`rda-test`:** `FakeGateway::accept` skips a connection whose WebSocket
  handshake fails and waits for the next one.

## Stored data and deployments

- **`LocalStore`** files use format version 3. A file written by an
  earlier version is refused with an error naming both versions, and is
  left unchanged. There is no migration: start from a new file; whatever
  the old file held, such as pending jobs, is not carried over.
- **Split deployments** (`rda-proxy gateway` with workers, unstable):
  `RedisBroker::publish` returns the stream entry IDs, workers no longer
  apply an external `READY` to their guild list, and the proxy resumes a
  saved session only together with its cache snapshot, so its first start
  after the upgrade identifies. Upgrade the proxy and the workers together.

## Coming from another library

This page is about upgrading an RDA bot. To port a bot written with
discord.js, discord.py, Serenity or Poise, read
[Coming from another library](coming-from.md): it maps their concepts to
RDA's.
