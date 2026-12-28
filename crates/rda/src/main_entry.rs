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

/// The stack of the thread `main` runs on. A main thread has only 1 MiB on
/// Windows, which nested futures that hold large responses can use up in a
/// debug build; an overflow ends the process without an error. The memory is
/// only taken when it is used.
const MAIN_STACK: usize = 8 * 1024 * 1024;

/// The stack of the runtime's worker threads, which run the handlers; tokio's
/// default is 2 MiB.
const WORKER_STACK: usize = 4 * 1024 * 1024;

/// Runs `main` to completion on a new multi-threaded runtime with every
/// driver enabled, and turns its result into the exit code.
pub fn run_main<F>(main: F) -> ExitCode
where
    F: Future,
    F::Output: MainOutput,
{
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK)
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

/// Runs the future that `main` makes, as [`run_main`] does, on a thread of
/// its own with a stack of 8 MiB. A panic goes on in the caller.
pub fn run_main_fn<F>(main: impl FnOnce() -> F + Send + 'static) -> ExitCode
where
    F: Future,
    F::Output: MainOutput,
{
    // Named like the thread it stands in for, which panic messages show.
    let thread = std::thread::Builder::new()
        .name("main".to_owned())
        .stack_size(MAIN_STACK)
        .spawn(move || run_main(main()));
    match thread {
        Ok(thread) => thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(error) => {
            report(&Error::internal(format!(
                "the thread of the main function cannot start: {error}"
            )));
            ExitCode::from(EX_SOFTWARE)
        }
    }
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
        // A bot started again repeats its start, whatever became of the
        // request that failed.
        RetryClass::After(_) | RetryClass::Backoff | RetryClass::OnlyIfIdempotent => EX_TEMPFAIL,
        _ => EX_SOFTWARE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_follow_the_culprit_and_retry_class() {
        assert_eq!(exit_code(&Error::internal("bug")), EX_SOFTWARE);
        let token = Error::from(rda_http::error::HttpError::__unauthorized(
            "GET /gateway/bot",
        ));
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

        let intents = Error::from(ShardStopped::new(FatalReason::DisallowedIntents));
        assert_eq!(exit_code(&intents), EX_CONFIG);
        let starts = Error::from(ShardStopped::new(FatalReason::session_starts_exhausted(
            std::time::Duration::from_secs(60),
        )));
        assert_eq!(exit_code(&starts), EX_TEMPFAIL);
        assert!(starts.to_string().starts_with("a shard stopped for good: "));
        // With a configured shard range the count has to change; without one
        // the next start reads it again.
        let mut sharding = ShardStopped::new(FatalReason::ShardingRequired);
        assert_eq!(
            exit_code(&Error::from(ShardStopped::new(
                FatalReason::ShardingRequired
            ))),
            EX_CONFIG
        );
        sharding.restart_helps = true;
        let sharding = Error::from(sharding);
        assert_eq!(exit_code(&sharding), EX_TEMPFAIL);
        assert_eq!(sharding.code(), "sharding-required");
        assert!(
            sharding.to_string().contains("start it again"),
            "{sharding}"
        );
    }

    #[test]
    fn a_wrong_setup_and_an_outage_at_the_sync_have_their_exit_codes() {
        use rda_http::commands::SyncError;
        use rda_http::error::HttpError;

        let setup = Error::from(crate::setup::BuildError::new(vec!["two of them".into()]));
        assert_eq!(exit_code(&setup), EX_CONFIG);
        assert!(stderr_report(&setup).ends_with("/e/setup"));
        let outage = HttpError::__status("PUT /x", 503, None, Default::default());
        assert_eq!(
            exit_code(&Error::from(SyncError::Http(outage))),
            EX_TEMPFAIL
        );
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

        let stopped = Error::from(crate::client::ShardStopped::new(FatalReason::TokenInvalid));
        let report = stderr_report(&stopped);
        assert_eq!(report.matches(&stopped.docs_url()).count(), 1, "{report}");
    }

    /// Goes down until `bytes` of stack are used.
    fn use_stack(bytes: usize) {
        fn deeper(top: usize, bytes: usize) -> u8 {
            let block = std::hint::black_box([1u8; 1024]);
            let used = top.abs_diff(block.as_ptr() as usize);
            if used >= bytes {
                block[used % 1024]
            } else {
                deeper(top, bytes) & std::hint::black_box(&block)[used % 1024]
            }
        }
        let top = 0u8;
        assert_eq!(deeper(&raw const top as usize, bytes), 1);
    }

    #[test]
    fn main_and_its_tasks_have_room_for_deep_futures() {
        /// Set for the child process. An overflow aborts the process, so
        /// the code that may overflow runs in one of its own.
        const CHILD: &str = "RDA_MAIN_STACK_CHILD";

        if std::env::var_os(CHILD).is_some() {
            let code = run_main_fn(|| async {
                use_stack(6 * 1024 * 1024);
                tokio::spawn(async { use_stack(3 * 1024 * 1024) })
                    .await
                    .unwrap();
            });
            assert_eq!(code, ExitCode::SUCCESS);
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "main_entry::tests::main_and_its_tasks_have_room_for_deep_futures",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_panic_in_main_ends_the_process_as_a_panic() {
        let result = std::panic::catch_unwind(|| {
            run_main_fn(|| async {
                if true {
                    panic!("on purpose");
                }
            })
        });
        let panic = result.unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"on purpose"));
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
