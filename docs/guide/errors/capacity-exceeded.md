# Capacity exceeded

Code: `capacity-exceeded` · `ErrorKind::CapacityExceeded` · the user sees the generic message

## What happens

Too many waits are open: event waits (`wait_for`), component collectors,
menus or inline modals. Each holds memory until it ends, so RDA caps them
per user and per process (at most 10 000 event waits,
`rda::event::MAX_WAITERS`).

## What to do

- Look for waits that never end: a wait without a timeout, or a loop that
  starts a new collector per event.
- Give waits a timeout (`.timeout(..)`), and prefer routed components
  (`#[component]`): they hold nothing while waiting and survive restarts.
- `error.retry_class()` is `RetryClass::Backoff`.

## Seen as

The handler's log line: `error_code=capacity-exceeded` and a `docs` link to this page.
