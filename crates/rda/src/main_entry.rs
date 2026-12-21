//! What `#[rda::main]` expands to: the runtime that runs the async `main`
//! and the exit code made from its result.

use std::future::Future;
use std::process::ExitCode;

use rda_base::error::{Culprit, RetryClass};

use crate::error::Error;

/// `EX_SOFTWARE` (sysexits.h): an internal error, such as a library bug
/// or an unrecoverable panic.
const EX_SOFTWARE: u8 = 70;
/// `EX_TEMPFAIL`: a temporary failure; starting again later may work.
const EX_TEMPFAIL: u8 = 75;
/// `EX_CONFIG`: the configuration is wrong (token, intents, shards).
const EX_CONFIG: u8 = 78;

/// What an `#[rda::main]` function may return.
#[diagnostic::on_unimplemented(
    message = "`#[rda::main]` cannot make an exit code from `{Self}`",
    label = "the main function returns `{Self}`",
    note = "return `rda::Result` (`Result<(), rda::Error>`), a `Result` whose error converts into `rda::Error`, or nothing"
)]
pub trait MainOutput {
    /// The process exit code for this result; prints the error, if any.
    fn into_exit_code(self) -> ExitCode;
}

impl MainOutput for () {
    fn into_exit_code(self) -> ExitCode {
        ExitCode::SUCCESS
    }
}

impl<E: Into<Error>> MainOutput for Result<(), E> {
    fn into_exit_code(self) -> ExitCode {
        match self {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let error = error.into();
                report(&error);
                ExitCode::from(exit_code(&error))
            }
        }
    }
}

/// Runs `main` to completion on a new multi-threaded runtime with every
/// driver enabled, and turns its result into the exit code.
pub fn run_main<F>(main: F) -> ExitCode
where
    F: Future,
    F::Output: MainOutput,
{
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            report(&Error::internal(format!(
                "the async runtime cannot start: {error}"
            )));
            return ExitCode::from(EX_SOFTWARE);
        }
    };
    runtime.block_on(main).into_exit_code()
}

/// Writes the error that ended `main` to standard error and to the log,
/// as a `main` returning `Result` does.
#[expect(
    clippy::print_stderr,
    reason = "the error that ends the process goes where `main`'s own error would"
)]
fn report(error: &Error) {
    tracing::error!(
        error = %error,
        reference = %error.reference(),
        error_code = error.code(),
        docs = %error.docs_url(),
        "the bot stopped with an error"
    );
    eprintln!("{}", stderr_report(error));
}

/// The text [`report`] writes to standard error: the error, then the page
/// that explains it unless the message links to it already (a stopped
/// shard's does).
fn stderr_report(error: &Error) -> String {
    let text = format!("Error: {error}");
    let docs = error.docs_url();
    if text.contains(&docs) {
        text
    } else {
        format!("{text}\n  what to do: {docs}")
    }
}

/// The exit code for `error`: [`EX_CONFIG`] when the configuration is at
/// fault, [`EX_TEMPFAIL`] when trying again later may work, and
/// [`EX_SOFTWARE`] otherwise.
fn exit_code(error: &Error) -> u8 {
    if error.culprit() == Culprit::Config {
        return EX_CONFIG;
    }
    match error.retry_class() {
        RetryClass::After(_) | RetryClass::Backoff => EX_TEMPFAIL,
        _ => EX_SOFTWARE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_follow_the_culprit_and_retry_class() {
        assert_eq!(exit_code(&Error::internal("bug")), EX_SOFTWARE);
        let token = Error::from(rda_http::error::HttpError::Unauthorized);
        assert_eq!(exit_code(&token), EX_CONFIG);
        let missing = Error::from(
            rda_model::secret::Token::from_env_var("RDA_TEST_TOKEN_THAT_IS_NEVER_SET").unwrap_err(),
        );
        assert_eq!(exit_code(&missing), EX_CONFIG);
        let store = Error::from(rda_store::StoreError::new(
            rda_store::StoreErrorKind::Unavailable,
            "connection refused",
        ));
        assert_eq!(exit_code(&store), EX_TEMPFAIL);
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn a_stopped_shard_exits_by_its_reason() {
        use rda_gateway::shard::close::FatalReason;

        use crate::client::ShardStopped;

        let intents = Error::from(ShardStopped(FatalReason::DisallowedIntents));
        assert_eq!(exit_code(&intents), EX_CONFIG);
        let starts = Error::from(ShardStopped(FatalReason::SessionStartsExhausted {
            reset_after: std::time::Duration::from_secs(60),
        }));
        assert_eq!(exit_code(&starts), EX_TEMPFAIL);
        assert!(starts.to_string().starts_with("a shard stopped for good: "));
    }

    #[test]
    fn the_report_links_the_page_of_the_error_once() {
        let error = Error::internal("bug");
        assert_eq!(
            stderr_report(&error),
            format!("Error: {error}\n  what to do: {}", error.docs_url())
        );
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn the_report_does_not_repeat_a_link_in_the_message() {
        use rda_gateway::shard::close::FatalReason;

        let stopped = Error::from(crate::client::ShardStopped(FatalReason::TokenInvalid));
        let report = stderr_report(&stopped);
        assert_eq!(report.matches(&stopped.docs_url()).count(), 1, "{report}");
    }

    #[test]
    fn main_runs_on_a_multi_threaded_runtime() {
        let code = run_main(async {
            let flavor = tokio::runtime::Handle::current().runtime_flavor();
            assert_eq!(flavor, tokio::runtime::RuntimeFlavor::MultiThread);
            Ok::<(), Error>(())
        });
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(().into_exit_code(), ExitCode::SUCCESS);
        assert_eq!(
            Err::<(), _>(Error::internal("bug")).into_exit_code(),
            ExitCode::from(EX_SOFTWARE)
        );
    }
}
