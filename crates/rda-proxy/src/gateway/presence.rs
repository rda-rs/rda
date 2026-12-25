//! The bot's presence on the proxy's shards.
//!
//! The broker keeps the last presence workers set per shard number. A
//! reshard to more shards adds numbers that have none, so they take the
//! presence the shards before the reshard have in common. The count the
//! proxies announced last says which numbers were there before.

use std::collections::HashMap;

use bytes::Bytes;
use rda_gateway::source::command::ShardCommand;
use rda_store::StoreError;

use super::bus::Bus;

/// The serialized presence of each shard that has one, by shard number.
pub(super) type Presences = HashMap<u32, Bytes>;

/// The presence that more than half of the shards have, as its newest
/// command; `stored` has an entry for every shard. `None` when they differ,
/// as for a bot that shows something else on each shard: none of those
/// belongs to a new shard.
fn shared(stored: Vec<Option<ShardCommand>>) -> Option<ShardCommand> {
    let shards = stored.len();
    let mut same: HashMap<Bytes, (usize, ShardCommand)> = HashMap::new();
    for command in stored.into_iter().flatten() {
        let (count, newest) = same
            .entry(command.payload.clone())
            .or_insert_with(|| (0, command.clone()));
        *count += 1;
        if newest.sent_at < command.sent_at {
            *newest = command;
        }
    }
    same.into_values()
        .find(|(count, _)| count * 2 > shards)
        .map(|(_, command)| command)
}

/// The presence for a shard the reshard added: the shared one, unless
/// workers set one for this number later. One from before stands for the
/// guilds of an earlier shard count.
fn for_added(own: Option<ShardCommand>, shared: &ShardCommand) -> ShardCommand {
    match own {
        Some(own) if own.sent_at >= shared.sent_at => own,
        _ => shared.clone(),
    }
}

/// What the shards `0..count` have in common.
async fn shared_by(bus: &Bus, count: u32) -> Result<Option<ShardCommand>, StoreError> {
    let mut stored = Vec::new();
    for shard in 0..count {
        stored.push(bus.last_presence(shard).await?);
    }
    Ok(shared(stored))
}

/// The presences `shards` identify with. A shard whose presence cannot be
/// read has none; [`missed`] finds it once the broker answers again.
pub(super) async fn of_shards(bus: &Bus, shards: &[u32]) -> Presences {
    match read(bus, shards).await {
        Ok(presences) => presences,
        Err(error) => {
            tracing::warn!(%error, ?shards, "cannot read the shards' last presences");
            Presences::new()
        }
    }
}

async fn read(bus: &Bus, shards: &[u32]) -> Result<Presences, StoreError> {
    let before = bus.shard_count().await?.unwrap_or(0);
    let shared = if shards.iter().any(|&shard| shard >= before) {
        shared_by(bus, before).await?
    } else {
        None
    };
    let mut presences = Presences::new();
    for &shard in shards {
        let own = bus.last_presence(shard).await?;
        let command = match &shared {
            Some(shared) if shard >= before => Some(for_added(own, shared)),
            _ => own,
        };
        if let Some(command) = command {
            presences.insert(shard, command.payload);
        }
    }
    Ok(presences)
}

/// Stores the shared presence for the shards that a count of `total` adds,
/// so they have it at every later start. Call it before the new count is
/// announced: afterwards nothing tells which shards are new. Several proxies
/// may do it at once, since each stores the same.
pub(super) async fn keep(bus: &Bus, total: u32) -> Result<(), StoreError> {
    let before = bus.shard_count().await?.unwrap_or(0);
    if before >= total {
        return Ok(());
    }
    let Some(shared) = shared_by(bus, before).await? else {
        return Ok(());
    };
    for shard in before..total {
        let own = bus.last_presence(shard).await?;
        if own.is_none_or(|own| own.sent_at < shared.sent_at) {
            let mut command = shared.clone();
            command.shard = shard;
            bus.send_command(&command).await?;
        }
    }
    Ok(())
}

/// The presences of `shards` that are not the one the shard identified with
/// (`known`): set while the new shards connected, when workers still sent
/// their commands to the shards before.
pub(super) async fn missed(
    bus: &Bus,
    shards: std::ops::Range<u32>,
    known: &Presences,
) -> Result<Vec<ShardCommand>, StoreError> {
    let mut missed = Vec::new();
    for shard in shards {
        if let Some(command) = bus.last_presence(shard).await?
            && known.get(&shard) != Some(&command.payload)
        {
            missed.push(command);
        }
    }
    Ok(missed)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rda_base::time::Wall;
    use rda_gateway::source::log::{LogBroker, MemoryLog};
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    fn bus() -> Bus {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let store = Arc::new(Memory::new(Arc::new(clock)));
        Bus::Log(LogBroker::new(
            Arc::new(MemoryLog::new()),
            store.clone(),
            store,
        ))
    }

    fn payload(status: &str) -> Bytes {
        let text = format!(
            r#"{{"op":3,"d":{{"since":null,"activities":[],"status":"{status}","afk":false}}}}"#
        );
        Bytes::from(text)
    }

    fn command(shard: u32, status: &str, at: i64) -> ShardCommand {
        ShardCommand::new(shard, payload(status), Wall::from_unix_millis(at)).unwrap()
    }

    #[test]
    fn the_shared_presence_is_the_one_of_most_shards() {
        let (idle, dnd) = (
            |at| Some(command(0, "idle", at)),
            Some(command(1, "dnd", 9)),
        );
        let found = shared(vec![idle(1), idle(3), dnd.clone()]).unwrap();
        assert_eq!(found.payload, payload("idle"));
        assert_eq!(found.sent_at, Wall::from_unix_millis(3), "the newest");
        assert!(shared(vec![idle(1), dnd.clone()]).is_none(), "a tie");
        assert!(shared(vec![dnd, None]).is_none(), "one shard of two");
        assert!(shared(vec![None, None]).is_none());
        assert!(shared(Vec::new()).is_none());
    }

    #[tokio::test]
    async fn added_shards_take_the_presence_and_keep_it() {
        let bus = bus();
        bus.announce_shards(2).await.unwrap();
        for shard in 0..2 {
            bus.send_command(&command(shard, "dnd", 100)).await.unwrap();
        }
        // Left over from a time with four shards.
        bus.send_command(&command(3, "idle", 1)).await.unwrap();

        let presences = of_shards(&bus, &[1, 2, 3]).await;
        for shard in 1..4 {
            assert_eq!(presences.get(&shard), Some(&payload("dnd")), "{shard}");
        }

        keep(&bus, 4).await.unwrap();
        bus.announce_shards(4).await.unwrap();
        for shard in 2..4 {
            let kept = bus.last_presence(shard).await.unwrap().unwrap();
            assert_eq!((kept.shard, &kept.payload), (shard, &payload("dnd")));
        }
        // The next start, with the new count announced.
        assert_eq!(of_shards(&bus, &[2]).await.get(&2), Some(&payload("dnd")));
        assert!(missed(&bus, 1..4, &presences).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_presence_set_while_the_new_shards_connect_is_found() {
        let bus = bus();
        bus.announce_shards(1).await.unwrap();
        bus.send_command(&command(0, "dnd", 100)).await.unwrap();
        let known = of_shards(&bus, &[0, 1]).await;
        // Workers still know one shard.
        bus.send_command(&command(0, "idle", 200)).await.unwrap();
        keep(&bus, 2).await.unwrap();
        let missed = missed(&bus, 0..2, &known).await.unwrap();
        let found: Vec<_> = missed
            .iter()
            .map(|command| (command.shard, command.payload.clone()))
            .collect();
        assert_eq!(found, [(0, payload("idle")), (1, payload("idle"))]);
    }

    #[tokio::test]
    async fn different_presences_are_not_passed_on() {
        let bus = bus();
        bus.announce_shards(2).await.unwrap();
        bus.send_command(&command(0, "dnd", 100)).await.unwrap();
        bus.send_command(&command(1, "idle", 100)).await.unwrap();
        keep(&bus, 3).await.unwrap();
        assert!(bus.last_presence(2).await.unwrap().is_none());
        assert_eq!(of_shards(&bus, &[0, 2]).await.len(), 1);
    }
}
