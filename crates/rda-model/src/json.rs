//! Parsing JSON into model types: [`FromJson`] and the JSON backend.
//!
//! Every top-level model type (anything a Discord endpoint returns, and lists
//! of those) implements [`FromJson`]. Parse through it rather than calling a
//! JSON library yourself: the parsing code is then compiled once, inside
//! `rda-model`, with the backend selected by features, instead of again in
//! every crate that parses.
//!
//! # Backends
//!
//! | Feature | Backend | Notes |
//! |---|---|---|
//! | (none) | `serde_json` | Portable; the default. |
//! | `json-simd` | `simd-json` | SIMD parsing; overwrites the input buffer. |
//! | `json-sonic` | `sonic-rs` | SIMD parsing on x86-64 and AArch64; this crate takes about twice as long to compile in release. |
//!
//! Features are additive: if several are enabled, `json-sonic` wins over
//! `json-simd`, which wins over `serde_json`. [`BACKEND`] says which one this
//! build uses.

use std::fmt;

// With both backend features on, `json-sonic` wins and simd-json goes unused;
// it is still a declared dependency of that feature.
#[cfg(all(feature = "json-simd", feature = "json-sonic"))]
use simd_json as _;

use crate::str::Str;

/// Parsing from a JSON buffer, compiled once inside `rda-model`.
///
/// Implemented for every type a Discord endpoint returns and for lists of
/// them (`Vec<T>`).
///
/// # Examples
///
/// ```
/// use rda_model::json::FromJson;
/// use rda_model::user::User;
///
/// let mut body = br#"{"id": "80351110224678912", "username": "Nelly", "discriminator": "0",
///                     "flags": 0, "public_flags": 0}"#.to_vec();
/// let user = User::from_json(&mut body)?;
/// assert_eq!(&*user.username, "Nelly");
/// # Ok::<(), rda_model::json::JsonError>(())
/// ```
pub trait FromJson: Sized {
    /// Parses a value from a JSON document.
    ///
    /// The buffer is taken mutably because the `json-simd` backend parses in
    /// place: afterwards its contents are unspecified, so don't reuse them
    /// (for logging, read them before parsing).
    ///
    /// # Errors
    ///
    /// Returns a [`JsonError`] if the buffer is not valid JSON or its shape
    /// does not match the type, for example a missing required field.
    fn from_json(json: &mut [u8]) -> Result<Self, JsonError>;
}

/// The JSON backend a build uses (see the [module docs](self)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JsonBackend {
    /// `serde_json`, the default.
    SerdeJson,
    /// `simd-json` (feature `json-simd`).
    SimdJson,
    /// `sonic-rs` (feature `json-sonic`).
    SonicRs,
}

impl JsonBackend {
    /// The backend's crate name, for logs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::SerdeJson => "serde_json",
            Self::SimdJson => "simd-json",
            Self::SonicRs => "sonic-rs",
        }
    }
}

impl fmt::Display for JsonBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The JSON backend this build uses, chosen by the `json-*` features.
pub const BACKEND: JsonBackend = if cfg!(feature = "json-sonic") {
    JsonBackend::SonicRs
} else if cfg!(feature = "json-simd") {
    JsonBackend::SimdJson
} else {
    JsonBackend::SerdeJson
};

/// A JSON document could not be parsed into a model type.
///
/// The message names the type and, where the backend reports it, the
/// position of the problem. It never includes the whole document, but the
/// backend may quote the offending value (for example `invalid type: string
/// "abc"`), so treat it like the payload when logging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    target: &'static str,
    message: Str,
}

impl JsonError {
    /// The name of the type that was being parsed, such as `User` or
    /// `list of Channel`.
    pub fn target(&self) -> &'static str {
        self.target
    }

    /// The backend's description of the problem.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Discord sent JSON that does not match {}: {}; if Discord changed this payload, \
             update RDA or report it",
            self.target, self.message
        )
    }
}

impl std::error::Error for JsonError {}

/// The serde traits a value needs for [`to_vec`] and [`from_slice`],
/// re-exported so that callers need no direct `serde` dependency for the
/// bounds. Derive them with `serde`'s derive macros as usual.
pub use serde_core::{Serialize, de::DeserializeOwned};

/// Serializes `value` as compact JSON, for values RDA stores on your
/// behalf (such as per-guild settings).
///
/// # Errors
///
/// A [`JsonError`] when `value`'s `Serialize` impl fails, for example a
/// map with non-string keys.
///
/// # Examples
///
/// ```
/// let bytes = rda_model::json::to_vec(&vec![1, 2, 3])?;
/// assert_eq!(bytes, b"[1,2,3]");
/// # Ok::<(), rda_model::json::JsonError>(())
/// ```
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, JsonError> {
    serde_json::to_vec(value).map_err(|e| JsonError {
        target: std::any::type_name::<T>(),
        message: Str::from(e.to_string()),
    })
}

/// Parses `json` as any `T: DeserializeOwned` with the selected backend,
/// the counterpart of [`to_vec`]. Model types implement [`FromJson`]
/// instead, which shares one parser per type.
///
/// # Errors
///
/// A [`JsonError`] naming `T` when the buffer is not valid JSON or does
/// not match `T`.
///
/// # Examples
///
/// ```
/// let mut bytes = b"[1,2,3]".to_vec();
/// let numbers: Vec<u8> = rda_model::json::from_slice(&mut bytes)?;
/// assert_eq!(numbers, [1, 2, 3]);
/// # Ok::<(), rda_model::json::JsonError>(())
/// ```
pub fn from_slice<T: DeserializeOwned>(json: &mut [u8]) -> Result<T, JsonError> {
    parse(json, std::any::type_name::<T>())
}

/// Parses `json` as `T` with the selected backend. Generated [`FromJson`]
/// impls call this, so each type's parser is instantiated here once.
pub(crate) fn parse<T: serde_core::de::DeserializeOwned>(
    json: &mut [u8],
    target: &'static str,
) -> Result<T, JsonError> {
    let error = |message: String| JsonError {
        target,
        message: Str::from(message),
    };
    #[cfg(feature = "json-sonic")]
    {
        sonic_rs::from_slice(json).map_err(|e| error(e.to_string()))
    }
    #[cfg(all(feature = "json-simd", not(feature = "json-sonic")))]
    {
        simd_json::serde::from_slice(json).map_err(|e| error(e.to_string()))
    }
    #[cfg(not(any(feature = "json-simd", feature = "json-sonic")))]
    {
        serde_json::from_slice(json).map_err(|e| error(e.to_string()))
    }
}

/// Parses with a seed instead of a plain `Deserialize` impl, for payloads
/// whose parsing needs context ([`parse_in_context`]).
pub(crate) fn parse_seed<'x, S: serde_core::de::DeserializeSeed<'x>>(
    json: &'x mut [u8],
    target: &'static str,
    seed: S,
) -> Result<S::Value, JsonError> {
    let error = |message: String| JsonError {
        target,
        message: Str::from(message),
    };
    #[cfg(feature = "json-sonic")]
    {
        let mut deserializer = sonic_rs::Deserializer::from_slice(json);
        let value = seed
            .deserialize(&mut deserializer)
            .map_err(|e| error(e.to_string()))?;
        deserializer.end().map_err(|e| error(e.to_string()))?;
        Ok(value)
    }
    #[cfg(all(feature = "json-simd", not(feature = "json-sonic")))]
    {
        let mut deserializer =
            simd_json::Deserializer::from_slice(json).map_err(|e| error(e.to_string()))?;
        seed.deserialize(&mut deserializer)
            .map_err(|e| error(e.to_string()))
    }
    #[cfg(not(any(feature = "json-simd", feature = "json-sonic")))]
    {
        let mut deserializer = serde_json::Deserializer::from_slice(json);
        let value = seed
            .deserialize(&mut deserializer)
            .map_err(|e| error(e.to_string()))?;
        deserializer.end().map_err(|e| error(e.to_string()))?;
        Ok(value)
    }
}

/// Parses a payload whose nested objects in `fields` lack `key`, filling it
/// from the payload's own top-level `from` field (a snowflake string). When
/// `from` is missing the payload is parsed as it is.
pub(crate) fn parse_in_context<T: serde_core::de::DeserializeOwned>(
    json: &mut [u8],
    target: &'static str,
    from: &str,
    key: &str,
    fields: &[&str],
) -> Result<T, JsonError> {
    // Copied out first: the parse may change the buffer.
    let [parent] = crate::fill::top_level(json, [from]);
    let Some(value) = parent.and_then(crate::fill::plain_string).map(Str::new) else {
        return parse(json, target);
    };
    let fill = crate::fill::Fill {
        fields,
        key,
        value: &value,
    };
    parse_seed(
        json,
        target,
        crate::fill::ContextSeed::<T> {
            fill,
            target: std::marker::PhantomData,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_follows_features() {
        let expected = if cfg!(feature = "json-sonic") {
            "sonic-rs"
        } else if cfg!(feature = "json-simd") {
            "simd-json"
        } else {
            "serde_json"
        };
        assert_eq!(BACKEND.to_string(), expected);
    }

    #[test]
    fn errors_name_the_type_but_not_the_document() {
        let mut json = br#"{"secret": "do-not-log"}"#.to_vec();
        let error = parse::<Vec<i64>>(&mut json, "User").unwrap_err();
        assert_eq!(error.target(), "User");
        let text = error.to_string();
        assert!(text.contains("User"), "{text}");
        assert!(!text.contains("do-not-log"), "{text}");
    }
}
