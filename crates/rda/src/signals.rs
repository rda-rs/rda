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
/// future waits for it is not kept for later. On Windows such a signal ends
/// the process again, so a second Ctrl-C cuts a shutdown short. If the
/// system refuses to report a signal, the future waits for the others.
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
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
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
    async fn sigterm_completes_the_shutdown_signal() {
        let mut signal = Box::pin(super::shutdown_signal());
        // The first poll registers the handlers; without them the signal
        // would end this process.
        let clock = rda_rt::tokio::RealClock::new();
        tokio::select! {
            () = &mut signal => panic!("nothing was sent"),
            () = clock.sleep(Duration::from_millis(50)) => {}
        }
        let sent = std::process::Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        tokio::time::timeout(Duration::from_secs(10), signal)
            .await
            .expect("SIGTERM was not seen");
    }
}
