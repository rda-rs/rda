use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use rda_base::time::Mono;

use super::*;

/// A dispatcher that records whether each envelope was marked as a join.
#[derive(Default)]
struct Seen(Mutex<Vec<bool>>);

impl Dispatch for Seen {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        self.0.lock().unwrap().push(envelope.joined);
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        0
    }
}

struct Bot {
    guilds: Arc<KnownGuilds>,
    seen: Arc<Seen>,
    held: Arc<AtomicBool>,
}

impl Bot {
    fn new() -> Self {
        Self {
            guilds: Arc::default(),
            seen: Arc::default(),
            held: Arc::default(),
        }
    }

    /// Sends the event `t` with data `d` from `shard` of `generation` and
    /// returns whether it was a join.
    fn send(&self, generation: u64, shard: u32, t: &str, d: &str) -> bool {
        let held = Arc::clone(&self.held);
        let observed = Observed {
            guilds: Arc::clone(&self.guilds),
            generation,
            // Only generations above 0 are ever held back here.
            held: Box::new(move || generation > 0 && held.load(Ordering::Relaxed)),
            inner: Arc::clone(&self.seen) as Arc<dyn Dispatch>,
        };
        let frame = Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{t}","d":{d}}}"#));
        let payload = rda_gateway::pipeline::process::parse(frame);
        assert!(matches!(payload, Payload::Event(_)), "{payload:?}");
        observed
            .try_dispatch(Envelope::new(shard, Mono::ZERO, payload))
            .unwrap();
        self.seen.0.lock().unwrap().pop().unwrap()
    }

    fn ready(&self, generation: u64, (shard, total): (u32, u32), guilds: &[u64]) {
        let guilds: Vec<_> = guilds
            .iter()
            .map(|id| format!(r#"{{"id":"{id}","unavailable":true}}"#))
            .collect();
        let ready = format!(
            r#"{{"v":10,"user":{{"id":"42","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"session_id":"s","resume_gateway_url":"wss://r","shard":[{shard},{total}],"application":{{"id":"42","flags":0}},"guilds":[{}]}}"#,
            guilds.join(",")
        );
        assert!(!self.send(generation, shard, "READY", &ready));
    }

    /// `GUILD_CREATE` of an available guild.
    fn create(&self, generation: u64, id: u64) -> bool {
        let guild = rda_test::client::TestGuild::new(id).json().to_string();
        self.send(generation, 0, "GUILD_CREATE", &guild)
    }

    fn outage(&self, t: &str, id: u64) -> bool {
        self.send(0, 0, t, &format!(r#"{{"id":"{id}","unavailable":true}}"#))
    }

    fn removed(&self, id: u64) {
        assert!(!self.send(0, 0, "GUILD_DELETE", &format!(r#"{{"id":"{id}"}}"#)));
    }
}

#[test]
fn only_a_guild_that_ready_did_not_list_was_joined() {
    let bot = Bot::new();
    bot.ready(0, (0, 1), &[1, 2]);
    assert!(!bot.create(0, 1), "loaded at the start");
    assert!(bot.create(0, 3), "added just now");
    assert!(!bot.create(0, 3), "reported once");
    assert!(!bot.create(0, 2), "a slow one is still only loaded");
}

#[test]
fn an_outage_is_no_join_and_a_join_during_one_waits_for_the_guild() {
    let bot = Bot::new();
    bot.ready(0, (0, 1), &[1, 2]);
    assert!(!bot.create(0, 1));
    assert!(!bot.outage("GUILD_DELETE", 1));
    assert!(!bot.create(0, 1), "back after an outage");
    // Listed, but down from the start.
    assert!(!bot.outage("GUILD_CREATE", 2));
    assert!(!bot.create(0, 2));
    // Added while the guild is down.
    assert!(!bot.outage("GUILD_CREATE", 3), "nothing to show yet");
    assert!(bot.create(0, 3));
    assert!(!bot.outage("GUILD_DELETE", 3));
    assert!(!bot.create(0, 3));
}

#[test]
fn a_guild_that_removes_the_bot_can_add_it_again() {
    let bot = Bot::new();
    bot.ready(0, (0, 1), &[1]);
    assert!(!bot.create(0, 1));
    bot.removed(1);
    assert!(bot.create(0, 1));
    // Left while the bot was away: the new session does not list it.
    bot.ready(0, (0, 1), &[]);
    assert!(bot.create(0, 1));
    // Joined while the bot was away: listed like every other.
    bot.ready(0, (0, 1), &[1, 5]);
    assert!(!bot.create(0, 5));
}

#[test]
fn without_the_guild_list_nothing_is_reported() {
    let bot = Bot::new();
    assert!(!bot.create(0, 1), "a resumed session of an earlier process");
    bot.guilds.lock().shards.insert((0, 0), Listed::default());
    assert!(!bot.create(0, 1), "known by now");
    assert!(bot.create(0, 2));
}

#[test]
fn a_repeated_event_is_not_reported() {
    let mut state = State::default();
    state.shards.insert((0, 0), Listed::default());
    let guild = rda_test::client::TestGuild::new(7).json();
    let frame = Bytes::from(format!(
        r#"{{"op":0,"s":1,"t":"GUILD_CREATE","d":{guild}}}"#
    ));
    let payload = rda_gateway::pipeline::process::parse(frame);
    assert!(!state.joined(0, 0, &payload, true));
    assert!(
        !state.joined(0, 0, &payload, false),
        "and known from then on"
    );
}

#[test]
fn resharding_reports_a_join_once_and_no_loaded_guild() {
    let bot = Bot::new();
    bot.ready(0, (0, 1), &[1]);
    assert!(!bot.create(0, 1));
    // The next generation connects, held back.
    bot.held.store(true, Ordering::Relaxed);
    bot.ready(1, (0, 1), &[1]);
    assert!(!bot.create(1, 1));
    // Joined now: both generations get the event, the held one first.
    assert!(!bot.create(1, 2));
    assert!(bot.create(0, 2), "the serving generation reports it");
    // Joined where another process serves the guild.
    assert!(!bot.create(1, 3));
    bot.held.store(false, Ordering::Relaxed);
    assert!(!bot.create(1, 3), "that process reported it");
    assert!(!bot.create(1, 2));
    assert!(bot.create(1, 4), "the new generation serves");
}
