# Scheduled events

An event happens in a stage channel, a voice channel or somewhere
outside Discord. `EventLocation` says which:

```rust
use rda::ext::EventLocation;

/// Plans tonight's movie night
#[command(guild_only)]
async fn movie_night(ctx: Ctx, channel: ChannelId) -> Result {
    let start = ctx.now() + hours(3);
    ctx.guild_id()?
        .create_scheduled_event(&ctx, "Movie night", start, EventLocation::Voice(channel))
        .description("Popcorn optional")
        .await?;
    ctx.reply("Movie night is planned.").await?;
    Ok(())
}
```

An external event needs a place and an end time:

```rust
# use rda::ext::EventLocation;
# let (ctx, guild, start, end): (Ctx, GuildId, Timestamp, Timestamp) = any();
guild
    .create_scheduled_event(&ctx, "Meetup", start, EventLocation::external("Town hall"))
    .end_time(end)
    .image(std::fs::read("assets/meetup.png")?)
    .await?;
```

| Builder | Methods |
|---|---|
| `create_scheduled_event(name, start, location)` | `end_time`, `description`, `image` (PNG, JPEG, GIF, WebP or AVIF bytes), `recurrence`, `reason` |
| `edit_scheduled_event(event)` | `name`, `description`, `clear_description`, `start_time`, `end_time`, `location`, `image`, `recurrence`, `clear_recurrence`, `start`, `complete`, `cancel`, `reason` |

The status only moves forward: a scheduled event can be **started** or
**canceled**, an active one **completed**, and a completed or canceled
event never changes again. Discord also moves it by itself: an external
event starts and ends at its planned times, a channel event ends a few
minutes after the last person left, and an event that never started is
canceled a few hours after its start time.

```rust
# let (ctx, guild, event_id): (Ctx, GuildId, rda::model::id::ScheduledEventId) = any();
guild.edit_scheduled_event(&ctx, event_id).start().await?;
```

Moving an event to an external place needs an end time in the same edit;
RDA sends the fields Discord requires for the new place (an empty
channel, the location) by itself.

A repeating event takes a `RecurrenceRule` (`rda::http::api`). Discord
accepts only a few shapes of rule from bots, and RDA checks them before
sending: every day on one of the sets Monday to Friday, Tuesday to
Saturday, Sunday to Thursday, Friday and Saturday, Saturday and Sunday,
or Sunday and Monday; every week (or every other week, `interval(2)`) on
one weekday; every month on one weekday of one week; every year on one
date. `count`, `end` and `by_year_day` cannot be set by bots.

```rust
use rda::http::api::RecurrenceRule;
use rda::model::scheduled_event::{RecurrenceRuleFrequency, RecurrenceRuleWeekday};
# use rda::ext::EventLocation;
# let (ctx, guild, lounge, start): (Ctx, GuildId, ChannelId, Timestamp) = any();

guild
    .create_scheduled_event(&ctx, "Game night", start, EventLocation::Voice(lounge))
    .recurrence(
        RecurrenceRule::new(RecurrenceRuleFrequency::Weekly, 1, start)
            .by_weekday([RecurrenceRuleWeekday::Friday]),
    )
    .await?;
```

One occurrence can be moved or canceled while the others stay. Name it by
the time it would start:

```rust
# let (ctx, guild, event_id): (Ctx, GuildId, rda::model::id::ScheduledEventId) = any();
# let (friday, saturday): (Timestamp, Timestamp) = any();
let change = guild.edit_event_occurrence(&ctx, event_id, friday).start_time(saturday).await?;
// Back to the usual time.
guild.restore_event_occurrence(&ctx, event_id, change.event_exception_id).await?;
```

`fetch_scheduled_events` and `fetch_scheduled_event` read events (add
`.with_user_count()` for the number of subscribers), and
`delete_scheduled_event` removes one. `scheduled_event_users(event)` is a
lazy pager over the subscribers, like the member and ban lists:

```rust
# let (ctx, guild, event_id): (Ctx, GuildId, rda::model::id::ScheduledEventId) = any();
let mut users = guild.scheduled_event_users(&ctx, event_id).with_member();
while let Some(subscriber) = users.next().await {
    let subscriber = subscriber?;
    // remind them, give them a role, ...
}
```

A guild has at most 100 events that are scheduled or active. Creating an
event needs Create Events, plus Manage Channels, Mute Members and Move
Members for a stage channel, or View Channel and Connect for a voice
channel.
Changing or deleting an event needs Manage Events, or Create Events for
an event the bot created, plus the same channel permissions. The
preflight checks this for events in the cache; it takes Create Events as
enough unless the cached event shows that someone else created it.
