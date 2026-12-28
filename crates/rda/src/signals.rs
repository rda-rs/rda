//! When a bot is asked to stop: [`shutdown_signal`], used by the client and
//! offered to programs that pass their own future to a server.

use std::io::Read as _;

/// The environment variable that makes a bot also stop when its standard
/// input ends: `rda dev` sets it and closes the input before each restart,
/// because Windows has no `SIGTERM` to send to another process.
pub(crate) const STOP_ON_STDIN_EOF_ENV: &str = "RDA_STOP_ON_STDIN_EOF";

/// Completes when the program is asked to stop: on Ctrl-C (`SIGINT`), on
/// Linux and macOS also on `SIGTERM`, on Windows also on Ctrl-Break, when
/// the console window is closed and when the system shuts down, and when
/// `rda dev` wants to restart the bot.
///
/// Give it to whatever takes a shutdown future:
/// `HttpBot::serve`, `WebhookEvents::serve`, `Client::run_until`, or a
/// server of your own that runs beside the bot. `Client::run` waits for it
/// by itself.
///
/// `SIGTERM` is how `docker stop`, Kubernetes and systemd ask a program to
/// stop. `tokio::signal::ctrl_c()` alone does not see it: such a bot is
/// killed in the middle of its handlers, in a container only after the
/// whole grace period.
///
/// Windows waits only a few seconds for a program whose console window was
/// closed, then ends it: enough to close the connections and save what is
/// there, not for handlers that take long. Stop such a bot with Ctrl-C.
/// The system tells only services, not programs in a console, that it shuts
/// down.
///
/// Call it as often as you like, for example once per server: every
/// future completes on the same signal. After the first call the signals
/// no longer end the process by themselves, so the program must return from
/// `main` once its servers have stopped; a signal that arrives while no
/// future waits for it is not kept for later. If the system refuses to
/// report a signal, the future waits for the others.
///
/// A second Ctrl-C cuts a long shutdown short: on Windows the system ends
/// the process, on Linux and macOS `Client::run` does. A program there
/// that only passes this future to servers ignores the second signal.
///
/// Needs one of the features `gateway`, `http-mode` and `webhook-events`,
/// and a native target.
///
/// # Panics
///
/// When it is first polled outside a tokio runtime, or in one built
/// without I/O (`enable_all` and `#[rda::main]` turn it on).
///
/// # Examples
///
/// An HTTP bot that also stops cleanly in a container:
///
/// ```no_run
/// # #[cfg(feature = "webhook-events")]
/// # async fn run(key: rda::crypto::PublicKey) -> rda::Result {
/// use rda::webhook_events::WebhookEvents;
///
/// WebhookEvents::new(key)
///     .serve(([0, 0, 0, 0], 8081), rda::shutdown_signal())
///     .await
/// # }
/// ```
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = received(tokio::signal::unix::SignalKind::terminate());
    #[cfg(windows)]
    let terminate = console_ended();
    #[cfg(not(any(unix, windows)))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
        () = stdin_closed() => {}
    }
}

/// Completes when the process receives a signal of `kind`; never if the
/// system refuses to report it.
#[cfg(unix)]
async fn received(kind: tokio::signal::unix::SignalKind) {
    match tokio::signal::unix::signal(kind) {
        Ok(mut signal) => {
            signal.recv().await;
        }
        Err(_) => std::future::pending::<()>().await,
    }
}

/// How long after the first signal another one still counts as the same: a
/// supervisor that signals the whole process group and a wrapper that passes
/// its signal on reach the bot twice, and nobody asked for haste.
#[cfg(all(unix, feature = "gateway"))]
const SAME_REQUEST: std::time::Duration = std::time::Duration::from_millis(500);

/// What a second signal does, for the log line of the first one.
#[cfg(feature = "gateway")]
pub(crate) const SECOND_SIGNAL: &str = if cfg!(unix) {
    "a second Ctrl-C or SIGTERM ends the program at once"
} else {
    "a second Ctrl-C ends the program at once"
};

/// After [`shutdown_signal`] has completed: completes when the program is
/// asked to stop once more, with Ctrl-C or `SIGTERM`, and returns the exit
/// code to end it with (128 plus the number of the signal, as shells report
/// a program that a signal ended).
///
/// Never completes on Windows, where nothing listens any more by then and
/// the system itself ends the process.
#[cfg(feature = "gateway")]
pub(crate) async fn asked_again(clock: &dyn rda_base::time::Clock) -> i32 {
    #[cfg(unix)]
    {
        use tokio::signal::unix::SignalKind;

        // A listener hears only the signals sent after it was made.
        clock.sleep(SAME_REQUEST).await;
        let signal = tokio::select! {
            () = received(SignalKind::interrupt()) => SignalKind::interrupt(),
            () = received(SignalKind::terminate()) => SignalKind::terminate(),
        };
        128 + signal.as_raw_value()
    }
    #[cfg(not(unix))]
    {
        let _ = clock;
        std::future::pending().await
    }
}

/// Completes when Windows ends the program in another way than with Ctrl-C:
/// Ctrl-Break, a closed console window, or (for a service) the shutdown of
/// the system.
///
/// Without a listener these end the process at once. With one, tokio keeps
/// Windows waiting after the last two until the process exits or the
/// system's time for it is up.
#[cfg(windows)]
async fn console_ended() {
    use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_shutdown};

    // They share one console handler: either all can be listened to, or none.
    let (Ok(mut interrupted), Ok(mut closed), Ok(mut shutdown)) =
        (ctrl_break(), ctrl_close(), ctrl_shutdown())
    else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = interrupted.recv() => {}
        _ = closed.recv() => {}
        _ = shutdown.recv() => {}
    }
}

/// Completes when standard input ends (or fails), if
/// [`STOP_ON_STDIN_EOF_ENV`] is set; never completes otherwise.
pub(crate) async fn stdin_closed() {
    if std::env::var_os(STOP_ON_STDIN_EOF_ENV).is_none() {
        return std::future::pending().await;
    }
    let (closed, wait) = tokio::sync::oneshot::channel::<()>();
    // A blocking read on its own thread: tokio's stdin would hold up the
    // runtime's shutdown while the read blocks. The thread is detached and
    // ends with the process. Several of them take turns on the lock, and
    // each sees the end.
    let spawned = std::thread::Builder::new()
        .name("rda-stdin-watch".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buffer = [0; 256];
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = closed.send(());
        });
    if spawned.is_err() || wait.await.is_err() {
        std::future::pending::<()>().await;
    }
    tracing::info!("standard input closed ({STOP_ON_STDIN_EOF_ENV}); shutting down");
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rda_base::time::Clock as _;

    // On Unix the test below checks it: the signal it sends reaches every
    // test of this process.
    #[cfg(not(unix))]
    #[tokio::test]
    async fn nothing_completes_the_shutdown_signal_by_itself() {
        let clock = rda_rt::tokio::RealClock::new();
        tokio::select! {
            () = super::shutdown_signal() => panic!("nothing was sent"),
            () = clock.sleep(Duration::from_millis(50)) => {}
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sigterm_completes_the_shutdown_signal_and_ctrl_c_then_cuts_it_short() {
        let send = |signal: &str| {
            let sent = std::process::Command::new("kill")
                .args([signal, &std::process::id().to_string()])
                .status()
                .unwrap();
            assert!(sent.success());
        };
        let mut signal = Box::pin(super::shutdown_signal());
        // The first poll registers the handlers; without them the signal
        // would end this process.
        let clock = rda_rt::tokio::RealClock::new();
        tokio::select! {
            () = &mut signal => panic!("nothing was sent"),
            () = clock.sleep(Duration::from_millis(50)) => {}
        }
        send("-TERM");
        tokio::time::timeout(Duration::from_secs(10), signal)
            .await
            .expect("SIGTERM was not seen");

        #[cfg(feature = "gateway")]
        {
            let mut again = Box::pin(super::asked_again(&clock));
            // The same request once more, passed on by a wrapper.
            send("-TERM");
            tokio::select! {
                code = &mut again => panic!("ended with {code}"),
                () = clock.sleep(super::SAME_REQUEST * 2) => {}
            }
            send("-INT");
            let code = tokio::time::timeout(Duration::from_secs(10), again)
                .await
                .expect("SIGINT was not seen");
            assert_eq!(code, 130);
        }
    }
}
