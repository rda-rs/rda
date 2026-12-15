//! The WebAssembly implementation: the JavaScript clock and event loop.
//!
//! - [`WasmClock`]: monotonic time from `performance.now()`, wall time from
//!   `Date.now()`, timers from `setTimeout`.
//! - [`WasmRuntime`]: spawns futures on the JavaScript event loop.
//! - [`TaskTracker`] and [`Cancellation`]: tracked tasks with a
//!   cancellation tree, like the tokio module's, plus
//!   [`TaskTracker::wait`] for a platform's "keep alive until" hook.
//!
//! On Cloudflare Workers the clock does not advance while code runs, only
//! across I/O (a Spectre mitigation): durations measured around pure
//! computation read zero, and timers fire relative to the last I/O.
//! Works in browsers and in JavaScript runtimes that provide these globals
//! (Node.js, Deno, Cloudflare Workers). Available only on `wasm32`.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use js_sys::{Function, Reflect};
use rda_base::rt::{BlockingWork, BoxFuture, Runtime, TaskControl, TaskHandle};
use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, Mono, Sleep, SleepImpl, Wall};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

use crate::jumps::JumpHub;

mod task;

pub use self::task::{Cancellation, ShutdownTimeout, TaskTracker};

/// A global JavaScript function by name, if the environment has it.
fn global_function(name: &str) -> Option<Function> {
    Reflect::get(&js_sys::global(), &JsValue::from_str(name))
        .ok()?
        .dyn_into::<Function>()
        .ok()
}

/// `performance.now()` in milliseconds, or `Date.now()` where there is no
/// `performance` object.
fn now_millis() -> f64 {
    let performance = Reflect::get(&js_sys::global(), &JsValue::from_str("performance")).ok();
    let now = performance.as_ref().and_then(|performance| {
        let function = Reflect::get(performance, &JsValue::from_str("now")).ok()?;
        let function = function.dyn_into::<Function>().ok()?;
        function.call0(performance).ok()?.as_f64()
    });
    now.unwrap_or_else(js_sys::Date::now)
}

/// Milliseconds to nanoseconds, clamped to `u64`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped first"
)]
fn nanos(millis: f64) -> u64 {
    (millis.max(0.0) * 1_000_000.0).min(u64::MAX as f64) as u64
}

/// The clock of a JavaScript environment.
///
/// Monotonic time is `performance.now()` since the clock was created; wall
/// time is `Date.now()`. [`boot`](Clock::boot) equals [`mono`](Clock::mono).
/// No jumps are detected yet, so [`subscribe_jumps`](Clock::subscribe_jumps)
/// never reports one. Cloning gives another handle to the same clock.
#[derive(Clone)]
pub struct WasmClock {
    origin: f64,
    jumps: Arc<JumpHub>,
}

impl WasmClock {
    /// A clock whose monotonic origin is now.
    pub fn new() -> Self {
        Self {
            origin: now_millis(),
            jumps: Arc::default(),
        }
    }
}

impl Default for WasmClock {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for WasmClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmClock")
            .field("mono", &self.mono())
            .finish()
    }
}

impl Clock for WasmClock {
    fn mono(&self) -> Mono {
        Mono::from_nanos(nanos(now_millis() - self.origin))
    }

    fn wall(&self) -> Wall {
        #[allow(clippy::cast_possible_truncation, reason = "Date.now() fits in i64")]
        Wall::from_unix_millis(js_sys::Date::now() as i64)
    }

    fn boot(&self) -> Boot {
        Boot::from_nanos(self.mono().as_nanos())
    }

    fn sleep_until(&self, deadline: Mono) -> Sleep {
        Sleep::new(WasmSleep {
            clock: self.clone(),
            deadline,
            timer: None,
        })
    }

    fn epoch(&self) -> ClockEpoch {
        self.jumps.epoch()
    }

    fn subscribe_jumps(&self) -> ClockJumps {
        self.jumps.subscribe()
    }
}

/// A pending `setTimeout` and the waker it calls.
struct Timer {
    id: JsValue,
    waker: Rc<RefCell<Option<Waker>>>,
    _callback: Closure<dyn FnMut()>,
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(clear) = global_function("clearTimeout") {
            let _ = clear.call1(&JsValue::NULL, &self.id);
        }
    }
}

struct WasmSleep {
    clock: WasmClock,
    deadline: Mono,
    timer: Option<Timer>,
}

impl WasmSleep {
    fn arm(&mut self, waker: &Waker) {
        if let Some(timer) = &self.timer {
            *timer.waker.borrow_mut() = Some(waker.clone());
            return;
        }
        let Some(set) = global_function("setTimeout") else {
            return;
        };
        let remaining = self.deadline.saturating_duration_since(self.clock.mono());
        let slot = Rc::new(RefCell::new(Some(waker.clone())));
        let fire = Rc::clone(&slot);
        let callback = Closure::<dyn FnMut()>::own_assert_unwind_safe(move || {
            if let Some(waker) = fire.borrow_mut().take() {
                waker.wake();
            }
        });
        // Round up so the timer never fires before the deadline.
        let millis = JsValue::from_f64((remaining.as_secs_f64() * 1000.0).ceil());
        if let Ok(id) = set.call2(&JsValue::NULL, callback.as_ref(), &millis) {
            self.timer = Some(Timer {
                id,
                waker: slot,
                _callback: callback,
            });
        }
    }
}

impl SleepImpl for WasmSleep {
    fn poll_sleep(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.clock.mono() >= this.deadline {
            this.timer = None;
            return Poll::Ready(());
        }
        if this
            .timer
            .as_ref()
            .is_some_and(|timer| timer.waker.borrow().is_none())
        {
            // The timer fired early (timers are coarse): arm a new one.
            this.timer = None;
        }
        this.arm(cx.waker());
        Poll::Pending
    }

    fn reset(self: Pin<&mut Self>, deadline: Mono) {
        let this = self.get_mut();
        this.deadline = deadline;
        this.timer = None;
    }

    fn deadline(&self) -> Mono {
        self.deadline
    }
}

/// The state shared by a spawned task and its handle.
#[derive(Default)]
struct TaskState {
    aborted: Cell<bool>,
    finished: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

struct Control(Rc<TaskState>);

impl TaskControl for Control {
    fn abort(&self) {
        self.0.aborted.set(true);
        if let Some(waker) = self.0.waker.borrow_mut().take() {
            waker.wake();
        }
    }

    fn is_finished(&self) -> bool {
        self.0.finished.get()
    }
}

/// Runs a task until it completes or is aborted.
struct Abortable {
    task: BoxFuture<'static, ()>,
    state: Rc<TaskState>,
}

impl Future for Abortable {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.state.aborted.get() || self.task.as_mut().poll(cx).is_ready() {
            self.state.finished.set(true);
            return Poll::Ready(());
        }
        *self.state.waker.borrow_mut() = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Spawns tasks on the JavaScript event loop.
///
/// There are no threads: [`spawn_blocking`](Runtime::spawn_blocking) runs its
/// work on the next turn of the event loop, so keep that work short.
#[derive(Clone, Copy, Debug, Default)]
pub struct WasmRuntime;

impl Runtime for WasmRuntime {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> TaskHandle {
        let state = Rc::new(TaskState::default());
        wasm_bindgen_futures::spawn_local(Abortable {
            task,
            state: Rc::clone(&state),
        });
        TaskHandle::new(Control(state))
    }

    fn spawn_blocking(&self, work: BlockingWork) -> TaskHandle {
        self.spawn(Box::pin(async move { work() }))
    }
}
