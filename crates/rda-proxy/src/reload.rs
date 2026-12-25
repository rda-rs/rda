//! Reading the tokens file again while the proxy runs, so adding a bot or
//! replacing a leaked token needs no restart (a restart would forget what
//! the rate limiters of all other bots learned).

use std::time::Duration;

use rda_base::rt::Runtime;
use rda_base::time::Clock;

use crate::config::TokensFile;
use crate::forward::Proxy;

/// How often the file is read. Reading it is the one way that works the
/// same for a file edited in place, a file replaced by a rename and a
/// mounted secret whose directory link is switched.
pub(crate) const EVERY: Duration = Duration::from_secs(5);

/// Follows `file` for ever: when its content changed and stayed the same
/// for two reads (an editor may be in the middle of writing it), `proxy`
/// forwards for the tokens in it. A file that cannot be read or has an
/// error is reported once and changes nothing.
pub(crate) async fn follow(
    proxy: &Proxy,
    file: &TokensFile,
    runtime: &dyn Runtime,
    clock: &dyn Clock,
) {
    let mut last: Option<Result<String, String>> = None;
    let mut settled = false;
    loop {
        let path = file.path.clone();
        let read = tokio::task::spawn_blocking(move || std::fs::read_to_string(path))
            .await
            .map_err(|error| error.to_string())
            .and_then(|text| text.map_err(|error| error.to_string()));
        if last.as_ref() != Some(&read) {
            last = Some(read);
            settled = false;
        } else if !settled {
            settled = true;
            apply(proxy, file, last.as_ref(), runtime);
        }
        clock.sleep(EVERY).await;
    }
}

/// Hands the settled content `read` to `proxy`.
fn apply(
    proxy: &Proxy,
    file: &TokensFile,
    read: Option<&Result<String, String>>,
    runtime: &dyn Runtime,
) {
    let tokens = match read {
        Some(Ok(text)) => file.parse(text).map_err(|error| error.to_string()),
        Some(Err(error)) => Err(error.clone()),
        None => return,
    };
    match tokens {
        Ok(tokens) => {
            let (added, removed) = proxy.set_tokens(&tokens, runtime);
            if !(added.is_empty() && removed.is_empty()) {
                tracing::info!(?added, ?removed, "the tokens file changed");
            }
        }
        Err(error) => tracing::error!(
            path = %file.path,
            %error,
            "cannot use the changed tokens file; forwarding for the bots it had before"
        ),
    }
}
