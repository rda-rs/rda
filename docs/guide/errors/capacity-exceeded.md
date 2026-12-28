# Capacity exceeded

Code: `capacity-exceeded` · `ErrorKind::CapacityExceeded` · the user sees the generic message

## What happens

Too many waits are open: event waits (`wait_for`), component collectors,
menus or inline modals. Each holds memory until it ends, so RDA caps them:

- waits for clicks and forms, at most 16 at once for one user and 50 000 in
  the process;
- waits for events, at most 10 000 in the process
  (`rda::event::MAX_WAITERS`).

## What to do

- Look for waits that pile up: a loop or an event handler that starts a new
  one each time while the old ones still run.
- Give waits a short timeout (`.timeout(..)`; most last five minutes without
  it), and prefer routed components
  (`#[component]`): they hold nothing while waiting and survive restarts.
- `error.retry_class()` is `RetryClass::Backoff`.

## Seen as

The handler's log line: `error_code=capacity-exceeded` and a `docs` link to this page.
