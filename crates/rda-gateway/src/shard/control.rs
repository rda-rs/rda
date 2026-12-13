//! Requests to a running shard from outside its task: currently a forced
//! reconnect.
//!
//! [`channel`] makes a [`ShardHandle`], which any task can hold and clone,
//! and a [`ShardControl`], which goes into
//! [`ShardOptions::control`](super::task::ShardOptions::control). The shard
//! task reads the requests while it runs; once it stops, requests fail.

use tokio::sync::mpsc;

/// How a requested reconnect continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reconnect {
    /// Close the connection keeping the session, and resume it on a new
    /// one: Discord replays the events sent in between, so none are lost.
    /// When there is no session to resume (the shard never reached
    /// `READY`, or Discord invalidated it), the shard identifies instead.
    Resume,
    /// Close the connection ending the session, and start a new one with
    /// IDENTIFY. Events sent in between are lost, the bot briefly shows as
    /// offline, and every identify uses one of the bot's daily session
    /// starts. Use it when the session itself is suspect, for example a
    /// cache that drifted from what Discord reports.
    Identify,
}

impl Reconnect {
    /// The close code the shard closes its connection with.
    pub(crate) const fn close_code(self) -> u16 {
        // discord: discord-api-docs developers/events/gateway.mdx,
        // "Disconnecting": closing with 1000 or 1001 invalidates the
        // session; any other code keeps it so it can be resumed.
        match self {
            Self::Resume => 4000,
            Self::Identify => 1000,
        }
    }
}

/// Makes a handle to send requests to a shard, and the end the shard task
/// reads them from.
pub fn channel() -> (ShardHandle, ShardControl) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (ShardHandle { sender }, ShardControl { receiver })
}

/// Sends requests to one running shard. Cheap to clone; made by
/// [`channel`].
#[derive(Clone, Debug)]
pub struct ShardHandle {
    sender: mpsc::UnboundedSender<Reconnect>,
}

impl ShardHandle {
    /// Asks the shard to close its connection and reconnect, resuming the
    /// session or starting a new one as `how` says.
    ///
    /// The request is acted on as soon as the shard task gets to it. A
    /// connected shard closes its connection at once and reconnects
    /// without the usual backoff; a request is not counted as a failure,
    /// so it never makes the shard give up. A shard that is already
    /// reconnecting continues doing so: [`Reconnect::Identify`] then makes
    /// it identify instead of resuming, and [`Reconnect::Resume`] changes
    /// nothing.
    ///
    /// Returns `false` when the shard has stopped (or its options were
    /// dropped without running it), so the request goes nowhere.
    pub fn reconnect(&self, how: Reconnect) -> bool {
        self.sender.send(how).is_ok()
    }

    /// Whether the shard has stopped reading requests.
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// The shard task's end of [`channel`]; give it to
/// [`ShardOptions::control`](super::task::ShardOptions::control).
#[derive(Debug)]
pub struct ShardControl {
    receiver: mpsc::UnboundedReceiver<Reconnect>,
}

/// The next request from `control`. Never completes when there is no
/// control, or once every [`ShardHandle`] is gone (then `control` is set to
/// `None`).
pub(crate) async fn requested(control: &mut Option<ShardControl>) -> Reconnect {
    if let Some(inner) = control {
        if let Some(request) = inner.receiver.recv().await {
            return request;
        }
        *control = None;
    }
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requests_arrive_in_order_until_the_shard_stops() {
        let (handle, control) = channel();
        let mut control = Some(control);
        assert!(handle.reconnect(Reconnect::Resume));
        assert!(handle.clone().reconnect(Reconnect::Identify));
        assert_eq!(requested(&mut control).await, Reconnect::Resume);
        assert_eq!(requested(&mut control).await, Reconnect::Identify);
        drop(control);
        assert!(handle.is_closed());
        assert!(!handle.reconnect(Reconnect::Resume));
    }

    #[test]
    fn a_control_without_handles_waits_forever() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let (handle, control) = channel();
        let mut control = Some(control);
        drop(handle);
        {
            let mut waiting = std::pin::pin!(requested(&mut control));
            let poll = waiting
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            assert!(poll.is_pending());
        }
        assert!(control.is_none());
    }

    #[test]
    fn close_codes_keep_or_end_the_session() {
        assert_eq!(Reconnect::Resume.close_code(), 4000);
        assert_eq!(Reconnect::Identify.close_code(), 1000);
    }
}
