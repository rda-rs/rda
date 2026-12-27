//! Context fill: fields Discord leaves out of nested objects because the
//! surrounding payload already has them.
//!
//! The channels, threads, voice states and presences inside `GUILD_CREATE`
//! carry no `guild_id`; the guild's `id` says which guild they belong to. RDA
//! fills such fields while parsing, so the parsed types always have them:
//!
//! 1. [`top_level`] finds the parent value (the guild `id`) with a quick scan
//!    of the raw bytes, before the real parse (which may change the buffer).
//! 2. [`ContextSeed`] parses the payload; for each listed field it wraps the
//!    deserializer so every object in that field's list that lacks the key
//!    gets it injected as its last entry.
//!
//! Objects that already have the key are left alone.

use std::fmt;
use std::marker::PhantomData;

use serde_core::de::value::StrDeserializer;
use serde_core::de::{
    self, DeserializeSeed, Deserializer, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde_core::forward_to_deserialize_any;

use crate::str::Str;

/// What to fill: the `key` to inject, with `value`, into the objects of the
/// payload's list fields named in `fields`.
#[derive(Clone, Copy)]
pub(crate) struct Fill<'a> {
    pub(crate) fields: &'a [&'a str],
    pub(crate) key: &'a str,
    pub(crate) value: &'a str,
}

/// Finds the raw values of `keys` in the top level of a JSON object, without
/// parsing the rest. A value is the exact bytes of the JSON value (a string
/// includes its quotes). Returns `None` for each key that is missing, and all
/// `None` when the input is not an object. Of a key that is there more than
/// once the last value counts, as in the parse, so the scan always goes to
/// the end: ask for all keys at once, because the scan of a large guild
/// takes a good part of the time its parse does.
pub(crate) fn top_level<'a, const N: usize>(
    json: &'a [u8],
    keys: [&str; N],
) -> [Option<&'a [u8]>; N] {
    let mut found = [None; N];
    let _ = scan(json, &keys, &mut found);
    found
}

fn scan<'a>(json: &'a [u8], keys: &[&str], found: &mut [Option<&'a [u8]>]) -> Option<()> {
    let mut at = skip_space(json, 0);
    if json.get(at) != Some(&b'{') {
        return None;
    }
    at += 1;
    loop {
        at = skip_space(json, at);
        match json.get(at)? {
            b'}' => return Some(()),
            b'"' => {}
            _ => return None,
        }
        let key_end = string_end(json, at)?;
        let key = &json[at + 1..key_end - 1];
        at = skip_space(json, key_end);
        if json.get(at) != Some(&b':') {
            return None;
        }
        at = skip_space(json, at + 1);
        let value_end = value_end(json, at)?;
        if let Some(index) = keys.iter().position(|k| k.as_bytes() == key) {
            found[index] = Some(&json[at..value_end]);
        }
        at = skip_space(json, value_end);
        match json.get(at)? {
            b',' => at += 1,
            b'}' => return Some(()),
            _ => return None,
        }
    }
}

fn skip_space(json: &[u8], mut at: usize) -> usize {
    while json.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// The index just past the string starting at `at` (which is a `"`).
fn string_end(json: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    loop {
        i += quote_or_backslash(json.get(i..)?)?;
        if json[i] == b'"' {
            return Some(i + 1);
        }
        // A backslash and the character it escapes.
        i += 2;
    }
}

/// The offset of the first `"` or `\` in `bytes`, looking at eight bytes at
/// a time: most of a payload is inside strings.
fn quote_or_backslash(bytes: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::MAX / 255;
    /// Sets the high bit of the first zero byte of `word`, and maybe of
    /// later ones; none if there is no zero byte.
    fn zero_bytes(word: u64) -> u64 {
        word.wrapping_sub(ONES) & !word & (ONES << 7)
    }
    let (words, rest) = bytes.as_chunks::<8>();
    for (index, word) in words.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        let found = zero_bytes(word ^ (ONES * u64::from(b'"')))
            | zero_bytes(word ^ (ONES * u64::from(b'\\')));
        if found != 0 {
            return Some(index * 8 + found.trailing_zeros() as usize / 8);
        }
    }
    let offset = rest.iter().position(|byte| matches!(byte, b'"' | b'\\'))?;
    Some(words.len() * 8 + offset)
}

/// The index just past the value starting at `at`.
fn value_end(json: &[u8], at: usize) -> Option<usize> {
    match json.get(at)? {
        b'"' => string_end(json, at),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = at;
            loop {
                match json.get(i)? {
                    b'"' => {
                        i = string_end(json, i)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        _ => {
            let mut i = at;
            while json
                .get(i)
                .is_some_and(|b| !matches!(b, b',' | b'}' | b']') && !b.is_ascii_whitespace())
            {
                i += 1;
            }
            (i > at).then_some(i)
        }
    }
}

/// The text of a raw JSON string value without its quotes, if it has no
/// escapes (snowflakes never do).
pub(crate) fn plain_string(raw: &[u8]) -> Option<&str> {
    let inner = raw.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    if inner.contains(&b'\\') {
        return None;
    }
    std::str::from_utf8(inner).ok()
}

/// Parses a `T` and fills the context into the listed fields, noting what
/// the parse tolerated in a decode context.
pub(crate) struct ContextSeed<'a, 'c, T> {
    fill: Fill<'a>,
    cx: &'c mut crate::decode::Context,
    target: PhantomData<fn() -> T>,
}

impl<'a, 'c, T> ContextSeed<'a, 'c, T> {
    pub(crate) fn new(fill: Fill<'a>, cx: &'c mut crate::decode::Context) -> Self {
        Self {
            fill,
            cx,
            target: PhantomData,
        }
    }
}

impl<'de, T: crate::de::Decode<'de>> DeserializeSeed<'de> for ContextSeed<'_, '_, T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        T::decode(
            Wrap {
                inner: deserializer,
                fill: self.fill,
                level: Level::Top,
            },
            self.cx,
        )
    }
}

/// Where a wrapped deserializer sits.
#[derive(Clone, Copy)]
enum Level {
    /// The payload object: its listed fields get filled.
    Top,
    /// The value of a listed field: a list (possibly `null`).
    Field,
    /// An element of that list: an object that gets the key.
    Element,
}

struct Wrap<'a, D> {
    inner: D,
    fill: Fill<'a>,
    level: Level,
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for Wrap<'_, D> {
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        let Self { inner, fill, level } = self;
        inner.deserialize_any(WrapVisitor {
            inner: visitor,
            fill,
            level,
        })
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        let Self { inner, fill, level } = self;
        match level {
            Level::Top | Level::Element => inner.deserialize_map(WrapVisitor {
                inner: visitor,
                fill,
                level,
            }),
            Level::Field => inner.deserialize_map(visitor),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        let Self { inner, fill, level } = self;
        match level {
            Level::Field => inner.deserialize_seq(WrapVisitor {
                inner: visitor,
                fill,
                level,
            }),
            _ => inner.deserialize_seq(visitor),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        let Self { inner, fill, level } = self;
        inner.deserialize_option(WrapVisitor {
            inner: visitor,
            fill,
            level,
        })
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf unit unit_struct newtype_struct tuple tuple_struct enum identifier
        ignored_any
    }
}

/// Wraps the visitor of a wrapped deserializer so the map or sequence it gets
/// is wrapped too.
struct WrapVisitor<'a, V> {
    inner: V,
    fill: Fill<'a>,
    level: Level,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for WrapVisitor<'_, V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(f)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        match self.level {
            Level::Top | Level::Element => self.inner.visit_map(WrapMap {
                inner: map,
                fill: self.fill,
                level: self.level,
                pending: Pending::None,
                seen: false,
            }),
            Level::Field => self.inner.visit_map(map),
        }
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        match self.level {
            Level::Field => self.inner.visit_seq(WrapSeq {
                inner: seq,
                fill: self.fill,
            }),
            Level::Top | Level::Element => self.inner.visit_seq(seq),
        }
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<V::Value, E> {
        self.inner.visit_bool(value)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<V::Value, E> {
        self.inner.visit_i64(value)
    }

    fn visit_i128<E: de::Error>(self, value: i128) -> Result<V::Value, E> {
        self.inner.visit_i128(value)
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<V::Value, E> {
        self.inner.visit_u64(value)
    }

    fn visit_u128<E: de::Error>(self, value: u128) -> Result<V::Value, E> {
        self.inner.visit_u128(value)
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<V::Value, E> {
        self.inner.visit_f64(value)
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<V::Value, E> {
        self.inner.visit_str(value)
    }

    fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<V::Value, E> {
        self.inner.visit_borrowed_str(value)
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<V::Value, E> {
        self.inner.visit_string(value)
    }

    fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<V::Value, E> {
        self.inner.visit_bytes(value)
    }

    fn visit_borrowed_bytes<E: de::Error>(self, value: &'de [u8]) -> Result<V::Value, E> {
        self.inner.visit_borrowed_bytes(value)
    }

    fn visit_byte_buf<E: de::Error>(self, value: Vec<u8>) -> Result<V::Value, E> {
        self.inner.visit_byte_buf(value)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<V::Value, D::Error> {
        self.inner.visit_newtype_struct(deserializer)
    }

    fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<V::Value, A::Error> {
        self.inner.visit_enum(data)
    }

    fn visit_none<E: de::Error>(self) -> Result<V::Value, E> {
        self.inner.visit_none()
    }

    fn visit_unit<E: de::Error>(self) -> Result<V::Value, E> {
        self.inner.visit_unit()
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<V::Value, D::Error> {
        self.inner.visit_some(Wrap {
            inner: deserializer,
            fill: self.fill,
            level: self.level,
        })
    }
}

/// What the next value of a wrapped map is.
enum Pending {
    /// An ordinary value.
    None,
    /// The value of a listed field.
    Field,
    /// The injected value.
    Injected,
}

struct WrapMap<'a, A> {
    inner: A,
    fill: Fill<'a>,
    level: Level,
    pending: Pending,
    /// Whether an element already had the key.
    seen: bool,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for WrapMap<'_, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        match self.inner.next_key::<Str>()? {
            Some(key) => {
                self.pending = match self.level {
                    Level::Top if self.fill.fields.contains(&&*key) => Pending::Field,
                    Level::Element if *key == *self.fill.key => {
                        self.seen = true;
                        Pending::None
                    }
                    _ => Pending::None,
                };
                let key: StrDeserializer<'_, A::Error> = (*key).into_deserializer();
                seed.deserialize(key).map(Some)
            }
            None if matches!(self.level, Level::Element) && !self.seen => {
                self.seen = true;
                self.pending = Pending::Injected;
                let key: StrDeserializer<'_, A::Error> = self.fill.key.into_deserializer();
                seed.deserialize(key).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, A::Error> {
        match std::mem::replace(&mut self.pending, Pending::None) {
            Pending::None => self.inner.next_value_seed(seed),
            Pending::Field => self.inner.next_value_seed(WrapSeed {
                inner: seed,
                fill: self.fill,
                level: Level::Field,
            }),
            // Through a `RawValue`, which also reads as `Some(value)` for
            // optional fields (a plain string deserializer does not).
            Pending::Injected => seed
                .deserialize(crate::raw::RawValue::String(Str::new(self.fill.value)))
                .map_err(de::Error::custom),
        }
    }
}

struct WrapSeq<'a, A> {
    inner: A,
    fill: Fill<'a>,
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for WrapSeq<'_, A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, A::Error> {
        self.inner.next_element_seed(WrapSeed {
            inner: seed,
            fill: self.fill,
            level: Level::Element,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

struct WrapSeed<'a, S> {
    inner: S,
    fill: Fill<'a>,
    level: Level,
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for WrapSeed<'_, S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<S::Value, D::Error> {
        self.inner.deserialize(Wrap {
            inner: deserializer,
            fill: self.fill,
            level: self.level,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_top_level_values_only() {
        let json = br#" { "channels": [{"id": "9", "x": "}"}], "name": "a\"b", "id" : "42",
            "unavailable": true, "n": -1.5e3 } "#;
        let [id, unavailable, n, missing] = top_level(json, ["id", "unavailable", "n", "missing"]);
        assert_eq!(id, Some(&br#""42""#[..]));
        assert_eq!(plain_string(id.unwrap()), Some("42"));
        assert_eq!(unavailable, Some(&b"true"[..]));
        assert_eq!(n, Some(&b"-1.5e3"[..]));
        assert_eq!(missing, None);
        assert_eq!(top_level(b"[1]", ["id"]), [None]);
        assert_eq!(top_level(br#"{"id": "1""#, ["id"]), [Some(&br#""1""#[..])]);
    }

    #[test]
    fn strings_end_at_their_closing_quote() {
        // Quotes, escaped quotes and escaped backslashes at every offset
        // of the eight bytes looked at together.
        for before in 0..20 {
            for after in 0..20 {
                for middle in ["", r#"\""#, r"\\", r#"\\\""#, "\u{fc}", "#", "]"] {
                    let string =
                        format!(r#""{}{middle}{}""#, "a".repeat(before), "b".repeat(after));
                    let json = format!(r#"{string},"more""#);
                    assert_eq!(string_end(json.as_bytes(), 0), Some(string.len()), "{json}");
                    let open = &string.as_bytes()[..string.len() - 1];
                    assert_eq!(string_end(open, 0), None, "{string}");
                }
            }
        }
        assert_eq!(string_end(br#""cut off \"#, 0), None);
    }

    #[test]
    fn the_last_of_a_repeated_key_counts() {
        let json = br#"{"id": "1", "unavailable": true, "id": "2", "unavailable": false}"#;
        assert_eq!(
            top_level(json, ["unavailable", "id"]),
            [Some(&b"false"[..]), Some(&br#""2""#[..])]
        );
    }

    /// What [`string_end`] has to agree with: one byte after the other.
    fn string_end_by_byte(json: &[u8], at: usize) -> Option<usize> {
        let mut i = at + 1;
        loop {
            match json.get(i)? {
                b'\\' => i += 2,
                b'"' => return Some(i + 1),
                _ => i += 1,
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn string_end_agrees_with_a_scan_by_byte(
            json in proptest::collection::vec(
                proptest::prop_oneof![
                    6 => proptest::prelude::any::<u8>(),
                    1 => proptest::prelude::Just(b'"'),
                    1 => proptest::prelude::Just(b'\\'),
                ],
                0..64,
            ),
            at in 0_usize..64,
        ) {
            proptest::prop_assert_eq!(string_end(&json, at), string_end_by_byte(&json, at));
        }
    }

    #[test]
    fn fills_missing_keys_in_listed_fields() {
        let json = r#"{"id": "5", "items": [{"name": "a"}, {"name": "b", "parent": "7"}], "other": [{"name": "c"}]}"#;
        let fill = Fill {
            fields: &["items"],
            key: "parent",
            value: "5",
        };
        let mut deserializer = serde_json::Deserializer::from_str(json);
        let mut cx = crate::decode::Context::default();
        let seed = ContextSeed::<crate::raw::RawValue>::new(fill, &mut cx);
        let value = seed.deserialize(&mut deserializer).unwrap();
        let text = serde_json::to_string(&value).unwrap();
        assert_eq!(
            text,
            r#"{"id":"5","items":[{"name":"a","parent":"5"},{"name":"b","parent":"7"}],"other":[{"name":"c"}]}"#
        );
    }
}
