# When the bot does not start

What the bot does when Discord refuses it, and when it crashes again and
again.

`run` returns an error, instead of retrying forever, when:

- the token is rejected (reset it in the Developer Portal),
- a privileged intent the bot asks for is not enabled in the Developer
  Portal (the message names it),
- the [setup is wrong](errors/setup.md), such as two commands with the
  same name or a test server the bot is not in,
- command sync fails, for example because of the
  [removal guard](command-sync.md),
- a gateway connection stops for good, for example after the token was
  reset while the bot was running,
- starting the shards would use the reserve of the daily
  [session starts](session-starts.md) (the message says when they reset),
- Discord could not be reached for ten minutes (see below).

## Discord cannot be reached

When the bot starts while the network is down or Discord answers with
server errors, it does not give up at the first failed request. It tries
again after a wait that grows from a second to a minute, logs a warning
each time, and stays in the health state `starting`. After ten minutes
`run` returns the last error, so whatever watches the bot takes notice.

`ClientBuilder::start_retry_limit(duration)` sets another limit: more
where nothing restarts the bot, `Duration::ZERO` to fail at once.

## Restart loops

An orchestrator restarts a bot that exits, and a bot with a revoked token
would then reconnect again and again. With a durable store
(`ClientBuilder::store`, for example on Redis), the client remembers
such errors: when a run stops with a configuration error (a rejected
token, privileged intents the application may not use (found before
connecting, or by a gateway close with 4014), a gateway connection closed
for good with code 4004 or 4010 to 4013 for a bad token or shard setting,
a refused proxy secret),
the next start with the same token, intents and
shard range waits before it contacts Discord. The wait is 1 minute,
doubles with each such error in a row up to 30 minutes, and counts from
the failure in the store's time, so a restart does not shorten it.
While it waits, the bot's `/healthz` passes (restarting would only start
the wait over) and `/readyz` fails with the state `fatal` and the last
reason. Changing the intents or the shard range, or using another token,
starts at once; the record is deleted once a run is fully ready and
expires after a day. Once you fixed the cause, `rda fatal clear` (see
[the CLI](cli.md#rda-fatal-the-crash-loop-marker)) deletes it by hand so
the next start connects at once; `rda fatal status` shows it. Exceeding
the session start reserve is not such an error: it exits with code 75
and is not delayed.

Temporary problems (network errors, Discord restarting a gateway
connection, rate limits) are handled inside the client: it reconnects and
resumes the session, and it waits out rate limits before sending.

What happens when a connection keeps failing, or when Discord's API has an
outage, is in [Outages](outages.md).
