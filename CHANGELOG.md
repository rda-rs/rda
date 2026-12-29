# Changelog

All notable changes to RDA are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
All crates in the workspace share one version and one changelog.

## [Unreleased]

### Breaking

What to change in your code. Most bots that use commands, buttons and forms
need none of it.

- **IDs know what they belong to.** About 60 fields and arguments that were a
  `GenericId` are a `StickerId`, `CommandId`, `EntitlementId` and so on:
  remove the `.cast()` there. New are `JoinRequestId`,
  `ScheduledEventExceptionId`, `OnboardingPromptId` and
  `OnboardingPromptOptionId`. A `GenericId` is left only where the kind
  depends on something else, such as the target of an audit log entry.
- **A message is 1 KB instead of 12 KB.** Its large parts that most messages
  do not have are in a `Box`: `referenced_message`, `interaction_metadata`,
  `interaction`, `thread`, `poll`, `application`, `resolved`, `call`, `actor`,
  `purchase_notification`, `role_subscription_data` and `shared_client_theme`.
  Reading them stays the same (`if let Some(poll) = &message.poll`); write
  `as_deref()` instead of `as_ref()` for an `Option<&Poll>`. The same goes for
  the `application` of an attachment, the `member` of a thread, the targets
  and the event of an invite, and the `user_rsvp` of a scheduled event.
- **`flags` fields are typed sets**: `member.flags.contains(MemberFlags::..)`
  instead of `member.flag_set()` or a number. `.bits()` gives the number.
  Users and applications, whose flags come in two fields, have `all_flags()`.
  Setters that took a number take the set. New sets are `ContentScanFlags`
  (with `ContentScanMetadata::is_flagged`), `UnfurledMediaFlags` and
  `LobbyMemberFlags`. `Capabilities::flags` is an `ApplicationFlags`.
- **Fields with named values are enums**: `MessageEmbed::kind` (`EmbedType`),
  `Activity::status_display_type`, `VoiceChannelEffectSend::animation_type`,
  `WidgetMember::status` and `ApplicationIdentity::provider_type`.
- **`new` of a request body no longer asks for a value Discord fixes**:
  `BlockMessageAction::new()`,
  `ApplicationCommandStringOption::new("reason", "Why")`.
- Lists of IDs are taken as IDs: `sku_ids` of `list_entitlements`,
  `include_roles` of both prune requests, `role_ids` and `target_user_ids` of
  `CreateGuildInviteRequest`. The `description` of
  `UpdateApplicationRequest` is a text.
- **One name for each thing.** Gone are `EditMember::nick` and `clear_nick`
  (use `nickname`), `EmbedImage::alt` (`description`),
  `MessageBuilder::push_strike`, `push_codeblock` and `quote`
  (`push_strikethrough`, `push_code_block`, `push_quote`). `nick` of a member
  who is added with an OAuth2 token is `nickname`.
- `Reply::attach_files` is `Reply::files`, like `embeds` and `components`; the
  files attached so far are in `attached_files()`.
- `ephemeral()` of a confirmation and of a paginator takes no value, as on a
  reply. Use `ephemeral_if(..)` for a condition.
- `AuditQuery::new(guild, actions)` finds entries with any target;
  `.for_target(id)` asks for one.
- `wait_for_modal` starts to wait when it is called, not when its future is
  awaited, so nothing is missed in between.
- `ModalField` has one `read`, which gets the label of the input.
- `VoiceShardSender::update_voice_state` takes a `VoiceStateRequest` (now in
  `rda::model::gateway::voice`, with public fields).
- The extension traits (`ChannelIdExt`, `MessageExt`, `OrUser` …) can only be
  implemented by RDA; implement `AsMessage` to give a type of your own the
  methods of a message. `ImageHash`, `ChoiceValue`, `Nonce` and
  `paginate::Bound` can get more variants, so a `match` on them needs a `_`
  arm. The refused color of `InvalidRoleColor` is in `value()`.
- `rda::executor` and `InteractionWorker` with its settings are no longer
  public: they are the inside of the client. The default limits of event
  handlers are in `rda::client`.
- **An edited message does not run its command twice.** With edit tracking,
  a prefix command that already ran runs again only with the new key
  `rerun_on_edit` on `#[command(prefix)]` or its `#[group(prefix)]`, for
  commands that show something. Before, `!pay 50` corrected to `!pay 60` paid
  both. A command that could not run before the edit still runs, and
  `Ctx::is_rerun` tells a command that it ran for an earlier text of the
  message.
- **`App::middleware` of a plugin covers its own event handlers**, as it does
  for commands and buttons. Before, a plugin that dropped an event kept it
  from every other plugin. Add a middleware for the whole bot with
  `ClientBuilder::middleware`.
- `#[derive(Choice)]` also implements `FromArg` and `IdSegment` and adds
  `CHOICES`, `select_option()` and `select_options()`. Remove your own if you
  wrote them by hand.
- The `handler` label of the metrics has the whole command: `tag add` instead
  of `tag` for each subcommand of `tag`.
- `Component::ActionRow` and `Component::TextDisplay` hold the new types
  `ActionRow` and `TextDisplay`, which have an `id` like every other
  component. `Component::row` and `Component::text` work as before.
- `name` and `desc` on a menu command (`user_menu`, `message_menu`) are an
  error. They were ignored.
- `get_guild_scheduled_event_user_counts` and `get_guild_widget_png` have
  setters for their query parameters.
- **Colors are a `Color`** instead of a number or hex text, wherever Discord
  sends one: embeds, containers, roles, users, super reactions and shared
  client themes. Remove `color_value()`, `accent_color_value()`,
  `burst_color_values()` and `color_values()`. The `color` and the
  `primary_color` of a role are `None` for a role without a color. In the raw
  requests, the setters of a role's colors take a `Color`, or a `u32`.
- **Times are a `Timestamp`** instead of a number of seconds or milliseconds:
  `TypingStart::timestamp`, `Activity::created_at`, `start` and `end` of
  `ActivityTimestamps`, `voice_start_time` and
  `ProvisionalToken::expires_at_s`. Remove `started_at()`, `created_time()`,
  `start_time()`, `end_time()` and `voice_started_at()`.
- **The language of a translation is a `Locale`**: write
  `.name_localization(Locale::De, "bannen")`, or `Locale::from_value(tag)` for
  a tag from a file. The macros still take the tag. The
  `name_localizations` and `description_localizations` Discord sends have
  `Locale` keys, and `Locale` can be sorted.
- The numeric `id` of a component is a `u32` where it is read, as in the
  builders.
- The maps of `ResolvedObjects` on a message have `ChannelId`, `UserId` and
  `RoleId` keys, the nicknames of a new group message `UserId` keys, and the
  counts of `ScheduledEventUserCount` `ScheduledEventExceptionId` keys.
- `Ready::shard` is `Option<[u32; 2]>`, `RateLimited::opcode` a `u32`,
  `ProvisionalToken::scopes` a list of `OAuth2Scope`, and the `locale` of the
  OpenID Connect user info a `Locale`.
- These can be missing and are an `Option`: `UserPii::locale` and
  `mfa_enabled`, `UnfurledMedia::id`, `ExternalConnectionIntegration::user`,
  `GuildInvite::guild_id`, `GuildChannelLocation::guild_id`. Old integrations
  of Twitch and YouTube without a user no longer make the list of all
  integrations fail.
- `update_lobby_message_external_moderation_metadata` and
  `update_user_message_external_moderation_metadata` take the metadata, a
  `BTreeMap<Str, Str>`. They had no argument for it and sent nothing.
- The roles and channels of a guild template have a `PlaceholderId` in place
  of a number or a `ChannelId`, and their overwrites are
  `GuildTemplateOverwrite`s. These IDs only mean something inside the
  template.
- More fields and arguments have the type they stand for:
  - The answer of a poll is a `u32` everywhere: in `PollAnswer`, a vote event,
    `PollWinner`, the cache, `answer_voters` and `poll_voters`. Passing the
    answer of an event on no longer needs a cast.
  - `integration_types_config` has `ApplicationIntegrationType` as its keys.
  - The IDs of a Twitch or YouTube integration and of a connected account's
    integrations are `IntegrationId`s, `OAuth2GetOpenIdConnectUserInfo::sub`
    is a `UserId`, and the files of `ModalComponent::FileUpload` are
    `AttachmentId`s (`ModalComponent::values` no longer has them).
  - `ActivityParty::size` is `[u32; 2]`; `home_header` and the `asset` of an
    avatar decoration are `ImageHash`es, which `CdnUrl::avatar_decoration`
    takes.
  - `CommandOption::channel_types` takes `ChannelType`s.
  - `RoleColors` is made of `Color`s: `solid` and `gradient` cannot fail, and
    `primary` is `None` for a role without a color. `InvalidRoleColor` and
    `RoleColors::MAX` are gone.
- The emoji of an onboarding option and the stickers of a
  `GuildWithCounts` are optional, as Discord may leave them out.
- Clearer names: `MessageApplication` (was
  `BasicApplicationResponseWithBot`), `ComputedPermissions`
  (`PermissionsResponse`), `SubscriptionStatus`
  (`SubscriptionResponseStatusType`), `BaseTheme`
  (`MessageShareCustomUserThemeBaseTheme`) and
  `ProvisionalToken::expires_at` (`expires_at_s`). Reading a guild's
  onboarding gives a `GuildOnboarding`, like changing it; `UserGuildOnboarding`
  is gone.
- `emoji(..)` of welcome channels and soundboard sounds takes
  everything a reaction does: a standard emoji, an `EmojiId`, or a custom
  emoji as text. It replaces `custom_emoji(..)`: write
  `.emoji(emoji_id)` or `.emoji((emoji_id, "name"))`. So does
  `default_reaction(..)` of a new or edited channel, which took a request
  type.
- The same goes for the emoji of buttons, select options, menu items,
  onboarding options and poll answers: `emoji(..)` and `answer_with_emoji(..)`
  take `impl Into<ReactionEmoji>`, and `custom_emoji(..)` and `AnswerEmoji`
  are gone. Write `.emoji(&emoji)` or
  `.emoji(ReactionEmoji::custom(id, "name").animated())`. A `ReactionEmoji`
  knows whether it `is_animated()`.
- `Http::reaction_users` and the reaction endpoints of
  `Http::api` take `impl Into<ReactionEmoji>` in place of text in the form
  `name:id`.
- Query parameters that are IDs name what they stand for, as in
  `list_messages(..).before(MessageId)`. They took the ID of anything.
  `search_threads(..).tag(..)` takes `TagId`s.
- Lists in request types take plain items instead of
  `Some(item)`: `roles`, `users`, `parse`, `available_tags`, autocomplete
  `choices` and others.
- Request types: `features` takes `GuildFeature`, the default of
  a `ColorPicker` a `Color`, the colors of a shared client theme a list of
  `Color`, and `RichEmbed::kind` an `EmbedType`.
- `RegisteredCommand::kind` and `NormalizedCommand::kind()` are
  an `ApplicationCommandType` instead of a number.
- The scopes in `HttpError::MissingScope` and
  `AuthorizationUrlError` are `OAuth2Scope`s instead of text.
- **Languages are a `Locale`** in `Locales` (`new`, `from_dir`, `add`, `get`,
  `message`, `translate`, `default_locale`, `locales`), its errors,
  `CommandSpec::localized` and the tools for tests. Text such as `"de"` still
  works where a language is given; `Locales::message` takes `ctx.locale()` as
  it is.
- **The webhook events are typed**: `WebhookEvent::kind` is an
  `ApplicationWebhookEventType`, which `WebhookEvents::on_error` gets too,
  every `timestamp` an `Option<Timestamp>`, the scopes of
  `ApplicationAuthorized` are `OAuth2Scope`s and its `guild` is a `Guild`. The
  `flags` of a `GameMessage` are `MessageFlags` and its `metadata` a map of
  texts.
- **Times you read are a `Timestamp`** instead of a `Wall`, so
  they can be shown with `relative()`: `QueuedJob::due_at`, `DeadJob::died_at`,
  `DrainReport::next_due`, `TaskControl::next_run`, `TaskCtx::scheduled_for`,
  `ScheduledCtx::scheduled_at`, `Cron::next_after`, the start of a recording
  and the argument of `Jobs::retry_all_dead`. `to_wall()` gives the old type.
  So do `expires_at()` of a `TokenGrant` and `expires_at()` and `issued_at()`
  of a `SignedUrl`. What takes the current time takes both types now, such as
  `EntitlementExt::is_active`, `TokenGrant::expires_within`,
  `SignedUrl::is_expired` and the checks of the cache.
- `Flow::user_id()` is a `UserId`, like `Ctx::user_id()`.
- `Capabilities::missing_intents()` gives `Intents` instead of their names;
  `names()` gives those.
- `Config::log_format()` is a `LogFormat`, which reads from text and
  is in `rda::config` too, without the `telemetry` feature.
- `PositionError::NotFound` is `RoleNotFound(RoleId)` or
  `ChannelNotFound(ChannelId)`. `CollectComponents::max` and the `max` of
  collected events take a `u32`, like the other collectors. `RestEntry::error` of a recording is a
  `TransportErrorKind`.
- `rda-test`: `SentMessage::flags` are `MessageFlags`,
  `Response::callback_type` is an `InteractionCallbackType`, `typed_option`
  takes an `OptionKind`, `TestClient::say` gives a `MessageId` and
  `PROMPT_MESSAGE` is one. IDs can be given as a number or as an ID
  (`bot.click("vote", message_id)`), also in `FakeVoice`.
- `rda-gateway`: `BotPresence::since` takes a `Wall` or a
  `Timestamp` instead of milliseconds.
- `rda-lavalink`: the `channel_id` of `VoiceServer` is a
  `ChannelId`, `PlayerState::time` an `Option<Timestamp>` and
  `PlaylistInfo::selected_track` an `Option<usize>`.
- `ModalComponent::Text` holds a `TextDisplay`, like the text of a message
  and of a section. `Modal::text("..")` works as before.
- **What Discord may leave out of your own application is an `Option`**:
  `owner`, `redirect_uris` and the three approximate counts of
  `PrivateApplication`. An answer without one of them failed to be read.
- `add_guild_member`, `add_group_dm_user`, `get_guild_new_member_welcome` and
  `update_application_identity_profile` return an `Option`: Discord may send
  nothing back, for example when the user is already a member. They failed
  then, although the request had worked.
  `get_guild_role_member_counts` returns a map of `RoleId`s to counts instead
  of the raw answer.
- `vibegrations_project_id` of an application is `conjure_project_id`, as
  Discord renamed it.
- The raw requests ask for what Discord requires: `kind` is an argument of the
  body of `set_channel_permission_overwrite`, and the `username` of
  `UpdateMyUserRequest` is a setter, so changing only the avatar needs no name.
- `CreateEntitlementRequest::new` takes the owner's `GenericId`. Use
  `for_guild(guild, sku)` and `for_user(user, sku)`, which set the owner's type
  too.
- `provider_type` in the paths of the application identity endpoints is an
  `ApplicationIdentityProviderAuthType`.
- `rda-lavalink`: `PlayerUpdate::end_time` is a `Patch<Duration>`, so an end
  that was set can be taken away again (`Patch::Null`).
- `rda-test`: `member_roles` of the test bot takes role IDs or numbers in
  anything that can be iterated: `[1, 2]` instead of `&[1, 2]`.
- `Player::play` of `rda-lavalink` returns a builder. Nothing changes for
  `.await`; write `.into_future()` where a future is needed. In place of
  `play_with(&track, data)`, write `play(&track).user_data(data)`.
- **A `match` on the fields of an error or event needs `..`**, as in
  `ErrorKind::Cooldown { remaining, .. }`: they can get more fields later. This
  goes for `ErrorKind`, `ChunkError`, `GatewayRequestError`, `SyncError`,
  `FetchError`, `VoiceError`, `CallEvent`, the errors and events of
  `rda-lavalink`, `CacheEvent` and the other errors of RDA.
- `PlaybackControl` has no `Error` type any more: its commands return
  `rda::Result`. Write `async fn skip(player: &impl PlaybackControl) -> Result`.
- `rda-lavalink`: `Player::pause(false)` is `resume()` and `pause()` takes no
  value. `Rest::update_player` always replaces the track that plays,
  `update_player_unless_playing` does not, and `update_session` takes the time
  a session can be resumed in, or `None`.
- `for_everyone()` of a paginator replaces `only_invoker(false)`.
- The lists of all values, such as `EventKind::ALL`, `CacheResource::ALL`,
  `CircuitClass::ALL` and `JobPriority::ALL`, are slices, so that a new value
  does not change their type: loop with `for &kind in EventKind::ALL`.
  `bytes_by_resource()` of the cache and `Sweeper::defaults()` give a `Vec`.
- Deleting and pinning a message and `bulk_delete` return a builder that takes a
  `reason(..)`. Nothing changes for `.await`; write `.into_future()` where a
  future is needed.
- `available_tags(..)` of a new or edited channel takes `ForumTagDraft`s, or the
  `ForumTag`s of a channel, in place of two request types.
- `VoiceStateUpdate::moved()` gives a `VoiceMove` with `from` and `to` instead of
  two IDs in a tuple.
- Bitrates and user limits of channels are `u32`, in what is received, in
  requests and in `max_bitrate()`. They were `i64` and `usize`.
- Request types: an image is an `ImageData` and a sound a `SoundData`
  (`rda::http::builders`), made from the bytes of the file, instead of text in
  the form Discord wants. The builders of `rda::ext` take the bytes as before.
  The `entity_metadata` of stage and voice events, which Discord ignores, is
  gone.
- **`ctx.reply_view(view)`** takes `.anyone()`, `.user(..)`, `.ephemeral()` and
  `.with(..)` before the `.await`, and gives a `ViewHandle`; its `message()` is
  what `reply_view` gave before. `reply_persistent_view(view)` takes the same,
  so a panel for everyone needs no `persistent_views()?.render(..)`.
- `AutocompleteCtx::option` is called `partial`, as on `Options`: it gives an
  `Option`, where `ctx.option(..)?` of a command gives a `Result`.
- `ErrorCtx::interaction` is called `core`, after the `InteractionCore` it
  gives; `user_id()`, `channel_id()` and `guild_id()` are new and also know a
  prefix command.
- `interaction::collect` has no `ComponentCollector`, `CollectorOptions`,
  `wait_for_component` and `wait_for_modal` functions any more. They needed
  parts of the client that a bot does not have; `ctx.wait_for_component(..)`,
  `ctx.collect_components(..)` and `ctx.modal::<M>()` do the same.
- **`singleton` of a task is a scope**: `#[task(every = mins(1), singleton)]`
  becomes `scope = singleton`, and `TaskOptions::singleton()` becomes
  `.scope(TaskScope::Singleton)`. It and `scope = cluster` were two settings
  that excluded each other.
- Dead jobs are chosen with a `JobFilter` everywhere:
  `jobs.retry_all_dead(Some("remind"), Some(time))` becomes
  `jobs.retry_all_dead(&JobFilter::new().name("remind").died_since(time))`,
  and `jobs.dead(50)` becomes `jobs.list_dead(&JobFilter::new()).await?.items`.
- `interaction::prompt::Answer`, the answer to `ctx.confirm(..)`, is called
  `ConfirmAnswer`; `Answer` is the one of a flow.
- `LocalTime::weekday` is a `Weekday` (`Weekday::Monday`) instead of a number;
  `weekday.number()` gives that.
- `TestClient::react` and `unreact` take the user before the message, as `say`
  does, and the message as a `MessageId`: the two could be swapped without
  anybody noticing.
- `Router::flows` replaces `Router::flow`, as on the client.
- Five more switches that are off by default take no `bool`: `temporary()`
  and `unique()` of a new invite, `Locales::isolating()`,
  `BotPresence::afk()`, `MemberRequest::presences()` and
  `ChannelPosition::lock_permissions()`. Each has an `.._if(..)` for a
  condition.
- **One trait for the parameters of every handler**: a type of your own that
  implements `FromContext` is a parameter of commands (also with a prefix form),
  components, forms, events, tasks, jobs and flows. `Extract` and
  `FromEventCtx` stay for values that need the command or event itself;
  `FlowExtract` is gone.
- The builder of a form is called `Form` (`builders::modal::Form`, also in the
  prelude); `Modal` is the trait of a typed form and its derive macro.
- What needs a user takes a `User` or a member too: `guild.ban(&ctx, &member)`,
  `guild.add_role(&ctx, &member, &role)`, `.user(&user)` of a question or a
  View. They take `impl Into<UserId>`, which an ID still is; only a value that
  the call itself converted (`"..".parse()?`, `id.into()`) needs its type
  named now.
- `resolve::ResolvedMember`, the deprecated name of `AnyMember`, is gone.
- Switches that are off by default take no `bool`: `chunk_guilds()` instead of
  `chunk_guilds(true)`, and `unique_args()` of `JobOptions`. With a condition
  there are `chunk_guilds_if(..)` and `unique_args_if(..)`.
- `ClientBuilder` and `App` have only `.flows(..)`, which takes one flow or a
  tuple of them, as `.commands(..)` does; `.flow(..)` is gone.
- `PollWinner` has one `emoji` instead of `emoji_id`, `emoji_name` and
  `emoji_animated`.
- **One handler for the errors of events**: `on_event_error` is async and gets
  an `EventErrorCtx`, as `App::on_event_error` in a plugin.
  `.on_event_error(|error, event| ..)` becomes
  `.on_event_error(async |failed: EventErrorCtx| ..)` with `failed.error()` and
  `failed.event()`; return `Ok(())` when the error is dealt with, or
  `failed.propagate()` to have it logged. In the same way `Tasks::on_error`
  gets one `TaskErrorCtx`, and `WebhookEvents::on_error` is async and gets a
  `WebhookEventErrorCtx`.
- **The moderation helpers need no `cache`**: `target.bannable(&ctx)?`,
  `moderation_block(&ctx, action)?`, `can_moderate(&ctx, moderator, &target,
  action)?` and so on read the client's cache through `ctx`. Remove the
  argument, and the handler's `Arc<Cache>` if nothing else uses it.
- **A `Member` of an interaction knows its server** (`guild_id`):
  `member.display_avatar_url()` and `avatar_url()` take no argument, and
  `.author(&member)` shows the avatar of the server, which it left out.
  `Member::embed_author(guild)` is gone; pass `&member`. `Resolved::new` and
  `Options::from_data` take the server's ID in place of a `bool`.
- **Form handlers are their own type.** `.modals(..)` and `register_modal`
  take only `#[modal]` functions, and `.components(..)` only `#[component]`
  ones: the wrong one compiled and never ran. Without macros, make a form
  handler with `ModalHandlerBuilder` instead of `ComponentBuilder`; a type of
  your own implements `ModalHandler` instead of `Component`, and what takes
  form handlers takes `impl IntoModals`.
- `rda-postgres`: `PostgresLedger` takes and returns an `EntitlementId` and an
  `ApplicationId` instead of two numbers that could be swapped.
- `rda-gateway`: the notices with fields in `Lifecycle` need `..` in a `match`.
  Make one with `Lifecycle::disconnected(..)`, `guild_left(..)` and so on.
- **Workers and gateway proxies of a bot must have the same partition count,
  and now they check it.** A worker with a lower one never saw the events of
  the partitions above it, without a word. The proxy records its count in the
  broker; a worker, or a second proxy, with another one stops with an error
  that names both numbers. To change the count, stop every proxy of the bot
  for a minute. Workers go on as before next to a proxy of an older release,
  which records nothing. In `rda-gateway` and `rda-redis`: `announce_partitions`
  and `check_partitions` of the two brokers, and `TestBroker` of the broker
  tests has `announce_partitions` too.
- **A broker error that cannot heal ends the bot.** With a wrong password, an
  invalid URL or damaged records, a worker tried again for ever and received
  no events; now `run` returns the error. A broker that cannot be reached is
  tried again as before. `rda_gateway::source::is_passing` tells the two apart
  for sources of your own.
- **`KafkaLogBuilder::partitions` and `command_partitions` are checked** against
  topics that exist, and `connect` fails when they differ: the records were
  looked for in the wrong partitions. Without the setting, the topic is used
  with the partitions it has, and a worker of `rda` creates it with its own
  partition count.
- **An identify queue is given as a queue**, not as a function that makes
  one: `Sharding::new().identify_queue(queue)` in place of
  `.identify_queue(move |_| queue.clone())`. An `IdentifyQueue` gets an
  `IdentifyRequest` with the shard and the bot's current `max_concurrency`:
  write `acquire(&self, request: IdentifyRequest)` and use `request.bucket()`.
  So a bot whose `max_concurrency` Discord raised starts its shards that fast
  after a reshard; before, it kept the value of its start. `new` of the
  memory, Redis and Postgres queues has no `max_concurrency` any more, and
  `rda_gateway`'s `ShardOptions` has it for shards without `session_starts`.
- `Store::from_redis(store)` and `Store::from_postgres(store)` take no clock:
  remove the second argument, and that of the Redis and Postgres identify
  queues. They use the clock of the store, which a test sets on its builder.
- `Store::memory(clock)` is `Store::in_memory_with_clock(clock)`, next to
  `Store::in_memory()`.
- `rda-test`: `MockResponse::rate_limited(wait)` has no second argument;
  `globally_rate_limited(wait)` is the answer for the whole bot.
- The feature `broker` of `rda` is `redis-broker`: it only ever stood for
  Redis, next to `nats` and `kafka`. The `features` label of
  `rda_build_info` names it the same.
- `LogSource::prefix` is `store_prefix`: it changes the keys of a NATS or Kafka
  broker in the bot's store, not the names of its streams or topics, as
  `RedisSource::prefix` does for Redis.
- **The settings of the NATS and Kafka logs have the same names.** `prefix` of
  `NatsLogBuilder` names its streams and its subjects at once: write
  `.prefix("bot")` for `.stream("BOT").subject("bot")`. The proxy has
  `--nats-prefix` (`RDA_PROXY_NATS_PREFIX`) in place of `--nats-stream` and
  `--nats-subject`, and the Helm chart `gatewayProxy.broker.natsPrefix`, which
  the workers get as `BOT_NATS_PREFIX`. The default names stay the same.
  `replication` of
  `KafkaLogBuilder` is `replicas`, which takes a `u16` for both.
  `delete_topics` and `delete_streams` are `delete_all`. `clock` of
  `KafkaLogBuilder` is gone: Kafka deletes records by their time, so
  it has to be the real one.
- **One rule for TLS**: `tls-aws-lc` or `tls-ring` is all that an encrypted
  connection needs, in every crate. `rda-redis` and `rda-postgres` no longer
  have a feature `tls` next to them, and `tls-aws-lc` is on by default there
  too: use `default-features = false` with `tls-ring`. Only Kafka asks for
  one more, `kafka-tls`, since its client then compiles ring as well. Nothing
  changes for bots that depend on `rda` alone.
- `Memory::purge_expired` and `LocalStore::purge_expired` are only the method
  of `Kv`, as on every store: `store.purge_expired().await?` with `Kv` in
  scope. `Memory` had one that returned a number at once.
- **Variants with fields can get more fields.** In `rda-gateway`, `rda-store`,
  `rda-cache`, `rda-lavalink`, `rda-redis`, `rda-rt` and `rda-test`, a `match`
  on a variant such as `JobState::Waiting { run_at, .. }`,
  `Enqueued::Replaced { old, .. }` or `ShardEvent::Dispatch { frame, .. }` needs
  the `..`. Make one with its function: `JobState::waiting(..)` and
  `claimed(..)`, `Enqueued::replaced(..)`, `CacheCommand::remove_guild(..)`,
  `CacheEntity::role(..)`, `Sweeper::archived_threads(..)` and
  `idle_dm_channels(..)`, `TrackUpdate::play(..)`,
  `RestErrorKind::retryable(..)`, `ShardEvent::dispatch(..)`,
  `FatalReason::session_starts_exhausted(..)`.
- **Lavalink names things as `rda::voice` does**: `LavalinkBuilder::voice_timeout`
  is `join_timeout`, `recv()` of its events is `next()`, and
  `Queue::push_front` is `push_next`.
- `rda-lavalink` had two types named `PlayerUpdate`: what a node reports about a
  player is a `PlayerStateUpdate` now, also as a variant of `Incoming`.
- `rda-gateway`: what only the other crates of RDA use is hidden from the
  documentation and no longer part of the public API: `waiter`,
  `persist::{fatal, generation, lease}`, `shard::{governor, overlap, peek}`,
  `pipeline::lost_guilds`, `source::{control, router}`, and the session and
  decompression state machines. `shard::heartbeat` is private. Bots reach
  what they need of it through `rda`.
- The exit codes of the `rda` tool tell a difference from a failure. A script
  or CI job that looks at the number must be changed:
  - `3` is new: a comparison ran and found a difference. `rda commands diff`,
    `rda commands check` (`rda lock check`), `rda skus pull --check`, and the
    dry runs of `rda commands sync` and `rda linked-roles sync` returned `1`
    for that.
  - `1` now means that the command failed. **Setup errors, unreadable files,
    failed builds and failed requests returned `2` before.**
  - `2` is only returned for a wrong command line.
- **`created_at()` of an ID gives a `Timestamp`**, which can be shown with
  `relative()`, instead of a `Wall`, and `created()` is gone. Write
  `created_at().to_wall()` where a `Wall` is needed.
- **Every `HttpError` knows the `route` of its request**, and
  `HttpError::route()` gives it without a `match`. `Unauthorized`,
  `RateLimiterUnavailable`, `CloudflareBan` and `InvalidRequestBrake` got the
  field, so `Unauthorized` in a `match` is `Unauthorized { .. }`. The `source`
  of `InvalidBody` is an `InvalidBodySource`, with the `ValidationError` or the
  `LinkedRolesError` in it, instead of a boxed error. When Discord's list of
  commands cannot be read while they are synced, the error is
  `HttpError::Json` and not `InvalidBody`.
- A `match` on the fields of a variant needs `..` for `Degradation`,
  `ArgErrorKind`, `VoiceSendError`, `ShardSessionChange`, `AcquireError`,
  `ModerationBlock` and `Obstacle`, too. Where your own code makes one, use a
  function: `ArgErrorKind::invalid("a number")` instead of
  `ArgErrorKind::Invalid { expected: "a number" }`.
- **The interaction endpoints of `Http::api` take their body by value**, like
  all others: `create_interaction_response(id, token, response)` instead of
  `&response`. The first response can be the request type itself, without
  `.into()`.
- `KeptFile::spoiler()` takes no value, as on a file. Use `spoiler_if(..)` for
  a condition; `spoiler_if(false)` shows a hidden file again.
- Texts in `CommandData`, `CommandDataOption`, `ComponentData`,
  `ModalSubmitData`, `ModalComponent` and `ResolvedChannel` are `Str`, as in all
  other types Discord sends, instead of `String`. `ModalComponent::values()`
  gives a `&[Str]`. A `Str` reads as a `&str`; `to_string()` makes a `String`.
- `guild_permissions`, `permissions_in`, `check_moderation` and the `check_…`
  functions of `rda::model::permissions` take the current time as a `Timestamp`
  or a `Wall`. Only code that lets the compiler find out the type, such as
  `now.into()`, has to name it.
- `OAuthHttp::list_lobby_messages(lobby)` returns a builder with `.limit(50)`
  instead of a second argument.
- **`new` of a request type takes its values in one order**: IDs, the kind, the
  key, the name, the title, the description, then the rest. **Check every call
  with two texts: with the texts swapped it still compiles**, and the bot sends
  the description as the name. This goes for the options of a command:

  ```rust
  // Before
  ApplicationCommandStringOption::new("Why", "reason")
  // Now
  ApplicationCommandStringOption::new("reason", "Why")
  ```

  The types whose texts changed places are the eleven
  `ApplicationCommand…Option`s, now `new(name, description)`, and
  `GithubRepository`, `GithubIssue`, `GithubDiscussion` and `GithubCheckRun`,
  which begin with the ID, the name or the title. For all other types the
  compiler finds the calls to change, such as
  `ModalInteractionCallbackData::new(custom_id, title, components)`,
  `ApplicationCommandPermission::new(id, kind, permission)` and
  `CreateGuildEmojiRequest::new(name, image)`. The builders of `rda` and
  `rda::ext` stay as they were.
- `new` of a request type also takes what Discord requires in practice, and
  the setter is gone: the kind of a `ChannelPermissionOverwriteRequest` and of
  an onboarding prompt, the duration of a
  `UserCommunicationDisabledActionMetadata`, the `action` on a join request,
  the channel of a stage or voice event, the end of an external event, the
  `actions` of an AutoMod rule and what its trigger looks for, the `interval`
  of a `RecurrenceRule` and the `access_token` of somebody added to a group
  DM. An
  external event no longer has a `channel_id` to set.
- **Request types that no method takes are gone** from `rda::http::api`, about
  50 of them: the types for the components of a message or form
  (`ButtonComponentForMessageRequest` and so on; use the builders in
  `rda::http::builders`) and the bodies of endpoints that a bot cannot call.
- `metadata` of `QuarantineUserAction` and `trigger_metadata` of the rules
  against spam are gone. Discord documents nothing that could be in them.
- **A thing that had two types has one**: `Attachment` is a file of a message,
  too (was `MessageAttachment`, and `Attachment::from` is no longer needed), a
  new thread is a `Thread` (`CreatedThread`), the application of an invite an
  `Application` (`InviteApplication`), the colors of a role in a template
  `GuildRoleColors` (`GuildTemplateRoleColors`), and a poll to send is made of
  `PollMedia` and `PollEmoji` (`PollMediaCreateRequest`,
  `PollEmojiCreateRequest`).
- The size of a file in bytes is a `u64`, in `Attachment::size` and
  `FileComponent::size`. The `id` in `GuildTemplateChannelTags` is a
  `PlaceholderId` instead of a number.
- **The endpoints of `Http::api` and their request types have names of one
  pattern**: `get_` for one thing and `list_` for several, `create_`,
  `update_`, `delete_` and `search_`, then the thing; `set_` replaces a whole
  value, such as a permission overwrite. The body of a method is
  its name with `Request`, such as `CreateMessageRequest` for
  `create_message`. This changes only names, so replacing them is enough.
  `OAuthHttp::get_lobby_messages` is `list_lobby_messages`, too. The methods
  of `rda` and `rda::ext` keep their names.

  Four variants of enums changed with the type in them: `ForumThread` and
  `TextThreadWithoutMessage` of `CreateThreadRequest` are `Forum` and `Text`,
  and `IncomingWebhook` and `IncomingWebhookUpdate` of `ExecuteWebhookRequest`
  are `Create` and `Update`.

  | Method before | now |
  | --- | --- |
  | `action_guild_join_request` | `update_guild_join_request` |
  | `applications_get_activity_instance` | `get_application_activity_instance` |
  | `bot_partner_sdk_token` | `create_provisional_token_as_bot` |
  | `bot_partner_sdk_unmerge_provisional_account` | `unmerge_provisional_account_as_bot` |
  | `bulk_remove_invite_target_users` | `bulk_delete_invite_target_users` |
  | `count_guild_scheduled_event_users` | `get_guild_scheduled_event_user_counts` |
  | `create_linked_lobby_guild_invite_for_self` | `create_my_lobby_guild_invite` |
  | `create_linked_lobby_guild_invite_for_user` | `create_lobby_guild_invite` |
  | `edit_lobby` | `update_lobby` |
  | `edit_lobby_channel_link` | `update_lobby_channel_link` |
  | `get_active_guild_threads` | `list_guild_active_threads` |
  | `get_answer_voters` | `list_poll_answer_voters` |
  | `get_application_role_connections_metadata` | `list_application_role_connections_metadata` |
  | `get_entitlements` | `list_entitlements` |
  | `get_guild_join_requests` | `list_guild_join_requests` |
  | `get_guild_webhooks` | `list_guild_webhooks` |
  | `get_guilds_onboarding` | `get_guild_onboarding` |
  | `get_invite_target_users` | `list_invite_target_users` |
  | `get_lobby_messages` | `list_lobby_messages` |
  | `get_openid_connect_userinfo` | `get_openid_connect_user_info` |
  | `get_public_keys` | `list_oauth2_public_keys` |
  | `get_self_voice_state` | `get_my_voice_state` |
  | `get_sku_subscriptions` | `list_sku_subscriptions` |
  | `get_soundboard_default_sounds` | `list_default_soundboard_sounds` |
  | `guild_role_member_counts` | `get_guild_role_member_counts` |
  | `guild_search` | `search_guild_messages` |
  | `invite_resolve` | `get_invite` |
  | `invite_revoke` | `delete_invite` |
  | `list_message_reactions_by_emoji` | `list_message_reaction_users` |
  | `partner_sdk_token` | `create_provisional_token` |
  | `partner_sdk_unmerge_provisional_account` | `unmerge_provisional_account` |
  | `poll_expire` | `end_poll` |
  | `preview_prune_guild` | `get_guild_prune_count` |
  | `put_guilds_onboarding` | `update_guild_onboarding` |
  | `remove_invite_target_user` | `delete_invite_target_user` |
  | `thread_search` | `search_threads` |
  | `update_self_voice_state` | `update_my_voice_state` |

  | Request type before | now |
  | --- | --- |
  | `ActionGuildJoinRequestRequest` | `UpdateGuildJoinRequestRequest` |
  | `ApplicationCommandAutocompleteCallbackRequest` | `AutocompleteInteractionCallbackRequest` |
  | `ApplicationCommandCreateRequest` | `CreateApplicationCommandRequest` |
  | `ApplicationCommandPatchRequestPartial` | `UpdateApplicationCommandRequest` |
  | `ApplicationCommandUpdateRequest` | `BulkSetApplicationCommandRequest` |
  | `ApplicationIdentityProfileUpdateRequest` | `UpdateApplicationIdentityProfileRequest` |
  | `ApplicationUpdateFormPartial` | `UpdateApplicationRequest` |
  | `BaseCreateMessageCreateRequest` | `ForumThreadMessageRequest` |
  | `BotAccountPatchRequest` | `UpdateMyUserRequest` |
  | `BotAddGuildMemberRequest` | `AddGuildMemberRequest` |
  | `BotPartnerSdkTokenRequest` | `CreateProvisionalTokenAsBotRequest` |
  | `BotPartnerSdkUnmergeProvisionalAccountRequest` | `UnmergeProvisionalAccountAsBotRequest` |
  | `BulkBanUsersRequest` | `BulkBanUsersFromGuildRequest` |
  | `BulkLobbyMemberRequest` | `BulkUpdateLobbyMemberRequest` |
  | `BulkRemoveInviteTargetUsersRequest` | `BulkDeleteInviteTargetUsersRequest` |
  | `CreateEntitlementRequestData` | `CreateEntitlementRequest` |
  | `CreateOrUpdateThreadTagRequest` | `CreateForumTagRequest` |
  | `CreatePrivateChannelRequest` | `CreateDmRequest` |
  | `CreateRoleRequest` | `CreateGuildRoleRequest` |
  | `CreateTextThreadWithMessageRequest` | `CreateThreadFromMessageRequest` |
  | `CreateTextThreadWithoutMessageRequest` | `CreateTextThreadRequest` |
  | `DefaultKeywordListUpsertRequest` | `CreateDefaultKeywordListRuleRequest` |
  | `DefaultKeywordListUpsertRequestPartial` | `UpdateDefaultKeywordListRuleRequest` |
  | `EditLobbyChannelLinkRequest` | `UpdateLobbyChannelLinkRequest` |
  | `EditLobbyRequest` | `UpdateLobbyRequest` |
  | `ExternalScheduledEventCreateRequest` | `CreateExternalScheduledEventRequest` |
  | `ExternalScheduledEventPatchRequestPartial` | `UpdateExternalScheduledEventRequest` |
  | `GuildIncidentActionsRequest` | `UpdateGuildIncidentActionsRequest` |
  | `GuildPatchRequestPartial` | `UpdateGuildRequest` |
  | `GuildScheduledEventExceptionCreateRequest` | `CreateGuildScheduledEventExceptionRequest` |
  | `GuildScheduledEventExceptionPatchRequestPartial` | `UpdateGuildScheduledEventExceptionRequest` |
  | `IncomingWebhookInteractionRequest` | `CreateMessageInteractionCallbackData` |
  | `IncomingWebhookRequestPartial` | `CreateWebhookMessageRequest` |
  | `IncomingWebhookUpdateForInteractionCallbackRequestPartial` | `UpdateMessageInteractionCallbackData` |
  | `IncomingWebhookUpdateRequestPartial` | `UpdateWebhookMessageRequest` |
  | `InteractionApplicationCommandAutocompleteCallbackIntegerData` | `AutocompleteCallbackIntegerData` |
  | `InteractionApplicationCommandAutocompleteCallbackNumberData` | `AutocompleteCallbackNumberData` |
  | `InteractionApplicationCommandAutocompleteCallbackStringData` | `AutocompleteCallbackStringData` |
  | `KeywordUpsertRequest` | `CreateKeywordRuleRequest` |
  | `KeywordUpsertRequestPartial` | `UpdateKeywordRuleRequest` |
  | `MentionSpamUpsertRequest` | `CreateMentionSpamRuleRequest` |
  | `MentionSpamUpsertRequestPartial` | `UpdateMentionSpamRuleRequest` |
  | `MessageCreateRequest` | `CreateMessageRequest` |
  | `MessageEditRequestPartial` | `UpdateMessageRequest` |
  | `MlSpamUpsertRequest` | `CreateMlSpamRuleRequest` |
  | `MlSpamUpsertRequestPartial` | `UpdateMlSpamRuleRequest` |
  | `ModalInteractionCallbackRequestData` | `ModalInteractionCallbackData` |
  | `PartnerSdkTokenRequest` | `CreateProvisionalTokenRequest` |
  | `PartnerSdkUnmergeProvisionalAccountRequest` | `UnmergeProvisionalAccountRequest` |
  | `PollAnswerCreateRequest` | `CreatePollAnswerRequest` |
  | `PollCreateRequest` | `CreatePollRequest` |
  | `SdkMessageRequest` | `CreateLobbyMessageRequest` |
  | `SoundboardCreateRequest` | `CreateGuildSoundboardSoundRequest` |
  | `SoundboardPatchRequestPartial` | `UpdateGuildSoundboardSoundRequest` |
  | `SoundboardSoundSendRequest` | `SendSoundboardSoundRequest` |
  | `StageScheduledEventCreateRequest` | `CreateStageScheduledEventRequest` |
  | `StageScheduledEventPatchRequestPartial` | `UpdateStageScheduledEventRequest` |
  | `UpdateDefaultReactionEmojiRequest` | `DefaultReactionEmojiRequest` |
  | `UpdateDmRequestPartial` | `UpdateDmRequest` |
  | `UpdateGroupDmRequestPartial` | `UpdateGroupDmRequest` |
  | `UpdateGuildChannelRequestPartial` | `UpdateGuildChannelRequest` |
  | `UpdateOnboardingPromptRequest` | `OnboardingPromptRequest` |
  | `UpdateRoleRequestPartial` | `UpdateGuildRoleRequest` |
  | `UpdateSelfVoiceStateRequestPartial` | `UpdateMyVoiceStateRequest` |
  | `UpdateThreadRequestPartial` | `UpdateThreadRequest` |
  | `UpdateThreadTagRequest` | `UpdateForumTagRequest` |
  | `UpdateVoiceStateRequestPartial` | `UpdateVoiceStateRequest` |
  | `UserProfileUpsertRequest` | `CreateUserProfileRuleRequest` |
  | `UserProfileUpsertRequestPartial` | `UpdateUserProfileRuleRequest` |
  | `VoiceScheduledEventCreateRequest` | `CreateVoiceScheduledEventRequest` |
  | `VoiceScheduledEventPatchRequestPartial` | `UpdateVoiceScheduledEventRequest` |
  | `WelcomeScreenPatchRequestPartial` | `UpdateGuildWelcomeScreenRequest` |

  The type of a request that is not sent yet is named after its method, so
  `GetEntitlements` is `ListEntitlements`.
  The warning about a deprecated field and the `item` label of
  `deprecated_usage_total` have the new names, too.
- **Helpers of `rda::ext` follow one pattern.** What asks Discord starts with
  `fetch_`, an ID argument also takes what has that ID (a role, a channel),
  and the context comes first:

  | Before | now |
  | --- | --- |
  | `message.start_thread(&ctx, name)` | `message.create_thread(&ctx, name)` |
  | `guild.active_threads(&ctx)` | `guild.fetch_active_threads(&ctx)` |
  | `guild.me(&ctx)` | `guild.fetch_me(&ctx)` |
  | `rda::ext::transcript(channel, &ctx)` | `rda::ext::transcript(&ctx, channel)` |
  | `CreateScheduledEvent::end` | `CreateScheduledEvent::end_time` |
  | `EditOccurrence::start`, `end` | `EditOccurrence::start_time`, `end_time` |
- `action_type` of the `GuildAuditLogEntryCreate` event is an `Option`, as in
  the audit log itself, so an entry without one no longer costs the event.
- **Contexts are the same in every handler:**
  - `ctx.http()` returns a `rda::context::ContextHttp` instead of a `&Http`. It
    has the methods of `Http`, and a helper it is given to does what it does
    with the context: the message passes the outgoing middleware and gets the default
    mentions, and the permission preflight runs. Before, all three were
    skipped without a word. Write `&ctx.http()` (or just `&ctx`) where you
    passed `ctx.http()`. `ctx.http().clone()` is still an `Http`, and
    `ctx.http().client()` is the `&Http` that knows nothing of the bot.
    `Context::http` in generic code changes the same way.
  - `PersistentViews::edit_message` takes the context (or an `Http`) and edits
    through the outgoing middleware, like the other message helpers.
  - `ctx.spawn(..)` returns the task's handle in a task, in a job and in code
    generic over `Context` too: remove the `?`. A `Runner`, a job `Worker` or
    a `Drain` that you started by hand now looks after such work itself.
    So `channel.typing_guard(&ctx)`, `message.delete_after(&ctx, ..)` and
    `ReplyHandle::delete_after` return no `Result` any more.
  - In a task and a job, `ctx.cancelled()` also completes when that run
    should stop, as `ctx.stopping()` does: when a singleton lost its lease or
    a worker lost the job. Work that went on until then ran beside the
    process that had taken over.
  - `ErrorCtx::guild_id` returns an `Option`, like `user_id` and `channel_id`:
    remove the `.ok()`.
- **What is on by default is turned off with one word**, not with `false`. Each
  has a form with a condition, such as `without_preflight_if(cfg!(test))`.

  | Before | Now |
  |---|---|
  | `ClientBuilder::preflight(false)` | `without_preflight()` |
  | `ClientBuilder::cache_refresh(false)` | `without_cache_refresh()` |
  | `HttpBotBuilder::auto_defer(false)` | `without_auto_defer()` |
  | `HttpBuilder::circuit_breakers(false)` | `without_circuit_breakers()` |
  | `HttpBuilder::coalesce_gets(false)` | `without_shared_gets()` |
  | `PrefixConfig::mention(false)` | `without_mention()` |
  | `PrefixConfig::case_insensitive(false)` | `case_sensitive()` |
  | `PrefixConfig::command_permissions(false)` | `without_command_permissions()` |
  | `CatchUp::follow_rest_budget(false)` | `without_rest_budget()` |
  | `Prune::compute_prune_count(false)` | `without_count()` |
  | `PostgresStoreBuilder::migrate(false)` | `without_migration()` |
  | `Telemetry::targets(false)` | `without_targets()` |
  | `Telemetry::otlp_metrics(false)`, `otlp_traces(false)`, `otlp_logs(false)` | `without_otlp_metrics()`, `without_otlp_traces()`, `without_otlp_logs()` |
  | `Otlp::metrics(false)`, `traces(false)`, `logs(false)` | `without_metrics()`, `without_traces()`, `without_logs()` |
- **The settings for shards are one value**, `rda::client::Sharding`:
  `.shards(range)` is `.sharding(range)`, and the rest is set on the value, as
  in `.sharding(Sharding::range(range).multiple_of(16))`.

  | Before, on `ClientBuilder` | Now, on `Sharding` |
  |---|---|
  | `shard_multiple(16)` | `multiple_of(16)` |
  | `auto_reshard(false)` | `without_resharding()` |
  | `session_start_reserve(n)`, `allow_mass_identify()`, `identify_queue(queue)` | the same names |


### Added

- `MessageUpdate::content_changed` tells an edit from the preview of a link,
  and `GuildMemberUpdate::rules_accepted` when a new member has accepted the
  rules and may write.
- `MessagesDeleted`: one event for deleted messages, whether one by one or many
  at once, for a bot that has to forget those it stored. `ReactionsChanged` is
  one event for the four of reactions, for a bot that counts them.
- `ctx.audit_reason(reason)`: a reason for the audit log that names the user
  who asked for the action.
- `AuditLogEntry::target` and `GuildAuditLogEntryCreate::target`: what an entry
  is about as an `AuditLogTarget`, such as `User(..)` or `Role(..)`.
  `AuditLogActionType::change_kind` says whether something was created, changed
  or deleted.
- What `format::truncate` returns goes into a builder as it is:
  `embed.title(truncate(&name, 256))`.
- `Message::parts` and `MessageCreate::parts`: what the author wrote and each
  message it forwards, for a word filter that cannot be passed by forwarding.
- `TestClient::gateway_requests`: what the bot asked the gateway for, such as
  its presence. `idle` waits until all of it has arrived.
- `rda_rt::crypto::sha256`: the SHA-256 hash of some bytes.
- `rda_store::S3Blobs` (feature `blob-s3` of `rda-store`): blobs such as
  transcripts in an S3 bucket, at Amazon or a service with the same protocol.
  Large blobs are uploaded in parts while they are written. Pass it to
  `Store::with_blobs`.
- `ComponentEmbed` (`rda::http::builders::component`): the preview Discord shows
  for a link to a page of your website, made of components. `script()` gives
  the element for the page, `json()` with `link()` serve it on its own, and
  what a preview cannot have, such as a button with a custom ID, is refused
  with its place.
- REST requests and gateway connections go through a SOCKS5 proxy, too:
  `HTTPS_PROXY=socks5h://host:1080`, or `NetworkProxy::new`. `ProxyServer` has
  `kind()` and `socks_login()`.
- `rda_rt::tokio::TaskTracker::wait` waits until no tracked task is running,
  without stopping any.
- `store::Hold` (`rda_store::Hold`): a lease with the time it counts from. It
  says when to renew it, when to stop relying on it and what the answer to a
  renewal means (`Renewal`), and it counts the time the computer was
  suspended.
- `store::conformance::FlakyLeases`: a lease store for tests that fails,
  answers late or never answers when the test tells it to.
- `TaskCtx` and `JobCtx` have `commands`, `persistent_views`, `wait_for` and
  `collect`, and `JobCtx` also has `shards` and `latency`, as event handlers
  do. In a runner or worker started without a client, `persistent_views`,
  `wait_for` and `collect` return an error that says so.
- `#[option(choices = ["red", "blue"])]` and `choices = [1, 5, 10]`: the only
  values of a `String`, integer or `f64` option, without an enum, in commands
  and `#[derive(Args)]` structs. Slash commands show them as Discord's
  choices; a prefix use takes a text in any case and is answered with the
  allowed values when nothing fits. The text key is `rda-value-not-a-choice`
  (English and German).
- `TestOutcome::error` has the error a handler ended with, with its causes.
  `assert_replied_with`, `submit_form` and the answers of a `FlowHarness` name
  it when they fail.
- A `TestClient` answers when the bot changes its own nickname or pictures in
  a server (`PATCH /guilds/{guild_id}/members/@me`).
- `ClientBuilder::interaction_timeout` sets how long a handler of a command,
  button, menu or form may run on a gateway client. It was always 14 minutes,
  which stays the default.
- `ClientBuilder::rest` changes settings of the REST client that `run` builds,
  such as timeouts, the global rate limit and the circuit breakers:
  `.rest(|http| http.timeout(secs(30)))`. `run_with_http` refuses a client
  with such settings.
- `Purge::outcome`, `BulkDelete::outcome` and `MoveMembers::outcome` return a
  `BulkOutcome`: what was done and what was not, also when a later request
  failed.
- Examples `scheduled_tasks` (recurring tasks, and a command that pauses one)
  and `persistent_view` (a sign-up list whose buttons work after a restart).
- The prelude has `Thread`, the option type for threads, like the other
  channel kinds. A type of that name that you define or import by name still
  wins. With a second glob import that has a `Thread`, name the one you mean.
- `rda-voice`: `Voice::join_or_start` joins like `Voice::join` and tells with
  `Joined::is_new` whether the call is new, for what is done once per call,
  such as announcing its songs.
- `rda-voice`: `Call::prepare` starts a track with its volume, its position
  and its pause already set, so that its first moments are not heard
  differently.
- `rda-lavalink`: `LoadResult::playlist_or_first` gives all tracks of a
  playlist, or else the track or the best match of a search.
- `rda-http`: `Reply::validate_edit_for` and `Reply::validate_response_for`,
  the checks the library makes before it sends an edit, and an answer to an
  interaction or a webhook message.
- `rda-http`: `Reply::validate` checks a shared client theme: 1 to 5 colors,
  an angle of 0 to 360 and a mix of 0 to 100.
- `MockDiscord::unanswered` lists the requests of the bot that the test set no
  answer for, and `TestOutcome::assert_replied_with` names them when it fails:
  the 404 they got is often the reason.
- `ReplayedCall::path` has the path of a request, also of one that matches no
  known route.
- `rda_store::conformance::claims`: checks what a claim of a queue backend is
  worth (racing claims, lapsed claims, removed jobs, empty payloads and
  checkpoints). It is part of `conformance::all`; `kv`, `lease` and
  `dead_jobs` check more of the documented promises too.
- A doc comment on a `#[command]` parameter describes the option, as it
  already did on the fields of an `Args` struct; `#[option(desc = "..")]`
  still wins.
- `usize` and `isize` as command options, prefix parameters and form fields.
- Prefix commands find a user, member or role written as `@name` that Discord
  did not turn into a mention.
- `rda i18n check` warns about `.ftl` files that lie outside a locale folder,
  such as `locales/de.ftl` (code `stray-file`). The bot does not load them.
  With `--strict` it is an error like the other warnings.
- `rda new`: `/ban` of the moderation template also bans users who have left
  the server.
- `InviteCode::find_all` finds every Discord invite link in a text, with its
  place and its code, like `Mention::find_all`.
- The users a message event mentions (`UserWithMember`) have `display_name`
  (the nickname in the server first), `is_bot`, `mention`, `avatar_url` and
  `display_avatar_url`, and stand where a user ID or a mention is asked for.
- `ScheduledEvent::url`, `AnyScheduledEvent::url` and
  `AnyScheduledEvent::location`.
- `User::tag`: the username, with the discriminator only for accounts that
  still have one.
- `rda-http`: in debug builds a new message logs a warning when an
  `attachment://` URL names a file the message does not have (often because of
  a space in the name), and when a Components V2 message has a file that no
  component shows.
- `rda-voice`: `Call::is_paused` tells whether the whole call is paused, for a
  button that pauses and resumes.
- `Reply::shared_client_theme` shares a client theme in a channel message.
- `Activity::large_image_url` and `small_image_url`, for assets of an
  application and for pictures from Spotify, Twitch, YouTube and elsewhere,
  and `SoundboardSound::url`.
- `Message::component` finds a button or menu of a received message by its
  custom ID, however deep it is, and `interactive_components` lists them all.
  `ComponentCtx::component` is the one that was used, and `selected_labels`
  has the texts of the chosen options.
- `TestClient` answers everyday requests from what the test knows: messages,
  the server with its channels and roles, members, users and direct messages.
  A click can change the message it is on, and a chosen member has the roles
  of the test server. Something that does not exist gives Discord's own error.
  - `TestClient::advance` moves the time of the bot. -
  `Invocation::attachment_file` and `upload_file` give a command or a form a
  file with content, and `MockDiscord::respond_file` answers a download.
- `HttpBotBuilder` got what only the gateway client had: `metrics_sink` and
  `max_concurrent_interactions`, and with the `gateway` feature
  `custom_id_signer` and `views_secret_from_env`. A bot that starts after
  `telemetry::init_with` with OTLP export sends its metrics there by itself.
- `http_mode::export_commands_with` hands `rda commands` the commands with
  their translations. `export_commands` knows only the texts in the code, so
  `rda commands sync` registered the commands of a Worker in one language.
- `CommandIds::from_commands` gives an HTTP bot the IDs of its commands, so
  `ctx.mention_command` works there.
- A shared sink (`Arc<Registry>`, `Arc<dyn MetricsSink>`) is a `MetricsSink`.
- `ExchangeCode::without_redirect_uri` exchanges the code an Activity gets
  from the Embedded App SDK. The exchange refused it before, since that code
  comes without a redirect URI.
- `ExchangeCode::external_auth` and `DeviceCode::external_auth` merge a
  provisional account of the Social SDK into the account of the user who logs
  in.
- `StoreError::message`: what went wrong, without the kind of the error.
- `Embed` implements `Serialize` and `Deserialize` in Discord's own JSON
  shape, so an embed can be a field of a settings file, a database column or
  stored state, and what embed editors on the web make can be read as it is.
- `AsHttp` is implemented for references and for `Arc<T>`, so
  `channel.send(&self.http, ..)` works for an `Arc` of anything that reaches
  Discord, and generic helpers take `&&ctx`.
- `Error::into_boxed` turns an RDA error into a `Box<dyn std::error::Error +
  Send + Sync>`, for functions that return one and for the cause in an error
  type of your own. Converted back with `?` it is the same error again, so a
  user error is still shown to the user; before, only the `anyhow` feature had
  such a way.
- `owners_skip_permissions()` on the client's and the HTTP bot's builder
  lets the bot's owners use commands without the `user_permissions` these ask
  for. It is off by default, never covers what the bot itself needs, and each
  such use is logged. `Owners::with_skip_permissions` does the same for a
  router in tests.
- `cooldown = ..` can be repeated on a command, a group and a component, and
  `.cooldown(..)` on their builders adds another limit instead of replacing
  the first: once per 10 seconds per user and 20 times a minute per server,
  for example. A use must be within all of them, and one that a limit refuses
  counts in none.
- `GenerationStore::mark_ready_of` reports shards ready only for a generation
  with the shard count they connected with.
- `MemoryLog::clear` empties the log and counts from 0 again, to test what a
  bot does when its topic was deleted.
- The guide shows a first test of the tutorial's bot, how to deploy a bot
  with a database, translations or more secrets, and points kept in SQLite.
- An autocomplete function can return a `Result` of its suggestions, so `?`
  works in it; an error reaches the error handlers and shows an empty list. A
  pair of a name and a `&str` is a suggestion too.
- `TaskCtx::ready` and `JobCtx::ready` wait until the bot is connected and
  its servers arrived. The first run of a task starts before that, so a task
  that reads the cache found it empty.
- `HttpError::RateLimited` says which kind of limit was hit (`kind`) and what
  Discord wrote about it (`error`), and `code()` gives the code: a channel's
  slowmode or the daily limit of new commands can be told from an ordinary
  limit. `retry_after` is no longer cut to an hour.
- `transport::ResponseLimit`: a request to a `Transport` can say how large its
  response may be.
- `Resolver::any_channel` and `find_any_channel` look up an ID that may be a
  channel or a thread, and give an `AnyChannel`.
- `ClientBuilder::shutdown_grace` sets how long the client waits for running
  handlers, jobs and tasks when it stops.
- `#[task(timeout = mins(2))]` and `TaskOptions::timeout` end a run that takes
  too long and count it as failed. A run without a limit that keeps its task
  from running again is in the log as a warning.
- The feature `redis` of `rda` includes the rate limits that several processes
  share, `rda::redis::RedisRateLimits` and `rda::redis::RedisSharedCounters`.
  They needed a dependency on `rda-redis` with its feature `ratelimit`.
- Metrics for Lavalink: `rda_lavalink_node_up`,
  `rda_lavalink_node_failures_total`, `rda_lavalink_node_playing_players`,
  `rda_lavalink_node_penalty`, `rda_lavalink_players_moved_total` and
  `rda_lavalink_track_failures_total`, each per node. A client given to
  `ClientBuilder::lavalink` reports to the bot's registry;
  `LavalinkBuilder::metrics` and `Lavalink::attach_metrics` name another
  sink.
- A Lavalink node behind a certificate from a private authority:
  `NodeConfig::tls_roots` takes the CA and `NodeConfig::tls_identity` a client
  certificate, for the websocket and the REST API of that node.
- `rda commands diff`, `rda commands sync`, `rda commands check` and
  `rda invite` take `--exec <PATH>`, which reads the commands from a bot
  binary that is built already, and `--release`, which builds the bot in
  release mode.
- **Durations with units for `rda-proxy`**: `--shutdown-grace` and
  `--projection-ttl` take `500ms`, `30s`, `5m`, `12h` or `7d`, as
  `--auto-defer-after` did. A number alone still means seconds.
- **`rda-proxy rest` connects to a Redis server with certificates of its own**:
  `--redis-ca-file`, `--redis-cert-file` and `--redis-key-file`, as
  `rda-proxy gateway` does.
- **Signed requests for the tests of an HTTP endpoint**:
  `rda_test::signed::RequestSigner` signs a body as Discord does. Build the
  `HttpBot` or `WebhookEvents` with its `public_key()` and send the `headers`
  it makes. It is `RequestSigner` in `rda::crypto` as well, with the feature
  `test-util`.
- **A Lavalink server for tests: `rda_test::lavalink::FakeLavalink`**
  (feature `lavalink` of `rda-test`). Give `fake.lavalink()` to the bot where
  it expects its `State<Lavalink>`: loads, joins, the queue, volumes and
  events work as with a real server, without one. A track plays until the test
  calls `finish`, `fail` or `play_for`; `serve` decides what a search finds,
  `next_track` gives what started, and `go_down` and `come_back` restart the
  server.
- **Stores of your own do what Redis and Postgres do.**
  `Store::with_identify_queue` says that the bot's processes share the store:
  they then share session starts and reshard together. `with_kv`,
  `with_leases` and `with_queues` take one role from another store, such as
  jobs in Redis and everything else in Postgres. Everything needed to write a
  store is in `rda::store`, with its tests in `rda::store::conformance`.
- `Broker::redis_with` takes a `RedisStore::builder(..)`, so a worker can reach
  a Redis whose certificate comes from an authority of your own.
- Types that had no path in `rda`: `rda::store::StoreError`,
  `rda::rt::TaskHandle` (what `ctx.spawn` returns) and `BoxFuture`,
  `rda::skew::ClockSkew` and `SkewWarning`, and
  `rda::interaction::collect::EndReason`.
- `HttpBotBuilder` has `store(..)` and `middleware(..)`, as `ClientBuilder`
  does.
- The macros take `desc` and `description` for the same key everywhere: in
  `#[command]`, `#[option]`, `#[group]` and `#[input]`.
- The prelude has `Jobs`, `Separator`, `Thumbnail`, `CachePolicy`,
  `MemberPolicy` and `WebhookCredentials`.
- `Reply` and `Container` have `.button(..)`, `.buttons(..)` and
  `.select(..)`, which make the rows themselves; `Container::empty()` starts one
  without components.
- A `Duration` option of a command takes `min` and `max`:
  `#[option(desc = "How long", min = secs(10), max = days(1))]`.
- A cached server answers the common questions itself: `cache.guild(id)?`
  has `guild()`, `name()`, `role(id)`, `channel_named(..)` and more, so
  `.structure()` is only needed for reads that must fit together.
- A placeholder of a custom ID can be an `Option`: `page:{filter}` with
  `filter: Option<RoleId>`.
- A typed form can be titled and labelled when it opens, such as in the user's
  language: `ctx.modal::<Report>().form(|form| form.title(..))`, with
  `Form::title`, `relabel` and `describe`.
- `channel.create_webhook(&ctx, "Deploys").client().await?` makes a webhook and
  gives the client that posts with it.
- Events, tasks, jobs and flows take `Option<State<T>>`, and `Option` of the
  other values, as commands do.
- A `#[derive(Args)]` group with `#[args(prefix)]` works in commands with a
  prefix form.
- `flow.pick::<Plan>("plan", "Which plan?")` asks with a button per variant of
  a `#[derive(Choice)]` enum and returns the variant.
- `check_target(&ctx, &member, action)`: one line that makes sure both the
  moderator and the bot may kick, ban, time out or manage a member, and tells
  the moderator why not. It asks Discord for what is not cached, so it works
  in HTTP mode. `Resolver::moderation_block_for` and
  `moderation_block_for_bot` give the reason for answers of your own.
- `GuildLeft`, the event for deleting what is stored about a server: the bot
  left, was removed, or the server is gone. With a store that outlives the
  process it also comes for servers left while the bot was offline, at the
  next start and once Discord confirms it, and again when a handler failed.
- `State<GuildConfigs>` handles all settings of a server at once: `delete`,
  and `export` and `import` as a file (`SavedConfigs`). It knows every type
  given to `guild_config`, also by plugins.
- Jobs: `.replace(key)` puts a job in the place of the one with the same key,
  so the last one wins, and `Jobs::cancel_unique` removes the job of a key.
  `Enqueued::Replaced` tells which job is gone. When that one is running in
  the same process, the run goes on to its end, so a job can enqueue its own
  next run.
  Stores have `QueueStore::replace` and `find_unique` for it, with a default
  for stores of your own.
- `Error::server_problem()` tells what is wrong on the side of a server:
  something is `Gone`, or the bot is not allowed to do it (`Forbidden`).
  `none_if_not_found()` on a result makes `None` of something that is gone.
- `Refresher::on_gone` runs when the message to edit was deleted.
- `GuildCache::voice_members` gives the members in a voice channel.
- `rda-test`: `submit_form(&opened)` fills in the form a command opened, with
  `field` and `upload`, by the labels the user sees, and checks what
  Discord checks. `voice_join` and `voice_leave` move users between voice
  channels, `TestGuild::voice_channel` adds one, and
  `TestClient::start_through` puts a transport of your own in between.
- `slowmode()` of channels and threads, `thread_slowmode()` of channels and
  `lifetime()` of invites give the length of time as a `Duration`.
- The `rda` tool as a ready-made program for Linux, Windows and macOS, on the
  GitHub page of each release from this one on.
- TLS for Kafka: feature `kafka-tls` of `rda` (`tls` of `rda-kafka`) with
  `KafkaLogBuilder::tls`, `tls_roots` for a private authority and
  `tls_identity` for a client certificate. `rda-proxy gateway` takes
  `kafka+tls://` URLs, `--kafka-ca-file`, `--kafka-cert-file` and
  `--kafka-key-file`.
- `TlsBackend::install_default`: chooses the crypto library of other crates
  in the process that use rustls, when a build has two.
- `TestBot::shut_down` stops the bot of a test as `Ctrl+C` does and tells
  whether the work started with `ctx.spawn` ended in time.
- `helpers::refresher::Refresher` keeps a busy message, such as a poll or a
  sign-up list, up to date with at most one edit per interval; the last
  change is always shown.
- `ClientBuilder::on_stopped` and `App::on_stopped` run when the last
  handler has ended, to save what the bot collected in memory.
- `ClientBuilder::without_intents` leaves out intents that handlers or
  plugins ask for, such as those for direct messages.
- `command-names = "kebab-case"` in `[package.metadata.rda]` of a bot's
  `Cargo.toml` names commands and groups of two words with a hyphen. New
  bots made with `rda new` have it.
- `helpers::roles::check_role_choice` refuses a role that the bot cannot
  give, or that the person who chose it could not give themselves, also in a
  bot without a cache. `ctx.resolve().role_block_for_bot(..)` and
  `role_block_for(..)` say why, as do `Cache::role_block_for_bot` and
  `role_block_for`; `RoleBlock::in_guild_for` asks about a guild you have.
  `Cache::permissions` and `bot_permissions` tell what someone may do in a
  whole server.
- `ctx.resolve().members(guild, users)` looks up many members at once: in the
  cache, then a hundred in one request over the gateway.
- `Secret::from_env` reads a secret of your own from a variable or from the
  file that its `_FILE` variable names.
- `#[job]` functions take `State<T>` parameters, and `Worker::state` gives
  them to a worker started by hand.
- `now()` and `guild_config()` are part of the `Context` trait, and every
  context can be handed to the message helpers, also as `&impl Context`.
- `audit_for(..).require_permission()` fails when the bot may not see the
  audit log, instead of `None`.
- `interaction::local`: hand the running bot a click, a form or a command
  that did not come from Discord, such as from your own website, and get
  every answer back (`Client::interactor`, `LocalInteraction`).
  `Interactor::member` looks up a visitor with the permissions they have.
- `ctx.resolve().permissions(guild, &member)` tells what a member may do in
  the whole server.
- `ClientBuilder::unknown_command` gets the commands without a handler of
  their own, and `ctx.guild_commands()` creates, lists and removes a server's
  commands while the bot runs (`Http::guild_commands` without a context).
- `HttpBotBuilder::plugin` adds a plugin to a bot that receives its
  interactions over HTTP. Plugins no longer need the `gateway` feature, so a
  bot on Cloudflare Workers can use them too.
- `Fetcher::request` sets headers, asks whether a file has changed
  (`if_none_match`, `if_modified_since`) and gives the answer's status and
  headers (`etag`, `retry_after`).
- `rda_test::web::MockWeb` answers a `Fetcher` in tests.
- `rda_test::voice::FakeVoice` (feature `voice` of `rda-test`) is a `Voice`
  without a voice server: the test says when a song ends or fails and when the
  bot is moved or disconnected.
- `Queue::move_to` and `Queue::insert`. `Song::start_at` starts a song in its
  middle, and `Song::with_key` names it, to save a queue and go on after a
  restart.
- `rda_test::client::TestClient` runs a whole bot in a test: `dispatch` an
  event and wait for its handlers, `run_task`, `say`, `join` a `TestGuild`, and
  the same commands and clicks as `TestBot`.
- `Invocation::answered` waits for the first answer of a command that then
  waits for a click.
- `Store::blobs` and `ctx.blobs()` keep transcripts, recordings and other
  large data under a name, whole or piece by piece, in a directory
  (`Store::blobs_in`) or a storage of your own (`Store::with_blobs`). In
  `rda-store`: the `BlobStore` trait, `Blobs`, `MemoryBlobs`,
  `DirectoryBlobs`, `conformance::blobs` and `StoreErrorKind::Invalid`.
- `TaskControl::is_running` tells whether a run of the task is under way.
- `MockResponse::delay` lets an answer of the mock take its time.
- `ctx.commands()` lists the bot's commands with their options, categories,
  plugins and permissions, and `ctx.available_commands()` those the user can
  use here, for a help command of your own.
- `#[component]` and `#[modal]` take `user_permissions`, `bot_permissions`,
  `permissions`, `guild_only`, `owners_only`, `requires_sku`, `check`,
  `cooldown` and `concurrency`, as commands do.
- `Concurrency::named` lets commands, buttons and forms share one limit and
  so take turns.
- Form fields can be numbers and `Duration`s, with `min` and `max`; these and
  menus also take a `placeholder`.
- `Target<Member>` gives a user menu the membership that Discord sends along,
  and `Option<Target<Member>>` is `None` for someone who left.
- `AnyEmoji` reads the emoji a user writes, Unicode or custom, as an option, a
  form field or an argument. Buttons, menu options and reactions take it, and
  their `emoji(..)` understands `<:name:id>`. They also take an emoji that was
  looked up, as `.emoji(&emoji)`.
- `InputError::with_source` keeps the cause of a source of your own that
  fails, and `Timestamp::saturating_from_wall` turns a time of the store into
  Discord's form.
- Audit log entries read their options (`channel_id`, `message_id`, `count`,
  `members_removed`, `rule_name`) and tell the `target_name`; a change gives
  its values as text with `old_text` and `new_text`.
- `AutoModerationRule` and `AnyScheduledEvent` have accessors for what every
  kind has, such as `id()` and `name()`.
- `MessageCreate::author_member` gives the author's membership to everything
  that takes a member, and a `MessageCreate` turns into a `Message`.
- `MessagePolicy::max_age` limits how long the cache keeps messages, and
  `only` which ones it keeps at all, for example those of servers with a
  message log. `CachedMessage::author_roles` has the author's roles.
- `Cache::said_in(guild, from).may_show_in(to)` tells whether what was said in
  one channel may be shown in another, and `role_permissions_in` what a role
  may do in a channel.
- `GuildCache::member_count` gives the number of members without a request.
- `GuildWithCounts` has the methods of `Guild`, such as `icon_url`.
- `App::now` and `Timestamp::from_system_time`.
- `Channel::guild_id`.
- `ExecutorStats::left_at_shutdown` counts the events that still waited when
  the bot stopped; the log says it too.
- `ClientBuilder::event_handler_timeout`,
  `ClientBuilder::max_concurrent_handlers` and
  `ClientBuilder::max_concurrent_interactions`.
- The log warns when commands and clicks wait because every place for
  interaction handlers is taken.
- One name for the same thing in every builder: `EditMember::nickname` and
  `clear_nickname`, `EmbedImage::description`, `ephemeral_if` on
  `ctx.confirm(..)` and `Paginator`, and `push_strikethrough`,
  `push_code_block` and `push_quote` on `MessageBuilder`. The names they
  replace are listed under "Breaking".
- `files` on `ctx.reply(..)` and on replies to a message, as on `Reply`.
- `JobHandler::FORMER_NAMES` and `#[job(former_names = ["old"])]`: jobs saved
  under a name the job had before still run.
- `Jobs::restart_dead` and `rda jobs retry <ID> --from-start` put a dead job
  back without its checkpoint, for a job whose new code cannot read the
  checkpoint of an older version. Stores have
  `QueueStore::forget_dead_checkpoint` for it (with a default that reports
  that the store cannot do it, with the new `StoreErrorKind::Unsupported`).
- `ConfigSection::FORMER_NAMES` and `ConfigSection::migrate`: settings saved
  under another name, or in a form that no longer parses, can still be read.
- The text `rda-form-outdated` (`texts::FORM_OUTDATED`).
- Guide: "Changing a bot that is running", on names that are storage keys, old
  buttons, rolling out and going back; how to rotate the View secret; what is
  lost when a bot moves to another store.
- `Voice::calls` and `Lavalink::players` list the calls and players of every
  server, for example to save all queues before the bot stops.
- `Input::file` plays a file from the disk while it reads it, so a recording
  of hours takes no more memory than a short sound; `Song::file` uses it.
  `Input::reader` plays audio that arrives while it plays, such as speech from
  a service.
- `insert`, `move_to` and `shuffle` of the Lavalink `Queue`, as the queue of
  `rda-voice` has them.
- `RecordError::CallEnded`.
- `PlaybackState::new`, for a `PlaybackControl` of your own, such as a fake
  player in tests.
- `WebRequest::is_for(link)` tells whether a request is for a link, however
  the link is written: `https://example.com` and `https://EXAMPLE.com:443/`
  are the same.
- `ComponentCtx::close_view` closes the View whose action runs: its buttons
  are grayed out and its timeout does not run.
- `ComponentCtx::message` and `ModalCtx::message` give the message that was
  clicked. In a test, `Invocation::message_fields` says what is in it.
- `Ui::embed`, `embeds` and `ephemeral` for the message of a View.
- `ClientBuilder::unknown_autocomplete` (also on `HttpBotBuilder` and
  `Router`) suggests values for commands without a handler of their own, and
  `AutocompleteCtx::command_name` says which command it is.
- `ComponentBuilder` has the keys of `#[component]`: `defer`, `ephemeral`,
  `guild_only`, `permissions`, `user_permissions`, `bot_permissions`,
  `owners_only`, `requires_sku`, `check`, `requires_role`, `any_role`,
  `cooldown`, `concurrency`, `on_error` and `middleware`. They come before
  `handler(..)`, as on `CommandBuilder`.
- `ephemeral`, `on_error` and `middleware` for `#[component]` and `#[modal]`:
  only the user sees the replies, and a handler has its own error handler and
  middleware, as commands do.
- `CommandInfo::contexts` says where a command can be used, and
  `localized_name` what the user's client calls it.
- `GuildCommands::refusing` refuses the names of the bot's own commands
  (`SyncError::Reserved`); `ctx.guild_commands()` does so by itself.
- `LocalUser::display_name`, `nick` and `avatar`.
- `Reply::sets_components` tells whether a reply sets or removes the
  components.
- `#[choice(integer)]` takes negative values: `Down = -1`.
- The errors about channel, message and file arguments, the texts of
  `Flow::confirm`, and a few more can be translated; German is built in. The
  new keys are in the table of `rda::texts`.
- `ctx.audit_entry(guild, actions)` finds audit log entries that name no
  target, such as those for members moved between voice channels, and
  `audit_for(..).filter(..)` keeps only the entries that fit.
- `WebhookCredentials::try_from(&webhook)` takes the ID and the token of a
  webhook that the bot made or fetched, to post through it.
- `rda::store` exports `Kv`, `KvEntry` and `Expect`, to keep small values of
  your own in the bot's store.
- `rda-test`: `Invocation::context`, `user_installed`, `message_fields`,
  `select_kind` and `edit` test a command in a direct message or as an app
  installed to a user, a click on a message with a content, and the other
  select menus. `SentMessage::id` tells the ID of a sent message, and
  `TestBot::own_message_ids` gives every followup its own.
- `rda-test`: a member's command or message in a `TestClient` comes with the
  roles and permissions they have in the `TestGuild`, messages have their text
  only as the intents allow, a click brings the message it is on, and commands
  that a server makes itself work.
- Plugins can register everything the bot can: `App::view`, `App::flow`,
  `App::flows`, `App::unknown_command` and `App::locales` (the bot's own texts
  win over a plugin's).
- `App::extend_group` and `ClientBuilder::extend_group` add subcommands to a
  slash command group that the bot or another plugin registers, such as
  `/admin backup`.
- `App::on_enabled` registers an event handler that skips servers where the
  plugin is switched off.
- `State<PluginToggles>` gives handlers toggles that know the bot's plugins:
  `plugins` lists them, `is_on` and `switch` refuse a name no plugin has.
  `set_everywhere` turns a plugin off for the whole bot, also in direct
  messages, and `is_on_everywhere` reads it.
- `App::update_state` changes a shared value several plugins add to.
  `App::ensure` adds a plugin unless it is there already.
- `App::requires_state`, `App::requires_cache` and `App::guild_config` say
  what a plugin needs; the client's `build` fails and names the plugin
  otherwise. `ClientBuilder::guild_config` declares the bot's own settings.
- The `handler` span of an interaction has a `command` field with the whole
  command, subcommands included.
- `GuildJoined`: an event for the bot being added to a server. `GuildCreate`
  also comes for every server at every start, so a "thanks for adding me"
  message belongs here. It is only sent when RDA is sure; a server that added
  the bot while it was offline is not reported.
- Events about the bot's connection, handled with `.on(..)` like any other:
  `AllShardsReady` (once per start, when every shard has its servers),
  `ShardConnected`, `ShardResumed`, `ShardDisconnected` (with Discord's close
  code and `will_reconnect`; once per lost connection, not per failed attempt)
  and `SessionInvalidated` (the events of the time offline are lost).
- `EventCtx::once("name", async || ..)`: does something once for an event,
  even if the event arrives again after a restart that resumed the session or
  in another worker. It keeps a record in the bot's store for 24 hours.
- `EventCtx::is_replay()`: whether the event may have been handled before the
  restart, or by another worker.
- `EventCtx::dedup_key()` and `rda::model::gateway::DedupKey`: a key that is
  the same each time an event arrives, to save next to its effect in a
  database of your own.
- `rda-gateway`: `ShardEvent::SessionInvalidated`,
  `Lifecycle::SessionInvalidated`, `Lifecycle::AllShardsReady`,
  `SeqToken::session` and `SeqToken::is_replay`, `StoredSession::received_seq`
  and `Envelope::joined`.
- `VoiceFrame::received_at` says when a received frame was handed out, to
  compare with its RTP timestamp, which the sender chooses.
- `GameMessage` has `kind`, `sent_at`, `edited_at` and `recipient_id`.
- `Timestamp::from_unix_secs`.
- An HTTP proxy between the bot and the internet: REST requests and gateway
  connections go through the proxy of `HTTPS_PROXY` or `ALL_PROXY`, except for
  the hosts in `NO_PROXY`. `ClientBuilder::network_proxy`,
  `HttpBuilder::network_proxy`, `TransportConfig::network_proxy` and
  `ShardOptions::network_proxy` set it in code (`NetworkProxy`).
- `HttpBuilder::timeout`, `HttpBuilder::upload_timeout` and `Request::timeout`
  say how long a request may take.
- `Request::only_if` asks right before a request is sent, and before every
  retry, whether it is still wanted. If not, it ends with
  `HttpError::NotWanted`.
- `CachePolicy::resource` can turn off emojis, stickers, stage instances and
  scheduled events, for bots that never look them up.
- `ShardHandle::commands_left` tells how many commands a shard may still send
  in this minute, and `ShardHandle::send_raw` sends one that RDA has no type
  for yet.
- `SessionConfig::library_name` sets the name a shard gives Discord for the
  library.
- `rda-proxy rest` reads its tokens file again when it changes, so a bot can
  be added or removed without a restart. The file holds up to 1000 tokens (64
  before).
- The error code `setup` (`ErrorKind::Setup`) with a help page: what `build`
  refuses, an invalid setting, a shard setup Discord would refuse, a command
  sync that would remove many commands, and a dev guild the bot is not in.
  `#[rda::main]` exits with 78 for it.
- The log says when a member saw no useful answer, once per handler: the first
  answer came too late (with the time it took), the handler returned without
  answering, a command, button or form has no handler, or a second copy of the
  bot had answered already.
- The log says when a command is switched off after panics, for how long, and
  when it is on again.
- A bot without a log prints one line at the start that says how to get one.
- `EntitlementType` names every type Discord documents, such as `Purchase`,
  `DeveloperGift` and `TestModePurchase`; these were `Unknown` before.
- `rda::http::error::codes` has a constant for all 246 error codes that
  Discord documents (60 before), such as `TAG_REQUIRED`, `MAX_ACTIVE_THREADS`
  and `MAX_FOLLOWUPS`.
- `ChannelType::is_thread`, `is_voice_based`, `is_text_based` and
  `is_sendable`, and `guild.has(GuildFeature::Community)`.
- `name()` on every enum of numbers gives Discord's name of the value, such as
  `GUILD_TEXT`, for logs. `Locale::language_name` gives the language in
  English.
- Audit log entries have `rule_trigger_type`, `application_id`, `prune_days`,
  `overwrite_id`, `overwrite_kind`, `integration_type` and `voice_status`.
- `rda::model::limits` has the limits of polls, bulk deletes, members, roles,
  channels, forum tags, scheduled events, emoji, stickers, sounds, AutoMod
  rules and the welcome screen, to check input before sending it.
- `AuthorizingIntegrationOwners::is_user_install_only` tells whether an
  interaction comes from an app that only the user installed.
- `channel_types = [stage]` is accepted for `stage_voice`.
- `GuildMemberUpdate::user_changed()`: whether the member's user has a new
  username, global name or avatar with this update.
- `MemberChunks::is_complete()`: whether every chunk of a member request
  arrived.
- `Cache::policy()` and `MemberPolicy::keeps_everyone()`.
- `MemberPolicy::keeps_own_member()`, and a warning when the client is built
  with a member policy that keeps others but not the bot's own membership,
  which every permission check of the cache needs.
- `GuildView::has_all_roles()` for custom guild views: a role such a view does
  not have was deleted, and the role hierarchy checks skip it.
- `SnapshotError::OtherPolicy`: `Cache::restore` refuses a snapshot whose
  cache kept less than the policy keeps now, so the shard starts a new session
  that brings the rest. What the policy no longer keeps is left out. Snapshots
  of 0.1.1 load as before.

- Metrics that had a name but no value now have one:
  `rda_gateway_backpressure_level`, `rda_events_abandoned_total`,
  `rda_task_restarts_total`, `rda_runtime_stall_seconds`,
  `rda_memory_pressure_level` (Linux), `rda_dns_failures_total`,
  `rda_tls_failures_total`, `rda_rest_auth_mismatch_total`,
  `rda_edits_skipped_total`, `rda_entitlement_duplicates_total` and
  `rda_entitlement_reconciled_total`. `rda_events_dropped_total` also counts
  presence and typing events dropped from a full queue (`low_priority`). The
  metrics guide says what each means.
- The log has a warning when a handler blocks the async runtime for more than
  two seconds. `RealClock::watch_with` reports such stalls to your own code.
- `Supervised::metrics` counts the restarts of a supervised task.
- `rda::shutdown_signal()` completes on Ctrl-C, on `SIGTERM` and when `rda
  dev` restarts the bot: pass it to `HttpBot::serve`, `WebhookEvents::serve`
  or `Client::run_until`. A bot that waited only for `tokio::signal::ctrl_c()`
  was killed in containers instead of stopping.
- `HttpBotBuilder::health_path` and `WebhookEvents::health_path` answer the
  health checks of load balancers and Kubernetes with `200`.
- `rda::workers::init_logs` writes the log of a Cloudflare Worker to its
  console, filtered by the variable `RUST_LOG`. Without it nothing was shown;
  setup errors, such as a missing token, now always are.
- `WebhookEvents::into_handler` gives a `WebhookEventHandler`, to receive
  webhook events in an HTTP server of your own.
- `rda dev --watch <PATH>` also restarts the bot when other files change, such
  as those read with `include_str!`.
- `build()` warns when `on_error` or `on_event_error` was called twice: the
  second handler replaces the first.
- New bots from the `community` and `music` templates of `rda new` have an
  invite command in their README that asks for everything their features need.
  `/server-log` checks that the bot may see the audit log.
- Guide, new pages: *Create channels and roles* (private channels, who may see
  what, roles and their order), *Run code around every command* (middleware)
  and *Commands users take with them* (apps that a user installs).
- Guide: how to copy the bot from Windows to a server and update it there, how
  to keep the token in a `.env` file, how to give the bot a permission, how to
  add a recipe to your own bot, emojis of the bot itself, waiting and heavy
  work in a handler, a list of every member with a role, unbanning, and
  whether a bot needs sharding.
- `DiscordError::fields` lists the fields of a request that Discord refused
  ("Invalid Form Body"), each with its path, code and reason.
- A poll answer takes the `AnyEmoji` that a user entered.
- `ClientBuilder::start_retry_limit`: how long a client keeps trying to start
  while Discord cannot be reached (ten minutes by default).
- `JobOptions::outage_limit` and `#[job(outage_limit = ..)]`: how long a job
  that cannot reach Discord is tried again without using an attempt (24 hours
  by default).
- `Charge::pressure` tells which memory budget for received events is nearly
  full.
- `ClientBuilder::guild_commands` registers commands that belong to certain
  servers, such as staff commands for the bot's own server. They are synced
  there at start-up, answer only there and are left out of help elsewhere
  (`CommandInfo::guilds` names their servers).
- `purge` deletes chosen messages: `only` takes a filter, `before`, `after`
  and `scan` say where to look, and `messages` returns what was deleted.
- `.reason(..)` for the audit log on `delete`, `pin` and `unpin` of a message,
  and on `bulk_delete` and `move_members`.
- `MessageExt::create_thread` is `start_thread` with `auto_archive`,
  `slowmode` and `reason`. `ChannelIdExt::starter_message` finds the message a
  thread began with.
- `create_channel` takes the settings of forum, media and voice channels
  (`available_tags`, `require_tag`, `default_reaction`, `default_sort_order`,
  `default_layout`, `default_auto_archive`, `thread_slowmode`,
  `video_quality`, `rtc_region`).
- Editing a channel can change permission overwrites (`overwrite`,
  `clear_overwrites`) in the same request, set `require_tag`, and turn a
  channel into a text or announcement channel.
- `GuildIdExt::add_member` adds a user to a server after a login with the
  `guilds.join` scope, with roles and a nickname.
- `ChannelIdExt::fetch_invites`.
- `create_invite` takes an `activity` or the `stream_of` a user.
- `AttachmentExt::to_upload` downloads a file to send it on, with its name,
  description and spoiler mark.
- `Timestamp`, `Color`, `InviteCode` and `EmojiId` are types for command
  options, with error texts in English and German. `Timestamp` and `Color`
  work in prefix commands too.
- `Mention::find_all` and `CustomEmoji::find_all` find the mentions and custom
  emojis in a text.
- `Color::parse` reads `#5865F2`, `#fff` and names, `Timestamp::from_markup`
  reads `<t:..>`, and `TimestampStyle::from_letter` its style.
- `format::scheduled_event_link`, and `format::GuildNavigation` for links such
  as `<id:customize>`.
- `MessageType::is_system` and `is_deletable`, `Message::is_system` and
  `is_forwardable`.
- `Permissions::ELEVATED`: the permissions for which Discord asks moderators
  for two-factor authentication.
- `GuildChannel::has_same_overwrites` and `GuildStructure::is_in_sync` tell
  whether a channel has the permissions of its category.
- `Preflighter::member_updates` for a `Preflighter` made by hand.
- `default = show` on a `#[group(prefix)]` names the subcommand that runs when
  a message names none: `!tag rules` works like `!tag show rules`.
- `PrefixConfig::allow_bots` lets bots and webhooks you run yourself invoke
  prefix commands. The bot's own messages never do.
- `Reply::clear_files` and `Reply::keep_file`: an edit can remove the files of
  a message, or keep some of them next to new ones.
- `Reply::nonce`: Discord does not post a second message with the same nonce
  within a few minutes. `JobCtx::idempotency_nonce` makes one that stays the
  same in every attempt of a job, so a job that runs again does not post
  again. Such a message is also sent again after a network or server error.
- `Request::idempotent` and `idempotent_if` allow the REST client to repeat a
  request that Discord carries out only once.
- `message.reply_to(&ctx, ..)` replies to any message: one the bot sent or
  fetched, the target of a message command, or a stored `MessageRef`.
  `SendMessage` has `ping_reply`, `ping_reply_if` and `with`.
- `middleware::interaction` (`point::Interaction`) runs around everything a
  user does with the bot: commands, prefix commands, clicks, forms and
  autocomplete requests, also those that Views and waiting handlers take. For
  a list of blocked users or a maintenance mode.
- `Ctx::insert_extension`, `Ctx::extension` and the `Extension<T>` parameter
  hand a value of one use from a middleware or check to the command.
- `EventCtx::wait_for_component` and `EventCtx::collect_components` wait for
  clicks in event handlers.
- `EventCtx::commands` lists the bot's commands, and `CommandInfo::aliases`
  has their other names in messages.
- `ComponentStream::restart` starts the time of a collection again, for games
  that give each move its own time.
- `Http::dm_channels`: the DM channels the client remembers.
- `Registry::end_waiters` and `Subscription::restart` in `rda-gateway`.
- `Id::to_i64` and `from_i64` for databases without unsigned numbers, with
  `From` and `TryFrom` for `i64` and `u64`; `Id::created()` is the time of the
  ID as a `Timestamp`. `rda::model::id::as_u64` saves an ID as a number in
  formats such as postcard.
- A `Choice` enum can be typed in prefix commands, by value or name, and stand
  in a custom ID, and has `CHOICES` and `select_options()`.
- `#[task]` and `#[job]` functions take `Arc<Cache>`, `Resolver` and `Http`,
  and types of your own that implement `context::FromContext`.
- `ctx.cache()` in every context. The error for `State<Cache>` says to take an
  `Arc<Cache>`.
- `CanUpdate` is the trait of the contexts with `update(..)`, for a panel that
  buttons and forms redraw. `InteractionContext` has `user_permissions`,
  `app_permissions`, `guild_locale` and `voice_channel`.
- `MessageRef`, `MessageLink`, `AnyEmoji`, `CustomEmoji` and `ReactionEmoji`
  can be saved with `serde`, and all but the first implement `FromStr`.
- `format::truncate` cuts text to a limit, `format::safe` makes a user's text
  harmless, and `format::duration` writes a `Duration` as `1d12h`.
- `SelectedOne<T>` gives a menu's handler the one value that was chosen.
- `ctx.resolve()` has `find_member`, `find_channel`, `find_role` and
  `find_user`, which give `None` for what does not exist and an error only
  when Discord cannot be asked.
- `UserOrMember` is an option for commands such as `/ban`: any user, with the
  membership of those in the server.
- `ctx.plugin_enabled::<P>(guild)` tells the events and tasks of a switchable
  plugin whether it is on.
- The permission checks of the cache and `Schedule::at` take a `Timestamp` as
  well as a `Wall`.
- Mentions and `Timestamp` markup convert to text (`embed.field("By",
  user.mention())`) and fill placeholders of `i18n!` messages; an avatar URL
  can be given to `Embed::thumbnail` as it is.
- `CreateChannel::overwrites` copies the permission overwrites of another
  channel, `OverwriteTarget::of` tells whose overwrite one is.
- `Cache::guild_name`, `GuildCache::voice_channel_of` and
  `GuildCache::channel_and_parents`.
- The prelude has `ConfigSection`, `Toggle`, `MessageRef`, `AsHttp`,
  `CanUpdate`, `SelectedOne` and `UserOrMember`.
- **Persistent Views from event handlers** `EventCtx::persistent_views(guild)`
  gives the renderer that `ctx.persistent_views()` gives in a command, so an
  event can send buttons that work for days. The guide shows how a job, a task
  or an event asks people something.
- The text `rda-view-waits` ("This menu waits for an answer first. Try again
  in a moment."), in English and German, and its key `texts::VIEW_WAITS`.
- `OAuthHttp::send` sends any request with the token of a user, also one that
  RDA has no method for. `set_guild_application_command_permissions` and
  `list_lobby_messages` are methods of their own.
- `Http::thread_members` (and `thread_members` on a channel ID) goes through
  all members of a thread, and `Http::subscriptions` through a user's
  subscriptions, page by page.
- `WebhookHttp::fetch_webhook`, `edit_webhook` and `delete_webhook` read,
  change and delete a webhook with its own token, without a bot.
- `launch_activity_instance` on a context or a `Responder` launches the
  Activity and returns the ID of its instance.
- Building a bot logs a warning for each command, component, modal and event
  handler with a `State<T>` parameter that nothing provides. Until now only
  the first use failed.
- `HttpBotBuilder::owners` and `HttpBotBuilder::locales`, as on
  `ClientBuilder`. Without owners, a bot over HTTP refused its `owners_only`
  commands to everybody; building it now warns when it has such commands and
  knows no owner. The translations also go into the command definitions.
- `CommandKind::from_type` and `OptionKind::from_type` read Discord's types,
  and both convert into them with `into()`.
- `OAuth2Scope::SdkSocialLayer` and `SdkSocialLayerPresence`.
- A `&ReactionEmoji` converts into a `ReactionEmoji`.
- `rda::time` and `rda::crypto` have the clock and the keys that the
  signatures of `rda` name (`RealClock`, `PublicKey`, `CustomIdSigner`,
  `SigningKey` …). A bot no longer needs `rda-rt` for them, and
  `rda new --template http-worker` does not add it.
- Form fields of `#[derive(Modal)]` can be a `Timestamp`, an `EmojiId`, an
  `InviteCode`, a `MessageLink`, or a `Vec` of a `#[derive(Choice)]` enum for
  several choices (checkboxes, or a menu for more than ten).
- `Flow` has `user()`, `member()`, `guild_id()`, `channel_id()`, `locale()`
  and `guild_locale()`. Flows go in as a tuple of up to 16, and tuples nest.
- `App::guild_commands` and `App::unknown_autocomplete` for plugins.
- `CommandOption::choice_localized` gives a choice its translations in code.
  Translated names that clash within a language, which Discord refuses, are
  a build error.
- `ShardDisconnected::close_code()` names why the gateway closed the
  connection (`GatewayCloseCode`).
- The parts of forms and sections can have an `id`, like other components:
  inputs, labels, menu items and texts.
- The answers of the raw API have the shortcuts of the other types:
  `icon_url()`, `banner_url()` and `avatar_url()` of guild previews, invites,
  applications and members; `id()`, `name()`, `user()` and more of `Webhook`,
  `Integration` and `Invite`; `name()`, `kind()` and `parent_id()` of
  `Channel`. The user of `GET /users/@me` turns into a `User`.
- Times as a `Duration`: `RateLimited::wait()`,
  `GatewayBotSessionStartLimit::resets_in()`, and `duration()` of
  `ThreadAutoArchiveDuration` and `AfkTimeout`.
- Lobby members: `clear_additional_name()` and `clear_metadata()` remove what
  was set.
- `JobState`, `FlowStatus` and the scope of a rate limit can be printed.
- Enums whose values are texts, such as `Locale`, `OAuth2Scope` and
  `GuildFeature`, implement `Display` and `FromStr`.
- `Entitlement::subscription_id` names the subscription an entitlement comes
  from.
- `Reply::keep_file` takes a `KeptFile` too, which changes the description or
  the spoiler of a file that stays on the message. `Upload::title` sets the
  title of a file, and `AttachmentRef` names a new or an existing file in the
  raw requests.
- `Reply::custom_ids()` lists the custom IDs of the buttons, menus and fields
  in a message.
- The lengths Discord sends in seconds or days have a method that gives a
  `Duration`: `TokenResponse::lifetime`, `ProvisionalToken::lifetime`,
  `IntegrationExpireGracePeriodType::duration`,
  `UserCommunicationDisabledActionMetadata::duration` and
  `SearchIndexNotReady::wait`.
- `Answer::values_as::<RoleId>()` reads the choices of a form's question as
  the type they stand for.
- `OAuth2Scope::ApplicationIdentitiesWrite` and the `reactions` of the
  messages a search or a pin gives.
- `IdentifyError::kind()` says whether a store failed for now or for good, and
  the error has its cause as `source()`. So does the Kafka source.
- `rda-test`: `TestGuild::member_role(user, role)` gives a role to a member of
  the test server.
- **Views do more by themselves.** The `ViewHandle` of `ctx.reply_view(view)`
  changes, reads and closes the View from a task. An
  `#[action(index)]` takes data that its button carries, and `#[check]` decides
  who may click.
- **Menus give objects.** `Selected<User>`, `<Member>`, `<GuildRole>` and
  `<ResolvedChannel>` hold what Discord sent with the choice, without a
  request; so do the fields of a form. `channel_types` limits a form's channel
  field, and `CategoryChannel` is an option type.
- **Shards and latency**: `shards()` and `latency()` of the client and of every
  context, for a `/ping` of your own.
- **SQL**: with the feature `sqlx-09`, IDs, `Timestamp` and `Permissions` are
  bound and read by `sqlx` 0.9 directly. `Permissions::to_i64` and `from_i64`
  do it by hand. The guide has a page about databases.
- **Time zones** (feature `cron`): `TimeZone` finds the next 7:30 in Berlin,
  reads `18:30` or `2027-01-31 18:30` as a user writes it, and is an option
  that suggests names.
- `Paginator::jump()` lets the user type a page number.
  `Component::page_buttons` makes the buttons of a list that survives a
  restart.
- `Confirm::user` asks somebody else, `Confirm::in_dm` in their direct
  messages.
- Servers: `change_roles` swaps roles in one request, `move_members` moves many
  people, `fetch` and `fetch_member` ask Discord instead of the cache, and
  `disable_invites` turns invites off until `enable_invites`.
- Channels: `Purge::newer_than` and `Purge::preview`, `EditThread::add_tag`,
  `remove_tag` and `pinned`, and `GuildChannel::tag_named`.
- Texts: `format::join_fitting` makes a list that ends in "and 5 more" when it
  is too long; `format::fill` and `format::placeholders` read texts with
  `{member}` that staff wrote.
- `Reply::components_of(&message)` turns the components of a received message
  into builders, and `Reply::change_button` changes one of them.
- `ctx.has_sku(..)`, `ctx.application_id()`, `AnyMember::user` and `is_bot`,
  `PollResults::votes(answer)`, and `IdList` for several IDs in a custom ID.
- `#[command(help = "..")]`: a longer text for `/help`. `CommandInfo` tells the
  kind, the choices and the limits of every option.
- Activities: `rda::activity::ActivityProxy` checks that a request to your web
  server comes from Discord and says who made it (proxy authentication, beta).
- OAuth2: `device_code` and `wait_for_device` log a user in from a program
  without a browser.
- Lavalink: `player.play(&track)` takes `start_at`, `end_at` and `paused`.
  `decode_track` reads saved tracks, every filter has a setter, the join can be
  undeafened, and a `PlayerSnapshot` has the filters, the ping and the repeat
  mode.
- Postgres, Redis and NATS: `tls_roots` trusts the certificate authority of
  your own server and `tls_identity` shows it a client certificate, as with
  Kafka. The proxy has `--redis-ca-file`, `--nats-ca-file` and the options for
  the certificate and its key.
- `rda-proxy quarantine` lists the events that the workers could not finish,
  hands them out again or discards them. `RedisSource` and `LogSource` set how
  often an event is tried and how long copies are recognized.
- `#[derive(Modal)]`: `types = ["image", ".pdf"]` says which files a field
  takes, and `min` and `max` how many values a `Vec` field does.
  `builders::Modal::raw` adds a component that RDA does not know.
- `helpers::channels::check_channel_choice` refuses a channel where the bot, or
  the person who chose it, lacks a permission the bot will need there.
- `ComponentCtx::component_id()` and `ComponentData::id`: the number of the
  clicked component in its message.
- `ChannelIdExt::fetch`, and `fetch_channels`, `fetch_roles` and `fetch_role` of
  a `GuildId`, ask Discord past the cache. An `ApplicationId` has `fetch_emoji`.
- `MemberData` has `avatar`, `display_avatar_url`, `premium_since` and
  `is_pending`. `MessageBuilder::mention` takes every kind of member.
- `url()` of `Invite`, `GuildInvite` and `InviteCreate`; `format::invite_link`
  and `format::game_mention`.
- `GuildChannel::role_overwrite` and `member_overwrite`.
- `Jobs::cancel_unique_args` cancels a job that is unique by its payload, and
  `SavedConfigs::remove` leaves settings out of a copy.
- `GameMessage::recipients`: the users of a game's direct message.
- `Id::from_created_at`, `max_from_created_at` and `timeout_started` also take
  a `Timestamp`, such as `ctx.now()`; remove an `.into()` in their argument, as its
  type would no longer be known.
- `dm_permission` of a command and `region` of a guild are marked as
  deprecated, as Discord says.
- `rda-test`: `react`, `unreact`, `member_join`, `member_leave` and `say_with`
  of a `TestClient`.
- The builders of `WebhookHttp` and `OAuth` have the settings of the one of
  `Http` that apply to them: `timeout`, `upload_timeout`, `network_proxy`,
  `metrics`, `dry_run`, `invalid_request_limit`, `base_url`, `transport` and
  `user_agent_suffix`. `OAuthBuilder::build_default` builds without a runtime
  and a clock, as `HttpBuilder::build_default` does.
- `WebhookIdExt::fetch` fetches a webhook by its ID.
- `TextChannel`, `VoiceChannel`, `ForumChannel` and `CategoryChannel` are in
  the prelude.
- `Call::set_priority` makes the bot a priority speaker: the clients turn
  everyone else down while it plays.
- `rda-lavalink`: plugins of a node can be used. `Event::Unknown` has the
  event's `data`, `Lavalink::rest` and `Rest::request` reach the plugin's
  routes, and `NodeStatus::session_id` has the ID their paths contain.

### Changed

- Log broker: a stopping consumer waits at most two seconds for a call of the
  log or the store, gives its partitions up side by side, and takes no new
  ones.
- `rda-gateway`: the log broker's consumer gives a store call up that does not
  answer before its next lease renewals are due.
- Postgres: a refused login, an unknown database and a missing right, table or
  schema are `StoreErrorKind::Invalid` errors instead of `Unavailable`, as for
  Redis and Kafka, so they no longer count as worth trying again. An
  unreachable server stays `Unavailable`. When the password is changed while a
  bot runs, its open connections go on working; once one has to be replaced,
  calls fail with `Invalid`: job workers log an error and try again, and an
  event source with its leases in that store stops with the error. Restart the
  bot with the new password.
- Redis: a call the account has no right to (`NOPERM`) and a login refused
  after the start are `StoreErrorKind::Invalid` errors instead of
  `Unavailable`, so an event source stops with the error instead of trying
  again.
- Jobs: a worker that cannot claim jobs for a reason that lasts (a missing
  right or table, a refused login) logs it at the level `error` with what to
  check, instead of as a warning. It still goes on trying.
- `#[command]` and the guide say that a parameter's doc comment describes its
  option, and that the options of a `prefix_only` command can have any order.
- `Flow::once` saves the result of a step again when the store fails for a
  moment: up to three more tries within two seconds. The step ran a second
  time later, with its request to Discord.
- On Linux and macOS, a second Ctrl-C or `SIGTERM` during a graceful shutdown
  of `Client::run` ends the process at once (exit code 130 or 143). Before, it
  was ignored. A signal within half a second of the first still is. On Windows
  a second Ctrl-C did so already. The log says so when the shutdown begins.
- `rda commands sync` says what to check when the bot has no commands but some
  are registered, instead of printing the error of the library.
- `rda new`: the http-worker template says how to export translated commands.
- Guide: the pages on graceful shutdown name the signals of Windows, and the
  moderation recipe bans people who have already left the server.
- A `TestClient` whose bot has stopped fails the test with the error the bot
  ended with, not with a pointer to its log.
- `FlowHarness::click`, `select` and `submit` say what the prompt shows when
  it has no such button, select or form. `click` does not take a select for a
  button any more.
- Postgres: errors name their cause, for example a refused connection, an
  unknown host or an untrusted certificate, instead of only "error connecting
  to server". A refused URL names the option with the invalid value and the
  form a URL has, never the password.
- Redis: a dedup window (`RedisConsumer::dedup_window`) and a projection TTL
  (`RedisCacheProjection::ttl`) are limited to about a hundred years.
- Macro errors say what to write instead: an allowed form of a refused command
  or option name, `String` for `&str`, `f64` for `f32`, `Ctx` for `&Ctx`,
  `User` for `&User` and so on.
- `rda new`: in the music template only members in the bot's voice channel can
  control the music while others listen there. `/queue` stays open to all.
- Guide: "How do I ...?" answers more questions (edit and delete messages,
  send a picture, ask the user something, find something by name, play a
  sound), and "Coming from another library" maps more of discord.js and
  discord.py: moderation, audit logs, cooldowns, formatters, webhooks, voice,
  greedy and flag arguments. What an event's `old` holds, cooldowns and
  concurrency limits have sections of their own.
- On Windows, `shutdown_signal` and `Client::run` now also stop cleanly on
  Ctrl-Break, when the console window is closed and when the system shuts
  down. Windows waits only a few seconds after the window is closed.
- `rda-http`: text, embeds, stickers, a poll or a theme in a Components V2
  message, a poll, stickers or a theme in an edit, components next to a select
  menu, and a changed form field that does not exist are reported as broken
  rules with what to do instead of as counts ("content in a Components V2
  message is 1, the limit is 0"). Their `ValidationError::kind` is `Invalid`;
  before, it was `TooMany`, or `TooFew` for the form field.
- `rda-http`: the errors for an empty command list and for two commands of one
  name say what to change.
- `EntitlementEvents::run_reconciliation` waits at least one second between
  two passes, as `reconcile_every` already did.
- `rda-voice`: `Call::stop` also ends a pause of the call. Before, the next
  track stayed silent until `Call::resume`.
- Helm chart: each pod gets only the files of the Secret that its component
  reads, and no token for the Kubernetes API. Keys that `env` entries of your
  own name go into `secrets.extraKeys`. `networkPolicy.metricsFrom` opens the
  management ports only, no longer the REST proxy's data port.
- `rda new` ignores files called `*-token` and `*-secret` in Git and Docker,
  and `.env` in every template. The Kubernetes example reads the token from
  the input instead of a file in the project.
- Template `community`: only administrators can turn on `/server-log`. It
  reports the deleted and edited messages of every channel the bot sees, and
  Manage Server alone does not let a member see those.
- **Edits and new messages survive a short failure at Discord.** The helpers
  of `rda::ext`, replies and followup edits send an edit again after a network
  error or a server error, up to three times. New channel messages are sent
  again too: each gets a random `nonce`, with which Discord posts it once.
  `without_message_nonces()` of `ClientBuilder` and
  `HttpBuilder` turns the nonces off, and
  `Reply::random_nonce()` makes one for requests of your own.
- A command that arrives with a subcommand, option or choice the running
  build does not have, as during a rolling deploy, tells the user "This
  command was changed. Please try again in a moment." (`rda-command-changed`)
  instead of "Something went wrong". It is still logged as an error.
- A button that shows nothing, and one whose style does not fit what it does
  (a link style without a URL), fail before they are sent.
- `#[command]` finds a required option after an optional one for the newer
  option types too, such as `Duration` and `Timestamp`, and says what is
  wrong with an `#[option]` on a parameter such as `State(db)`.
- `ctx.update` in a click handler with `defer = reply` is an error until the
  handler sent its new message, whatever the time. It worked in a fast handler
  and failed in one that took over 2.5 seconds. After the message it always
  works.
- People no longer wait for each other on a persistent View that anyone may
  click, also while one of them fills in a form its action opened. One person
  who closed such a form kept a ticket panel busy for everybody for up to ten
  minutes. An action that leaves the state as it was no longer puts an older
  one back; when a state in the store changed meanwhile, the user is asked to
  try again (`rda-view-changed`).
- **Breaking:** `Args::complete` returns a `Result` of the suggestions. The
  derive macro writes it; only hand-written implementations change.
- A REST request costs less CPU: the rate limiter wakes up once for a request
  instead of twice, and not at all for the first response to an interaction.
  A reply with embeds is checked without writing its JSON first.
- The built-in `/help` lists what the member can use: not the commands of
  plugins that are off in the server, nor those whose permissions they lack.
  Long lists have buttons for the pages and a menu of the categories.
- A plugin's task may have the name of a task that is there already: it then
  gets the plugin's name in front instead of a panic. Not so when one of the
  two is a cluster task or a singleton, which other processes know by name.
- `old` values that the cache never keeps are now named in one line at
  `info` for each reason, not in a warning for each event.
- `ctx.spawn(..)` and the other functions that return a `TaskHandle` no
  longer ask you to use the handle.
- Permissions are named as Discord's settings name them: "Manage Server"
  instead of "Manage Guild", "Manage Expressions", "View Server Insights".
- `MockDiscord::respond`, `respond_always` and `calls_to` panic on a path that
  Discord does not have, such as `{emoji}` for `{emoji_name}`, and name the
  one that was probably meant.
- `ReactionEmoji::matches` ignores the invisible `U+FE0F` that some clients
  add to an emoji.
- An error of an event handler is logged when there is no `on_event_error`;
  before, it was dropped in silence.
- Each handler of an event has a time limit of its own (one minute). Before,
  all handlers of an event shared it.
- The time an event handler or a prefix command waits (`wait_for`, `collect`,
  a prompt, a click) no longer counts toward its limit, and the next events of
  its channel, server or member run meanwhile.
- A handler that waits when the client stops is dropped; before, its wait
  ended as if the time were up.
- Waits (`wait_for`, `collect`, `wait_for_message`) no longer take the bot's
  own messages, unless the client includes them.
- When more than half of the places for event handlers are taken, one server
  gets at most a quarter of them on top, so a raid does not hold up the other
  servers.
- `#[rda::main]` runs the function on a thread with a stack of 8 MiB, and the
  runtime's worker threads have 4 MiB. The 1 MiB of a Windows main thread was
  little for a debug build that fetches long lists.
- A running bot removes the expired entries of its store every hour, also
  without jobs. Until now only the jobs worker did, so expired views, flows
  and shared cooldowns stayed in memory or in the store's file.
- A waiting event is charged to the shard's byte budget with the size of its
  parsed struct, not only of its JSON. A short message takes about twelve
  times the memory of its JSON, so a bot that fell behind held several times
  the limit.
- Gateway events take less CPU time to read: parsing the data of a server
  takes about 40% fewer instructions, and a message about 20% fewer.
- `Cache::sweepers` leaves out the member sweeper when the member policy keeps
  everyone: it looked at every member and removed none.
- A cache snapshot is kept for at least `Persistence::max_session_age`, also
  when `max_snapshot_age` is shorter.
- When the start-up command sync would remove more than 20% of the commands,
  the bot logs an error with both ways out, keeps the registered commands and
  starts, instead of stopping. A rollback to an older version no longer keeps
  the bot offline. `Http::sync_commands` still returns the error.
- `GuildConfig::update` runs its closure on the newest stored value at once,
  and keeps stored top-level fields that the type does not have.
- `PluginToggles::set` logs a warning for a name no toggleable plugin has.
- `Voice::join` and `Lavalink::join` return at once when the bot is connected
  in the channel already, and send Discord nothing.
- `Player::enqueue` starts the track that waited longest when nothing plays
  but tracks wait, and answers `Queued` for the new one.
- `CallEvent::Disconnected` comes after the `TrackEnd` events of the tracks
  that the end of the call stopped.
- `OggOpus` used as an `OpusSource` of its own ends with an error when the
  file's packets are not 20 ms long; as an `Input` it is decoded.
- `CachePolicy::members` always keeps the bot's own member too, except with
  `MemberPolicy::none()`. With a policy such as `MemberPolicy::voice()` the
  cache could not tell what the bot may do.
- `Client::set_presence` no longer fails because one of several shards does
  not run at the moment; that shard identifies with the new presence when it
  starts again. It still fails when none runs.
- **A key given twice in `#[group]`, `#[view]` or `#[flow]` is a compile
  error**, as in `#[command]`. The last one won silently, so a permission
  could be lost.
- A use costs its cooldown only when it runs: the concurrency limit and the
  arguments come first now. A use with a typo in its arguments, or one refused
  because another is running, costs nothing.
- `/register guild` and `/register clear-guild` ask first when the server has
  commands the bot does not know, and go on with `confirm`.
- `Http::clear_commands` keeps the entry point command of an app with an
  Activity when it clears the global commands, as a sync does.
- `/help` and `ctx.available_commands()` leave out commands that cannot be
  used where the user is, such as `guild_only` ones in a DM. `/help` shows and
  finds commands by the name in the user's language as well.
- A component or modal prefix that starts with `rda:` logs a warning, because
  RDA uses it for its own buttons.
- An error in `#[command]`, `#[group]`, `#[component]`, `#[modal]` or
  `#[flow]` no longer brings a second one where the item is used.
- The `community` template gives the role for new members once they have
  accepted the rules of the server.
- The role menu recipe refuses roles that the member who posts the menu could
  not give.
- When two parts of the bot use the same command name, custom ID prefix, job,
  flow or persistent View, the error names the plugins.
- Two jobs, flows or persistent Views of one name in different calls are a
  build error with the other problems instead of a panic.
- A toggleable plugin on a client without a store is a build error, and so are
  two toggleable closure plugins with the same name.
- An event handler's error is logged with the plugin and the function it comes
  from, and the start-up lines about privileged intents name the plugin.
- `build` logs a warning when a plugin replaces a state or the handler of
  unknown commands that another plugin or the bot set, and when a plugin's
  `Tasks` or `Jobs` registry has settings that apply to the whole bot.
- Two settings types with the same `ConfigSection::NAME` are logged as an
  error when both are used.
- A command used through `interaction::local` is refused as in Discord when
  its definition does not allow the use: without its `default_permissions`, or
  in the wrong place for `guild_only` and `contexts`. The guide page "Use the
  bot from your website" says what else a website must check itself.
- `rda-proxy rest` answers a request without the secret or a known bot token
  from its headers alone, before the body arrives.
- Recordings without `keep_content` also replace the texts typed into a modal,
  polls, reasons, the text AutoMod matched and the state of activities.
- The debug output of `FetchRequest`, `FetchResponse` and `InteractionRequest`
  has the names of headers and the length of the body, not their contents, and
  links without their query.
- The moderation template, example and recipe show members' names as plain
  text, so a name cannot look like a link or a mention.
- Requests to addresses with `http://` never go through a proxy. `HTTP_PROXY`
  was used for them before, and showed the proxy the bot token.
- A `HTTPS_PROXY` or `ALL_PROXY` that RDA cannot use, such as a SOCKS4 proxy,
  makes connections fail with a message that says so.
- Bots made with `rda new` show their log (`rda::telemetry::init()`); only the
  production template did.
- A user who closes a form or does not answer is logged at DEBUG, no longer as
  a failed handler.
- Log lines name the whole command (`mod warn add`), and a panic with its
  message.
- Handlers without `-> Result`, and values that are not commands, buttons,
  forms, tasks, jobs or event handlers, give a compile error that says what to
  write.
- Cluster tasks need no `.jobs(tasks.occurrences())` any more: the client
  registers the job that runs them by itself, for its own tasks and for those
  of plugins. Registering it, also more than once, still works.
- A bot with singleton or cluster tasks but no store warns when it is built,
  because they never run.
- An event that does not parse marks its guild for a refresh only if it can
  leave the guild's structure, members or voice states wrong. A broken
  message, presence or soundboard event no longer costs REST requests.
- `GUILD_BAN_ADD` no longer removes the member from the cache; the
  `GUILD_MEMBER_REMOVE` that Discord sends as well does, and has the member as
  its `old` too.
- A cache that keeps messages for a maximum age sweeps them as often as that
  age needs, also when `CachePolicy::sweep` says a longer interval or off.
- The Helm chart needs `bot.image.tag` (and `workers.image.tag` with workers).
  It used the version of the chart before, which no image of a bot has. The
  images of the proxies keep that default.
- HTTP bots and webhook event servers keep a connection that served a signed
  request open for up to 130 seconds instead of 5. Reverse proxies reuse their
  connections for 60 to 120 seconds and could lose an interaction on one that
  was just closed.
- HTTP bots log a warning when they refuse a signed request because of the
  clock, and when no signature ever fits the public key.
- `HttpBot::serve_listener` fails when `RDA_MODE` and the REST client given to
  it disagree about the dry run, as `Client` does.
- `rda dev` also watches SQL files and `.dev.vars`.
- The image built from `deploy/docker/bot.Dockerfile` runs in `/home/nonroot`,
  where the bot may write; mount a volume at `/home/nonroot/data` to keep a
  store on disk. `bot.dockerignore` beside it keeps `.env` out of the build.
- A bot that saves its sessions (`persist_sessions`) and lets RDA choose the
  shard count now reshards by itself when Discord asks for more shards.
  Before, it stopped. The next start resumes the sessions of the new shards.
- When Discord asks for more shards and a client without a shard range does
  not reshard (`Sharding::without_resharding`), `#[rda::main]` exits with code 75 (try
  again) instead of 78, and the next start does not wait: it reads the shard
  count again. `Error::culprit` is then `Infra` and `Error::retry_class`
  `Backoff`.
- Guide: *Your first bot* shows the log of a bot that is ready and says what
  to do when the server ID is wrong. *Where to go next* has a complete
  `main.rs` for a bot in several files, and more topics, by group.
- Guide: pages that need a feature say `cargo add rda --features ..`, which
  keeps the features you have, instead of a line that replaces them. Imports
  and crates that an example needs are shown.
- Guide: *Use a database* is under "Data and time" now, and "Get started" on
  the website and in the README begins with *Create your app*.
- A client that starts while Discord cannot be reached repeats its first
  requests, with a warning each time, instead of returning the first error. A
  stop signal ends the wait.
- A job whose request never got to Discord (no connection, a rate limit, an
  open circuit breaker) runs again later without using an attempt. Before, an
  outage of a few minutes moved every due job to the dead jobs.
- `POST` and `PATCH` requests are tried again too when no connection could be
  made, since nothing was sent then.
- The executor drops the waiting events of the key that holds the most memory
  before a shard's budget is full, limits what a guild may have waiting behind
  a guild-wide event, and warns when it drops events.
- `add_roles` and `remove_roles` send the member's whole role list only when
  the bot has the `GUILD_MEMBERS` intent; otherwise one request per role.
- `escape_markdown` leaves links, mentions, custom emojis and timestamps as
  they are, so they still work.
- `rda_test::client::TestClient` gives registered commands an ID.
- A wait for clicks on a message ends when the message is deleted
  (`EndReason::Deleted`) instead of holding the handler until its timeout. The
  bot must receive message events for it.
- `user.send` opens the DM channel once and remembers it, up to 10,000 of
  them, instead of asking Discord for it before each message.
- An audit log reason of more than 512 characters is cut and ends in `…`. The
  request used to fail, so the ban did not happen.
- An optional handler parameter (`Option<GuildConfig<T>>`,
  `Option<CurrentGuild>`) is `None` only when there is nothing: outside a
  server, for something Discord does not know, or without a store or cache.
  When the store or Discord fails, the command now stops with that error.
- A command that returns without an answer while a task it started with
  `ctx.spawn` still has its context now waits for that task's answer. Before,
  the user got "Done, but there was nothing to show." and then the answer.
- A flow started by an action of a View sends a message of its own. Before,
  its first prompt replaced the View's message.
- A parameter of a handler may have the name of the handler: `#[command] async
  fn color(ctx: Ctx, color: String)` and `State(pages): State<Pages>` in
  `async fn pages` compile now, for commands, components, modals, jobs, tasks
  and flows. A handler may also be called `result`.
- Clicks on a View whose action waits for a click or a message (such as
  `ctx.confirm(..)`) get a note to try again after two seconds. Before, they
  waited for minutes and then ran on a View that had changed.
- The Redis and Postgres stores report a wrong URL, a missing TLS or cluster
  feature and values the server refuses (a NUL in a key, a number above
  `i64::MAX`) as `StoreErrorKind::Invalid`, not as `Unavailable` or
  `Corrupt`: trying again does not help. So do Redis, NATS and Kafka when the
  server refuses the login, and NATS when the credentials file cannot be read.
- An edit without changes is no error for members, incident actions and event
  occurrences either, so a command whose options are all optional needs no
  check of its own.
- A `ban` or `bulk_ban` that should delete more than 7 days of messages is a
  user error, which the user reads, like the other limits.
- The in-process store copies less: a job from enqueue to completion takes half
  the instructions, and so does a look at a queue with nothing due.

### Fixed

- **Security:** voice encryption (`davey`) is on 0.3 with OpenMLS 0.10, which
  fixes malformed MLS messages that could crash the bot or block a thread for
  seconds, and possible timing side channels (RUSTSEC-2026-0387).
- `NatsLog::delete_all` and `KafkaLog::delete_all` stopped at the first stream
  or topic that did not exist and left the others. One that is gone counts as
  deleted.
- Voice: jumping in a decoded track could lose the first 20 ms after the jump,
  and a jump past the end could leave the track silent instead of ending it.
- A debug build of a bot no longer overflows the 1 MiB stack that the main
  thread has on Windows when it runs under `#[tokio::main]`.
- Redis broker: a consumer whose account lacks the right to acknowledge events
  now ends with that error instead of handling the events again until they are
  quarantined.
- Redis broker: a stopping consumer gives its partitions up side by side and
  within five seconds, and does not wait for ever to acknowledge events, also
  when Redis does not answer.
- Log broker: a consumer whose log or store did not answer could not stop. It
  kept its partitions until the client gave up on the shutdown, and they moved
  only after their lease ran out.
- Redis broker: a call that took long, such as one waiting for a lost
  connection, stopped a consumer from renewing the leases of all its
  partitions, and one partition whose lease could not be taken kept it from
  taking the others.
- Redis broker: a consumer whose account lacks the right to claim pending
  events, to create the consumer group again or to quarantine an event now
  ends with that error instead of trying again for ever.
- Jobs: the time a computer was suspended counts in the claims of running and
  waiting jobs. A worker that wakes up no longer goes on with a job that
  another worker may have taken over.
- Brokers (log and Redis): a consumer whose request for a partition was
  answered late relied on the lease for too long, so two workers could handle
  the same events. The lease now counts from the request.
- Log broker: a store call that never answered stopped a consumer from
  renewing the leases of all its partitions, and one partition whose lease
  could not be taken kept it from taking the others.
- After a computer was suspended, broker partitions, shard sessions and the
  slots of a queue's global limit count the time it slept: a process that
  wakes up no longer goes on with work another process may have taken over.
- OAuth2: the refresh of a token no longer goes on renewing a lease that was
  lost.
- `rda-proxy gateway` says which task crashed when a shard ends with a panic.
- `idle` of a collection of clicks or events (`ComponentStream`,
  `CollectStream`) counts from the last one taken, or from the start, instead
  of from the latest call of `next()`: in a `select!` loop with a shorter
  timer it never ran out. The time a handler takes between two calls counts
  now; what arrived meanwhile is still delivered.
- Workers: `JobCtx::t` returns the translation instead of calling itself until
  the stack was used up.
- Workers: replacing a job through `rda::workers::job_store` is one step in
  the Durable Object, so a Worker that is cut off no longer loses both jobs;
  cancelling a job by its key takes one request instead of reading the whole
  queue. Deploy the Worker and the Durable Object from the same build.
- Redis: `forget_dead_checkpoint` of a dead job that cannot be read is a
  `Corrupt` error, as in the other stores, instead of `true`.
- Redis cache projection: `CHANNEL_PINS_UPDATE` changes the
  `last_pin_timestamp` of a kept channel or thread.
- `LocalStore::open` of a file that is not a store file is a `Corrupt` error,
  as documented, instead of `Unavailable`.
- Flows: a write that the store made without answering no longer counts as the
  write of another run, which ended the flow.
- Resolver: a guild or channel that several lookups fetched with one request
  is no longer remembered when it changed after that request was sent.
  Permission checks could use the old roles or overwrites for ten seconds.
- Resolver: a remembered guild is forgotten when its emojis or stickers
  change.
- The log names an error handler that returned without an answer also when the
  command's own handler was named for that before.
- `builtins::servers`: a long server name full of markdown characters no
  longer breaks the bold text around it.
- When messages with prefix commands are deleted in bulk, the request that
  deletes the answers is sent again after a server error or a dropped
  connection.
- `rda commands`, `rda invite` and others read the last value of a variable
  that is twice in `.env`, as the bot does, when they decide whether a token
  is set.
- `rda new`: a double click on Close in a ticket of the community template
  saves the conversation once, and a member cannot block another member's
  ticket with a thread of the same name.
- Guide: the ticket recipe posted its panel in channels that cannot have
  private threads, where every click on the button failed. `/ticket-panel` now
  refuses them.
- Guide: jobs of a type that is not registered move to the dead jobs after a
  day on Cloudflare Workers too. The page said that they do not.
- `strict_accessibility` and the accessibility warnings count for message
  edits, updates of a component's message and webhook edits too. Only the
  parts an edit sets are checked.
- An answer to an interaction or a webhook message made of stickers or a
  shared theme alone, which cannot be sent there, is refused with the reason
  instead of arriving at Discord empty.
- A replay whose client cannot start or stops early fails with the client's
  error, and a request to an unknown route is reported with its path.
- The rate limit check of a simulation keeps every 429 of a route, not only
  the last one.
- `MockResponse::error` sends valid JSON for a message with line breaks and
  other control characters.
- The `Retry-After` header of `MockResponse::rate_limited` is in whole
  seconds, rounded up, as Discord sends it.
- Cache: `USER_UPDATE` changes the bot's cached user, and
  `CHANNEL_PINS_UPDATE` the `last_pin_timestamp` of a cached channel or
  thread.
- Redis broker: events that no handler had seen could go to quarantine after
  Redis failed for a few seconds while a partition was taken over; a failed
  claim no longer counts as a delivery.
- Redis broker: an event of a newer release whose quarantine failed is tried
  again after a second instead of when the partition changes hands.
- Redis: `Duration::MAX` as the dedup window or projection TTL no longer makes
  every acknowledgement or write fail.
- Redis cache projection: guilds that missed an event while Redis was out of
  reach are always removed from it, and guilds that only had unrelated events
  are kept. A stored member that cannot be decoded is replaced by its next
  update.
- `TableStore::replace` replaces a job in one transaction, and `find_unique`
  uses the index.
- `days(..)` works in every macro key that takes a duration without being
  imported, like `secs`, `mins` and `hours`.
- A `prefix_only` command can have optional parameters before required ones.
- An `#[on_timeout]` method can return any error that converts into
  `rda::Error`, like the other methods of a `#[view]` block.
- A mistake in a `#[view]` block, an `Args` or a `Modal` struct is reported
  alone, without errors about missing implementations after it.
- A role given by name in a prefix command is looked up at Discord while the
  cached server is waiting to be loaded again, instead of being refused.
- The details of one command in `/help` and the prefix help stay within the
  embed limit when a long `help` text meets many options; sending them failed
  before.
- `rda new`: the music template names the missing permission (View Channel,
  Connect or Speak) instead of failing to join without a reason.
- `rda new`: `/ticket-panel` of the community template is refused, with the
  reason, in a channel that cannot hold private threads and with a staff role
  that the bot may not mention. Before, the panel was posted and its tickets
  never reached the staff.
- `rda new`: the starboard of the community template declares the Message
  Content intent itself, deletes the other copies when deleting one fails, and
  copes with copies that a moderator deleted.
- `rda new`: the README of the community template says who can see
  `/server-log`.
- `rda dev` and the commands that build the bot say how to install Rust when
  cargo is missing.
- `rda linked-roles` explains a rejected token and a missing connection like
  the other commands.
- Guide: the page on translations said that every key must be in the default
  locale. Only the keys of replies must.
- Guide: the page on flows named the signing key `SIGNING_SECRET`. It is the
  key of persistent Views, `VIEW_SECRET` in the other pages.
- `edit_scheduled_event` sends an edit again after a server error or a dropped
  connection, unless the edit changes the event's status.
- A direct message is no longer lost when opening the DM channel fails once:
  the request is sent again after a server error or a dropped connection.
- `purge` and `bulk_delete` send a failed bulk delete again instead of
  stopping at the first server error or dropped connection.
- The health server answers 500 when rendering `/metrics` panics. Before, each
  panic used up one of its connections for good, until it answered no probe
  any more.
- `code_block` and `MessageBuilder::push_code_block`: a text with four or more
  backticks in a row no longer ends the block early.
- `InviteCode::parse` reads `https://discord.gg/invite/abc` and links with an
  upper-case `HTTPS://`.
- `CommandSpec::validate` refuses a subcommand that holds subcommands, instead
  of leaving it to Discord to refuse the registration.
- `rda-http`: a webhook message with an empty username, a thread name over 100
  characters, more than five tags or a voice message is refused before
  sending, with the reason. Discord answered such a message with a 400.
- `rda-http`: `strict_accessibility` and the accessibility warnings count for
  messages sent with `WebhookHttp::send` too.
- `rda-http`: a repeated `id` on a text of a section or an item of an overflow
  menu is found before sending.
- Entitlements: a purchase whose handlers were running when the process
  stopped is delivered as `Created` again by the next reconciliation. It came
  as `Updated`, so a handler that credits purchases gave the buyer nothing.
- Entitlements: the end of a subscription is no longer lost when
  reconciliation meets it while another delivery handles it and that delivery
  then fails.
- Jobs: when the store fails to record the result of a run, the worker tries
  again for up to ten minutes instead of running the finished job a second
  time. `Drain` tries a second time after a second.
- Flows: the timeout of a prompt is kept when the clock of the store is ahead
  of the host's. The job failed its three attempts too early, and the buttons
  of the prompt stayed.
- OAuth2: `OAuthManager::revoke` revokes the authorization that is stored, not
  an older token that this process could not save before the user authorized
  the bot again.
- A panic in a frame tap, frame filter or metrics sink no longer loses the
  event the shard was busy with: the shard resumes from before it, so Discord
  sends it again. An event that panics a second time is left out, with an
  error in the log, and a panic on `READY` starts a new session.
- A shard that Discord closes with 4011 right after a reshard asks for more
  shards again, also when an earlier request was still being retried. A
  process no longer asks for shards another process has already asked for.
- `rda-proxy gateway`: a session lease lost while the proxy waits for the
  other leases of a new shard generation is taken again instead of ending the
  reshard for every process.
- `deploy/prometheus/rda-rules.yaml`: the alerts on a Cloudflare ban and on a
  used up reconnect budget now also fire for the first one a process counts,
  and the alert on dead jobs no longer fires when dead jobs are removed.
- `rda-voice`: a queue whose last song was ended by `Call::play_only` stayed
  paused, so that a song pushed later never started. It is now paused only
  when songs wait in it.
- `rda`: `PlaybackControl::state` of a voice queue was `None` while its song
  was still loading or its songs waited in a paused queue, so that commands
  said nothing was playing.
- `rda-lavalink`: the docs of `Lavalink::load` and `Rest::load_tracks` say
  that the node opens the links, and what that means for links from members.
- `create_thread` in an announcement channel asks for an announcement thread,
  the only kind of public thread there, when the cache knows the channel.
- `Store::in_memory()` follows the clock given to `ClientBuilder::clock`, so
  cooldowns, saved timers and leases end when a test moves its clock. -
  `TestClient` uses the bot's own HTTP settings: strict accessibility, a dry
  run, nonces and the clock.
- `Locales::from_dir` warns about a `.ftl` file next to the language folders,
  which it leaves out; its docs called that an error.
- `rda commands diff` and `sync` know the commands that belong to servers
  (`guild_commands`): a server is compared with its own ones, and the dev
  guild with all of them. Before, they were shown as commands to remove.
  `Client::command_manifest` has them under `guild_commands`. - The `rda` tool
  suspects the token only when Discord refused it. Without a connection it
  says so, in every command. - Two `rda dev` for the same bot no longer want
  the same copy of its program, which failed on Windows.
- The starboard of the community template shows messages from an
  age-restricted channel only on a board that is age-restricted too, and posts
  a message whose copy was lost when the bot stopped half-way.
- `rda-proxy` closes the connection of a client that takes nothing of an
  answer for 30 seconds. One that never read could keep its place, and 1,024
  of them kept everybody else out.
- Recordings no longer keep the join secrets of an activity, a bot token
  written as `TOKEN=...` or inside Markdown, and the texts of member and
  message searches, which stayed in although the docs said that secrets and
  content are removed. Share an older recording only after looking for them.
- `ctx.audit_for(&update)` with a `ChannelUpdate` finds who changed the
  channel's permissions. Discord logs that as an action of its own, which was
  not looked for, so the answer was "no entry" after five seconds.
- The docs say that cooldowns, concurrency limits and in-memory Views do
  nothing useful on Cloudflare Workers, where a bot lives as long as one
  request. Opening a View there logs a warning.
- An HTTP bot with persistent Views or flows but no signing key, or with flows
  and no store, fails at `build` instead of at the first use, as a client
  does.
- The features `http-mode` and `webhook-events` together compile for wasm32,
  where webhook events add nothing.
- `rda-postgres`: expired entries and old dead jobs are deleted 1000 at a
  time. With very many of them, the one statement ran into the statement
  timeout and nothing was ever deleted.
- `rda-postgres`: while the server does not answer, calls that wait for the
  same connection attempt fail together with it instead of trying again one
  after another, which made late calls wait for minutes.
- Refreshing the OAuth2 tokens of users no longer leaves a record per user in
  the store for good: the refresh leases have 1024 names instead of one for
  each user.
- A panic no longer takes a part of the bot down for good. A gateway shard
  whose connection panics (a bug, or the bot's own metrics sink or recorder)
  resumes its session on a new connection, counted in
  `rda_task_restarts_total{task="shard"}`; before, it stayed silent while the
  health endpoint said it was ready. The rate limiter starts over, cache
  sweeps go on after a filter of the cache policy panicked, and a cache
  command that panics is given up (`CommandOutcome::Panicked`) instead of
  ending the client. A worker behind a broker starts the processing task of a
  shard again.
- `Client::run` returns an error, not `Ok(())`, when a part of the client
  crashed that cannot be started again, so a service manager restarts the bot.
- A metrics sink that panics (`ClientBuilder::metrics_sink`) loses that one
  value and nothing else.
- A server whose cached data cannot be repaired, such as one a member model
  panics for, is fetched again more and more rarely, up to once a minute,
  instead of every second.
- Ogg Opus made of several streams, one after the other, plays to its end:
  files put together with `cat`, and live stations that start a new stream for
  each title. A file ended after its first part, and a live source went on in
  silence. The length of such a file is that of all parts.
- `EditTracking::track_deletion` also deletes the bot's answers when the
  invoking messages are deleted in bulk, as purge commands and moderation bots
  do. Until now only a message deleted on its own took its answer along.
- **Prefix commands take ordinary text.** A command with a flag refused more
  than 64 words and any quote that is never closed (`'tis the season`), and an
  `Option<T>` or `greedy` option before a free text did the same with the
  quote. Such text now goes to the `rest` option as typed.
  `Args::token_if_closed` reads an argument that may be left out.
- A `prefix_only` command is no longer refused because a server denied some
  other command under Server Settings > Integrations. Where the whole bot is
  denied, the answer does not point to a slash command that does not exist
  (`rda-command-denied`).
- A click that `View::check` refuses does not keep the View open: it closes
  when it would have without the click.
- **A request right after the bot changed its own permissions is sent.** The
  permission preflight used the cache, which had not heard of a role or an
  overwrite the bot had just changed, and refused the next request with
  `MissingPermissions`. For five seconds after such a change Discord decides.
  `add_roles` and `remove_roles` do not build on a cached role list that the
  bot has just changed either.
- `create_channel(..).require_tag(true)` works: Discord ignores the flags of
  a new channel, so they are set with a second request.
- Permissions in a voice channel that the bot or a member is connected to
  without View Channel are unknown, not empty, so requests there are sent.
- A bot without `persist_sessions` ends its gateway sessions when it stops,
  so Discord shows it offline at once.
- `check_target` asks Discord for the server when a member has a role that
  is newer than the copy at hand. In HTTP mode, a moderator could act on
  somebody above them for up to ten seconds.
- With `CachePolicy::thread_members`, the cache knows the permissions of
  listed members in private threads.
- `ChannelIdExt::sync_overwrites` checks for Manage Channels too, which
  Discord asks for.
- `GuildIdExt::bulk_ban` returns who is banned when a later batch fails,
  instead of only the error.
- `OAuthManager::forget` also drops a token that could not be saved.
- When the private answer after a public "thinking..." could not be sent,
  the user gets a note instead of nothing.
- A click on a form of a shared flow that somebody else has open is answered
  with a note.
- `wait_for` no longer loses an event that arrives together with its
  timeout.
- `Request::max_wait` limits the waits of all attempts together. Each
  attempt could wait as long again.
- Deleting new messages, those older than two weeks and the others is rate
  limited apart, as Discord does it. A purge of old messages drew 429s.
- A 401 for a missing scope no longer turns off a user token that works.
- `Debug` of `Redirect` and `AuthorizationUrl` hides the `state`.
- An embed, file, reaction or sticker of a message that cannot be read is
  left out, and the message arrives.
- `rda new --template community`: `/welcome`, `/server-log`, `/starboard`
  and `/ticket-panel` refuse a channel the bot cannot write in and a role it
  cannot give, instead of failing later where only the log shows it.
  `/welcome` names a placeholder that does not exist, and the invite link asks
  for Attach Files, which saved tickets need.
- The dry run of `rda commands sync` and `rda linked-roles sync` no longer
  prints a command to copy that has lost `--global` and the other arguments.
- `rda jobs --help` says that `cancel` also stops a running job.
- The guide's `/give` for points no longer asks for the bot to have Manage
  Server.
- A Redis worker no longer counts an event as delivered that it read and
  never handed to a handler, because it shut down or lost touch with Redis for
  a while. After a few of those, events were quarantined unseen.
- Workers with hundreds of partitions renew their leases side by side, and a
  partition whose lease or pending events cannot be taken care of does not
  hold up the others.
- The NATS and Kafka brokers keep the progress of a partition small while
  one event takes long. It grew by 8 bytes with every event handled meanwhile
  and was written as a whole each time. A partition with over 1,024 such
  events gets a record that workers of 0.1.1 cannot read, so update all
  workers.
- Of two gateway proxies with different partition counts that start
  together, one is refused. Both could pass the check.
- `rda-proxy rest` with shared limits lets other requests on a new route go
  at once when it refuses one, instead of after ten seconds.
- The gateway proxy lets at most 128 member requests and similar commands of
  workers wait for a shard, drops those whose worker gave up meanwhile, and
  sends presences and voice states without waiting behind them. After a burst
  of requests, a voice join could go out minutes late.
- The gateway proxy says in its log when it drops worker commands for their
  age, which also happens when the clocks of the two differ.
- Two gateway proxies that started in the same millisecond, in containers
  with the same process ID, could both run a shard.
- `Client::request_members` ends with the new `ChunkError::ShardStopped`
  when the shard that asked stops, for example in a reshard, instead of
  waiting ten seconds for an answer that cannot come.
- `is_replay` is right again after a process that stopped before Discord had
  sent the missed events: the process after it took them for new ones.
- The Kafka broker reads a topic that was deleted and created again from its
  beginning, as the NATS broker did already. Its events were skipped, and
  later ones could end up in quarantine without a handler having seen them.
- The NATS and Kafka brokers create a stream or topic that vanished while
  the bot runs. Publishing and reading failed until a process was restarted.
- Kafka: a worker asks for 256 KiB of a partition at a time instead of 4
  MiB. A worker that had to catch up on 256 partitions could hold 1 GiB of
  events.
- `KafkaLogBuilder::connect` no longer tries to create topics that exist,
  which accounts without that right were refused.
- The Redis broker acknowledges an event that failed too often only once it
  is in the quarantine stream. When Redis refused to store it there, for
  example because it was out of memory, the event was gone from both.
- A worker on the Redis broker goes on reading its partitions while the
  cache snapshots of newly taken ones are fetched. One gateway proxy that did
  not answer held up every partition of the worker, long enough for
  interactions to fail.
- `rda-proxy gateway` survives an outage of Redis. A shard whose session
  lease could not be renewed for about 18 seconds used to end the whole proxy,
  without saving a session. Now only that shard disconnects, keeps the events
  that are not published yet, and resumes its session once it has the lease
  again.
- Resharding across processes no longer disturbs the cache of the shards
  that still serve. While the new shards wait for the cut-over, their events
  used to leave positions in the cache that made it skip the serving shards'
  events, and their `GUILD_CREATE`s replaced complete member lists with
  partial ones. Now they add only the guilds that no connected shard of the
  process serves; if the new generation is given up, those guilds are removed
  again. After the cut-over, `ClientBuilder::chunk_guilds` asks for the
  members that are still missing. `Stages::standby` (with `Standby` and
  `StandbyState`), `Cache::expect_shard_guilds` and `Cache::set_shard_total`
  offer the same to programs that run shards themselves.
- A session lease that is lost while the new shards of a coordinated reshard
  wait gives that shard generation up at once. Before, the cut-over went ahead
  when the shard had already been reported ready, and its guilds got no events
  until the next restart.
- After a long stall, such as a suspended machine, a voice call goes on at
  once where it was, instead of preparing and dropping every frame it missed.
- A song from a finished HLS playlist no longer ends when one of its pieces
  fails to load once: the piece is asked for up to three times.
- Songs of a voice queue that repeats as a whole stay in it when
  `Call::play_only` takes over: the song that played goes to the end, as after
  a skip.
- A voice connection that a Lavalink node did not take is sent again: a few
  times when the node answers with an error, and when a node that was away for
  a moment is back. Before, the player went on without being heard.
- A Lavalink player whose guild got a new gateway session, and whose channel
  Discord did not let the bot join again, is removed after 90 seconds with a
  `PlayerDisconnected` event (`LavalinkBuilder::reconnect_timeout` sets the
  time). Before, it stayed for ever, and joins of the same channel failed.
- A voice call outlasts a network outage of more than about 25 seconds. A call
  that lost its voice connection waits for a new one for 90 seconds instead of
  the join timeout (`VoiceBuilder::reconnect_timeout` sets it), and time in
  which the guild's shard is offline does not count. After a new gateway
  session, more than about 110 calls on one shard get enough time to join
  again.
- `Voice::join` asks Discord again when an earlier question for the same
  channel got no answer, instead of waiting for it.
- Voice calls and Lavalink players go on when the client starts more shards
  while it runs: they join their channel again through the new shards. Before,
  the shard that Discord closed ended its calls, the new shards interrupted
  others while they connected, and the rest ended with the old shards.
- A task, job, flow or component handler with more than seven parameters no
  longer makes Clippy complain about `too_many_arguments`; commands already did
  not.
- Resharding waits until all new shards are connected at the same time. A shard
  that lost its connection while the others still connected left its servers
  without events after the switch, and `Client::health` and `Client::shards`
  showed it as ready.
- `LocalStore` works again after the disk was full or failed for a moment. Every
  later operation failed until the bot was restarted.
- A shard that starts a new session while the bot's event queues are full keeps
  the session. It gave up on it after two seconds and tried again each minute,
  which could use up the day's session starts.
- Jobs that come faster than the catch-up pace no longer keep a queue behind
  for good: the pace rises until the worker gains on the queue, and a warning
  says so. A pace set with `CatchUp::rate` is kept.
- Attachments between 16 and 20 MiB can be downloaded, and larger ones with
  `max_size`. The client read at most 16 MiB whatever it was asked for, and the
  error named the file's own size as the limit. A large download also has more
  time than 15 seconds.
- A connection that could not be made in time fails with
  `TransportErrorKind::Connect` instead of `Timeout`. The request was never
  sent, so it is tried again, also a `POST`.
- One unusually long rate limit window no longer makes all later windows of
  its bucket as long, which let requests wait, or fail, that Discord would have
  accepted.
- The first message of a forum post (`create_post`) passes the outgoing
  middleware, and with it the client's default for mentions, like every other
  message sent through a context.
- `check_channel_choice` checks Send Messages In Threads for a thread instead
  of Send Messages, which does not count there. It accepted threads the bot
  could not write in and refused others it could.
- A `shutdown_grace` of a job worker or of the tasks over ten seconds has an
  effect. The client ended after ten seconds whatever they said, so a job that
  needed longer was cut off and lost an attempt.
- An event of a guild whose handler outlived its `GUILD_DELETE` no longer
  disturbs the order of the guild's events when the bot is back in it.
- An error handler that returns `Ok` without an answer, such as one that only
  logs, no longer leaves the user on "thinking…". They get a short note, and
  the log says once which command it was.
- Follow-ups and edits of an interaction wait for the rate limit, up to 10
  seconds. They failed at once with `HttpError::RateLimited`, so a loop of
  `ctx.followup(..)` lost its last messages. The first answer still never
  waits.
- A request never waits longer than its `max_wait` for a permit. Behind an
  earlier request on the same route it did, also with a `max_wait` of zero.
- `types = [..]` of an `Attachment` option is checked for files of a message
  too, not only in the slash form of a command.
- A call whose connection was lost while a move to another channel got no
  answer could end instead of going back to its channel, and its tracks and
  queue with it.
- A request waited for ever when the task of the rate limiter had been aborted
  or had panicked. It now fails with `AcquireError::Unavailable`.
- A bot in many large servers reconnected while it started: when the data of
  the servers came faster than the bot took it and filled the 64 MiB a shard
  may keep waiting, the shard closed its connection at once. It now stops
  reading until there is room, and reconnects only after two seconds without
  any.
- `Jobs::cancel` says what happens to a job that is running: its worker stops
  it at the next renewal of its claim. It said that the run finishes.
- File types of an upload option are sent in lower case, as Discord keeps
  them: a command with `.PDF` looked changed at every start.
- The permission check before a request covers the slowmode of a thread and
  unlocking one, which need Manage Threads too.
- `Modal::validate` also finds file types that Discord does not know, texts
  over 4000 characters together, a checkbox group of which nothing can be
  chosen or too much is preselected, and an `id` used twice.
- `rda-proxy` was built without TLS for Redis, so a `rediss://` URL, which it
  accepted, could not connect.
- `Ffmpeg`: an FFmpeg that was installed by a package manager such as
  Chocolatey or Scoop, which put a small program in front of it, could run on
  after its track was dropped. It now ends with the track.
- A button whose template separates numbers with `-`, such as
  `move:{x}-{y}`, was "no longer valid" when the first number was negative.
- A job is not run again when Discord did what it asked for and only the
  answer could not be read: it sent its message once more with every
  attempt. It moves to the dead jobs at once, with the reason
  `DeadReason::AnswerUnreadable`.
- The rate limiter of a dropped REST client could stay in memory: its task
  was woken just before the last handle was gone, and then slept for good.
- `split_message` cut through the ``` of a code block when it had to cut a
  long word next to it, and the block then showed as plain text.
- Rate limits: a slow request that reaches Discord when the next window has
  begun counts in that window. Until now one request too many could follow, and
  Discord answered it with a 429.
- `FakeGateway` told every shard in `READY` that it is shard 0 of 1. It now
  names the shard that identified, so tests with several shards see what
  Discord sends.
- The first reply after `ctx.defer_ephemeral()` was public unless it was marked
  `.ephemeral()` itself. It now fills the private placeholder and stays
  private.
- `ctx.confirm(..)` and `ctx.paginate(..)` missed a click that came before
  Discord had confirmed the message. They no longer ask Discord for the message
  either, and two confirmations of one command have different buttons.
- The user of an OAuth2 sign-in could not be read when Discord left out
  `locale` or `mfa_enabled`.
- A panic while events were waiting, for example a failed assertion in a
  test, ended in a stack overflow that hid its message.
- Commands named with a raw identifier (`r#move`) no longer fail to compile.
- An event handler that panicked or ran over a minute ended without a word and
  took the other handlers of its event with it. Both are now reported to
  `on_event_error` or logged.
- 128 open prompts, forms or waits for a click stopped every command of the
  bot. A handler that waits gives its place back.
- `PollEnded` never came for the bot's own polls.
- A giveaway of `rda new --template community` could name its winners twice
  when the bot stopped just after it had sent the message, or when
  `/giveaway end` came as the time was up.
- A burst of events no longer makes a shard close its connection and resume.
  64 waiting events were enough for that. Up to 1,024 may wait now, and a
  shard whose channel is full waits up to 2 seconds for room.
- The rate limiter no longer looks at every waiting route for each response.
  With thousands of requests to different channels waiting for the global
  limit, that kept a processor core busy.
- The message cache counts the text of embeds, components, polls and forwarded
  messages. It counted 256 bytes for each, so it could hold several times its
  byte limit.
- `Cache::guild_of_channel`, which many requests ask first, remembers that a
  channel is in no cached guild (a DM, for example) instead of looking through
  every guild each time.
- A compressed gateway message that waits no longer keeps 32 KiB of memory for
  itself, and a dropped message larger than the limit no longer leaves a
  buffer of that size behind.
- The memo of fetched guilds and channels keeps an answer when only other
  guilds changed while it was on its way. In a large bot it hardly kept any.
- Handlers, streams, waits and middleware share one copy of an event. Each of
  them made its own, for `GUILD_CREATE` a copy of the whole guild.
- An open `wait_for` or `collect` is only asked about events of its kind, and
  no longer copies each of them before its filter runs. With hundreds of open
  waits on messages that took a good part of a processor core.
- `rda` builds with `oauth` as its only feature beside a TLS backend.
- On `wasm32`, a wait longer than about 24 days no longer wakes its task all
  the time (Node.js turns such a timer into one of 1 ms).
- A bot whose sessions may be resumed for longer than ten minutes
  (`Persistence::max_session_age`) resumes them with a cache, too. The cache
  snapshot expired first, so the shards identified instead.
- A shard is connected after `RESUMED` whatever sequence number the event has.
  One that repeats the last number was dropped as a duplicate, and the shard
  reconnected again and again as if the connection were dead.
- A 429 with the scope `shared` that names no bucket is not counted as an
  invalid request, and `TooManyKind::Shared` is reported for it. Later
  requests still wait until it ends.
- A rate limit bucket with a reported limit of zero opens again after its
  window.
- Jobs in a queue that no registered job names any more (the job moved to
  another queue or was removed), and in shard parts after `shard_affine` was
  removed, waited for ever and were not listed. The client now runs them, with
  a warning, and listings and `rda jobs` show them.
- An older build's `GuildConfig::update` deleted the settings fields a newer
  build had saved.
- A click on a flow that a newer build started, or that this build does not
  have, ended the flow. It is now left alone.
- A persistent View whose state no longer parses only said "This menu
  expired." The log now has the reason.
- A cluster task whose schedule was changed ran at once for occurrences the
  old schedule never had. The new schedule counts from the first start.
- A form opened before a radio group, checkbox group or checkbox was added
  read the new field as unanswered. The user is now asked to open the form
  again. For other optional inputs that are missing the log has a warning.
- An error about a checkpoint that does not parse names the job and the way
  out.
- `GuildCache::member_count` documents that it is `None` after a resume from a
  snapshot of 0.1.0 or 0.1.1.
- A move to a channel that is full or closed to the bot no longer ends the
  music: `join` fails, and the call or the Lavalink player goes on in its
  channel. Before, any member could end everybody's queue that way.
- The timeout of an old `join` no longer ends a newer one, and a `join` that
  nobody waits for any more is undone.
- A Lavalink node that restarts or hangs no longer stops the queues of all
  servers: its players are restored in the background, 16 at a time.
- A call or player that someone moves waits for the new voice server instead
  of connecting to the old one with a token that is no longer valid.
- A late "left the channel" of the old gateway session no longer ends the call
  or the player that is joining again.
- A Lavalink player asks for a new voice connection when Discord closed it
  with 4006 or 4009, up to three times in a row.
- A Lavalink track that fails before the node has answered no longer blocks
  the queue.
- `PlayerMoved` is also sent when only a later attempt to move a player to
  another node succeeds.
- `Player::play` sends the track's `user_data` along.
- `Recording::start` fails with `CallEnded` when the call has ended, instead
  of a recording whose `next` waits for ever.
- `Call::play_only` keeps the queue's song that is still loading, and holds
  back songs that were pushed just before.
- A crossfade into a song with `start_at` is at most half of what is left of
  that song.
- Ogg Opus files whose packets are not 20 ms long play at the right speed.
- A presence set while the bot runs stays when the bot reshards, and when a
  shard starts again after its session lease was lost. Before, the new shards
  showed the presence the client was built with. A presence of one shard
  (`Client::set_shard_presence`) lasts until the shard count changes.
- `set_presence` reaches the shards of a bot that runs in several processes
  after a coordinated reshard. Before, it went to the shard numbers the
  process had at the start, and failed or missed some of the new ones.
- `Cache::role_block_for` no longer says that an administrator would give more
  than they have, for a role with a permission this version does not know.
- `MockWeb` finds the answer for a link however it is written. Before, an
  answer for `https://example.com` was never used, as the request asks for
  `https://example.com/`.
- The documentation says what the code does for cooldowns with several uses
  (all at once, then one back every `period / uses`), `wait_for_modal`,
  `Paginator::timeout`, the menu of `/help`, `GuildCommands::list`,
  `Cache::message`, `TaskControl::runs` and `is_running`, `count` and
  `channel_id` of audit log entries, and `RequiredPermissions::check`.
- A user who closed a form that a View's action opened blocked the whole View
  until the form's time was over. Now the same user can click again, and
  others are told that someone is filling in a form.
- A flow went on waiting for a modal that the user had closed. The button
  opens it again now.
- A wrong value in a flow's modal ended the flow. The user is told what is
  wrong and can send the form again.
- After an edited prefix command ran again, a click on the new question could
  answer the question of the run before.
- A flow that started with a private message went on in public after a modal.
- `ctx.modal()` answered a wrong value with "Something went wrong" before it
  explained it.
- A View kept old buttons, embeds or text that its new render no longer has.
- The end of `ctx.paginate` wrote its last page over what a handler of one of
  the page's own buttons had written.
- Buttons made before a custom ID template changed say that they are no longer
  valid, instead of "Something went wrong", and cost no cooldown.
- A job that removes the buttons of an expired persistent View tries again
  after a server error.
- The menu and buttons of `/help` still mean the same category after a release
  that adds another one, and members who can use no command are told so.
- The names that servers give their own commands no longer become metric
  labels.
- `ctx.audit_for` named the wrong moderator when two changes to the same
  member, channel or role came shortly after each other, and explained a
  member who left with the kick before. An entry must now have the change that
  the event shows, and a kick or ban explains one event.
- `rda dev` restarts the bot when `rda.toml` changes.
- The `community` template opens one ticket for a double click, and removes
  copies from the starboard when the reactions are cleared or the message is
  deleted.
- Clicks on a View, and the answers to a flow, now go through the error
  handlers and the switch of the plugin that opened them, as the rest of the
  plugin does. A panic in a View's action reaches the error handlers too.
- A subcommand that keeps panicking no longer closes its whole group: each
  subcommand has a circuit breaker of its own.
- `Tasks::on_error` of a plugin's registry is told about that registry's
  tasks; it was dropped when the bot or another plugin had tasks already.
- A playlist of a live stream (HLS) takes no more memory than its text, even
  with a long link or header for every piece.
- A stream whose pieces have no audio ends after a few of them, instead of
  loading one after the other without playing anything.
- `OggOpusWriter` and `WavWriter` fill a pause only as far as time has really
  passed, so timestamps that jump ahead cannot make a recording grow without
  end.
- `NatsLog::builder` takes several URLs separated by commas, as its
  documentation says; such a list failed to connect.
- One presence, activity, voice state, scheduled event, stage instance or
  soundboard sound that RDA cannot read no longer costs the whole server when
  the bot starts or a member list arrives: only that entry is left out and
  counted as dropped. The same goes for one unreadable component of a message.
- An activity with the application ID `0` has no application, instead of
  failing the presence it is in.
- Received components read without the fields Discord documents as optional:
  `id` (0), `min_values` and `max_values` (1), `spoiler` (`false`), and
  `divider` (`true`) and `spacing` (small) of a separator.
- A shared client theme without a base theme no longer fails its message
  (`Unset`), nor do missing `flags` or `components` of a forwarded message or
  a search result.
- Scheduled events without exceptions of their recurrence, AutoMod actions
  without `metadata`, and a lobby, resolved member, created thread or template
  channel without `flags`, counts or `template` no longer fail to parse.
- An upload of a large file no longer fails after 15 seconds: it gets two
  minutes. An upload that takes too long on a slow connection no longer counts
  as an outage of Discord.
- A request over a REST proxy waits as long for its turn as the caller allows.
  The proxy used its own limit, and the client gave up after 15 seconds.
- `rda-proxy rest` gives uploads two minutes to reach Discord.
- An error message longer than Discord allows is cut instead of not shown, and
  a message about an error that cannot be sent is logged.
- The cause kept by `user_context` and `into_user` is in the log, in the field
  `causes`.
- A failed command sync at the start counts as the request that failed: an
  outage exits with 75, and `http_error()` and `retry_class()` work. For a dev
  guild the message names the server and the setting it came from.
- Texts about a missing state, a refused removal of commands and an unused
  voice manager name the methods of the client builder.
- A task, job, webhook event handler or outgoing middleware that panics has
  the panic's message in its error.
- With `CommandSyncPolicy::leader`, going back to the version before within
  ten minutes left the commands of the newer version on Discord. Two versions
  that start at the same time now sync one after the other.
- A dry run with `CommandSyncPolicy::leader` took the lease without
  registering anything, so the other processes skipped their sync.
- A plugin with cluster tasks could not register them: a bot with cluster
  tasks of its own panicked, and a task renamed because of a taken name never
  ran. A control taken before the rename now controls the task.
- Jobs enqueued by a plugin's commands in an `HttpBot` were lost; they are
  saved in the bot's `Store` now.
- A panic in a task's `before` or `after` hook or in the tasks' `on_error`
  handler ended the task without a word. A panic while an `on_stopped` handler
  or a hand-written `JobHandler` was called ended the shutdown or the queue's
  worker.
- `OAuthManager::revoke` forgot a refreshed token that was not saved yet when
  Discord could not be reached, so trying again revoked the wrong one.
- `KvTokenStore::previous_key` with a key that has the ID of the current one
  could not read its tokens.
- A stop signal or `Client::shutdown` during start-up (reading the
  application, syncing the commands, waiting for a rate limit) was only
  noticed once the shards ran. `rda-proxy` notices it, too.
- A run that failed at start-up left its tasks behind, and a second run of the
  same client had no cache sweepers and no detection of clock jumps.
- After a reshard to fewer shards than processes, a process without shards
  reported all of them in its health and worked on the jobs of every shard.
- On a Redis Cluster, a conditional write whose answer was lost could report a
  conflict with itself.
- The settings cache of a store looked through all its entries at each read
  once it had more than 4096 fresh ones.
- The `old` member of an event shows the username, global name and avatar from
  before the event, also when a presence update told the change first. It
  showed the new ones.
- Permission and moderation checks work again after a role of the bot was
  deleted; they gave no answer until the bot's next member update.
- A shard lease whose store does not answer is given up in time, and one slow
  lease no longer holds up the renewal of the others.
- Presences that come with requested members reach the cache.
- `chunk_guilds` goes on after a restart that resumes the session: guilds
  whose members were not all loaded are requested.
- A shard that resumes the session of an earlier process sends the configured
  presence.
- A second `GUILD_MEMBER_ADD` for a member the cache has does not raise the
  member count.
- A log broker consumer stops handing out the rest of a batch when its lease
  on the partition is gone.
- A presence or voice state update whose write failed goes out on the next
  connection.
- A voice state that arrives after its member left the guild does not bring
  the member back into the cache.
- A lost chunk of a member request is logged, and `chunk_guilds` asks again.
- A former owner leaves a cache that kept them for owning the guild, and a
  private thread the bot was removed from leaves the cache.
- `RDA_MODE=dry-run` and `rda dev --dry-run` were ignored by HTTP bots, which
  sent everything to Discord. They are dry runs now.
- A Kubernetes Service with a name such as `rda-rest` stopped bots and proxies
  from starting: the variables Kubernetes adds for it were refused as unknown
  settings. The Helm chart and the StatefulSet of `rda new` also turn them
  off.
- `HttpBot::serve` and `WebhookEvents::serve` stop when `rda dev` restarts
  them, instead of being killed after 30 seconds.
- A webhook events path without a leading `/` is an error instead of a server
  that answers every request with `404`.
- `rda commands check` and the other commands that read the bot's commands no
  longer need a token, or the public key of an HTTP bot, as documented.
- What a bot prints no longer ends up in the output of `rda jobs --json` and
  other commands that run the bot.
- `rda new` accepts a folder that holds only `.git`, and puts a path with
  spaces in quotes in the steps it prints.
- `rda entitlements`, `rda linked-roles` and `rda webhooks` no longer say that
  Discord refused a request that never reached it.
- `rda::telemetry` no longer panics on wasm32.
- The role menu recipe refuses roles that the member could not give
  themselves, and offers a role that was given twice only once.
- The music page starts Lavalink for the bot's own machine only and turns off
  its source that opens any address a member types.
- The guide adds features with `cargo add`, which keeps those the bot has, and
  names the feature wherever code needs one. The feature table has `oauth`.
- The README and the guide take the examples from the release instead of
  `main`.
- Corrected in the guide: files in prefix commands, the time limit of
  handlers, when to defer, work that goes on after an event, features of the
  voice client, the intents of the gateway proxy, and links to the wrong page.
- Guide: the program of *Call a web API* did not build in a new project, and
  the example of *Per-guild settings* never posted its welcome message.
- Guide: the service in *Put it online* gives the bot a folder it may write
  to. Without it, a bot with `Store::local("data/bot.redb")` could not start.
  The container page says how to keep the bot's data when the container is
  replaced, and its token file can be read by the bot.
- When Discord refuses a request with "Invalid Form Body", the error says
  which fields are wrong and why (`embeds[0].title[BASE_TYPE_MAX_LENGTH]:
  ..`). A refused command sync names the command too.
- A limit below a bucket, such as the one on renaming a channel, no longer
  holds every other request of the route when Discord sends the headers of the
  bucket with it.
- `emoji(..)` of onboarding options, welcome channels and soundboard sounds,
  and the emoji of a poll answer, take a custom emoji written as in a message
  (`<:name:id>`), as buttons do.
- `Modal::validate` finds an empty title, label, description or text, a text
  that is too long, and a custom ID of an input that is empty or too long.
  Discord refused these modals before.
- An empty text in a `Section` is found before the message is sent.
- `FileDisplay::new("my file.txt")` finds the attachment, whose name is
  changed to `my_file.txt` when it is uploaded.
- `disable_components` and `disable_on_timeout` also gray out the items of
  overflow menus.
- `Fetcher::get` names the status of an error page that is larger than the
  size limit, instead of "the file is larger ..".
- `FetchPolicy::hosts` accepts names with letters beyond ASCII.
- An answer to an interaction no longer counts as sent when no connection to
  Discord could be made: it is tried again while there is time, and then fails
  with an error.
- A gateway that accepts connections and drops them before the shard could
  identify costs neither the session nor a pause of 30 minutes; nor does a
  failed TLS handshake.
- A correction of the system clock by less than ten seconds no longer
  reconnects every shard.
- A shard notices sooner that its connection died while a Windows machine
  slept.
- A cron task no longer stays silent until its old next time when the system
  clock is set back by five minutes or more; the same for cluster tasks.
- `add_roles` and `remove_roles` without the `GUILD_MEMBERS` intent gave back
  roles a moderator had taken away, and failed for a member with a role that
  was deleted.
- `purge` failed when a message could not be deleted by anyone, such as the
  first one of a thread, or when somebody deleted a message meanwhile. The
  same goes for `bulk_delete` with a single message.
- `content_safe` left a mention in place when a character such as `ü` followed
  it closely.
- `strip_markdown` kept the closing marker after a link (`||https://..||`).
- `create_thread` checks the name before it sends anything.
- `Args` refused messages of more than 4000 bytes, which a normal message in
  Chinese, Japanese or Korean can have. The longest message Discord allows now
  fits in every script.
- A paginator kept the image of the page before when the next page had no
  file.
- `Attachment::save` writes the file on a thread of its own, so a slow disk
  does not stop the bot's other work.
- An error after an inline form (`ctx.modal`) is shown where the user sent the
  form. Before, it came as a second message, and the form got a "thinking..."
  placeholder that never went away. A form that the handler answers elsewhere,
  or not at all, no longer leaves one either.
- Clicks and forms that a waiting command takes are answered like the command:
  ephemerally if it is `ephemeral`, and through the outgoing middleware of its
  plugin. Actions of an in-memory View are ephemeral by default if the command
  that opened it is.
- Waits inside a slash command, click or form (`wait_for`, `collect`,
  `wait_for_component`, `ctx.modal`) end shortly before the handler's own time
  limit. Before, a long wait was cut off with the handler, and the code for
  "nobody answered" never ran.
- A group and its subcommand with a `concurrency` limit of the same name no
  longer block each other: the use counts once.
- A user who closed the form of a command with a `concurrency` limit can use
  the command again at once, instead of after the form's timeout.
- The buttons of `ctx.confirm` and `ctx.paginate` go away when the handler is
  stopped while it waits, for example by the `Timeout` middleware. A click on
  one left by a crash says "This menu expired."
- **Views show their last state** The next click on a View, and its
  `on_timeout`, wait until the message shows the render of the click before.
  Before, a slow update could land last: the message then showed an older
  state, or live buttons on a View that was closed.
- A View does not time out while one of its actions runs; its time without
  clicks starts again when the action ends.
- Clicks that wait for their turn on a View no longer count toward the
  handlers that run at the same time, so they cannot keep commands from
  running.
- `ctx.confirm(..)` and `ctx.paginate(..)` turn other people's clicks away
  without holding up the prompt. More than 16 of them at once ended it as
  "timed out" before the right person's click was read.
- An expired persistent View or flow prompt made of components alone keeps
  them, grayed out. RDA tried to remove them all, which Discord refuses, so
  the buttons stayed usable.
- `flow.finish(..)` removes the embeds, the text and the buttons of the last
  prompt when the final message has none of its own.
- The documentation of `Confirm::ephemeral` says what happens to a deferred
  answer of the other visibility.
- Views with `remove_on_expiry` lose their buttons, and flows end, on time in
  every bot with a store. That needed a job the bot had to register, and
  nothing said so when it did not. A View that cannot do it, because the bot has
  no store, is a warning when the bot is built.
- The `defer` setting of `#[component]` and `#[modal]` (and of
  `ComponentBuilder`) works for handlers added with `.components(..)` and
  `.modals(..)`. It was ignored, so a click could be acknowledged before its
  handler opened a modal.
- After the gateway proxy reshards to more shards, the new shards show the
  bot's presence too, and one set while they connect is not lost.
- `rda commands check` and the command lock of `rda-test` said "up to date"
  when only a limit of an option, its channel or file types, its
  `autocomplete`, a choice's name or the order had changed. Every difference
  is now reported: a tighter limit as breaking, a looser one as a setting,
  names and order as cosmetic.
- A guild template with a permission overwrite for `@everyone` could not be
  read, because its placeholder ID is `0`. `GuildTemplateSnapshot` also has
  the `icon_hash` of the guild.
- The `Debug` output of a `ProvisionalToken` showed its `id_token`.
- The cursor of a pager said "at the end" after `discard_buffered()` or a
  `drain()` over its limit dropped items of the last page, so resuming from it
  missed them.
- An empty path parameter, such as an empty invite code, fails as
  `HttpError::InvalidRequest`, as documented, not as `InvalidBody`.
- The accessibility advice for embed images names the method that exists,
  `EmbedImage::description`.
- `i18n!`: a message that shows another one (`{ intro }`) also asks for the
  variables of that message. They were missing from its struct, so the text
  could not fill them in.
- `#[job]`, `#[task]`, `#[choice]`, `#[modal]` and `#[meta]` refuse a key that
  is given twice; the last one won without a word. A mistake in a `#[job]` or
  `#[task]` no longer causes further errors where the function is used.
- `#[view(timeout = mins(2))]` works without importing `mins`.
- `rda-proxy gateway --intents` refuses a number with bits that are no intent.
  It dropped them without a word, so a mistyped number went unnoticed.
- `TaskCtx::guard` said a singleton still holds its lease between 60% and 67%
  of the lease's time without a renewal, although the holder gives it up at
  60%.
- `Jobs::drain` keeps to the queue's `global_limit`. It ran jobs beside the
  slots that workers take.
- `EntitlementEvents::reconcile_every` with an interval of zero listed the
  entitlements without a pause; the shortest interval is one second.
- `ClientBuilder::build` lists problems with prefix commands and with
  `chunk_guilds` together with all others, not alone.
- Tuples of components and modals nest, as the compiler's hint says:
  `.components(((a, b), c))`.
- The `features` label of `rda_build_info` names every feature that changes
  what a bot does, such as `postgres`, `nats` and `kafka`.
- Webhook events: the documentation of `shutdown` said that running handlers
  are canceled. They are waited for, up to ten seconds.
- `rda-test`: a role, member, channel or thread event for a server that was
  described without that list is kept instead of dropped, and each
  `Invocation::entitlement` has its own ID and the user it belongs to.
- `Debug` no longer prints the join, spectate and match secrets of an activity.
- The documentation says what each query setter does, which bot permissions an
  event needs, which cache setting fills `old`, what every message type means
  and which language a `Locale` is. About 150 other places said something the
  code does not do, among them the errors of `ClientBuilder::build`, the end
  of a poll, a waiting event handler and the keys of `#[command]`.
- The guide shows `OAuthManager` for the login with Discord and
  `#[derive(RoleConnectionMetadata)]` with `LinkedRoles` for linked roles,
  instead of doing both by hand.
- `Recording::announce_again` posted its notice for a call that had already
  ended. It fails with `RecordError::CallEnded`.
- **Linked roles could not log anyone in.** Discord refuses PKCE together with
  the `role_connections.write` scope, and every link had it. Links with that
  scope leave it out; without a client secret the link says so when it is made.
- **A `View` nobody clicked stayed active forever**: its time only began with
  the first click. It is grayed out after its timeout in any case.
- Voice: a network that blocks UDP was reported as a timeout after many tries.
  It is a `VoiceError::NoUdp`, which says what to open.
- Lavalink: the position of a paused track ran on, and the players of a shard
  that resumed or stopped for good were left in the wrong state.
- `/shutdown` and the other owner commands, `Capabilities` and
  `rda entitlements` handle an application whose owner or counts Discord
  leaves out.
- A too long description or title of a file is an error before the message is
  sent, with the file's place in it.
- Voice: the first words after a call became end-to-end encrypted were lost
  when others still sent them unencrypted.

## [0.1.1] - 2026-12-23

The highlights:

- **Voice without a Lavalink server** plays MP3, AAC, FLAC, Ogg and WAV
  files, links and radio streams, with a queue, crossfades, an equalizer and
  one source for many calls.
- **Everyday helpers** for servers, webhooks, stickers, templates, message
  search, invites and transcripts, so fewer bots need the raw endpoints.
- **Discord's new components:** overflow menus, collapsibles and color
  pickers.
- **Commands:** cooldowns that can be given back, help by category, files in
  prefix commands, and Views and tasks that say what happens at their end.
- **A new guide** that starts at the beginning, with one question per page.
- **Fewer surprises in production:** many fixes to shutdown, reconnects,
  resharding, job workers and the proxy.

`rda-voice` decodes audio files with Symphonia (its `decode` feature, which
the `voice` feature of `rda` includes). Symphonia is licensed under the
MPL-2.0, which covers its own files only, not your bot.

### Added

- Discord's new components: overflow menus (`OverflowMenu`, `MenuItem`),
  collapsibles (`Collapsible`, `CollapsibleItem`), color pickers in modals
  (`ColorPicker`, read with `ModalCtx::color`) and thumbnail sizes
  (`Thumbnail::size`). Menu items are handled by `#[component]` like
  buttons, and `rda-test` finds them in sent messages.
- `rda new --template community` writes a bot with a server log, welcome
  messages, a starboard, giveaways and tickets, each in a file of its own,
  and `rda new --template music` one that plays files, uploads and radio
  stations in voice channels.
- `CreateInvite::only_users` and `role` limit an invite to certain users
  and give a role to those who join; `rda::ext::invite_users` changes the
  list later.
- `ChannelIdExt::clone_channel` copies a channel with its settings,
  permissions and tags.
- `GuildIdExt::edit_event_occurrence` and `restore_event_occurrence` move or
  cancel one occurrence of a recurring event.
- `GuildIdExt::fetch_join_requests`, `approve_join_request` and
  `reject_join_request`; `fetch_role_member_counts`, `fetch_vanity_url`,
  `fetch_widget`, `edit_widget`, `fetch_integrations` and
  `delete_integration`.
- `rda::ext::create_lobby` and `LobbyIdExt` for the lobbies of games that
  use the Discord Social SDK.
- `rda::ext::transcript` turns a channel or thread into a text or HTML file.
- `rda commands` works for bots in HTTP mode: `HttpBot::serve` hands over the
  commands like a gateway bot, and `rda::http_mode::export_commands` does it
  for Cloudflare Workers. New `http-worker` projects have it set up, and the
  tool also reads the token from `.dev.vars`.
- `App::requires_store` lets a plugin say that it needs a store.
- `rda-voice` plays MP3, AAC, FLAC and Ogg Vorbis files, and WAV files at
  any usual sample rate: `Input::bytes` recognizes them, and `Decoded` also
  tells how long a file is. Decoding runs on its own thread, so it does not
  delay the call. The `decode` feature is on by default; `rda`'s `voice`
  feature includes it.
- `Call::queue` in `rda-voice` plays songs one after the other: add, skip,
  shuffle, remove, pause and repeat the song or the queue. The next song is
  loaded while the current one plays, so it follows without a pause. Songs
  come from files, bytes, links or your own code, and `CallEvent::SongStart`,
  `SongFailed` and `QueueEnd` tell what happens. `PlaybackControl` works on
  the queue too.
- `TrackHandle::fade_to` and `fade_out`, and `Call::fade_in`, change the
  volume evenly over a time.
- `Queue::set_crossfade` blends songs into each other.
- `Equalizer` changes the bass, the treble or any band of a track
  (`TrackHandle::set_equalizer`) or of a queue (`Queue::set_equalizer`).
- `Metadata` reads the title, artist, album and length of an audio file, and
  `Song::open_file`, `open_bytes` and `open_url` name songs after them.
  `Song::artist`, `Input::duration`, `OpusSource::duration` and
  `PcmSource::duration` are new too.
- `Input::stream` and `Song::stream` play MP3 and AAC radio streams, also
  HLS ones (`.m3u8`).
- `input::Ffmpeg` plays anything an installed FFmpeg can read, with its
  filters and your own arguments.
- `TrackHandle::repeat` plays a track again a number of times,
  `TrackHandle::reached` waits until it has reached a position, and
  `TrackHandle::duration` tells its length.
- `Call::set_bitrate` sets the bitrate of the encoded audio.
- `FetchStream::url` tells where a link led to.
  `Fetcher::open` in `rda-http` reads any link piece by piece.
- `Input::url` and `Song::url` play audio files from links. `rda-http`'s new
  `fetch` module downloads them: a `Fetcher` opens only `https` links to the
  hosts its `FetchPolicy` allows (Discord's CDN by default), never addresses
  in the bot's own network, and limits size, time and redirects. Use it for
  any link a user gives the bot.
- `VoiceBuilder::leave_when_empty` lets the bot leave a voice channel in
  which it has been alone for a while (`DisconnectReason::Empty`).
- `CallStats::frames_underrun` counts the frames that were silent because
  the audio was not decoded in time.
- `GuildIdExt::edit` changes a guild's name, icon, banner, channels and
  other settings, and `edit_my_profile` how the bot looks in that guild;
  `rda::ext::edit_profile` changes the bot's name, avatar and banner
  everywhere.
- `ctx.reply(..).delete_after(secs(5))` deletes an answer after a while,
  ephemeral ones too; `ReplyHandle::delete_after` and
  `MessageExt::delete_after` do it for messages already sent.
- `GuildIdExt::fetch_stickers`, `edit_sticker`, `delete_sticker` and
  `fetch_ban` (one user's ban, or `None`).
- `ChannelIdExt::delete_overwrite`, `follow` (an announcement channel) and
  `set_voice_status`.
- Guild templates: `fetch_templates`, `create_template`, `edit_template`,
  `sync_template` and `delete_template` on `GuildIdExt`, and
  `rda::ext::fetch_template` for the code or link of any template.
- `GuildIdExt::search_messages` searches a server's messages and waits while
  Discord builds the search index. `HttpError::search_index_not_ready`
  recognizes that answer for direct users of `Api::guild_search`.
- `#[option(flag)]` on a type other than `bool` reads a value from a prefix
  command: `--days 7` or `--days=7`.
- The client logs its gateway intents when it starts and says which handler,
  plugin or setting asked for each privileged one. The error about a
  privileged intent that is not enabled names it too.
- `GuildIdExt::create_sticker` uploads a sticker, and `rda-http` gained the
  three endpoints that take a file in a form: `create_guild_sticker`,
  `update_invite_target_users` and `upload_application_attachment`.
- `http.api().guild_search(..)` takes every filter Discord offers: authors,
  author types, channels, mentions, replies, `has`, embeds, links,
  attachments and the sort order. `thread_search(..)` takes the sort order
  and the tag setting.
- `rda-test`: `Invocation::on_message` sets the message an interaction comes
  from, to test a form that was opened from a button.
- The guide has a new beginning: six short pages lead from creating the
  application to a suggestion box bot that runs on a server
  (`examples/examples/suggestion_box.rs` is the finished bot).
- `Embed::from` turns a received embed into a builder, to change it and send
  it again; `Embed::insert_field`, `replace_field`, `remove_field`,
  `clear_fields` and `field_index` change its fields.
- `Message::system_text` says in English what a system message means, such
  as "Nelly pinned a message."; transcripts show it.
- `GuildCache::members` and `members_with_role` list the cached members.
- `GuildIdExt::edit_incident_actions` pauses invites and direct messages
  during a raid.
- `GuildIdExt::set_stage_speaker`, `set_my_stage_speaker` and
  `request_to_speak` decide who speaks on a stage.
- `ChannelIdExt::sync_overwrites` gives a channel the permissions of its
  category.
- `GuildIdExt::fetch_preview`, `fetch_voice_regions` and
  `rda::ext::fetch_sticker_packs`.
- `PremiumGuildTier::max_emojis`, `max_stickers`, `max_bitrate` and
  `max_upload_bytes`, and `Guild::max_bitrate`, tell what a server can have.
- `clear_*` setters on more requests whose fields Discord lets you empty,
  such as scheduled events, incident actions and voice channel statuses.
- `Registry::rejected` in `rda_gateway::waiter` counts refused waits.
- `StoreErrorKind::TooLarge`: a store or message broker refuses something
  because of its size.
- `Jobs::configure_workers` sets up the job workers the client starts
  (concurrency, visibility, shutdown grace) per queue, and
  `Tasks::shutdown_grace` sets how long running tasks may finish when the bot
  stops.
- `GuildConfig::delete` removes a guild's saved settings without reading
  them, for settings that no longer parse.
- `shard::overlap::Overlap::generation` (rda-gateway): the filter of one
  generation of shards, which tells an event that happened twice from the
  other generation's copy
- `TaskTracker::child` (rda-rt, wasm): a tracker for a part of the tasks,
  stopped without the rest
- Application identity profiles: `Api::update_application_identity_profile`
  and `get_application_identity_profile` store and read the game data Discord
  shows on a user's profile; `list_user_application_identities`,
  `list_application_identities_by_external_id` and
  `delete_application_identity` manage the identities.
- `OAuthHttp::get_my_guild_member` (the user's roles in a server, with the
  `guilds.members.read` scope) and
  `get_current_user_application_entitlements`.
- `Request::optional`, also on the request builders: `None` when Discord
  answers without a body, as `add_guild_member` does for someone who is in
  the server already.
- Request builders with query parameters, such as `ExecuteWebhook`, have
  `files`, `reject_on_ratelimit`, `header`, `query` and `send_with_stats`, as
  plain requests do.
- Typed setters for request fields that take raw JSON:
  `CreateGuildInviteRequest::with_role_ids` and `with_target_user_ids`,
  `PruneGuildRequest::with_include_roles` and
  `ApplicationUpdateFormPartial::with_description`.
- `nsfw` on the raw requests that create and edit commands, `flags` on
  `CreateGuildChannelRequest`, `metadata` on `SdkMessageRequest`,
  `dm_spam_detected_at` and `raid_detected_at` on `GuildIncidentsData`, and
  `clear_secondary_color` and `clear_tertiary_color` on `RoleColors`.
- Values Discord documents but its schema leaves out: five guild features,
  `MessageType::PurchaseNotification` and two connected account providers.
- `#[derive(Modal)]` fields can be more than text: `bool` (a checkbox),
  string enums with `#[derive(Choice)]` (radio buttons), `UserId`, `RoleId`,
  `ChannelId` and lists of them (select menus), `Attachment` and
  `Vec<Attachment>` (file uploads) and `Color`. The new `ModalField` trait
  names what a field shows and reads; an `Option` makes any of them optional.
- More for channels, roles and members: `EditChannel` sets the bitrate, user
  limit, video quality, voice region and all forum settings; role builders
  take `icon`, `gradient` and `holographic`; `GuildIdExt::remove_roles`,
  `ChannelIdExt::unlock`, `MessageExt::remove_reaction` (somebody else's
  reaction) and `MessageExt::link`.
- Component builders have `id`, the number Discord sends back with a
  message's components. `Container::component` and `text`, `Section::text`
  and `MediaGallery::item` add children one by one, so a container can mix
  component types; `Reply::components` and `Reply::attach_files` add several
  at once.
- `ValidationError::kind` with `ValidationKind`, so code can tell a value
  that is too long from a duplicate.
- `Error::http_error` returns the REST error behind an error however it was
  wrapped. `Error::into_user` and `ResultExt::user_context` turn an error
  into a message for the user and keep the original for the log, which
  `or_user` drops.
- `AutocompleteCtx::user`, `member`, `locale` and `guild_locale`.
- Errors about the arguments of prefix commands (missing, wrong form, out of
  bounds, repeated flags, a missing subcommand) are translatable `rda-` texts
  and built in for German.
- A warning at start-up when a `MessageCreate` handler is registered without
  the `MESSAGE_CONTENT` intent, which leaves the text of most messages empty.
- Guide: *Call a web API* (websites, links from users, `Fetcher`) and
  *Outages*.
- `Client::request_channel_info` (the status of a server's voice channels and
  since when somebody is in them) and `request_soundboard_sounds` ask the
  gateway for them.
- Typed flags: `flag_set()` on channels, members, users, attachments, roles,
  embeds, activities, invites and applications gives a set such as
  `ChannelFlags` or `MemberFlags` instead of a number, and
  `Guild::system_channel_flag_set` too. `Attachment::is_spoiler` and
  `GuildChannel::is_obfuscated` answer two common questions.
- `View::timeout` and `on_timeout` give a View its own time to live and a
  last word when it is over; `#[view(timeout = .., disable_on_timeout)]` and
  `#[on_timeout]` do it for the macro, and `Reply::disable_components` grays
  out all buttons and menus of a message.
- Tasks: `retry(3, secs(5))` repeats a failed run, and `Tasks::on_error`
  handles the errors of all tasks in one place.
- Voice: `Call::set_self_mute`, `set_self_deaf`, `channel_id` and `latency`.
- `input::Shared` in `rda-voice` plays one input in many calls at once, such
  as a radio station; it is read and encoded once, however many calls play
  it.
- `WebhookIdExt::edit` and `delete`, `rda::ext::edit_application`
  (description, tags, pictures, install link), the discovery splash, features
  and system channel flags of `GuildIdExt::edit`, and the flags of
  `edit_member`.
- Prefix commands: `Attachment` parameters take the files of the message, and
  `PrefixConfig::on_unknown` gets messages that name no command.
- `#[command(category = "..")]`, also on groups and builders: `/help` and the
  prefix help list commands below the heading of their category.
- `Ctx::wait_for_message` waits for the next message of the command's user in
  its channel, and `EventCtx::is_mentioned` tells whether a message names the
  bot (`Message::mentions_user` for any user).
- Cooldowns: `Ctx::reset_cooldowns` gives back the use of a command that did
  nothing, `cooldown_left` and `reset_cooldown` work on a `Cooldown` of your
  own, and `check_cooldown_for` counts against any key, also
  `CooldownKey::Custom`.
- Audit log: `entry.change("name")` finds a change, `old_as` and `new_as`
  read its values as a type, and `roles_added` and `roles_removed` list the
  roles of a member update.
- Cache: `GuildStructure::channels_in` lists a category's channels in
  Discord's order, and `GuildCache::members_who_can_view` the cached members
  who can see a channel.
- `Error::is_dm_closed` tells that a user takes no direct messages from the
  bot, and `rda-http` names more of Discord's error codes.
- CDN links to avatar decorations can also be JPEG, WebP or AVIF
  (`format(..)`); the default stays PNG, which can be animated.
- Webhook events of games that use the Social SDK: `LobbyMessageCreate`,
  `GameDirectMessageCreate` and their update and delete events.
- `InviteGuild::welcome_screen`.
- Cooldowns can depend on who uses the command: `Cooldown::limit_by` takes a
  function that picks the limit of each use (`CooldownLimit`), and
  `Cooldown::owners_exempt` leaves the bot's owners out. Both work in the
  `cooldown` key, also with `.shared()`.
- `Cache::current_bot_role`, `GuildStructure::bot_role` and `booster_role`
  find the bot's own role, another bot's and the role of the boosting
  members; `GuildRole::bot_id` and `is_booster_role` tell what a role is.
- `Guild::invites_paused`, `dms_paused`, `raid_detected_at` and
  `dm_spam_detected_at` tell whether invites or direct messages are paused
  and whether Discord saw a raid.

### Changed

- The guide is sorted by topic, with one question per page: the long
  pages are split, every recipe has its own page, "How do I ...?" gives
  short answers, and what only large bots need has its own part. Old
  addresses lead to the new pages. "Versions and stability" starts with
  the rules that apply to 0.x.
- Metrics that had a name but no value are recorded now: the wait for an
  IDENTIFY, reconnects because the handlers fell behind, decompression
  errors, sequence gaps and repeats, dropped and quarantined events, channel
  visibility, pages fetched, partly read interactions, and open waits and
  Views. The documentation of `rda::metrics` says which names are still
  reserved.
- Every endpoint method of `Api` says what it does, which permission it needs
  and what it returns; the query setters name the range Discord accepts, and
  request types the methods that take them.
- The three old pin endpoints, `delete_message_days` of a ban and `color` of
  a role request are marked `#[deprecated]`, as Discord documents them; the
  note names what to use instead.
- Replies are checked for more of Discord's limits before they are sent:
  empty messages, text displays, containers, embed fields and option labels,
  attachment descriptions over 1024 characters, more than 100 listed
  mentions, duplicate option values and more preselected options than
  allowed. A single file may be as large as the whole request allows; the
  lower limit of 20 MiB per file is gone.
- The command and modal macros refuse at compile time what used to fail or be
  ignored at run time: a key given twice, an empty description, `min_length`
  above `max_length`, two choices with the same name, and `admins_only`
  combined with other permissions.
- `rda dev` restarts the bot when a Fluent file changes, also when the binary
  stays the same. `rda invite --from <FILE>` implies `--from-commands`.
- `rda new` writes container, Kubernetes and Worker names in lowercase with
  `-`, as those need, and pins the version of `worker-build`.

### Fixed

- A paused voice track ends when it is stopped; before, its `TrackEnd` came
  only when other audio played.
- Reading a list of messages, such as the pinned messages, needs far less
  stack: in debug builds on Windows it could overflow the main thread.
- `http.api().get_guild_join_requests(..)` can filter by `status`.
- `format::split_message` panicked, or returned messages that were too long,
  when a code block began with a very long word as its language.
- In debug builds, a damaged audio file could panic in `Input::bytes`, and a
  cut-off encryption message could end a voice call. Both are errors now.
- A bot token that is missing, malformed or rejected at start-up has the
  error code `token-invalid`, like one refused by the gateway, instead of
  `internal` or `http`.
- The error an `#[rda::main]` bot stops with is printed with a link to the
  page that explains it, and logged with its `error_code` and `docs`.
- Voice: a silent call keeps its UDP connection open, a repeated Opus file
  starts again when it is mixed with other audio, and joining a call that
  has ended starts a new one.
- Lavalink: a player that was left and joined again at once is no longer
  ended by the late answer to the leave, a failed skip changes nothing, a
  track the node refuses is passed over, and the queue goes on when the node
  was away for a moment.
- Two commands from one function keep their own definitions when a
  `Commands` value is mapped.
- `delete_after` works for replies sent from error handlers.
- A flow goes on when the process that handled its last step died: a click
  takes it over after a minute.
- Changing a message to Components V2 from a component clears its old text
  and embeds, which Discord requires. An upload keeps the attachments the
  request lists already.
- Archived threads can be read with `limit(1)`.
- A bot started while the network is down tries again at least once a
  minute; before, it paused for half an hour after a few attempts.
- A shard that closed because the handlers fell behind waits until there is
  room again, also when many small events filled its queue.
- A worker whose handlers are busy still tells the broker that it is alive,
  and workers and the gateway go on by themselves when Redis lost its data.
- Postgres: the longest time to live (`Duration::MAX`) no longer fails.
  Redis: an empty unique key of a job is a key like any other. Stores in
  memory and in a file skip an unreadable entry when they remove expired
  ones.
- A guild that became unavailable while it was fetched stays unavailable in
  the cache.
- `rda-proxy` stops using a shared count of invalid requests it could not
  read for ten minutes.
- A shard whose IDENTIFY Discord never answers pauses after a few attempts.
  It could use up the day's session starts before.
- The gateway tells a client that is behind with its events when a shard goes
  offline; health checks could show such a shard as ready.
- `Config::load` accepts the variables the `rda` tool sets, so `rda dev` and
  `rda commands` work for bots that use it.
- `rda-proxy gateway`: a resharding that is given up no longer stops the
  shards that serve, and one event larger than NATS or Kafka accepts no
  longer blocks its shard for good. Such an event is dropped, counted and
  logged.
- Workers on NATS go on by themselves when the stream was deleted, commands
  of workers survive a short failure of the store, events written by a newer
  release go to the quarantine instead of being dropped, and reading a
  backlog from Kafka no longer fetches the same records many times.
- Cluster tasks: an occurrence whose scheduler died, or whose job could not
  be enqueued, is no longer lost when the task's period is short or when
  several missed occurrences run; one is no longer scheduled twice after a
  slow enqueue; and an occurrence of a task that a process does not know
  waits for one that does instead of using up its attempts.
- Job worker: a store call that never answers no longer keeps the worker from
  renewing its claims, which let a second worker run the same job, or from
  stopping. Postgres connections notice a dropped network within 30 seconds
  on Linux even while a query is on its way.
- Live resharding no longer adds a second worker to every queue, and with
  shards split across processes each process works on the jobs of its own
  shards. A bot restarted with fewer shards works on the jobs left in the
  parts of its former shards.
- OAuth2: a refreshed user token is not lost when saving it fails or the
  caller gives up, and a refresh that waits for a rate limit keeps its lease.
- Jobs with long unique keys (`#[job(unique = args)]` with a large payload)
  can be enqueued on Postgres, and unique keys of job types with `:` in their
  names no longer collide with those of others.
- Singleton tasks count their lease from when it was asked for, stop before
  another process may take it even with a short `lease_ttl`, and stay
  registered when their `before` hook fails because the lease was lost.
- An error a job returns while the worker is stopping is kept with the job,
  and `GiveUp` then moves it to the dead jobs.
- Redis wakes waiting job workers when a job is put back, as at shutdown.
- RDA settings given as a list or table in `rda.toml` are refused instead of
  ignored.
- The linked roles job gives up on errors another attempt cannot fix.
- Lavalink: a node that answers with a 5xx, 408 or 429 no longer uses up the
  whole queue; the track is tried again, and when the node stays away it goes
  back to the front of the queue
- Lavalink: leaving a channel tells Discord at once, so a `join` right after
  it is not undone by the late leave
- Flows: a `once` step that takes longer than a minute keeps its hold on the
  flow; another process no longer runs it a second time
- Flows: the timeout job no longer ends a flow whose prompt was answered and
  whose next step still runs
- Resharding: an event that happens twice with the same content during the
  overlap, such as a reaction added again, is delivered twice
- REST: a request that waits for its rate limit no longer holds the circuit
  breaker's one probe, which refused every other request meanwhile
- REST: a wrong `X-RateLimit-Reset-After` header holds a bucket for an hour
  at most
- Cloudflare Workers: a bot kept between requests no longer stays cancelled
  after one request that ran longer than 25 seconds
- `FlowHarness::restart` ends the handlers that still run, as the end of the
  process would
- `#[command]`: clippy no longer reports a command with many options for its
  number of parameters
- `Api::execute_webhook` waits for the message by default. Without `wait`, it
  sent the message and then failed to read the empty answer.
- Errors of `ctx.reply`, `followup` and `update` have the retry class and
  culprit of the REST error behind them; a 503 was reported as a mistake of
  the developer that must not be retried.
- `split_message` never returns an empty message or an empty code block.
  `strip_markdown` keeps markers that are never closed, such as the `||` in
  `a || b`.
- Durations with a fraction of a second are rounded up, not down, in bans,
  invites, slowmode, lobbies and AutoMod: 500 ms no longer means 0.
- The `rda` tool reads `.env` files with a byte order mark, a comment after a
  quoted value, and `NAME= # comment` as empty.
- `rda jobs` keeps job payloads in a folder only you can read, and errors
  about `--newer-than` name that option.
- `TestBot` fails with a message for a payload that is not an interaction
  instead of waiting forever.
- The gateway proxy's `/readyz` stays ready when a shard that a reshard
  replaced disconnects last.
- The guide: which intents a message handler needs, what prefix commands can
  do, when privileged intents need Discord's approval (10,000 users, not 100
  servers), `Store::in_memory()`, and other outdated statements and examples.
- **Voice joins during a shard outage:** a join, move or leave while the
  guild's shard was reconnecting was dropped, and the call then rejoined its
  old channel or timed out. The shard now keeps it and sends it once it has a
  session again, for `rda-voice` and `rda-lavalink` alike.
- **Announced recordings:** a user who left while the voice connection was
  being set up again kept being recorded when they came back. They now need a
  new notice, as after any other leave.
- `CallEvents::next` returns `None` after `CallEvent::Disconnected`, as
  documented. It waited forever as long as a handle of the call or its queue
  existed.
- A voice source that panics fails its own track (`TrackEnd::Failed`) instead
  of ending the call's audio for good, and a voice server that ends every
  session right after it is ready no longer makes the call rejoin without a
  limit.
- **Lavalink:** a player whose restore failed is restored again after a
  pause, a restored track goes on where the node was lost instead of skipping
  the outage, a position never runs past the end of the track, and changing
  the volume while the queue waits to start the next track no longer stops
  the queue.
- Requests that wait for a rate limit are no longer sent once Cloudflare has
  blocked the IP address, the invalid request limit is close or the token
  turned out to be invalid. This concerns `rda-http` and the REST proxy.
- **REST proxy:** a client has 30 seconds to send a request body, so slow
  clients cannot hold every connection, and an answer from Discord counts for
  the rate limits even when the client that asked is gone.

## [0.1.0] - 2026-12-21

### Highlights

The first release of RDA, an easy and reliable Discord library for Rust.

- **Commands:** slash commands from plain `async fn`s with typed options,
  choices, autocomplete, subcommand groups and context menus; prefix
  commands from the same function; checks, cooldowns, a built-in help, and
  command syncing that only sends changes (`commands.lock`).
- **Components and modals:** buttons, select menus and forms routed by
  custom ID, signed Views that keep working after a restart, Components V2
  layouts, pagination and confirmation prompts.
- **Messages and servers:** embeds, files, polls, stickers, threads,
  webhooks, scheduled events, auto moderation and more, with permission and
  role hierarchy checks before a request is sent. Types and endpoints are
  generated from Discord's OpenAPI schema.
- **Reliable core:** rate limits respected before sending, gateway
  sessions protected from reconnect storms, interactions always answered
  in time, a cache with per-resource policies, graceful shutdown.
- **Background work:** recurring tasks (fixed rate, cron with time
  zones), retried background jobs and multi-step flows that survive
  restarts.
- **Scaling out:** Redis and Postgres stores, a REST proxy, a gateway
  proxy with workers on Redis Streams, NATS JetStream or Kafka, coordinated
  resharding across processes, HTTP-mode bots and Cloudflare Workers.
- **Voice:** music through Lavalink, or voice with DAVE end-to-end
  encryption without it.
- **Operations:** metrics and OpenTelemetry adapters, stable error codes
  with an explanation page each (`rda.rs/e/<code>`), recording and replay
  of production traffic.
- **Testing:** `rda-test` runs bots against a fake Discord with a
  controllable clock.
- **Tooling:** the `rda` command-line tool (`rda new`, `rda dev`, command
  diffs and syncs, invite links) and `rda-proxy`.

Everything above was built before this first release, so there is no
list of changes against an earlier version. Code written against the
`main` branch before the release finds every breaking change in
[Migrating to 1.0](https://rda.rs/guide/migrating-to-1.0.html); the
commit history has the details.

[Unreleased]: https://github.com/rda-rs/rda/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/rda-rs/rda/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/rda-rs/rda/releases/tag/v0.1.0
