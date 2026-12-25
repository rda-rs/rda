//! The run mode from the environment, for bots without a configuration.

/// Whether `RDA_MODE`, as looked up with `variable`, asks for a dry run:
/// `None` when it is not set.
///
/// # Errors
///
/// A message when it is neither `live` nor `dry-run`.
pub(crate) fn dry_run_in(
    variable: impl FnOnce(&str) -> Option<String>,
) -> Result<Option<bool>, String> {
    let Some(value) = variable("RDA_MODE") else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "live" => Ok(Some(false)),
        "dry-run" => Ok(Some(true)),
        _ => Err(format!(
            "RDA_MODE must be `live` or `dry-run`, found {value:?}"
        )),
    }
}

/// [`dry_run_in`] the process environment.
pub(crate) fn dry_run_from_env() -> Result<Option<bool>, String> {
    dry_run_in(|name| std::env::var(name).ok())
}

#[cfg(test)]
mod tests {
    use super::dry_run_in;

    #[test]
    fn the_mode_is_live_dry_run_or_an_error() {
        let mode = |value: Option<&str>| dry_run_in(|_| value.map(str::to_owned));
        assert_eq!(mode(None), Ok(None));
        assert_eq!(mode(Some("live")), Ok(Some(false)));
        assert_eq!(mode(Some(" Dry-Run ")), Ok(Some(true)));
        assert!(mode(Some("dryrun")).unwrap_err().contains("`dry-run`"));
    }
}
