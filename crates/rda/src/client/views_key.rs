//! The key that signs the custom ids of Views.

use std::sync::Arc;

use rda_base::time::Clock;

use crate::interaction::router::Router;

/// The signer to give the bot of `router` for what `views_secret_from_env`
/// read, if it was called; the error says what is wrong with it.
#[cfg(any(feature = "gateway", feature = "flows"))]
pub(crate) fn views_signer(
    secret: Option<std::result::Result<rda_rt::crypto::SigningKey, String>>,
    router: &Router,
    clock: &Arc<dyn Clock>,
) -> std::result::Result<Option<rda_rt::crypto::CustomIdSigner>, String> {
    use rda_rt::crypto::CustomIdSigner;
    let Some(key) = secret.transpose()? else {
        return Ok(None);
    };
    if router.states().get::<CustomIdSigner>().is_ok() {
        return Err(
            "both `custom_id_signer` and `views_secret_from_env` set the custom ID signer; keep \
             one"
            .to_owned(),
        );
    }
    Ok(Some(CustomIdSigner::new(key, Arc::clone(clock))))
}

/// The signing key in the environment variable `variable` or the file
/// `{variable}_FILE` names, read through `lookup`; the error says what to
/// set and never contains the secret.
#[cfg(any(feature = "gateway", feature = "flows"))]
pub(crate) fn views_key_from(
    variable: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> std::result::Result<rda_rt::crypto::SigningKey, String> {
    use rda_rt::crypto::{MIN_SECRET_LEN, SigningKey};
    let file_variable = format!("{variable}_FILE");
    let present = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
    let (secret, source) = match (present(variable), present(&file_variable)) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "both {variable} and {file_variable} are set; keep one of them for the \
                 persistent View signing key"
            ));
        }
        (Some(secret), None) => (secret.trim().to_owned(), variable.to_owned()),
        (None, Some(path)) => {
            let path = path.trim();
            let text = std::fs::read_to_string(path).map_err(|error| {
                format!("cannot read the persistent View signing key file {path} ({file_variable}): {error}")
            })?;
            (
                text.trim().to_owned(),
                format!("the file in {file_variable}"),
            )
        }
        (None, None) => {
            return Err(format!(
                "no signing key for persistent Views and flows: set {variable} (or \
                 {file_variable}, naming a file) to at least {MIN_SECRET_LEN} random bytes, \
                 such as the output of `openssl rand -base64 48`"
            ));
        }
    };
    SigningKey::new('A', secret.as_bytes()).map_err(|_| {
        format!(
            "the persistent View signing key in {source} has {} bytes; use at least \
             {MIN_SECRET_LEN} random bytes, such as the output of `openssl rand -base64 48`",
            secret.len()
        )
    })
}
