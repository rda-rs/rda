//! Flows whose store fails for a moment: the work of a `once` step is done,
//! so its result must not be lost.
#![cfg(all(feature = "flows", not(target_arch = "wasm32")))]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::flow::{Flow, FlowBuilder, FlowDef, FlowStatus};
use rda::interaction::ctx::Ctx;
use rda::store::Store;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock as _, Wall};
use rda_rt::test::TestClock;
use rda_store::{Expect, Kv, KvEntry, StoreError};
use rda_test::flow::{FlowHarness, START};

/// What happens to a write.
#[derive(Clone, Copy)]
enum Fault {
    /// It does not reach the store.
    Lost,
    /// It is written, but the answer does not arrive.
    Unanswered,
}

/// A store whose next writes fail.
struct FaultyKv {
    inner: Arc<dyn Kv>,
    faults: Mutex<VecDeque<Fault>>,
}

impl Kv for FaultyKv {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        self.inner.now()
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        self.inner.get(key)
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        let fault = self.faults.lock().unwrap().pop_front();
        Box::pin(async move {
            match fault {
                None => self.inner.put(key, value, ttl, expect).await,
                Some(Fault::Lost) => Err(StoreError::unavailable("the connection is down")),
                Some(Fault::Unanswered) => {
                    self.inner.put(key, value, ttl, expect).await?;
                    Err(StoreError::unavailable("the connection was closed"))
                }
            }
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.inner.delete(key, expect)
    }
}

/// How often the flow charged its user, and the faults the store has after
/// each charge.
struct Charges {
    count: AtomicU32,
    then: Vec<Fault>,
    kv: Arc<FaultyKv>,
}

fn charging() -> FlowDef {
    FlowBuilder::new("charging", 1).run(async |flow: Flow| {
        let charges = flow.state::<Arc<Charges>>()?;
        let count: u32 = flow
            .once("charge", async || {
                charges.kv.faults.lock().unwrap().extend(&charges.then);
                Ok(charges.count.fetch_add(1, Ordering::SeqCst) + 1)
            })
            .await?;
        let again = flow
            .confirm("again", format!("Charge {count}. OK?"))
            .await?;
        flow.finish(format!("charge {count}: {again}")).await
    })
}

/// Charges the user
#[rda::command]
async fn charge(ctx: Ctx) -> rda::Result {
    ctx.start_flow(&charging()).await
}

/// A bot whose store has the faults `then` after each charge.
fn harness(then: Vec<Fault>) -> (FlowHarness, Arc<Charges>) {
    let clock = TestClock::new(START);
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    let kv = Arc::new(FaultyKv {
        inner: Arc::clone(store.kv()),
        faults: Mutex::default(),
    });
    let store = store.with_kv(Arc::clone(&kv) as Arc<dyn Kv>);
    let charges = Arc::new(Charges {
        count: AtomicU32::new(0),
        then,
        kv,
    });
    let shared = Arc::clone(&charges);
    let harness = FlowHarness::with_store(clock, store, move |router| {
        router
            .state(Arc::clone(&shared))
            .flows(charging())
            .register(charge)
    });
    (harness, charges)
}

#[tokio::test(start_paused = true)]
async fn the_result_of_a_step_outlives_a_short_store_failure() {
    for then in [
        vec![Fault::Lost, Fault::Lost, Fault::Lost],
        vec![Fault::Unanswered],
        vec![Fault::Lost, Fault::Unanswered, Fault::Lost],
    ] {
        let (mut harness, charges) = harness(then);
        let prompt = harness.start("charge").send().await;
        assert!(charges.kv.faults.lock().unwrap().is_empty());
        let state = harness.instance(&prompt).await.unwrap();
        assert_eq!(state.status, FlowStatus::Running);
        assert_eq!(state.steps, ["charge"]);

        // The next process reads the result instead of charging again.
        harness.restart();
        let done = harness.click(&prompt, "yes").send().await;
        done.assert_replied_with("charge 1: true");
        assert_eq!(charges.count.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_step_gives_up_on_a_store_that_stays_away() {
    // One write and three more tries.
    let (harness, charges) = harness(vec![Fault::Lost; 4]);
    let start = harness.clock().mono();
    let outcome = harness.start("charge").send().await;
    assert!(charges.kv.faults.lock().unwrap().is_empty());
    assert_eq!(charges.count.load(Ordering::SeqCst), 1);
    assert_eq!(harness.instance_id(&outcome), None, "no prompt is shown");
    let waited = harness.clock().mono().saturating_duration_since(start);
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Responding to an Interaction": the first answer is due within 3 s.
    assert!(waited < Duration::from_secs(3), "{waited:?}");
}
