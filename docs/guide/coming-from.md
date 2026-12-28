# Coming from another library

If you have written a bot with discord.js, discord.py, Serenity, Poise or
Twilight, most of what you know carries over: the Discord concepts are the same,
and only the names and the shape of the code change. This page maps the
concepts of those libraries to RDA's, with links to the chapters that
explain each one.

All RDA examples assume `use rda::prelude::*;`.

## What is different everywhere

A few things work differently from most of these libraries. Knowing them
saves the most surprises:

- **Commands are functions with an attribute.** `#[command]` turns an
  `async fn` into a slash command; its parameters are the options, its
  doc comment the description. There is no command handler to write and
  no `interactionCreate` switch: you register commands on the client
  builder with `.commands((ping, roll))`, and RDA routes each interaction
  to its handler.
- **Commands are synced for you.** At start-up the client compares its
  commands with Discord's and updates them only when they changed. Set
  `RDA_DEV_GUILD` while you develop to sync to one test server, where
  changes show at once. There is no separate deploy script; see
  [Command sync](command-sync.md).
- **Slow commands are deferred for you.** A command that has not answered after 2.5
  seconds is deferred automatically, and your later `ctx.reply(..)` fills
  in the placeholder. You rarely call `defer` yourself.
- **Intents are worked out for you.** Registering a handler for an event
  adds the intent it needs. Only Message Content must be asked for by
  hand; see [Intents](intents.md).
- **Messages ping nobody by default.** A mention in the text shows the
  name, but no user, role or `@everyone` is notified unless the message
  allows it. The other libraries leave this to Discord by default,
  which notifies the users, roles and `@everyone` written in the text. See
  [Mentions and pings](formatting.md#mentions-and-pings).
- **Errors are values for the user.** A handler returns `rda::Result`.
  A *user error* (`rda::bail!("..")`, `rda::ensure!(..)`,
  `.or_user("..")`) is shown to the user as is; any other error shows a
  generic message with a short reference and is logged. See
  [Errors](command-errors.md).
- **Buttons survive restarts.** A routed component handler
  (`#[component("vote:{id}")]`) finds its data in the custom ID, so it
  keeps working after a restart without registering anything again. See
  [Handling clicks](components-and-modals.md#handling-clicks).

## From discord.js

| discord.js | RDA |
|---|---|
| `new Client({ intents })`, `client.login(token)` | `Client::from_env()?.commands(..).run().await` reads the token from `RDA_TOKEN`; intents come from your handlers ([Your first bot](first-bot.md)) |
| `client.commands = new Collection()` and a command handler file per command | One `#[command] async fn` per command, registered with `.commands(..)` ([Commands](commands.md)) |
| `deploy-commands.js` with `REST` and `Routes` | Nothing: the client syncs at start-up; `rda commands diff` and `rda commands sync` from [the `rda` tool](cli.md) when you want to see or apply changes by hand |
| `SlashCommandBuilder` options (`addStringOption`, `setRequired`, `setMinValue`, `addChoices`) | Typed parameters: `Option<T>` for optional ones, `#[option(min = .., max = ..)]`, `#[option(choices = [..])]` or `#[derive(Choice)]` enums ([Options](options.md)) |
| `interaction.reply({ content, ephemeral })` | `ctx.reply("..").ephemeral().await?` |
| `deferReply()`, `editReply()`, `followUp()` | Automatic defer; `handle.edit(..)` on the returned `ReplyHandle`; `ctx.followup(..)` ([Answering](replying.md)) |
| `client.on(Events.InteractionCreate)` with `isButton()` and `customId` checks | `#[component("prefix:{field}")]` handlers, routed by custom ID ([Handling clicks](components-and-modals.md#handling-clicks)) |
| `ButtonBuilder`, `ActionRowBuilder`, `StringSelectMenuBuilder` | `Button`, `Select` and `Component` builders ([Components and modals](components-and-modals.md)) |
| `ModalBuilder` and `TextInputBuilder` | `#[derive(Modal)]` on a struct, `ctx.modal::<M>()` or a `#[modal]` handler ([Modals](forms.md)) |
| `EmbedBuilder`, `AttachmentBuilder` | `Embed`, `Upload` ([Messages](messages.md)) |
| `channel.send(..)`, `message.edit(..)`, `message.react(..)` | `channel.send(&ctx, ..)`, `message.edit(&ctx, ..)`, `message.react(&ctx, ..)` ([Messages](messages.md)) |
| `client.on(Events.GuildMemberAdd, member => ..)` | `.on(async \|member: GuildMemberAdd\| ..)`: the parameter's type selects the event ([Events](events.md)) |
| `Events.GuildCreate` for a new server; `Events.ClientReady` | `GuildJoined` (`GuildCreate` also comes for every server at each start); `AllShardsReady` ([Events](lifecycle-events.md#the-connection)) |
| `client.guilds.cache`, `guild.members.cache` (a `Collection`) | The cache: an `Arc<Cache>` handler parameter ([The cache](cache.md)) |
| `guild.members.fetch(id)`, `guild.channels.fetch(id)` (cache first, then the API) | `ctx.resolve().member(guild, id)`, `.channel(id)`: the cache first, then Discord ([Cache first, then Discord](cache.md#cache-first-then-discord)) |
| `Partials` for uncached messages, reactions and members | Not needed: events always carry Discord's data and IDs; the cached value before a change or deletion is the `old` field, `None` when the cache did not have it ([What it was before](events.md#what-it-was-before)) |
| `awaitMessageComponent()`, `createMessageComponentCollector()` | `handle.wait_for_click()`, `handle.clicks()` on a reply ([Answering](replying.md)) |
| `channel.awaitMessages()`, `createMessageCollector()`, `awaitReactions()` | `ctx.wait_for(..)` and `ctx.collect(..)` with a filter and a timeout ([Waiting for an event](waiting.md#waiting-for-an-event)) |
| `member.permissionsIn(channel)`, `PermissionsBitField` | `ctx.permissions_in(user, channel)`, `Permissions` ([Permissions](permission-checks.md)) |
| `setDefaultMemberPermissions(..)` | `#[command(default_permissions = BAN_MEMBERS)]`, plus `user_permissions` and `bot_permissions` checked on every use ([Required permissions](command-permissions.md#required-permissions)) |
| `member.roles.add(role)`, `guild.members.ban(user)`, `channel.bulkDelete(50)` | `guild.add_role(&ctx, user, role)`, `guild.ban(&ctx, user)`, `channel.purge(&ctx, 50)`, called on the IDs ([Moderation](moderation.md)) |
| `guild.fetchAuditLogs(..)` | `guild.audit_log(&ctx)`, or `ctx.audit_for(&event)` for who caused an event ([Find out who did it](audit-log.md)) |
| A `Collection` of timestamps for cooldowns | `#[command(cooldown = per_user(secs(10)))]` ([Cooldowns](checks.md#cooldowns)) |
| `time(date, 'R')`, `userMention(id)`, `bold(..)`, `escapeMarkdown(..)` | `timestamp.relative()`, `id.mention()`, and `bold`, `escape_markdown` and more in `rda::model::format` ([Formatting](formatting.md)) |
| `WebhookClient` | `WebhookHttp` ([Webhooks](threads-and-webhooks.md#webhooks)) |
| Keyv for a prefix or a setting per server; Sequelize | `GuildConfig` ([Per-guild settings](settings.md)); sqlx ([Use a database](database.md)) |
| `@discordjs/voice`: `joinVoiceChannel`, `createAudioPlayer`, `createAudioResource` | `voice.join(guild, channel)`, then `call.play(..)` with an `Input` ([Voice](voice.md)) |
| `setInterval` for periodic work | `#[task(every = mins(5))]` ([Recurring tasks](tasks.md)) |
| `ShardingManager` | The client runs every shard itself; [shard ranges](sharding.md) split them across processes |
| nodemon, pm2 | `rda dev` restarts the bot when a file changes ([the `rda` tool](cli.md)); a systemd service keeps it running ([Put it online](put-online.md)) |

## From discord.py

### `discord.ext.commands`

| discord.py | RDA |
|---|---|
| `commands.Bot(command_prefix="!")` | `.prefix(PrefixConfig::new().prefix("!"))`; a command takes prefixes with `#[command(prefix)]` ([Prefix commands](prefix-commands.md)) |
| `@bot.command()` | `#[command(prefix)]`: a hybrid command that runs as a slash command and from messages, like `@commands.hybrid_command()` |
| Converters (`member: discord.Member`, `channel: discord.TextChannel`) | Typed parameters (`UserId`, `Member`, `TextChannel`, ...) ([Options](options.md)) |
| `*, text: str`, `commands.Greedy[..]`, `commands.FlagConverter` | `#[option(rest)]`, `#[option(greedy)]`, `#[option(flag)]` ([Options from text](prefix-options.md)) |
| `ctx.send(..)` | `ctx.reply(..)` |
| `ctx.author`, `ctx.guild`, `ctx.channel` | `ctx.user()`, `ctx.guild_id()?`, `ctx.channel_id()`; for the server's name, roles and channels see [the cache](cache.md) |
| `async with ctx.typing()` | `#[command(prefix, typing)]`, or `channel.typing_guard(&ctx)?` ([Commands that take a while](prefix-answers.md#commands-that-take-a-while)) |
| `commands.Cog`, `bot.add_cog(..)`, `load_extension(..)` | A `Plugin`: its `build` registers commands, components, handlers, tasks and state on an `App`; add it with `.plugin(..)` ([Plugins](plugins.md#plugins)) |
| `@commands.Cog.listener()`, `@bot.event` | `.on(async \|event: MessageCreate\| ..)` on the client or a plugin's `App` ([Events](events.md)) |
| `on_guild_join`; `on_ready`, `on_shard_connect`, `on_shard_resumed`, `on_shard_disconnect` | `GuildJoined`; `AllShardsReady` (once per start), `ShardConnected`, `ShardResumed`, `ShardDisconnected` ([Events](lifecycle-events.md#the-connection)) |
| `@commands.check(predicate)` | `#[command(check = predicate)]`, where the check is an `async fn(Ctx) -> Result` that rejects with a user error instead of returning `False` ([Checks and cooldowns](checks.md)) |
| `@commands.has_permissions(..)`, `@commands.bot_has_permissions(..)` | `user_permissions = ..`, `bot_permissions = ..` ([Required permissions](command-permissions.md#required-permissions)) |
| `@commands.is_owner()`, `@commands.guild_only()` | `owners_only`, `guild_only` |
| `@commands.cooldown(1, 10, BucketType.user)` | `cooldown = per_user(secs(10))`; `.uses(n)` for the rate, `per_guild`, `per_channel`, `per_member` and `global` for the buckets ([Cooldowns](checks.md#cooldowns)) |
| `@commands.max_concurrency(..)` | `concurrency = per_guild(1)`, with `.queue()` to wait instead of rejecting ([One at a time](checks.md#one-at-a-time)) |
| `@command.error`, `cog_command_error`, `on_command_error` | `on_error = handler` on the command, `app.on_error(..)` in a plugin, `.on_error(..)` on the client ([Errors](command-errors.md)). discord.py calls all three; RDA stops at the first handler that returns `Ok` |
| `before_invoke`, `after_invoke`, `bot.check` | [Middleware](middleware.md) (`rda::middleware::command`) on the client, a plugin, a group or a command |
| The built-in `!help` (`HelpCommand`) | `rda::builtins::help()`: a `/help` command that lists every command ([Ready-made commands](ready-made-commands.md)) |
| `bot.wait_for("message", check=.., timeout=..)` | `ctx.wait_for(\|message: &MessageCreate\| ..).timeout(secs(30))`; `None` when the time runs out ([Waiting for an event](waiting.md#waiting-for-an-event)) |
| `@tasks.loop(minutes=5)` | `#[task(every = mins(5))]` added with `.tasks(..)` ([Recurring tasks](tasks.md)) |
| `@tasks.loop(time=datetime.time(9, 0, tzinfo=..))` | `#[task(cron = "0 9 * * *", tz = "Europe/Berlin")]` (feature `cron`) |
| Attributes on the bot (`bot.db = pool`) | `.state(pool)` on the builder and a `State<Pool>` parameter ([Shared state](commands.md#shared-state)) |
| `guild.get_member(id)` (cache) and `guild.fetch_member(id)` (API) | `cache.member(guild, id)` reads only the cache; `ctx.resolve().member(guild, id)` tries the cache, then Discord |
| `discord.utils.get(guild.roles, name="..")` | `role_named("..")` and `channel_named("..")` on a cached guild ([The cache](cache.md)) |
| `discord.utils.format_dt(date, "R")` | `timestamp.relative()` ([Formatting](formatting.md)) |
| `member.add_roles(role)`, `member.ban(..)`, `channel.purge(limit=50)` | `guild.add_role(&ctx, user, role)`, `guild.ban(&ctx, user)`, `channel.purge(&ctx, 50)`, called on the IDs ([Moderation](moderation.md)) |
| `voice_channel.connect()`, `voice_client.play(discord.FFmpegPCMAudio(..))` | `voice.join(guild, channel)`, then `call.play(..)` ([Voice](voice.md)); FFmpeg only for unusual formats ([Playing through FFmpeg](voice-ffmpeg.md)) |
| `asyncio.to_thread(..)`, `asyncio.create_task(..)` | `tokio::task::spawn_blocking(..)`, `ctx.spawn(..)` ([Slow code and waiting](troubleshooting.md#slow-code-and-waiting)) |

### `discord.app_commands`

| discord.py | RDA |
|---|---|
| `@app_commands.command()`, `@bot.tree.command()` | `#[command]` |
| `@app_commands.describe(x="..")` | A doc comment on the parameter, or `#[option(desc = "..")]`; the function's doc comment describes the command |
| `app_commands.Range[int, 1, 10]` | `#[option(min = 1, max = 10)]` |
| `Literal[..]`, `@app_commands.choices(..)`, an `Enum` parameter | `#[option(choices = ["a", "b"])]`, or `#[derive(Choice)]` on an enum ([Choices](option-choices.md#choices)) |
| `@app_commands.autocomplete(x=..)` | `#[option(autocomplete = complete_x)]` ([Autocomplete](autocomplete.md)) |
| `app_commands.Transformer` | Implement `SlashOption` (`rda::interaction::command`) for a type of your own, or use `#[derive(Args)]` for a group of options ([Option groups](option-choices.md#option-groups)) |
| `app_commands.Group` | `#[group(subcommands(..))]` ([Groups and subcommands](command-groups.md#groups-and-subcommands)) |
| `@app_commands.context_menu()` | `#[command(user_menu = "..")]`, `#[command(message_menu = "..")]` ([Context menus](command-groups.md#context-menus)) |
| `@app_commands.default_permissions(..)`, `@app_commands.guild_only()` | `default_permissions = ..`, `guild_only` |
| `@commands.dynamic_cooldown(..)`, `checks.dynamic_cooldown(..)` | `cooldown = per_user(secs(30)).limit_by(function)` |
| `@app_commands.checks.has_permissions(..)`, `checks.cooldown(..)` | `user_permissions = ..`, `cooldown = ..` |
| `await bot.tree.sync()` | Automatic at start-up ([Command sync](command-sync.md)) |
| `interaction.response.send_message(..)`, `response.defer()`, `followup.send(..)` | `ctx.reply(..)`, automatic defer (or `ctx.defer()`), `ctx.followup(..)` |
| `@command.error`, `tree.on_error` | `on_error = handler` on the command, `.on_error(..)` on the client |
| `discord.ui.View` with `@discord.ui.button` | `#[view]` on the state struct's impl block with `#[action]` methods, opened with `ctx.reply_view(..)` ([Views](views.md)); or a routed `#[component]` handler |
| `View.on_error`, `View.interaction_check` | Action errors go to the usual error handlers; `ctx.reply_view` lets only the invoking user click, and a `#[check]` method decides for a View opened with `ctx.reply_view(view).anyone()` |
| Persistent views (`timeout=None`, a fixed `custom_id`, `bot.add_view(..)`) | Routed `#[component]` handlers survive restarts by themselves; `#[view(persistent)]` keeps a whole state struct in signed custom IDs ([Views that survive a restart](persistent-views.md)) |
| `discord.ui.Modal` | `#[derive(Modal)]` ([Modals](forms.md)) |
| `discord.Embed`, `discord.File`, `discord.AllowedMentions` | `Embed`, `Upload`, `AllowedMentions` ([Messages](messages.md)) |

## From Serenity and Poise

### Serenity

| Serenity | RDA |
|---|---|
| `impl EventHandler` with `async fn message(&self, ctx, msg)` | `.on(async \|message: MessageCreate\| ..)`, one closure or function per event ([Events](events.md)) |
| `guild_create` with `is_new`; `shards_ready`, `resume`, `shard_stage_update` | `GuildJoined`; `AllShardsReady`, `ShardResumed`, `ShardConnected` and `ShardDisconnected` ([Events](lifecycle-events.md#the-connection)) |
| `GatewayIntents` passed to `Client::builder` | Worked out from your handlers; add Message Content with `.intents(..)` ([Intents](intents.md)) |
| `Context` with `ctx.http` and `ctx.cache` | Handler parameters: `Http`, `Arc<Cache>`, `EventCtx`, `State<T>` |
| `ctx.data` (a `TypeMap` behind a lock) | `.state(value)` on the builder and a `State<T>` parameter, with no lock or key type ([Shared state](commands.md#shared-state)) |
| `ChannelId::say`, `send_message` with `CreateMessage` | `channel.send(&ctx, ..)` with a `Reply` ([Messages](messages.md)) |
| `CreateEmbed`, `CreateAttachment`, `CreateAllowedMentions` | `Embed`, `Upload`, `AllowedMentions` |
| `CreateInteractionResponse` and `create_response` | `ctx.reply(..)`, `ctx.followup(..)`, `ctx.show_modal(..)` |
| `Command::set_global_commands`, `GuildId::set_commands` | Automatic sync at start-up |
| `cache.guild(id)`, `to_channel(&ctx)` and `CacheHttp` | `Arc<Cache>` for cache reads; `ctx.resolve()` for the cache, then Discord |
| `ComponentInteractionCollector`, `message.await_component_interaction(..)`, `channel.await_reply(..)` | `handle.wait_for_click()`, `handle.clicks()`, `ctx.wait_for(..)`, `ctx.collect(..)` |
| `EditAttachments::keep(id)`, `EditMessage::remove_all_attachments()` | `Reply::keep_file(id)`, `Reply::clear_files()` ([Edit messages](reading-messages.md)) |
| `CreateMessage::nonce(..)` with `enforce_nonce(true)` | `Reply::nonce(..)`, which sets both ([Jobs](job-failures.md)) |
| `message.reply(..)`, `message.reply_ping(..)` | `message.reply(..)` in a handler, `message.reply_to(&ctx, ..)` on any other message; `.ping_reply()` |
| The standard framework (`#[command]`, `#[group]`, `StandardFramework`) | `#[command(prefix)]` hybrid commands and `#[group]` ([Prefix commands](prefix-commands.md)) |
| `ShardManager` | The client runs every shard itself; [shard ranges](sharding.md) split them across processes |

### Poise

Poise is the closest to RDA: commands are attributed functions in both.
The keys mostly keep their meaning:

| Poise | RDA |
|---|---|
| `#[poise::command(slash_command)]` | `#[command]` |
| `#[poise::command(slash_command, prefix_command)]` | `#[command(prefix)]` |
| `#[poise::command(context_menu_command = "..")]` | `#[command(user_menu = "..")]` or `#[command(message_menu = "..")]` |
| `Context<'_, Data, Error>` | `Ctx`; errors are `rda::Error`, so no error type parameter |
| `ctx.data()` (the `Data` struct from `setup`) | `State<T>` parameters for any number of values given with `.state(..)` ([Shared state](commands.md#shared-state)) |
| `ctx.say(..)`, `ctx.send(CreateReply::default()..)` | `ctx.reply(..)` with a string or a `Reply` |
| `#[description = ".."]` or a doc comment | A doc comment on the function or parameter, or `desc = ".."` |
| `subcommands("add", "remove")` | `#[group(subcommands(add, remove))]` |
| `check = "fn"`, `FrameworkOptions::command_check` | `check = fn`; a global check is command [middleware](middleware.md) on the client |
| `required_permissions`, `required_bot_permissions`, `default_member_permissions` | `user_permissions`, `bot_permissions`, `default_permissions` |
| `owners_only`, `guild_only`, `hide_in_help` | `owners_only`, `guild_only`, `hidden` |
| `user_cooldown = 10`, `guild_cooldown = 60` | `cooldown = per_user(secs(10)), cooldown = per_guild(secs(60))` |
| `FrameworkOptions::manual_cooldowns` | Leave the key out and call `ctx.check_cooldown(&cooldown)` where the use should count |
| `FrameworkOptions::skip_checks_for_owners` | `.owners_skip_permissions(true)` for `user_permissions` only ([Owner-only commands](command-permissions.md#owner-only-commands)); a `check` lets owners through itself |
| `category = ".."`, `help_text_fn` | `category = ".."`, `help = ".."` ([Ready-made commands](ready-made-commands.md)) |
| `broadcast_typing` | `typing`, next to `prefix` |
| `discard_spare_arguments` | A last parameter `#[option(rest)] _rest: Option<String>` |
| `case_insensitive_commands`, `mention_as_prefix` | `.case_insensitive(..)`, `.mention(..)` on `PrefixConfig` ([Choose the prefix](prefix-triggers.md)) |
| `on_error = "fn"` on a command, `FrameworkOptions::on_error` | `on_error = fn` on a command or group, `.on_error(..)` on the client. Poise calls the command's handler instead of the global one; RDA calls the command's first and hands the error on when it returns `ctx.propagate()` ([Errors](command-errors.md)) |
| `pre_command`, `post_command` | Command [middleware](middleware.md), which runs around the handler |
| `ctx.set_invocation_data(..)`, `ctx.invocation_data::<T>()` | `ctx.insert_extension(..)`, an `Extension<T>` parameter ([Hand a value to the command](checks.md#hand-a-value-to-the-command)) |
| `subcommand_required` | Always so: a group itself does nothing, and `!tag` alone lists its subcommands. `default = show` on the group runs a subcommand instead ([A default subcommand](prefix-commands.md#a-default-subcommand)) |
| `track_edits`, `EditTracker`, `invoke_on_edit` | `.edit_tracking(EditTracking::new(..))` for the whole bot, and `rerun_on_edit` on each command that runs again ([Re-running edited commands](prefix-edits.md)) |
| `track_deletion` | `EditTracking::track_deletion()` |
| `?` in a function with an error type of your own | `.map_err(rda::Error::into_boxed)?`, or the feature `anyhow` ([Errors](command-errors.md)) |
| `PrefixFrameworkOptions::ignore_bots = false` | `.allow_bots([..])` with the IDs of the bots and webhooks ([Choose the prefix](prefix-triggers.md)) |
| `#[autocomplete = "fn"]` | `#[option(autocomplete = fn)]` |
| `#[choices("a", "b")]` | `#[option(choices = ["a", "b"])]` |
| `#[derive(poise::ChoiceParameter)]`, `#[derive(poise::Modal)]` | `#[derive(Choice)]`, `#[derive(Modal)]` |
| `poise::builtins::register_globally`, `register_application_commands_buttons` | Automatic sync at start-up; `rda::builtins::register()` for an owner-only command that syncs on demand ([Ready-made commands](ready-made-commands.md)) |
| `poise::builtins::paginate` | `ctx.paginate(..)` with a `Paginator` ([Confirmations and pages](prompts.md)) |
| `serenity::ComponentInteractionCollector` inside a command | `handle.wait_for_click()` and `handle.clicks()` |

### songbird

The feature `voice` of `rda` ([Voice](voice.md)):

| songbird | RDA |
|---|---|
| `register_songbird()`, `songbird::get(ctx)` | `.voice(Voice::new())` on the client, a `State<Voice>` parameter |
| `manager.join(guild, channel)`, `Call` | `voice.join(guild, channel)`, `Call`: cheap to clone, with no lock |
| `play_input`, `play_only_input` | `call.play(input)`, `call.play_only(input)` |
| `File::new(path)`, `HttpRequest::new(client, url)` | `Input::file(path)`, `Input::url(&fetcher, url)`, `Input::stream(..)` for live audio ([Audio inputs](voice-inputs.md)) |
| `YoutubeDl` | None, on purpose. [Lavalink](music.md) with a source plugin plays such links |
| The `builtin-queue` feature, `TrackQueue` | `call.queue()`, with repeat, shuffle and crossfade ([The queue](voice-queue.md)) |
| `TrackHandle::add_event(Event::Delayed(..), ..)`, `TrackEvent::End` | `track.reached(position).await`, `track.ended().await`; `call.events()` for the whole call |
| `Driver` events `SpeakingStateUpdate`, `ClientDisconnect` | `CallEvent::SpeakingStart`, `SpeakingEnd`, `ClientDisconnect`, once receiving is on |
| `DecodeMode`, `VoiceTick` | `Voice::builder().receive()` and a `Recording`, which needs consent ([Receive and record voice](voice-recording.md)) |

## From Twilight

Twilight gives you the parts and you write the loop; RDA's client is the
loop. Its parts are crates of their own too, for programs that need only
one of them.

| Twilight | RDA |
|---|---|
| `while let Some(item) = shard.next_event(..)`, `create_iterator` | `.on(..)` handlers on the client, which starts the shards Discord recommends; `rda_gateway::shard::task::run` for a shard of your own |
| `twilight_http::Client`, `client.create_message(id).content(..)` | `Http` with a method per route: `http.api().create_message(id, body)`; `channel.send(&http, ..)` for the common ones ([REST without a bot](rest-only.md)) |
| `InMemoryCache`, `ResourceType` | `Arc<Cache>`, kept up to date by the client; `CachePolicy` ([The cache](cache.md)) |
| `Standby::wait_for_message(..)` | `ctx.wait_for(..)`, `ctx.collect(..)` ([Waiting](waiting.md)) |
| `twilight-interactions`: `CommandModel`, `CreateCommand` | `#[command]`, or `#[derive(Args)]` for a group of options |
| `twilight_mention::Mention` | `id.mention()`; `timestamp.relative()` ([Formatting](formatting.md)) |
| `twilight-util`: `EmbedBuilder`, `CommandBuilder`, `PermissionCalculator` | `Embed`, `CommandBuilder`, `cache.permissions_in(..)` |
| `twilight-gateway-queue` | Built in; Redis shares it between processes ([Several processes](several-processes.md)) |
| `twilight-lavalink` | The feature `lavalink` ([Music](music.md)) |
| The containers `http-proxy` and `gateway-proxy` | `rda-proxy rest` and `rda-proxy gateway`, which are no drop-in replacements ([The REST proxy](rest-proxy.md), [the gateway proxy](gateway-proxy.md)) |

## Where to go next

- [Your first bot](first-bot.md) sets up a first bot in a few
  minutes.
- [Commands](commands.md) and [Components and modals](components-and-modals.md)
  cover what most ports need.
- The [cookbook](cookbook.md) has complete bots for common tasks
  (welcome messages, role menus, tickets, moderation, reminders), which
  are a good place to compare your existing code with RDA's.
