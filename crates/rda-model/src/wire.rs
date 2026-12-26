//! Values whose JSON form is not that of their type: times sent as numbers
//! and colors sent as numbers or hex text.
//!
//! The generator names the form of such a field (`[wire_type]` in
//! `codegen/overrides.toml`). The field then has the type a bot wants, and
//! writing the object back gives the JSON Discord sent.

use serde_core::{Deserialize, Deserializer, Serialize, Serializer};

use crate::color::Color;
use crate::decode::Context;
use crate::str::Str;
use crate::timestamp::Timestamp;

/// One form of a value in Discord's JSON.
pub(crate) trait Form {
    /// The JSON value it is read from and written as.
    type Json: for<'de> Deserialize<'de> + Serialize;
    /// The value it stands for.
    type Value;

    /// The value of `json`; `None` for one that stands for nothing, such as
    /// a time outside the years 0000 to 9999.
    fn read(json: Self::Json) -> Option<Self::Value>;

    /// `value` in this form.
    fn write(value: &Self::Value) -> Self::Json;
}

/// Reads a value in the form `F`. An unreadable number is `None` like a
/// missing one, so an application that sets the start of its activity to
/// nonsense costs the bot that time and not the presence.
pub(crate) struct Read<F: Form>(pub(crate) Option<F::Value>);

impl<'de, F: Form> crate::de::Decode<'de> for Read<F> {
    fn decode<D: Deserializer<'de>>(deserializer: D, _: &mut Context) -> Result<Self, D::Error> {
        let json = Option::<F::Json>::deserialize(deserializer)?;
        Ok(Self(json.and_then(F::read)))
    }
}

/// Writes a value in the form `F`.
pub(crate) struct Write<'a, F: Form>(pub(crate) &'a F::Value);

impl<F: Form> Serialize for Write<'_, F> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        F::write(self.0).serialize(serializer)
    }
}

/// A color as the number `0xRRGGBB`.
pub(crate) struct ColorNumber;

impl Form for ColorNumber {
    type Json = i64;
    type Value = Color;

    fn read(number: i64) -> Option<Color> {
        let rgb = u32::try_from(number).ok().filter(|rgb| *rgb <= 0xFF_FFFF);
        rgb.map(Color::new)
    }

    fn write(color: &Color) -> i64 {
        i64::from(*color)
    }
}

/// The color of a role as a number, where 0 is a role without a color.
// discord: developers/topics/permissions.mdx, "Role Object": roles without
// colors (`color == 0`) do not count towards the final computed color in the
// user list.
pub(crate) struct RoleColor;

impl Form for RoleColor {
    type Json = i64;
    type Value = Option<Color>;

    fn read(number: i64) -> Option<Option<Color>> {
        Some(ColorNumber::read(number).filter(|color| *color != Color::BLACK))
    }

    fn write(color: &Option<Color>) -> i64 {
        color.map_or(0, i64::from)
    }
}

/// Colors as texts like `#5865f2`.
pub(crate) struct HexColors;

impl Form for HexColors {
    type Json = Vec<Str>;
    type Value = Vec<Color>;

    /// Text that is no color is left out.
    fn read(texts: Vec<Str>) -> Option<Vec<Color>> {
        Some(
            texts
                .iter()
                .filter_map(|text| Color::from_hex(text))
                .collect(),
        )
    }

    fn write(colors: &Vec<Color>) -> Vec<Str> {
        let text = |color: &Color| Str::new(&format!("#{:06x}", color.get()));
        colors.iter().map(text).collect()
    }
}

/// Colors as texts like `5865F2`.
pub(crate) struct BareHexColors;

impl Form for BareHexColors {
    type Json = Vec<Str>;
    type Value = Vec<Color>;

    fn read(texts: Vec<Str>) -> Option<Vec<Color>> {
        HexColors::read(texts)
    }

    fn write(colors: &Vec<Color>) -> Vec<Str> {
        let text = |color: &Color| Str::new(&format!("{:06X}", color.get()));
        colors.iter().map(text).collect()
    }
}

/// Two numbers that are never negative, such as the number of a shard and the
/// total number of shards.
// discord: developers/events/gateway-events.mdx, "Ready": `shard?` is an
// array of two integers (shard_id, num_shards); "Activity Party": `size?` is
// an array of two integers (current_size, max_size).
pub(crate) struct Pair;

impl Form for Pair {
    type Json = Vec<i64>;
    type Value = [u32; 2];

    fn read(numbers: Vec<i64>) -> Option<[u32; 2]> {
        let [first, second] = <[i64; 2]>::try_from(numbers).ok()?;
        Some([u32::try_from(first).ok()?, u32::try_from(second).ok()?])
    }

    fn write(pair: &[u32; 2]) -> Vec<i64> {
        pair.map(i64::from).to_vec()
    }
}

/// A time as Unix seconds.
pub(crate) struct UnixSecs;

impl Form for UnixSecs {
    type Json = i64;
    type Value = Timestamp;

    fn read(seconds: i64) -> Option<Timestamp> {
        Timestamp::from_unix_secs(seconds)
    }

    fn write(time: &Timestamp) -> i64 {
        time.as_unix_secs()
    }
}

/// A time as Unix milliseconds.
pub(crate) struct UnixMillis;

impl Form for UnixMillis {
    type Json = i64;
    type Value = Timestamp;

    fn read(millis: i64) -> Option<Timestamp> {
        Timestamp::from_unix_millis(millis)
    }

    fn write(time: &Timestamp) -> i64 {
        time.as_unix_millis()
    }
}
