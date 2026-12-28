use std::sync::atomic::Ordering;
use std::time::Duration;

use rda_base::time::Clock;
use rda_gateway::dispatch::{Envelope, Lifecycle};
use rda_http::builders::Reply;
use rda_http::client::Http;

use super::dispatch::OwnMessages;
use super::wait::PRUNE_EVERY;
use super::*;
use crate::executor::EventHandler;
use crate::interaction::ctx::{State, States};
use crate::middleware::Chain;

#[test]
fn message_reply_flags_with_a_condition_match_the_plain_ones() {
    let reply = || MessageReply {
        http: None,
        outgoing: None,
        channel_id: rda_model::id::ChannelId::new(1).unwrap(),
        message_id: rda_model::id::MessageId::new(2).unwrap(),
        reply: Reply::new(),
        ping_reply: false,
    };
    assert!(reply().ping_reply_if(true).ping_reply);
    assert!(!reply().ping_reply().ping_reply_if(false).ping_reply);
    assert_eq!(reply().tts_if(true).reply, Reply::new().tts());
    assert_eq!(reply().tts().tts_if(false).reply, Reply::new());
}

#[test]
fn events_bring_their_intents_and_match_only_their_dispatch() {
    assert!(intents_of::<GuildMemberAdd>().contains(Intents::GUILD_MEMBERS));
    assert!(intents_of::<PresenceUpdate>().contains(Intents::GUILD_PRESENCES));
    assert!(intents_of::<AnyEvent>().is_empty());
    let deleted = DispatchEvent::GuildDelete(Box::new(
        rda_model::json::FromJson::from_json(&mut br#"{"id": "1", "unavailable": true}"#.to_vec())
            .unwrap(),
    ));
    let delete = GuildDelete::from_dispatch(&deleted).unwrap();
    assert!(delete.is_unavailable() && !delete.is_removed());
    assert!(delete.old.is_none(), "filled from the cache only");
    assert!(GuildCreate::from_dispatch(&deleted).is_none());
    assert_eq!(
        AnyEvent::from_dispatch(&deleted).unwrap().kind(),
        EventKind::GuildDelete
    );
}

#[test]
fn a_parse_error_names_its_event_sequence_number_and_guild() {
    let payload = rda_gateway::pipeline::process::parse(bytes::Bytes::from_static(
        br#"{"op":0,"s":42,"t":"CHANNEL_UPDATE","d":{"id":"9","guild_id":"5","type":"x"}}"#,
    ));
    let failed = EventParseError::from_payload(&payload).unwrap();
    assert_eq!(failed.kind(), EventKind::ChannelUpdate);
    assert_eq!(failed.seq(), Some(42));
    assert_eq!(failed.guild_id().map(|id| id.get()), Some(5));
}

#[test]
fn an_oversized_notice_becomes_an_oversized_event_and_nothing_else() {
    use rda_gateway::shard::task::OversizedMessage;

    let guild = rda_model::id::GuildId::new(7);
    let dropped = Payload::Lifecycle(Lifecycle::Oversized(OversizedMessage::new(
        Some(EventKind::GuildCreate),
        guild,
        40 << 20,
    )));
    let event = OversizedEvent::from_payload(&dropped).unwrap();
    assert_eq!(event.kind(), Some(EventKind::GuildCreate));
    assert_eq!(event.name(), Some("GUILD_CREATE"));
    assert_eq!(event.guild_id(), guild);
    assert_eq!(event.bytes(), 40 << 20);
    assert!(EventParseError::from_payload(&dropped).is_none());
    let unread = Payload::Lifecycle(Lifecycle::Oversized(OversizedMessage::new(
        None,
        None,
        1 << 30,
    )));
    let event = OversizedEvent::from_payload(&unread).unwrap();
    assert_eq!(
        (event.kind(), event.name(), event.guild_id()),
        (None, None, None)
    );
    let other = Payload::Lifecycle(Lifecycle::disconnected(None, true));
    assert!(OversizedEvent::from_payload(&other).is_none());
}

#[cfg(feature = "cache")]
#[test]
fn delete_events_take_only_their_own_old_value() {
    let dispatch =
        |kind, json: &str| DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap();
    let role = dispatch(
        EventKind::GuildRoleDelete,
        r#"{"guild_id":"1","role_id":"2"}"#,
    );
    let thread = dispatch(
        EventKind::ThreadCreate,
        r#"{"id":"3","guild_id":"1","type":11,"name":"t","parent_id":"4","owner_id":"1","message_count":0,"member_count":1,"flags":0,"total_message_sent":0,"thread_metadata":{"archived":false,"auto_archive_duration":60,"locked":false}}"#,
    );
    let DispatchEvent::ThreadCreate(thread) = thread else {
        unreachable!()
    };
    let old = rda_cache::OldValue::Thread(Arc::new(rda_model::channel::Thread::from(&*thread)));
    let event = GuildRoleDelete::from_dispatch(&role)
        .unwrap()
        .with_old(&old);
    assert!(event.old.is_none(), "a value of another kind is ignored");
    let bulk = dispatch(
        EventKind::MessageDeleteBulk,
        r#"{"ids":["5","6"],"channel_id":"4"}"#,
    );
    let event = MessageDeleteBulk::from_dispatch(&bulk).unwrap();
    assert!(event.old.is_empty());
    assert_eq!(event.ids.len(), 2);
}

/// A REST client for tests that never sends anything.
fn test_http() -> Http {
    let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    http
}

fn guild_delete(shard: u32, seq: u64) -> Envelope {
    let frame =
        format!(r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":"1","unavailable":true}}}}"#);
    let mut envelope = Envelope::new(
        shard,
        rda_base::time::Mono::from_nanos(seq),
        rda_gateway::pipeline::process::parse(bytes::Bytes::from(frame)),
    );
    envelope.seq = Some(seq);
    envelope
}

/// Hands the first `full` envelopes back, then takes everything.
struct FullAtFirst(std::sync::atomic::AtomicUsize);

impl rda_gateway::dispatch::Dispatch for FullAtFirst {
    fn try_dispatch(
        &self,
        envelope: Envelope,
    ) -> std::result::Result<(), rda_gateway::dispatch::Overflow> {
        let left = self.0.load(Ordering::Relaxed);
        if left == 0 {
            return Ok(());
        }
        self.0.store(left - 1, Ordering::Relaxed);
        Err(rda_gateway::dispatch::Overflow(envelope))
    }

    fn abandon_heaviest_key(&self) -> usize {
        0
    }
}

fn received<E>(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<E>) -> usize {
    std::iter::from_fn(|| receiver.try_recv().ok()).count()
}

#[tokio::test]
async fn an_envelope_the_executor_hands_back_reaches_the_waits_once() {
    use rda_gateway::dispatch::Dispatch;

    let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
        rda_base::time::Wall::from_unix_millis(0),
    ));
    let mut states = States::default();
    states.insert(EventWaiters::new(Arc::clone(&clock)));
    let waiters: State<EventWaiters> = states.get().unwrap();
    let mut events = waiters.register_many(|_: &AnyEvent| true).unwrap();
    let dispatch = WaitingDispatch {
        own: OwnMessages {
            included: false,
            bot: Arc::default(),
            application: Arc::default(),
        },
        waiters,
        components: rda_gateway::waiter::Registry::new(clock),
        http: test_http(),
        outgoing: Chain::default(),
        executor: Arc::new(FullAtFirst(std::sync::atomic::AtomicUsize::new(2))),
    };

    let mut envelope = guild_delete(0, 1);
    for _ in 0..2 {
        let Err(rda_gateway::dispatch::Overflow(back)) = dispatch.try_dispatch(envelope) else {
            panic!("the executor is full");
        };
        envelope = back;
    }
    assert!(dispatch.try_dispatch(envelope).is_ok());
    assert_eq!(received(&mut events), 1, "three offers, one event");

    // The next envelopes are new events again.
    assert!(dispatch.try_dispatch(guild_delete(0, 2)).is_ok());
    assert!(dispatch.try_dispatch(guild_delete(1, 2)).is_ok());
    assert_eq!(received(&mut events), 2);
}

#[tokio::test]
async fn a_panicking_wait_filter_ends_only_its_own_wait() {
    let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
        rda_base::time::Wall::from_unix_millis(0),
    ));
    let waiters = EventWaiters::new(clock);
    let http = test_http();
    let outgoing = Chain::default();
    let mut broken = waiters
        .register_many(|_: &AnyEvent| -> bool { panic!("filter bug") })
        .unwrap();
    let mut events = waiters.register_many(|_: &AnyEvent| true).unwrap();

    waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
    waiters.feed(&guild_delete(0, 2), false, &http, &outgoing);
    assert_eq!(received(&mut events), 2, "later events still arrive");
    assert_eq!(received(&mut broken), 0);
    assert!(
        matches!(
            broken.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ),
        "the panicking wait was removed"
    );
    assert_eq!(waiters.waiters.lock().unwrap().len(), 1);
}

/// Where the payload of an event is in memory.
fn address<T>(payload: &T) -> usize {
    std::ptr::from_ref(payload).addr()
}

#[tokio::test]
async fn everybody_who_takes_an_event_shares_one_copy() {
    let (states, _clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let mut wait = waiters.register_many(|_: &GuildDelete| true).unwrap();
    let mut whole = waiters.register_many(|_: &AnyEvent| true).unwrap();
    // The events are kept until the end: a copy that is freed could
    // leave its address to the next one.
    let seen: Arc<std::sync::Mutex<(Vec<GuildDelete>, Vec<AnyEvent>)>> = Arc::default();
    let mut handlers = Handlers::default();
    for _ in 0..2 {
        let seen = Arc::clone(&seen);
        handlers.add(move |event: GuildDelete| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap().0.push(event);
                Ok(())
            }
        });
    }
    let any = Arc::clone(&seen);
    handlers.add(move |event: AnyEvent| {
        let any = Arc::clone(&any);
        async move {
            any.lock().unwrap().1.push(event);
            Ok(())
        }
    });
    let (http, outgoing) = (test_http(), Chain::default());
    let dispatcher = Dispatcher::new(
        handlers,
        states.clone(),
        false,
        Chain::default(),
        Chain::default(),
    )
    .with_http(http.clone());
    let mut stream = dispatcher.subscribe::<GuildDelete>();

    let envelope = guild_delete(0, 1);
    waiters.feed(&envelope, false, &http, &outgoing);
    dispatcher.handle(envelope).await;

    let (mut events, mut dispatches) = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!((events.len(), dispatches.len()), (2, 1));
    events.push(wait.try_recv().unwrap());
    events.push(stream.next().await.unwrap());
    dispatches.push(whole.try_recv().unwrap());
    let first = address(events[0].payload());
    assert!(events.iter().all(|event| address(event.payload()) == first));
    assert_eq!(address(&*dispatches[0]), address(&*dispatches[1]));
    // Nothing but the events holds it, so the last one can take it out.
    let last = events.pop().unwrap();
    drop(events);
    assert!(Arc::try_unwrap(last.into_payload()).is_ok());
}

#[tokio::test]
async fn an_event_is_offered_only_to_waits_that_can_take_it() {
    let (states, _clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let _own = waiters.register_many(|_: &GuildDelete| true).unwrap();
    let _any = waiters.register_many(|_: &AnyEvent| true).unwrap();
    let _message = waiters.register_many(|_: &MessageCreate| true).unwrap();
    let _unknown = waiters.register_many(|_: &UnknownEvent| true).unwrap();
    let _hidden = waiters.register_many(|_: &ChannelHidden| true).unwrap();
    let list = waiters.waiters.lock().unwrap();
    assert_eq!(list.for_payload(&guild_delete(0, 1).payload).len(), 2);
    let unknown = rda_gateway::pipeline::process::parse(bytes::Bytes::from_static(
        br#"{"op":0,"s":1,"t":"SOMETHING_NEW","d":{}}"#,
    ));
    assert_eq!(list.for_payload(&unknown).len(), 2);
}

#[tokio::test]
async fn waits_nobody_waits_for_go_without_an_event_of_their_kind() {
    let (states, _clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let (http, outgoing) = (test_http(), Chain::default());
    let kept = waiters.register_many(|_: &MessageCreate| true).unwrap();
    for _ in 1..MAX_WAITERS {
        drop(waiters.register_many(|_: &MessageCreate| true).unwrap());
    }
    assert_eq!(open_waits(&states), MAX_WAITERS);
    let another = waiters.register_many(|_: &MessageCreate| true);
    assert!(another.is_ok(), "the list is full of waits that ended");
    assert_eq!(open_waits(&states), 2);
    drop(another);
    for seq in 0..u64::from(PRUNE_EVERY) {
        waiters.feed(&guild_delete(0, seq), false, &http, &outgoing);
    }
    assert_eq!(open_waits(&states), 1);
    drop(kept);
    assert_eq!(waiters.counts(), (0, 0));
}

/// Counts the timers it makes.
struct CountingClock {
    clock: rda_rt::test::TestClock,
    timers: std::sync::atomic::AtomicUsize,
}

impl Clock for CountingClock {
    fn mono(&self) -> rda_base::time::Mono {
        self.clock.mono()
    }
    fn wall(&self) -> rda_base::time::Wall {
        self.clock.wall()
    }
    fn boot(&self) -> rda_base::time::Boot {
        self.clock.boot()
    }
    fn sleep_until(&self, deadline: rda_base::time::Mono) -> rda_base::time::Sleep {
        self.timers.fetch_add(1, Ordering::Relaxed);
        self.clock.sleep_until(deadline)
    }
    fn epoch(&self) -> rda_base::time::ClockEpoch {
        self.clock.epoch()
    }
    fn subscribe_jumps(&self) -> rda_base::time::ClockJumps {
        self.clock.subscribe_jumps()
    }
}

#[tokio::test]
async fn a_handler_that_ends_at_once_needs_no_timer() {
    use rda_gateway::dispatch::Dispatch as _;

    let clock = Arc::new(CountingClock {
        clock: rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0)),
        timers: std::sync::atomic::AtomicUsize::new(0),
    });
    let ran = Arc::new(tokio::sync::Semaphore::new(0));
    let mut handlers = Handlers::default();
    let counter = Arc::clone(&ran);
    handlers.add(move |_: GuildDelete| {
        let counter = Arc::clone(&counter);
        async move {
            counter.add_permits(1);
            Ok(())
        }
    });
    let tracker = rda_rt::tokio::TaskTracker::new();
    let dispatcher = Dispatcher::new(
        handlers,
        waiting_states().0,
        false,
        Chain::default(),
        Chain::default(),
    )
    .with_http(test_http())
    .with_limits(Limits {
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        tracker: tracker.clone(),
        limit: rda_base::time::secs(60),
    });
    let executor = crate::executor::Executor::new(
        dispatcher,
        Arc::clone(&clock) as Arc<dyn Clock>,
        tracker,
        crate::executor::ExecutorConfig::default(),
    );
    assert!(executor.try_dispatch(guild_delete(0, 1)).is_ok());
    ran.acquire().await.unwrap().forget();
    assert_eq!(clock.timers.load(Ordering::Relaxed), 0);
}

/// Shared values with the waits of a test clock.
fn waiting_states() -> (States, rda_rt::test::TestClock) {
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let mut states = States::default();
    states.insert(EventWaiters::new(Arc::new(clock.clone())));
    (states, clock)
}

#[tokio::test(start_paused = true)]
async fn waits_for_events_the_intents_never_deliver_fail_at_once() {
    let (states, _clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    // Before the client's intents are known, nothing is refused.
    assert_eq!(
        undelivered::<MessageCreate>(Intents::GUILDS),
        Some(intents_of::<MessageCreate>())
    );
    let early = wait_for(&states, |_: &MessageCreate| true);
    assert!(early.registered.is_ok());
    drop(early);
    let open = open_waits(&states);

    waiters.set_intents(Intents::GUILDS | Intents::DIRECT_MESSAGES);
    let error = wait_for(&states, |_: &GuildMemberAdd| true)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("`wait_for` for `GuildMemberAdd`"), "{error}");
    assert!(error.contains("GUILD_MEMBERS"), "{error}");
    let error = collect(&states, |_: &ReactionAdd| true)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("GUILD_MESSAGE_REACTIONS or DIRECT_MESSAGE_REACTIONS"),
        "{error}"
    );
    assert_eq!(open_waits(&states), open, "nothing was registered");

    // One of several intents is enough, and some events need none.
    assert!(
        wait_for(&states, |_: &MessageCreate| true)
            .registered
            .is_ok()
    );
    assert!(
        wait_for(&states, |_: &ChannelCreate| true)
            .registered
            .is_ok()
    );
    assert!(wait_for(&states, |_: &AnyEvent| true).registered.is_ok());
    assert!(
        wait_for(&states, |_: &EntitlementCreate| true)
            .registered
            .is_ok()
    );
}

fn open_waits(states: &States) -> usize {
    states
        .get::<EventWaiters>()
        .unwrap()
        .waiters
        .lock()
        .unwrap()
        .len()
}

#[tokio::test(start_paused = true)]
async fn a_collection_lets_go_of_its_wait_when_it_ends() {
    let (states, _clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let (http, outgoing) = (test_http(), Chain::default());
    let mut stream = collect(&states, |_: &AnyEvent| true)
        .max(1)
        .stream()
        .unwrap();
    waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
    assert!(stream.next().await.is_some());
    assert!(stream.next().await.is_none(), "ended after one event");
    // The next event finds the wait's receiver gone and removes it,
    // instead of buffering events nobody takes.
    waiters.feed(&guild_delete(0, 2), false, &http, &outgoing);
    assert_eq!(open_waits(&states), 0);
    drop(stream);
}

#[tokio::test(start_paused = true)]
async fn a_collection_that_overflows_ends_after_the_held_events() {
    let (states, _clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let (http, outgoing) = (test_http(), Chain::default());
    let mut stream = collect(&states, |_: &AnyEvent| true).stream().unwrap();
    for seq in 0..=COLLECT_CAPACITY as u64 {
        waiters.feed(&guild_delete(0, seq), false, &http, &outgoing);
    }
    assert_eq!(open_waits(&states), 0, "the full collection ended");
    let mut taken = 0;
    while stream.next().await.is_some() {
        taken += 1;
    }
    assert_eq!(taken, COLLECT_CAPACITY);
    assert!(stream.overflowed());
}

#[tokio::test(start_paused = true)]
async fn a_collection_times_out_counting_from_its_start() {
    let (states, clock) = waiting_states();
    let collection = collect(&states, |_: &AnyEvent| true).timeout(Duration::from_secs(10));
    clock.advance(Duration::from_secs(10)).await;
    let started = clock.mono();
    let events = collection.await.unwrap();
    assert!(events.is_empty());
    assert_eq!(clock.mono(), started, "no further wait at the `.await`");
}

#[tokio::test(start_paused = true)]
async fn the_idle_time_of_a_collection_runs_on_in_a_select_loop() {
    let (states, clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let (http, outgoing) = (test_http(), Chain::default());
    let mut stream = collect(&states, |_: &AnyEvent| true)
        .idle(Duration::from_secs(10))
        .stream()
        .unwrap();
    let started = clock.mono();
    let (mut events, mut ticks) = (0, 0);
    loop {
        tokio::select! {
            biased;
            event = stream.next() => match event {
                Some(_) => events += 1,
                None => break,
            },
            () = clock.sleep(Duration::from_secs(4)) => {
                ticks += 1;
                assert!(ticks < 10, "the idle time never runs out");
                if ticks == 2 {
                    waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
                }
            }
        }
    }
    // The event came after 8 seconds.
    assert_eq!((events, ticks), (1, 4));
    let took = clock.mono().saturating_duration_since(started);
    assert_eq!(took.as_secs(), 18);
}

#[tokio::test(start_paused = true)]
async fn an_event_that_came_while_the_handler_was_busy_is_given() {
    let (states, clock) = waiting_states();
    let waiters = states.get::<EventWaiters>().unwrap();
    let (http, outgoing) = (test_http(), Chain::default());
    let mut stream = collect(&states, |_: &AnyEvent| true)
        .idle(Duration::from_secs(10))
        .stream()
        .unwrap();
    clock.advance(Duration::from_secs(12)).await;
    waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
    clock.advance(Duration::from_secs(3)).await;
    assert!(stream.next().await.is_some(), "the idle time is over");
    let given = clock.mono();
    assert!(stream.next().await.is_none());
    let waited = clock.mono().saturating_duration_since(given);
    assert_eq!(waited.as_secs(), 10, "counted from the event");

    let mut stream = collect(&states, |_: &AnyEvent| true)
        .idle(Duration::from_secs(10))
        .stream()
        .unwrap();
    clock.advance(Duration::from_secs(12)).await;
    let called = clock.mono();
    assert!(stream.next().await.is_none());
    assert_eq!(clock.mono(), called, "nothing came, and the time is over");
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn the_event_context_reads_member_models() {
    use rda_cache::{Cache, CacheModel, CachePolicy, CachedMember, MemberPolicy};
    use rda_model::id::{GuildId, UserId};

    struct MemberId(UserId);
    impl CacheModel<CachedMember> for MemberId {
        fn from_full(member: &CachedMember) -> Self {
            Self(member.user_id)
        }
    }

    let cache =
        Cache::with_policy(CachePolicy::default().member_model::<MemberId>(MemberPolicy::all()));
    let dispatch =
        |kind, json: &str| DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap();
    cache.apply(&dispatch(
        EventKind::GuildCreate,
        r#"{"id":"1","unavailable":true}"#,
    ));
    cache.apply(&dispatch(
        EventKind::GuildMemberAdd,
        r#"{"guild_id":"1","roles":[],"user":{"id":"5","username":"u","discriminator":"0","global_name":null,"avatar":null},"nick":null,"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}"#,
    ));
    let mut states = States::default();
    states.insert(Arc::new(cache));
    let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    let ctx = EventCtx {
        own_message: false,
        http,
        states,
        shard: 0,
        outgoing: Chain::default(),
        bot: None,
        application: None,
        event: audit::EventMark {
            shard: 0,
            seq: None,
            received_at: rda_base::time::Mono::ZERO,
        },
        replay: false,
        dedup: None,
    };
    let (guild, user) = (GuildId::new(1).unwrap(), UserId::new(5).unwrap());
    let model = ctx.member_model::<MemberId>(guild, user).unwrap();
    assert_eq!(model.0, user);
    assert!(
        ctx.member_model::<MemberId>(guild, UserId::new(6).unwrap())
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn the_event_context_reads_guild_settings_from_the_store() {
    use crate::config::ConfigSection;

    #[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
    struct Greeting {
        text: String,
    }

    impl ConfigSection for Greeting {
        const NAME: &'static str = "greeting";
    }

    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let ctx = |states| EventCtx {
        own_message: false,
        http: test_http(),
        states,
        shard: 0,
        outgoing: Chain::default(),
        bot: None,
        application: None,
        event: audit::EventMark {
            shard: 0,
            seq: None,
            received_at: rda_base::time::Mono::ZERO,
        },
        replay: false,
        dedup: None,
    };
    let guild = rda_model::id::GuildId::new(1).unwrap();
    let error = ctx(States::default())
        .guild_config::<Greeting>(guild)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("ClientBuilder::store"), "{error}");

    let mut states = States::default();
    states.insert(crate::store::Store::in_memory_with_clock(Arc::new(clock)));
    let ctx = ctx(states);
    let mut greeting = ctx.guild_config::<Greeting>(guild).await.unwrap();
    assert_eq!(
        greeting.text, "",
        "a guild without settings gets the default"
    );
    greeting
        .update(|greeting| greeting.text = "Hallo".to_owned())
        .await
        .unwrap();
    let read = ctx.guild_config::<Greeting>(guild).await.unwrap();
    assert_eq!((read.guild(), read.text.as_str()), (guild, "Hallo"));
    let other = ctx
        .guild_config::<Greeting>(rda_model::id::GuildId::new(2).unwrap())
        .await;
    assert_eq!(other.unwrap().text, "");
}
