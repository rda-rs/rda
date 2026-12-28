//! Running a command that talks to Discord: the async runtime, the REST
//! client with the bot's token, and the application ID.

use std::path::Path;
use std::sync::Arc;

use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_model::id::ApplicationId;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

use crate::config::Settings;
use crate::{EXIT_FAILED, Streams};

/// Loads the settings of the current directory (token, application ID,
/// `.env`), builds a REST client and runs `work` with it and the
/// application's ID, read from Discord when `RDA_APPLICATION_ID` is not
/// set. Returns `work`'s exit code, or the one for a failure when the setup
/// fails (the reason is printed).
pub(crate) fn run<'s>(
    streams: &mut Streams<'s>,
    work: impl AsyncFnOnce(Http, ApplicationId, &mut Streams<'s>) -> u8,
) -> u8 {
    let settings = match Settings::load(Path::new(".")) {
        Ok(settings) => settings,
        Err(message) => return fail(streams, &message),
    };
    let token = match settings.token() {
        Ok(token) => token,
        Err(message) => return fail(streams, &message),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return fail(streams, &format!("cannot start the async runtime: {error}"));
        }
    };
    runtime.block_on(async {
        let tasks = TaskTracker::new();
        let built = Http::builder(token).build(
            &TokioRuntime::new(tasks.clone()),
            Arc::new(RealClock::new()),
        );
        // The limiter task runs as long as its handle is held.
        let (http, _limiter) = match built {
            Ok(built) => built,
            Err(error) => {
                return fail(streams, &format!("cannot create the HTTP client: {error}"));
            }
        };
        let application = match settings.application_id() {
            Ok(Some(application)) => application,
            Ok(None) => match http.api().get_my_application().await {
                Ok(application) => application.id,
                Err(error) => {
                    return fail(
                        streams,
                        &format!("cannot read the application (is the token right?): {error}"),
                    );
                }
            },
            Err(message) => return fail(streams, &message),
        };
        let code = work(http, application, streams).await;
        tasks.cancellation().cancel();
        code
    })
}

/// Says that a request failed with `error`: that Discord refused `what`
/// (such as `the change`), or, when it got no answer, that Discord could
/// not be reached.
pub(crate) fn failure(what: &str, error: &HttpError) -> String {
    match error {
        HttpError::Transport { .. } => format!("error: could not reach Discord: {error}"),
        _ => format!("error: Discord refused {what}: {error}"),
    }
}

/// Prints `message` as an error; returns the exit code for it.
fn fail(streams: &mut Streams<'_>, message: &str) -> u8 {
    let _ = writeln!(streams.err, "error: {message}");
    EXIT_FAILED
}
