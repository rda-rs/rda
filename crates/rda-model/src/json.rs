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

#[cfg(not(any(feature = "json-simd", feature = "json-sonic")))]
use std::borrow::Cow;
use std::fmt;

// With both backend features on, `json-sonic` wins and simd-json goes unused;
// it is still a declared dependency of that feature.
#[cfg(all(feature = "json-simd", feature = "json-sonic"))]
use simd_json as _;

use crate::de::{Decode, In};
use crate::decode::{Context, DecodeReport};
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

    /// Parses a value like [`from_json`](Self::from_json) and adds what
    /// the parse tolerated to `report`: fields that did not arrive and
    /// were read as their default, list elements that did not parse and
    /// were left out, and enum values or object shapes this version of RDA
    /// does not know (see [`decode`](crate::decode)). Record the report to
    /// a metrics sink to see when Discord's payloads drift.
    ///
    /// The buffer is only read: the `json-simd` backend parses a copy.
    /// Nothing is added to `report` when the parse fails.
    ///
    /// Every model type of this crate reports its degradations. The
    /// default, for implementations outside it, parses with
    /// [`from_json`](Self::from_json) and reports nothing.
    ///
    /// # Errors
    ///
    /// Returns a [`JsonError`] if the buffer is not valid JSON or its shape
    /// does not match the type in a way the parser cannot tolerate.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::{Channel, ChannelType};
    /// use rda_model::decode::{DecodeReport, Degradation};
    /// use rda_model::json::FromJson;
    ///
    /// let body = br#"{"id": "41771983423143937", "type": 99}"#;
    /// let mut report = DecodeReport::new();
    /// let channel = Channel::from_json_reported(body, &mut report)?;
    /// assert!(matches!(channel, Channel::Unknown { .. }));
    /// let unknown = Degradation::UnknownVariant { type_name: "Channel" };
    /// assert_eq!(report.count(unknown), 1);
    /// # Ok::<(), rda_model::json::JsonError>(())
    /// ```
    fn from_json_reported(json: &[u8], report: &mut DecodeReport) -> Result<Self, JsonError> {
        let _ = report;
        Self::from_json(&mut json.to_vec())
    }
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
    /// For the other RDA crates, which read some answers by hand.
    #[doc(hidden)]
    pub fn __new(target: &'static str, message: impl Into<Str>) -> Self {
        Self {
            target,
            message: message.into(),
        }
    }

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

/// What a hand-written `Serialize` or `Deserialize` impl needs besides the
/// traits above, from the same `serde`.
pub use serde_core::{Deserialize, Deserializer, Serializer, de, ser};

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

/// The buffer a parse reads: mutable for the `json-simd` backend, which
/// parses in place, shared for the others.
#[cfg(all(feature = "json-simd", not(feature = "json-sonic")))]
type Input<'x> = &'x mut [u8];
/// The buffer a parse reads: mutable for the `json-simd` backend, which
/// parses in place, shared for the others.
#[cfg(not(all(feature = "json-simd", not(feature = "json-sonic"))))]
type Input<'x> = &'x [u8];

/// Whether the backend parses in place, so a failed parse leaves the
/// buffer unusable for a second attempt.
const IN_PLACE: bool = cfg!(all(feature = "json-simd", not(feature = "json-sonic")));

/// The nested lists of a gateway payload that lack a key the payload has
/// at its top level (see [`crate::fill`]): `key` is filled from the
/// payload's `from` field into the objects of the lists in `fields`.
#[derive(Clone, Copy)]
pub(crate) struct Within {
    pub(crate) from: &'static str,
    pub(crate) key: &'static str,
    pub(crate) fields: &'static [&'static str],
}

/// How an attempt hands the buffer to the parser: straight to the type's
/// parser, or through the context fill of [`Within`]. A type parameter
/// rather than a runtime choice, so the fill wrapper is only compiled for
/// the payloads that use it.
trait Source: Copy {
    /// Parses a `T` from `json`, noting degradations in `cx`.
    fn parse<T: for<'de> Decode<'de>>(
        self,
        json: Input<'_>,
        target: &'static str,
        cx: &mut Context,
    ) -> Result<T, JsonError>;
}

/// Parse the payload as it is.
#[derive(Clone, Copy)]
struct Plain;

impl Source for Plain {
    fn parse<T: for<'de> Decode<'de>>(
        self,
        json: Input<'_>,
        target: &'static str,
        cx: &mut Context,
    ) -> Result<T, JsonError> {
        parse_seed(json, target, In::<T>::new(cx))
    }
}

/// Fill the value of a [`Within`] (read before the parse) into the nested
/// lists; parse as it is when the payload lacks the value.
#[derive(Clone, Copy)]
struct Filled<'a>(&'a Within, Option<&'a str>);

impl Source for Filled<'_> {
    fn parse<T: for<'de> Decode<'de>>(
        self,
        json: Input<'_>,
        target: &'static str,
        cx: &mut Context,
    ) -> Result<T, JsonError> {
        let Self(within, Some(value)) = self else {
            return Plain.parse(json, target, cx);
        };
        let fill = crate::fill::Fill {
            fields: within.fields,
            key: within.key,
            value,
        };
        parse_seed(json, target, crate::fill::ContextSeed::<T>::new(fill, cx))
    }
}

/// One parse attempt of a generated type: strict, or salvaging (dropping
/// elements of tolerant lists that do not parse). Returns the value and
/// what it tolerated.
fn attempt<T: for<'de> Decode<'de>, S: Source>(
    json: Input<'_>,
    target: &'static str,
    salvage: bool,
    source: S,
) -> Result<(T, DecodeReport), JsonError> {
    let mut cx = Context::new(salvage);
    let value = source.parse(json, target, &mut cx)?;
    Ok((value, cx.into_report()))
}

/// The text to fill from the raw JSON of a [`Within::from`] field, copied
/// because the parse may change the buffer; `None` when the field is missing
/// or not a plain string.
pub(crate) fn fill_text(raw: Option<&[u8]>) -> Option<Str> {
    raw.and_then(crate::fill::plain_string).map(Str::new)
}

/// Strictly first, then, if that fails, once more salvaging. The
/// `json-simd` backend consumes the buffer on the first attempt, so with
/// it there is no second one.
fn in_place<T: for<'de> Decode<'de>, S: Source>(
    json: &mut [u8],
    target: &'static str,
    source: S,
) -> Result<T, JsonError> {
    match attempt::<T, S>(json, target, false, source) {
        Ok((value, _)) => Ok(value),
        Err(error) if IN_PLACE => Err(error),
        Err(error) => attempt::<T, S>(json, target, true, source)
            .map(|(value, _)| value)
            .map_err(|_| error),
    }
}

/// Like [`in_place`] without changing the buffer (the `json-simd` backend
/// parses a copy for each attempt), adding what the successful attempt
/// tolerated to `report`.
fn reported<T: for<'de> Decode<'de>, S: Source>(
    json: &[u8],
    target: &'static str,
    source: S,
    report: &mut DecodeReport,
) -> Result<T, JsonError> {
    let run = |salvage| {
        #[cfg(all(feature = "json-simd", not(feature = "json-sonic")))]
        let result = attempt::<T, S>(&mut json.to_vec(), target, salvage, source);
        #[cfg(not(all(feature = "json-simd", not(feature = "json-sonic"))))]
        let result = attempt::<T, S>(json, target, salvage, source);
        result
    };
    // The first error is the one to report: the salvaging attempt may fail
    // at a later point, which would hide where the payload first differed.
    let (value, tolerated) = match run(false) {
        Ok(done) => done,
        Err(error) => run(true).map_err(|_| error)?,
    };
    report.merge(&tolerated);
    Ok(value)
}

/// Parses a generated type for [`FromJson::from_json`]: strictly first,
/// then, if that fails, once more dropping the elements of tolerant lists
/// that do not parse (not with the `json-simd` backend, which consumes the
/// buffer on the first attempt).
pub(crate) fn decode<T: for<'de> Decode<'de>>(
    json: &mut [u8],
    target: &'static str,
) -> Result<T, JsonError> {
    in_place::<T, Plain>(json, target, Plain)
}

/// Parses a generated type for [`FromJson::from_json_reported`] like
/// [`decode`], adding what the parse tolerated to `report`.
pub(crate) fn decode_reported<T: for<'de> Decode<'de>>(
    json: &[u8],
    target: &'static str,
    report: &mut DecodeReport,
) -> Result<T, JsonError> {
    reported::<T, Plain>(json, target, Plain, report)
}

/// Where a generated parse reads from: a buffer it may consume
/// ([`FromJson::from_json`]), or a shared one with a report to add to
/// ([`FromJson::from_json_reported`]).
pub(crate) enum Buffer<'a> {
    /// Parse in place, report nothing.
    InPlace(&'a mut [u8]),
    /// Parse without changing the buffer; add degradations to the report.
    Reported(&'a [u8], &'a mut DecodeReport),
}

impl Buffer<'_> {
    /// The bytes, for a scan before the parse.
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::InPlace(json) => json,
            Self::Reported(json, _) => json,
        }
    }

    /// Parses a generated type with [`decode`] or [`decode_reported`].
    pub(crate) fn decode<T: for<'de> Decode<'de>>(
        self,
        target: &'static str,
    ) -> Result<T, JsonError> {
        match self {
            Self::InPlace(json) => decode(json, target),
            Self::Reported(json, report) => decode_reported(json, target, report),
        }
    }

    /// Parses a generated type like [`decode`](Self::decode), filling the
    /// context of `within` into its nested lists.
    pub(crate) fn decode_within<T: for<'de> Decode<'de>>(
        self,
        target: &'static str,
        within: &Within,
    ) -> Result<T, JsonError> {
        let [parent] = crate::fill::top_level(self.bytes(), [within.from]);
        let value = fill_text(parent);
        self.decode_filled(target, within, value)
    }

    /// Like [`decode_within`](Self::decode_within) with the `value` to fill
    /// already read from the payload, for a caller that scanned it for more
    /// than that.
    pub(crate) fn decode_filled<T: for<'de> Decode<'de>>(
        self,
        target: &'static str,
        within: &Within,
        value: Option<Str>,
    ) -> Result<T, JsonError> {
        let source = Filled(within, value.as_deref());
        match self {
            Self::InPlace(json) => in_place::<T, Filled<'_>>(json, target, source),
            Self::Reported(json, report) => reported::<T, Filled<'_>>(json, target, source, report),
        }
    }
}

/// Parses one buffered element of a tolerant list again, from its JSON
/// text and with the backend's own deserializer: the parsers the strict
/// path compiled anyway, instead of a second copy of every element type's
/// parser for [`RawValue`](crate::raw::RawValue). Slower, but it only runs
/// for payloads whose strict parse failed.
pub(crate) fn reparse<T: for<'de> Decode<'de>>(
    raw: &crate::raw::RawValue,
    cx: &mut Context,
) -> Result<T, JsonError> {
    #[cfg(all(feature = "json-simd", not(feature = "json-sonic")))]
    let value = parse_seed(&mut to_vec(raw)?, "list element", In::<T>::new(cx));
    #[cfg(not(all(feature = "json-simd", not(feature = "json-sonic"))))]
    let value = parse_seed(&to_vec(raw)?, "list element", In::<T>::new(cx));
    value
}

/// Parses with a seed instead of a plain `Deserialize` impl, for payloads
/// whose parsing needs context ([`attempt`]).
pub(crate) fn parse_seed<T, S>(
    json: Input<'_>,
    target: &'static str,
    seed: S,
) -> Result<T, JsonError>
where
    S: for<'x> serde_core::de::DeserializeSeed<'x, Value = T>,
{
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
        // Checked once as a whole: `from_slice` checks every string on its
        // own, which costs several times as much.
        let (text, invalid) = match std::str::from_utf8(json) {
            Ok(text) => (Cow::Borrowed(text), None),
            Err(e) => (Cow::Owned(stand_in(json)), Some(e)),
        };
        let mut deserializer = serde_json::Deserializer::from_str(&text);
        seed.deserialize(&mut deserializer)
            .and_then(|value| deserializer.end().map(|()| value))
            .map_err(|e| match invalid {
                None => error(e.to_string()),
                Some(invalid) => error(format!("{e} (the text is not valid UTF-8: {invalid})")),
            })
    }
}

/// Text that parses like `json`, which is not valid UTF-8, does when every
/// string is checked where it is read: an error in a string the target
/// type reads, and nothing in one it skips.
///
/// Every invalid sequence becomes an escaped surrogate without its other
/// half, which is just that: refused in a string that is read, accepted in
/// one that is skipped. Parsing the bytes themselves would take a second
/// copy of every type's parser, for text Discord never sends.
#[cfg(not(any(feature = "json-simd", feature = "json-sonic")))]
#[cold]
fn stand_in(json: &[u8]) -> String {
    let mut text = String::with_capacity(json.len() + 16);
    for chunk in json.utf8_chunks() {
        text.push_str(chunk.valid());
        if chunk.invalid().is_empty() {
            continue;
        }
        let backslashes = text.bytes().rev().take_while(|byte| *byte == b'\\');
        text.push_str(if backslashes.count() % 2 == 0 {
            // The dot keeps an escaped surrogate that follows from being
            // taken for the other half.
            r"\ud800."
        } else {
            // After an open escape: an unknown one, refused everywhere.
            "?"
        });
    }
    text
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
