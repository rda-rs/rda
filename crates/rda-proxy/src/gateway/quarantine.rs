//! `rda-proxy quarantine`: the events the workers could not finish.

use std::fmt::Write as _;
use std::sync::Arc;

use rda_base::time::Clock;
use rda_gateway::source::QuarantinedEvent;
use rda_model::timestamp::Timestamp;
use rda_rt::tokio::RealClock;
use rda_store::StoreError;

use super::bus::Bus;
use super::{GatewayConfig, Stopped};

/// Events listed, or taken at once with `all`, in one run.
const LIMIT: usize = 1000;

/// What `rda-proxy quarantine` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Manage {
    /// Shows the events.
    List,
    /// Publishes events again.
    Replay(Which),
    /// Gives events up.
    Discard(Which),
}

/// The events an action applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    /// Every event in quarantine.
    All,
    /// These, by partition and ID.
    Some(Vec<(u32, String)>),
}

impl Which {
    /// Reads the IDs that `list` prints (`<partition>/<id>`), or `all`.
    pub(crate) fn parse(args: &[String]) -> Result<Self, String> {
        match args {
            [] => return Err("missing the events: `all`, or IDs from the list".to_owned()),
            [all] if all == "all" => return Ok(Self::All),
            _ => {}
        }
        args.iter()
            .map(|text| {
                text.split_once('/')
                    .and_then(|(partition, id)| Some((partition.parse().ok()?, id.to_owned())))
                    .ok_or_else(|| {
                        format!("`{text}` is no event ID; they look like `12/1718000000000-3`")
                    })
            })
            .collect::<Result<_, _>>()
            .map(Self::Some)
    }
}

/// Runs `action` on the broker of the proxy configured by `config` and
/// returns what to print. Never contacts Discord.
///
/// # Errors
///
/// A message when Redis or the broker cannot be reached or fails.
pub(crate) async fn manage(config: &GatewayConfig, action: &Manage) -> Result<String, String> {
    let store = super::connect(config).await?;
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let bus = super::broker(config, &store, &clock)
        .await
        .map_err(|stopped| match stopped {
            Stopped::Failed(error) | Stopped::Config(error) | Stopped::RetryLater(error) => error,
            Stopped::Clean => "the broker was closed".to_owned(),
        })?;
    bus.check_partitions()
        .await
        .map_err(|error| error.to_string())?;
    run(&bus, action)
        .await
        .map_err(|error| format!("the broker failed: {error}"))
}

/// Runs `action` on `bus`.
pub(super) async fn run(bus: &Bus, action: &Manage) -> Result<String, StoreError> {
    let (which, replay) = match action {
        Manage::List => return Ok(describe(&list(bus).await?)),
        Manage::Replay(which) => (which, true),
        Manage::Discard(which) => (which, false),
    };
    let events = match which {
        Which::Some(events) => events.clone(),
        Which::All => list(bus)
            .await?
            .into_iter()
            .map(|event| (event.partition, event.id.into()))
            .collect(),
    };
    let mut out = String::new();
    let mut done = 0;
    for (partition, id) in events {
        let found = match (bus, replay) {
            (Bus::Redis(broker), true) => broker.replay(partition, &id).await?,
            (Bus::Redis(broker), false) => broker.discard(partition, &id).await?,
            (Bus::Log(broker), true) => broker.replay(partition, &id).await?,
            (Bus::Log(broker), false) => broker.discard(partition, &id).await?,
        };
        if found {
            done += 1;
        } else {
            let _ = writeln!(out, "{partition}/{id} is not in quarantine");
        }
    }
    let what = if replay {
        "published again"
    } else {
        "discarded"
    };
    let _ = writeln!(out, "events {what}: {done}");
    Ok(out)
}

async fn list(bus: &Bus) -> Result<Vec<QuarantinedEvent>, StoreError> {
    match bus {
        Bus::Redis(broker) => broker.quarantined(LIMIT).await,
        Bus::Log(broker) => broker.quarantined(LIMIT).await,
    }
}

/// One line per event. The event's content is not shown: it is what users
/// wrote.
fn describe(events: &[QuarantinedEvent]) -> String {
    if events.is_empty() {
        return "no events in quarantine\n".to_owned();
    }
    let mut out = String::new();
    for event in events {
        let _ = write!(out, "{}/{}  ", event.partition, event.id);
        let _ = match &event.event {
            Ok(envelope) => {
                let _ = write!(out, "{}  shard {}", envelope.t, envelope.shard);
                match Timestamp::from_wall(envelope.received_at) {
                    Some(received) => write!(out, "  received {received}"),
                    None => Ok(()),
                }
            }
            Err(error) => write!(out, "unreadable: {error}"),
        };
        if let Some(attempts) = event.attempts {
            let _ = write!(out, "  attempts {attempts}");
        }
        out.push('\n');
    }
    if events.len() == LIMIT {
        let _ = writeln!(out, "(the first {LIMIT}; there may be more)");
    }
    out
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use rda_base::time::Wall;
    use rda_gateway::source::log::{Append, LogBroker, MemoryLog, PartitionLog as _, Topic};
    use rda_gateway::source::{EventEnvelope, codec};
    use rda_store::Memory;

    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|&arg| arg.to_owned()).collect()
    }

    #[test]
    fn events_are_named_by_partition_and_id() {
        assert_eq!(Which::parse(&strings(&["all"])), Ok(Which::All));
        assert_eq!(
            Which::parse(&strings(&["12/17-0", "3/4"])),
            Ok(Which::Some(vec![
                (12, "17-0".to_owned()),
                (3, "4".to_owned())
            ]))
        );
        for args in [&[][..], &["12"], &["x/1"], &["all", "1/2"]] {
            assert!(Which::parse(&strings(args)).is_err(), "{args:?}");
        }
    }

    #[tokio::test]
    async fn events_are_listed_replayed_and_discarded() {
        let log = MemoryLog::new();
        let store = Arc::new(Memory::new(Arc::new(RealClock::new())));
        let broker = LogBroker::new(Arc::new(log.clone()), store.clone(), store).partitions(4);
        let bus = Bus::Log(broker);
        let list = Manage::List;
        assert_eq!(run(&bus, &list).await.unwrap(), "no events in quarantine\n");

        let raw = Bytes::from_static(b"{\"content\":\"private\"}");
        let received = Wall::from_unix_millis(1_700_000_000_000);
        let event = EventEnvelope::new(7, "s", 1, 5, 2, "MESSAGE_CREATE", raw, received);
        let data = codec::encode(&event, None);
        let records = [
            Append::new(2, None, &data),
            Append::new(2, None, &data),
            Append::new(3, None, b"\x63"),
        ];
        log.append(Topic::Quarantine, &records).await.unwrap();

        let text = run(&bus, &list).await.unwrap();
        assert!(text.contains("2/0  MESSAGE_CREATE  shard 7"), "{text}");
        assert!(text.contains("3/2  unreadable"), "{text}");
        assert!(!text.contains("private"), "{text}");

        let some = Which::Some(vec![(2, "0".to_owned()), (2, "9".to_owned())]);
        let text = run(&bus, &Manage::Replay(some)).await.unwrap();
        assert_eq!(
            text,
            "2/9 is not in quarantine\nevents published again: 1\n"
        );
        assert_eq!(log.len(Topic::Events, 2), 1);
        let text = run(&bus, &Manage::Discard(Which::All)).await.unwrap();
        assert_eq!(text, "events discarded: 2\n");
        assert_eq!(run(&bus, &list).await.unwrap(), "no events in quarantine\n");
    }
}
