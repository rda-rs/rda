//! The two classification axes every RDA error carries.
//!
//! Every error type in RDA can say whether retrying makes sense
//! ([`RetryClass`]) and who is responsible for it ([`Culprit`]). The library uses
//! these to decide on retries, circuit breakers and degraded mode, and to choose the
//! text shown to the Discord user. They live in this crate so that every RDA crate
//! classifies its errors the same way, and your own code can read them too.
//!
//! | Error | `RetryClass` | `Culprit` |
//! |---|---|---|
//! | 5xx, connection error, timeout | [`OnlyIfIdempotent`](RetryClass::OnlyIfIdempotent) | [`Discord`](Culprit::Discord) / [`Network`](Culprit::Network) |
//! | 429 Too Many Requests | [`After`](RetryClass::After)`(retry_after)` | — |
//! | invalid bot token | [`Never`](RetryClass::Never) | [`Config`](Culprit::Config) |
//! | 403 Missing Permissions | [`Never`](RetryClass::Never) | [`Permissions`](Culprit::Permissions) |
//! | invalid request body | [`Never`](RetryClass::Never) | [`Developer`](Culprit::Developer) |
//! | storage backend error | [`Backoff`](RetryClass::Backoff) | [`Infra`](Culprit::Infra) |

use std::time::Duration;

/// Whether, and when, an operation that failed with an error may be retried.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RetryClass {
    /// Retrying cannot help: the request is invalid, forbidden or the
    /// configuration is wrong.
    Never,
    /// Retry after the given delay, typically from a `Retry-After` value.
    After(Duration),
    /// Retry with exponential backoff and jitter; the cause is transient but its
    /// duration is unknown.
    Backoff,
    /// Retry only if the operation is idempotent: the request may or may not have
    /// taken effect (for example a timeout after the request was sent), so
    /// repeating a non-idempotent request such as sending a message could
    /// duplicate it.
    OnlyIfIdempotent,
}

impl RetryClass {
    /// Whether a retry may be attempted at all for an operation that is
    /// `idempotent` or not.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::error::RetryClass;
    ///
    /// assert!(RetryClass::OnlyIfIdempotent.allows_retry(true));
    /// assert!(!RetryClass::OnlyIfIdempotent.allows_retry(false));
    /// assert!(!RetryClass::Never.allows_retry(true));
    /// ```
    pub const fn allows_retry(self, idempotent: bool) -> bool {
        match self {
            Self::Never => false,
            Self::After(_) | Self::Backoff => true,
            Self::OnlyIfIdempotent => idempotent,
        }
    }
}

/// Who is responsible for an error, which decides how it is reported.
///
/// The culprit selects the message template a Discord user sees and the log
/// level. Internal details (database messages, paths, URLs) are never shown to
/// users regardless of the culprit.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Culprit {
    /// The Discord user did something invalid (bad input, on cooldown). The
    /// message is shown to them.
    User,
    /// The bot or the user lacks a Discord permission.
    Permissions,
    /// Discord failed (5xx responses, outages).
    Discord,
    /// The network between the bot and Discord failed (DNS, TLS, connection reset).
    Network,
    /// A bug in the bot's code: an invalid request, a panic, a missing response.
    Developer,
    /// The bot is configured wrongly (invalid token, missing privileged intent).
    Config,
    /// A storage or other infrastructure dependency failed.
    Infra,
}

/// Defines an error enum whose variants carry stable error codes.
///
/// Internal to RDA (hidden, not covered by semver). Write the enum as usual
/// and end each variant with `=> "code"`; the macro emits the enum and, from
/// that one list:
///
/// - `code()`: the variant's code, from an exhaustive `match`, so a variant
///   without a code does not compile;
/// - `docs_url()`: `https://rda.rs/v/{major}.{minor}/e/{code}`, with the
///   version of the crate that invokes the macro, so the link describes
///   the release line in use;
/// - a line on every variant's documentation naming its code and linking
///   to its page;
/// - `ERROR_CODES`, every code in declaration order (hidden; read by the
///   tests that tie codes to their pages).
///
/// Codes are kebab-case ASCII and unique across all RDA crates. A released
/// code never changes: a variant that goes away leaves its code retired,
/// with its page kept.
#[doc(hidden)]
#[macro_export]
macro_rules! __error_codes {
    (
        $(#[$enum_meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$variant_meta:meta])*
                $variant:ident $({ $($fields:tt)* })? => $code:literal
            ),* $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        $vis enum $name {
            $(
                $(#[$variant_meta])*
                #[doc = ""]
                #[doc = concat!(
                    "Error code `", $code, "`: [what it means and what to do](https://rda.rs/v/",
                    env!("CARGO_PKG_VERSION_MAJOR"), ".", env!("CARGO_PKG_VERSION_MINOR"),
                    "/e/", $code, ")."
                )]
                $variant $({ $($fields)* })?,
            )*
        }

        impl $name {
            /// Every error code of this type, in declaration order.
            #[doc(hidden)]
            pub const ERROR_CODES: &'static [&'static str] = &[$($code),*];

            /// The stable error code of this variant, such as
            /// `rate-limited`: kebab-case, unique across RDA and never
            /// changed once released, so it suits log filters, metrics and
            /// alert rules. Each variant's documentation names its code.
            pub const fn code(&self) -> &'static str {
                match self {
                    $(Self::$variant { .. } => $code,)*
                }
            }

            /// The page that explains this variant and what to do about
            /// it: `https://rda.rs/v/{major}.{minor}/e/{code}`, for the
            /// release line of this crate, so it always describes the code
            /// that runs. The link holds nothing but the version and the
            /// code.
            pub fn docs_url(&self) -> String {
                format!(
                    concat!(
                        "https://rda.rs/v/",
                        env!("CARGO_PKG_VERSION_MAJOR"),
                        ".",
                        env!("CARGO_PKG_VERSION_MINOR"),
                        "/e/{}"
                    ),
                    self.code()
                )
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    // The generated methods are `pub`, as on the real error types.
    #[allow(unreachable_pub)]
    mod sample {
        crate::__error_codes! {
            /// A test enum.
            #[derive(Debug)]
            #[allow(dead_code)]
            pub enum Sample {
                /// A unit variant.
                Plain => "plain-one",
                /// A struct variant.
                WithFields {
                    /// A field.
                    value: u8,
                } => "with-fields",
            }
        }
    }
    use sample::Sample;

    #[test]
    fn codes_and_links_come_from_one_list() {
        assert_eq!(Sample::Plain.code(), "plain-one");
        assert_eq!(Sample::WithFields { value: 1 }.code(), "with-fields");
        assert_eq!(Sample::ERROR_CODES, ["plain-one", "with-fields"]);
        assert_eq!(
            Sample::Plain.docs_url(),
            format!(
                "https://rda.rs/v/{}.{}/e/plain-one",
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR")
            )
        );
    }

    #[test]
    fn retry_rules() {
        assert!(RetryClass::After(Duration::from_secs(1)).allows_retry(false));
        assert!(RetryClass::Backoff.allows_retry(false));
        assert!(!RetryClass::Never.allows_retry(false));
    }
}
