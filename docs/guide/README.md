# The RDA guide

This guide walks you from an empty project to a bot that is ready to run in
production. It explains the ideas; the API reference (rustdoc) has every
detail, and the [examples](../../examples/examples) are complete bots you
can run.

> RDA is before 1.0: the API can still change between 0.x releases (0.1
> to 0.2). This guide matches the release chosen in the version menu at
> the top of the page; see [Stability and support](stability.md).

## Chapters

1. [Getting started](getting-started.md): create the application in the
   Developer Portal, get a token, invite the bot and write a first command.
2. [Commands](commands.md): options and choices, groups and subcommands,
   context menus, autocomplete, checks, cooldowns and errors.
3. [Components and modals](components-and-modals.md): buttons, select
   menus and forms, routed by custom ID so they survive restarts.
4. [Events](events.md): intents, event handlers, waiting for and
   collecting events.
5. [Messages](messages.md): sending, editing and deleting messages,
   embeds, files, reactions, formatting and mentions, webhooks, threads
   and forum posts, and permission checks.
6. [Guild features](guild-features.md): scheduled events, auto
   moderation rules, stages, the soundboard, onboarding and the welcome
   screen.
7. [Deploying](deploying.md): configuration, command sync, graceful
   shutdown, several processes on Redis, metrics, dashboards and the
   container image, and the current limits.
8. [OAuth2 and linked roles](oauth2.md): act on a user's behalf with the
   authorization code grant and PKCE, keep tokens fresh, and set up
   linked roles.
9. [HTTP interactions and webhook events](http-interactions.md): receive
   interactions on an Interactions Endpoint URL instead of the gateway,
   and Discord's webhook events.
10. [Per-guild settings](settings.md): a store, typed settings per
    server, and safe concurrent updates.
11. [Prefix commands](prefix-commands.md): hybrid commands that also run
    from messages like `!roll 20`, and why new bots should not need them.
12. [Background jobs](jobs.md): work that runs later and is retried
    until it succeeds: reminders, delayed clean-up, retries.
13. [Premium apps](monetization.md): gate commands behind a SKU, the
    premium button, checking and consuming entitlements, test
    entitlements and entitlement events.
14. [Music with Lavalink](music.md): run a Lavalink server, join voice
    channels, play and queue tracks, filters, and failover between
    several nodes.
15. [Flows](flows.md): one `async fn` that asks several questions in a
    row (buttons, selects, modals) and survives restarts.
16. [The `rda` tool](cli.md): `rda new` for a new project, `rda dev`
    to rebuild and restart the bot on every change, command diffs,
    syncs and `commands.lock` checks, permission values and invite links,
    linked role metadata and test entitlements.
17. [Recurring tasks](tasks.md): work on a schedule (fixed rate, fixed
    delay, cron with time zones), singletons and cluster-wide tasks.
18. [Voice without Lavalink](voice.md): join voice channels and play
    Opus audio with `rda-voice`, and what it does not support yet.
19. [Recording, replay and dry runs](debugging.md): record a production
    bot's traffic (redacted), replay an incident in a test with a fake
    clock, and run a new version against real traffic without sending
    changes.
20. [Serverless and Cloudflare Workers](workers.md): HTTP-mode bots
    without the gateway, on Cloudflare Workers with `rda new --template
    http-worker`, and the platform's limits.
21. [Cookbook](cookbook.md): complete bots for common tasks: welcome
    messages, a role menu, tickets, moderation commands, reminders, a
    leaderboard, autocomplete, cooldowns and translations.

Reference:

- [Troubleshooting](troubleshooting.md): where to look first, error
  codes, and the compiler errors around handlers.
- [Error index](errors/README.md): every error code RDA reports, what it
  means and what to do.
- [Compatibility](compatibility.md): supported Rust versions, platforms,
  Discord API version and feature flags.
- [Stability and support](stability.md): what the semver promise covers,
  unstable features, Discord deprecations, the MSRV policy and supported
  releases.
- [Migrating to 1.0](migrating-to-1.0.md): every change a bot written
  against the 0.x API needs, with the code before and after.
- [Coming from another library](coming-from.md): discord.js,
  discord.py, Serenity and Poise concepts and their RDA counterparts.

## Examples

Every example is a small bot with a comment at the top saying how to run
it. Run one with:

```sh
RDA_TOKEN=... cargo run -p rda-examples --example hello
```

| Example | Shows |
|---|---|
| `hello` | The smallest bot: one command and a log line |
| `slash_options` | Typed options, limits, choices, option groups (`Args`) |
| `groups_tags` | Subcommands, checks, cooldowns, user errors |
| `context_menu` | User and message context menu commands |
| `embeds` | Embeds: fields, footers and authors, colors, several embeds in one message |
| `autocomplete` | Suggestions while the user types |
| `buttons_poll` | Routed buttons that update a message, a select menu |
| `components_v2` | Components V2 layouts: containers, sections, thumbnails, galleries, files |
| `prompts` | A yes/no confirmation and a paginated list |
| `modal_feedback` | Forms: routed `#[modal]` handlers and inline `ctx.modal()` |
| `welcome_events` | Member and message events, collecting reactions |
| `music` | A Lavalink music bot with a queue per server |
| `basic` | A bit of everything in one bot |
| `basic_without_macros` | The same building blocks without procedural macros |
| `cookbook_*` | The recipes of the [cookbook](cookbook.md), one per example |
