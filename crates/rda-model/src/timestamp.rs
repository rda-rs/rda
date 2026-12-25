//! ISO 8601 timestamps as Discord sends them.
//!
//! Discord writes dates as RFC 3339 strings such as `2021-01-01T00:00:00.000000+00:00`.
//! The gateway sends microseconds, the REST API milliseconds, and some fields have no
//! fractional part at all. [`Timestamp`] accepts all of these and stores the instant
//! as Unix milliseconds, which is the precision every Discord-side comparison needs.

use std::fmt;
use std::num::NonZeroU64;
use std::ops::{Add, AddAssign, Sub, SubAssign};
use std::str::FromStr;
use std::time::Duration;

use rda_base::time::Wall;

/// The first millisecond of 0000-01-01T00:00:00Z.
const MIN_MILLIS: i64 = -62_167_219_200_000;
/// The last millisecond of 9999-12-31T23:59:59.999Z.
const MAX_MILLIS: i64 = 253_402_300_799_999;

/// A point in time, in UTC, with millisecond precision.
///
/// Parsed from and written as RFC 3339 (the ISO 8601 profile Discord uses).
/// Parsing accepts 0 to 9 fractional digits (anything below a millisecond is
/// truncated), `Z` or a numeric offset, and years 0000 to 9999. Timestamps are
/// written as `YYYY-MM-DDTHH:MM:SS.mmm+00:00`.
///
/// `Option<Timestamp>` is 8 bytes. The model never reads the system clock; to get
/// "now", convert the current [`Wall`] time from a clock with
/// [`from_wall`](Self::from_wall).
///
/// # Examples
///
/// ```
/// use rda_model::timestamp::Timestamp;
///
/// let gateway: Timestamp = "2021-03-04T05:06:07.891234+00:00".parse().unwrap();
/// let rest: Timestamp = "2021-03-04T07:06:07.891+02:00".parse().unwrap();
/// assert_eq!(gateway, rest);
/// assert_eq!(gateway.to_string(), "2021-03-04T05:06:07.891+00:00");
/// ```
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(
    // Unix milliseconds with the sign bit flipped: preserves ordering, and zero
    // (i64::MIN milliseconds) is far outside the supported range, which gives the
    // niche for `Option<Timestamp>`.
    NonZeroU64,
);

impl Timestamp {
    /// Creates a timestamp from Unix milliseconds, or `None` outside the years
    /// 0000 to 9999.
    pub const fn from_unix_millis(millis: i64) -> Option<Self> {
        if millis < MIN_MILLIS || millis > MAX_MILLIS {
            return None;
        }
        match NonZeroU64::new(millis.cast_unsigned() ^ (1 << 63)) {
            Some(bits) => Some(Self(bits)),
            None => None,
        }
    }

    /// Creates a timestamp from whole Unix seconds, or `None` outside the
    /// years 0000 to 9999.
    ///
    /// Discord counts in seconds in a few places: when a user started typing,
    /// when a voice call started, and in its `<t:...>` message formatting.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::timestamp::Timestamp;
    ///
    /// let start = Timestamp::from_unix_secs(1_614_834_367).unwrap();
    /// assert_eq!(start.to_string(), "2021-03-04T05:06:07.000+00:00");
    /// assert_eq!(start.as_unix_secs(), 1_614_834_367);
    /// assert_eq!(Timestamp::from_unix_secs(i64::MAX), None);
    /// ```
    pub const fn from_unix_secs(seconds: i64) -> Option<Self> {
        match seconds.checked_mul(1000) {
            Some(millis) => Self::from_unix_millis(millis),
            None => None,
        }
    }

    /// The Unix milliseconds of this timestamp.
    pub const fn as_unix_millis(self) -> i64 {
        (self.0.get() ^ (1 << 63)).cast_signed()
    }

    /// The whole Unix seconds of this timestamp (rounded down), as used by
    /// Discord's `<t:...>` message formatting.
    pub const fn as_unix_secs(self) -> i64 {
        self.as_unix_millis().div_euclid(1000)
    }

    /// Converts a wall-clock time, or `None` outside the years 0000 to 9999.
    pub const fn from_wall(wall: Wall) -> Option<Self> {
        Self::from_unix_millis(wall.as_unix_millis())
    }

    /// Converts a time of the operating system, such as when a file was
    /// changed, or `None` outside the years 0000 to 9999. Parts of a
    /// millisecond are dropped.
    ///
    /// For the time of now, ask a context or a plugin's `App` with `now()`
    /// instead: they read the client's clock, which a test can set.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::{Duration, UNIX_EPOCH};
    /// use rda_model::timestamp::Timestamp;
    ///
    /// let time = UNIX_EPOCH + Duration::from_secs(90);
    /// assert_eq!(Timestamp::from_system_time(time).unwrap().as_unix_secs(), 90);
    /// ```
    pub fn from_system_time(time: std::time::SystemTime) -> Option<Self> {
        let millis = |duration: Duration| i64::try_from(duration.as_millis()).ok();
        Self::from_unix_millis(match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => millis(after)?,
            Err(before) => -millis(before.duration())?,
        })
    }

    /// The same instant as a [`Wall`] time.
    pub const fn to_wall(self) -> Wall {
        Wall::from_unix_millis(self.as_unix_millis())
    }

    /// The latest supported timestamp, 9999-12-31T23:59:59.999Z.
    pub const MAX: Self = match Self::from_unix_millis(MAX_MILLIS) {
        Some(max) => max,
        None => panic!("the last supported millisecond is a timestamp"),
    };

    /// The earliest supported timestamp, 0000-01-01T00:00:00.000Z.
    pub const MIN: Self = match Self::from_unix_millis(MIN_MILLIS) {
        Some(min) => min,
        None => panic!("the first supported millisecond is a timestamp"),
    };

    /// The timestamp `duration` later, or `None` past the year 9999.
    ///
    /// Timestamps have millisecond precision, so anything below a
    /// millisecond in `duration` is dropped.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use rda_model::timestamp::Timestamp;
    ///
    /// let start = Timestamp::from_unix_millis(0).unwrap();
    /// let later = start.checked_add(Duration::from_secs(90)).unwrap();
    /// assert_eq!(later.as_unix_secs(), 90);
    /// assert_eq!(Timestamp::MAX.checked_add(Duration::from_millis(1)), None);
    /// ```
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        let millis = i64::try_from(duration.as_millis()).ok()?;
        Self::from_unix_millis(self.as_unix_millis().checked_add(millis)?)
    }

    /// The timestamp `duration` earlier, or `None` before the year 0000.
    ///
    /// Anything below a millisecond in `duration` is dropped.
    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        let millis = i64::try_from(duration.as_millis()).ok()?;
        Self::from_unix_millis(self.as_unix_millis().checked_sub(millis)?)
    }

    /// The timestamp `duration` later, or [`Timestamp::MAX`] past the
    /// year 9999.
    ///
    /// Anything below a millisecond in `duration` is dropped.
    pub fn saturating_add(self, duration: Duration) -> Self {
        self.checked_add(duration).unwrap_or(Self::MAX)
    }

    /// The timestamp `duration` earlier, or [`Timestamp::MIN`] before the
    /// year 0000.
    ///
    /// Anything below a millisecond in `duration` is dropped.
    pub fn saturating_sub(self, duration: Duration) -> Self {
        self.checked_sub(duration).unwrap_or(Self::MIN)
    }

    /// How much later this timestamp is than `earlier`, or `None` if it is
    /// earlier.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use rda_model::timestamp::Timestamp;
    ///
    /// let start = Timestamp::from_unix_millis(1_000).unwrap();
    /// let end = start + Duration::from_secs(5);
    /// assert_eq!(end.checked_duration_since(start), Some(Duration::from_secs(5)));
    /// assert_eq!(start.checked_duration_since(end), None);
    /// ```
    pub fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        let millis = self
            .as_unix_millis()
            .checked_sub(earlier.as_unix_millis())?;
        u64::try_from(millis).ok().map(Duration::from_millis)
    }

    /// Parses an RFC 3339 timestamp (see the type documentation for what is
    /// accepted).
    ///
    /// # Errors
    ///
    /// Returns [`ParseTimestampError`] when the text is not an RFC 3339 date-time,
    /// a field is out of range (such as February 30), or the year is outside
    /// 0000 to 9999 after applying the offset.
    pub fn parse(text: &str) -> Result<Self, ParseTimestampError> {
        parse_rfc3339(text.as_bytes())
            .and_then(Self::from_unix_millis)
            .ok_or_else(|| ParseTimestampError {
                text: text.chars().take(64).collect(),
            })
    }
}

/// `timestamp + duration`: the timestamp `duration` later.
///
/// Anything below a millisecond in `duration` is dropped. Use
/// [`Timestamp::checked_add`] or [`Timestamp::saturating_add`] for a
/// duration that may come from user input.
///
/// # Panics
///
/// Panics if the result is past the year 9999.
impl Add<Duration> for Timestamp {
    type Output = Self;

    fn add(self, duration: Duration) -> Self {
        self.checked_add(duration)
            .expect("timestamp overflow: the result is past the year 9999")
    }
}

/// `timestamp += duration`, as [`Add`].
///
/// # Panics
///
/// Panics if the result is past the year 9999.
impl AddAssign<Duration> for Timestamp {
    fn add_assign(&mut self, duration: Duration) {
        *self = *self + duration;
    }
}

/// `timestamp - duration`: the timestamp `duration` earlier.
///
/// Anything below a millisecond in `duration` is dropped. Use
/// [`Timestamp::checked_sub`] or [`Timestamp::saturating_sub`] for a
/// duration that may come from user input.
///
/// # Panics
///
/// Panics if the result is before the year 0000.
impl Sub<Duration> for Timestamp {
    type Output = Self;

    fn sub(self, duration: Duration) -> Self {
        self.checked_sub(duration)
            .expect("timestamp overflow: the result is before the year 0000")
    }
}

/// `timestamp -= duration`, as [`Sub`].
///
/// # Panics
///
/// Panics if the result is before the year 0000.
impl SubAssign<Duration> for Timestamp {
    fn sub_assign(&mut self, duration: Duration) {
        *self = *self - duration;
    }
}

/// The error returned when text is not a valid timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseTimestampError {
    text: String,
}

impl fmt::Display for ParseTimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` is not a valid timestamp; expected RFC 3339 such as `2021-01-01T00:00:00.000+00:00`",
            self.text
        )
    }
}

impl std::error::Error for ParseTimestampError {}

/// The same instant as a [`Wall`] time; see [`Timestamp::to_wall`].
///
/// It lets a method that takes a wall time, such as a member's
/// `is_timed_out`, take a context's `now()` directly.
impl From<Timestamp> for Wall {
    fn from(timestamp: Timestamp) -> Self {
        timestamp.to_wall()
    }
}

impl FromStr for Timestamp {
    type Err = ParseTimestampError;

    fn from_str(text: &str) -> Result<Self, ParseTimestampError> {
        Self::parse(text)
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`, a public-domain algorithm).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12; // March = 0
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date of a day count since 1970-01-01 (inverse of [`days_from_civil`]).
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

const fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)` into Unix milliseconds.
fn parse_rfc3339(s: &[u8]) -> Option<i64> {
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let bytes = s.get(range)?;
        bytes.iter().try_fold(0i64, |acc, &b| {
            b.is_ascii_digit().then(|| acc * 10 + i64::from(b - b'0'))
        })
    };
    let separators = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if s.len() < 20
        || separators.iter().any(|&(i, c)| s[i] != c)
        || !matches!(s[10], b'T' | b't' | b' ')
    {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    // RFC 3339 allows a leap second (60); like Unix time, it counts as the next second.
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut rest = &s[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix(b".") {
        let len = fraction.iter().take_while(|b| b.is_ascii_digit()).count();
        if !(1..=9).contains(&len) {
            return None;
        }
        // Keep the first three digits (milliseconds), padding shorter fractions.
        for i in 0..3 {
            millis = millis * 10
                + fraction
                    .get(i)
                    .filter(|_| i < len)
                    .map_or(0, |&b| i64::from(b - b'0'));
        }
        rest = &fraction[len..];
    }

    let offset_minutes = match rest {
        b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let field = |a: u8, b: u8| {
                (a.is_ascii_digit() && b.is_ascii_digit())
                    .then(|| i64::from(a - b'0') * 10 + i64::from(b - b'0'))
            };
            let (hours, minutes) = (field(*h1, *h2)?, field(*m1, *m2)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            let total = hours * 60 + minutes;
            if *sign == b'-' { -total } else { total }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_minutes * 60;
    Some(seconds * 1000 + millis)
}

/// Writes `YYYY-MM-DDTHH:MM:SS.mmm+00:00`.
impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let millis = self.as_unix_millis();
        let (days, ms_of_day) = (millis.div_euclid(86_400_000), millis.rem_euclid(86_400_000));
        let (year, month, day) = civil_from_days(days);
        let (hour, minute) = (ms_of_day / 3_600_000, ms_of_day / 60_000 % 60);
        let (second, milli) = (ms_of_day / 1000 % 60, ms_of_day % 1000);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}+00:00"
        )
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({self})")
    }
}

impl serde_core::Serialize for Timestamp {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde_core::Deserialize<'de> for Timestamp {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(TimestampVisitor)
    }
}

struct TimestampVisitor;

impl serde_core::de::Visitor<'_> for TimestampVisitor {
    type Value = Timestamp;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an RFC 3339 timestamp string")
    }

    fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<Timestamp, E> {
        Timestamp::parse(value).map_err(E::custom)
    }
}

// Times of the gateway that are numbers instead of ISO 8601 text, in the unit
// Discord documents for each.

impl crate::gateway::TypingStart {
    /// When the user started typing: [`timestamp`](Self::timestamp) as a
    /// [`Timestamp`]. `None` only for a number outside the years 0000 to
    /// 9999.
    // discord: developers/events/gateway-events.mdx, "Typing Start": "Unix
    // time (in seconds)".
    pub const fn started_at(&self) -> Option<Timestamp> {
        Timestamp::from_unix_secs(self.timestamp)
    }
}

impl crate::gateway::Activity {
    /// When the activity was added to the user's session:
    /// [`created_at`](Self::created_at) as a [`Timestamp`]. `None` only for
    /// a number outside the years 0000 to 9999.
    ///
    /// When the user started what the activity shows (the "elapsed" time in
    /// the client) is in [`timestamps`](Self::timestamps).
    // discord: developers/events/gateway-events.mdx, "Activity Structure":
    // "Unix timestamp (in milliseconds)".
    pub const fn created_time(&self) -> Option<Timestamp> {
        Timestamp::from_unix_millis(self.created_at)
    }
}

impl crate::gateway::ActivityTimestamps {
    /// When the activity started: [`start`](Self::start) as a
    /// [`Timestamp`]. `None` when Discord sent no start, or a number outside
    /// the years 0000 to 9999: applications set these times themselves.
    // discord: developers/events/gateway-events.mdx, "Activity Timestamps":
    // "Unix time (in milliseconds)".
    pub fn start_time(&self) -> Option<Timestamp> {
        self.start.and_then(Timestamp::from_unix_millis)
    }

    /// When the activity ends: [`end`](Self::end) as a [`Timestamp`]. `None`
    /// when Discord sent no end, or a number outside the years 0000 to 9999.
    pub fn end_time(&self) -> Option<Timestamp> {
        self.end.and_then(Timestamp::from_unix_millis)
    }
}

impl crate::gateway::VoiceChannelStartTimeUpdate {
    /// When the current call started:
    /// [`voice_start_time`](Self::voice_start_time) as a [`Timestamp`].
    /// `None` when the call ended.
    // discord: developers/events/gateway-events.mdx, "Voice Channel Start
    // Time Update": "Unix timestamp (in seconds)".
    pub fn voice_started_at(&self) -> Option<Timestamp> {
        self.voice_start_time.and_then(Timestamp::from_unix_secs)
    }
}

impl crate::gateway::ChannelInfoChannel {
    /// When the current call in the channel started:
    /// [`voice_start_time`](Self::voice_start_time) as a [`Timestamp`].
    /// `None` when no call is running.
    pub fn voice_started_at(&self) -> Option<Timestamp> {
        self.voice_start_time.and_then(Timestamp::from_unix_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(text: &str) -> i64 {
        Timestamp::parse(text)
            .unwrap_or_else(|e| panic!("{e}"))
            .as_unix_millis()
    }

    #[test]
    fn number_fields_read_in_the_unit_discord_uses() {
        fn read<T: crate::json::DeserializeOwned>(json: &str) -> T {
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {json}"))
        }
        let time = |time: Option<Timestamp>| time.map(Timestamp::as_unix_millis);

        let typing: crate::gateway::TypingStart =
            read(r#"{"channel_id": "1", "user_id": "2", "timestamp": 1700000000}"#);
        assert_eq!(time(typing.started_at()), Some(1_700_000_000_000));
        let activity: crate::gateway::Activity = read(
            r#"{"name": "a", "type": 0, "created_at": 1700000000001,
                "timestamps": {"start": 1700000000002, "end": 9223372036854775807}}"#,
        );
        assert_eq!(time(activity.created_time()), Some(1_700_000_000_001));
        let times = activity.timestamps.unwrap();
        assert_eq!(time(times.start_time()), Some(1_700_000_000_002));
        assert_eq!(times.end_time(), None);
        let mut call: crate::gateway::VoiceChannelStartTimeUpdate =
            read(r#"{"id": "1", "guild_id": "2", "voice_start_time": 1700000000}"#);
        assert_eq!(time(call.voice_started_at()), Some(1_700_000_000_000));
        call.voice_start_time = None;
        assert_eq!(call.voice_started_at(), None);
        let channel: crate::gateway::ChannelInfoChannel =
            read(r#"{"id": "1", "voice_start_time": 1700000000}"#);
        assert_eq!(time(channel.voice_started_at()), Some(1_700_000_000_000));

        assert_eq!(time(Timestamp::from_unix_secs(-1)), Some(-1000));
        assert_eq!(Timestamp::from_unix_secs(i64::MIN), None);
        assert_eq!(Timestamp::from_unix_secs(MAX_MILLIS / 1000 + 1), None);
    }

    #[test]
    fn option_is_eight_bytes() {
        assert_eq!(size_of::<Option<Timestamp>>(), 8);
    }

    #[test]
    fn accepts_discord_variants() {
        let expected = 1_580_608_922_020;
        assert_eq!(millis("2020-02-02T02:02:02.020000+00:00"), expected); // gateway, µs
        assert_eq!(millis("2020-02-02T02:02:02.020+00:00"), expected); // REST, ms
        assert_eq!(millis("2020-02-02T02:02:02.02Z"), expected);
        assert_eq!(millis("2020-02-02T02:02:02.020999999z"), expected); // truncated
        assert_eq!(millis("2020-02-02T02:02:02+00:00"), expected - 20);
        assert_eq!(millis("2020-02-02T04:32:02.020+02:30"), expected);
        assert_eq!(millis("2020-02-01T23:02:02.020-03:00"), expected);
    }

    #[test]
    fn rejects_invalid_input() {
        for text in [
            "",
            "2020-02-02",
            "2020-02-02T02:02:02",  // no offset
            "2020-02-30T00:00:00Z", // no such day
            "2019-02-29T00:00:00Z", // not a leap year
            "2020-13-01T00:00:00Z",
            "2020-01-01T24:00:00Z",
            "2020-01-01T00:00:00.Z", // empty fraction
            "2020-01-01T00:00:00.1234567890Z",
            "2020-01-01T00:00:00+0000", // offset without colon
            "2020-01-01T00:00:00Z ",
            "+020-01-01T00:00:00Z",
            "0000-01-01T00:00:00+01:00", // before year 0 in UTC
        ] {
            assert!(Timestamp::parse(text).is_err(), "accepted {text:?}");
        }
    }

    #[test]
    fn leap_years_and_boundaries() {
        assert_eq!(millis("2000-02-29T00:00:00Z"), 951_782_400_000);
        assert_eq!(millis("1970-01-01T00:00:00Z"), 0);
        assert_eq!(millis("1969-12-31T23:59:59.999Z"), -1);
        assert_eq!(millis("0000-01-01T00:00:00Z"), MIN_MILLIS);
        assert_eq!(millis("9999-12-31T23:59:59.999Z"), MAX_MILLIS);
        assert_eq!(
            millis("2016-12-31T23:59:60Z"),
            millis("2017-01-01T00:00:00Z")
        );
    }

    #[test]
    fn display_round_trips() {
        for text in [
            "2021-12-31T23:59:59.999+00:00",
            "2021-01-01T00:00:00.000+00:00",
            "0000-01-01T00:00:00.000+00:00",
            "1969-07-20T20:17:40.000+00:00",
            "9999-12-31T23:59:59.999+00:00",
        ] {
            assert_eq!(Timestamp::parse(text).unwrap().to_string(), text);
        }
        let ts = Timestamp::from_unix_millis(-1).unwrap();
        assert_eq!(ts.as_unix_secs(), -1);
        assert_eq!(Timestamp::from_wall(ts.to_wall()), Some(ts));
        assert_eq!(Timestamp::from_unix_millis(MAX_MILLIS + 1), None);
    }

    #[test]
    fn arithmetic_with_durations() {
        let start = Timestamp::from_unix_millis(1_000).unwrap();
        let later = start + Duration::from_millis(2_500);
        assert_eq!(later.as_unix_millis(), 3_500);
        assert_eq!(later - Duration::from_millis(2_500), start);
        let mut moving = start;
        moving += Duration::from_secs(1);
        moving -= Duration::from_millis(500);
        assert_eq!(moving.as_unix_millis(), 1_500);
        // Below a millisecond is dropped.
        assert_eq!(start + Duration::from_nanos(999_999), start);

        assert_eq!(Timestamp::MAX.checked_add(Duration::from_millis(1)), None);
        assert_eq!(Timestamp::MIN.checked_sub(Duration::from_millis(1)), None);
        assert_eq!(start.checked_add(Duration::MAX), None);
        assert_eq!(start.saturating_add(Duration::MAX), Timestamp::MAX);
        assert_eq!(start.saturating_sub(Duration::MAX), Timestamp::MIN);
        assert_eq!(
            later.checked_duration_since(start),
            Some(Duration::from_millis(2_500))
        );
        assert_eq!(start.checked_duration_since(later), None);
        assert_eq!(Timestamp::MAX.to_string(), "9999-12-31T23:59:59.999+00:00");
        assert_eq!(Timestamp::MIN.to_string(), "0000-01-01T00:00:00.000+00:00");
    }

    #[test]
    #[should_panic(expected = "past the year 9999")]
    fn adding_past_the_range_panics() {
        let _ = Timestamp::MAX + Duration::from_millis(1);
    }

    #[test]
    fn serde_round_trip() {
        let ts: Timestamp = serde_json::from_str("\"2021-01-01T00:00:00.000000+00:00\"").unwrap();
        assert_eq!(
            serde_json::to_string(&ts).unwrap(),
            "\"2021-01-01T00:00:00.000+00:00\""
        );
        assert!(serde_json::from_str::<Timestamp>("1609459200").is_err());
    }
}
