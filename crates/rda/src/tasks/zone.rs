//! [`TimeZone`]: times of day where a user lives.

use std::fmt;
use std::str::FromStr;

use jiff::civil::{Date, DateTime, Time};
use rda_model::command::OptionKind;
use rda_model::json::{Deserialize, Deserializer, Serialize, Serializer, de};
use rda_model::raw::RawValue;
use rda_model::timestamp::Timestamp;
use rda_model::utils::args::{ArgErrorKind, FromArg};

use crate::interaction::command::{OptionError, SlashOption};

/// An IANA time zone such as `Europe/Berlin` (feature `cron`): turns the
/// `18:30` that a user writes into a [`Timestamp`], daylight saving time
/// included.
///
/// Discord does not tell a bot where its users live. Ask once and keep the
/// answer: a `TimeZone` is a command option (with
/// [`suggest`](Self::suggest) for the autocomplete), and it is stored as its
/// name.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
/// use rda::tasks::TimeZone;
///
/// async fn zones(_ctx: AutocompleteCtx, typed: String) -> Vec<String> {
///     TimeZone::suggest(&typed)
/// }
///
/// /// Reminds you at a time of day
/// #[command]
/// async fn remind(
///     ctx: Ctx,
///     #[option(desc = "When, such as 18:30 or 2027-01-31 18:30")] when: String,
///     #[option(desc = "Your time zone", autocomplete = zones)] zone: TimeZone,
/// ) -> Result {
///     let now = ctx.http().clock().wall();
///     let at = zone.parse(&when, now).or_user("Write the time as `18:30`.")?;
///     ctx.reply(format!("I will remind you {}.", at.relative())).await?;
///     Ok(())
/// }
/// # let _ = remind;
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct TimeZone {
    zone: jiff::tz::TimeZone,
}

/// A moment as a clock and a calendar in a [`TimeZone`] show it; from
/// [`TimeZone::local`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalTime {
    /// The year.
    pub year: i16,
    /// The month, 1 to 12.
    pub month: u8,
    /// The day of the month, from 1.
    pub day: u8,
    /// The hour, 0 to 23.
    pub hour: u8,
    /// The minute.
    pub minute: u8,
    /// The second.
    pub second: u8,
    /// The day of the week.
    pub weekday: Weekday,
}

/// A day of the week, in [`LocalTime::weekday`]. Its `Display` form is the
/// English name.
///
/// The days are in the order of ISO 8601, from Monday to Sunday, so
/// `weekday >= Weekday::Saturday` is the weekend in many countries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
// Exhaustive on purpose: a week has seven days, and a match should name them.
pub enum Weekday {
    /// Monday, the first day of the week in ISO 8601.
    Monday,
    /// Tuesday.
    Tuesday,
    /// Wednesday.
    Wednesday,
    /// Thursday.
    Thursday,
    /// Friday.
    Friday,
    /// Saturday.
    Saturday,
    /// Sunday, the last day of the week in ISO 8601.
    Sunday,
}

impl Weekday {
    /// The number of the day in ISO 8601: 1 for Monday to 7 for Sunday.
    pub const fn number(self) -> u8 {
        self as u8 + 1
    }
}

impl fmt::Display for Weekday {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Monday => "Monday",
            Self::Tuesday => "Tuesday",
            Self::Wednesday => "Wednesday",
            Self::Thursday => "Thursday",
            Self::Friday => "Friday",
            Self::Saturday => "Saturday",
            Self::Sunday => "Sunday",
        })
    }
}

impl From<jiff::civil::Weekday> for Weekday {
    fn from(day: jiff::civil::Weekday) -> Self {
        match day {
            jiff::civil::Weekday::Monday => Self::Monday,
            jiff::civil::Weekday::Tuesday => Self::Tuesday,
            jiff::civil::Weekday::Wednesday => Self::Wednesday,
            jiff::civil::Weekday::Thursday => Self::Thursday,
            jiff::civil::Weekday::Friday => Self::Friday,
            jiff::civil::Weekday::Saturday => Self::Saturday,
            jiff::civil::Weekday::Sunday => Self::Sunday,
        }
    }
}

/// How many names [`TimeZone::suggest`] gives.
// discord: developers/interactions/application-commands.mdx,
// "Autocomplete": at most 25 choices.
const SUGGESTIONS: usize = 25;

impl TimeZone {
    /// The time zone called `name`, such as `Europe/Berlin` or `UTC`, in any
    /// case.
    ///
    /// # Errors
    ///
    /// [`UnknownTimeZone`] when the time zone database has no such name.
    pub fn get(name: &str) -> Result<Self, UnknownTimeZone> {
        let unknown = || UnknownTimeZone(name.into());
        let zone = jiff::tz::TimeZone::get(name.trim()).map_err(|_| unknown())?;
        // A zone without a name could not be stored.
        zone.iana_name().ok_or_else(unknown)?;
        Ok(Self { zone })
    }

    /// Universal time.
    pub const fn utc() -> Self {
        Self {
            zone: jiff::tz::TimeZone::UTC,
        }
    }

    /// The zone's name.
    pub fn name(&self) -> &str {
        self.zone.iana_name().unwrap_or("UTC")
    }

    /// Up to 25 names for what a user typed so far, for an autocomplete:
    /// first those whose city begins with it, then those that contain it.
    ///
    /// ```
    /// use rda::tasks::TimeZone;
    ///
    /// assert_eq!(TimeZone::suggest("new y")[0], "America/New_York");
    /// ```
    pub fn suggest(typed: &str) -> Vec<String> {
        let typed = typed.trim().to_lowercase().replace(' ', "_");
        let mut found: Vec<(u8, String)> = jiff::tz::db()
            .available()
            .filter_map(|name| {
                let name = name.as_str();
                // The rest are aliases and offsets, not where someone lives.
                let place = name.contains('/')
                    && !["Etc/", "posix/", "right/", "SystemV/", "US/"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix));
                if !place && name != "UTC" {
                    return None;
                }
                let lower = name.to_lowercase();
                let city = lower.rsplit('/').next().unwrap_or_default();
                let rank = if city.starts_with(&typed) {
                    0
                } else if lower.contains(&typed) {
                    1
                } else {
                    return None;
                };
                Some((rank, name.to_owned()))
            })
            .collect();
        found.sort_unstable();
        found.dedup();
        found.truncate(SUGGESTIONS);
        found.into_iter().map(|(_, name)| name).collect()
    }

    /// The moment a clock in the zone shows `hour`:`minute` on that day;
    /// `None` for a date or a time that does not exist, such as February 30.
    ///
    /// A time that is skipped when daylight saving time begins is moved on
    /// by the length of the gap (02:30 becomes 03:30); of one that comes
    /// twice when it ends, this is the first.
    ///
    /// ```
    /// use rda::tasks::TimeZone;
    ///
    /// let berlin = TimeZone::get("Europe/Berlin").unwrap();
    /// let party = berlin.at(2027, 7, 1, 20, 0).unwrap();
    /// assert_eq!(party.to_string(), "2027-07-01T18:00:00.000+00:00");
    /// ```
    pub fn at(&self, year: i16, month: u8, day: u8, hour: u8, minute: u8) -> Option<Timestamp> {
        let date = Date::new(year, month.try_into().ok()?, day.try_into().ok()?).ok()?;
        self.on(date, time_of_day(hour, minute)?)
    }

    /// The next moment after `after` at which a clock in the zone shows
    /// `hour`:`minute`: today or tomorrow. `None` for a time that does not
    /// exist.
    ///
    /// ```
    /// use rda::tasks::TimeZone;
    /// use rda::model::timestamp::Timestamp;
    ///
    /// let berlin = TimeZone::get("Europe/Berlin").unwrap();
    /// let now = Timestamp::parse("2027-01-31T19:00:00Z").unwrap();
    /// let wake = berlin.next(7, 30, now).unwrap();
    /// assert_eq!(wake.to_string(), "2027-02-01T06:30:00.000+00:00");
    /// ```
    pub fn next(
        &self,
        hour: u8,
        minute: u8,
        after: impl Into<rda_base::time::Wall>,
    ) -> Option<Timestamp> {
        let after = Timestamp::from_wall(after.into())?;
        let time = time_of_day(hour, minute)?;
        let mut date = self.zoned(after)?.date();
        // Today, tomorrow, and the day after for a gap at midnight.
        for _ in 0..3 {
            if let Some(at) = self.on(date, time)
                && at > after
            {
                return Some(at);
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    /// The moment a user wrote as text: `18:30`, which is the next one after
    /// `now`, or with a date before it, `2027-01-31 18:30`. `None` for
    /// anything else. A date may be in the past; compare it with `now` where
    /// that matters.
    pub fn parse(&self, text: &str, now: impl Into<rda_base::time::Wall>) -> Option<Timestamp> {
        let clock = |text: &str| -> Option<(u8, u8)> {
            let (hour, minute) = text.trim().split_once(':')?;
            (minute.len() == 2).then_some(())?;
            Some((hour.parse().ok()?, minute.parse().ok()?))
        };
        let text = text.trim();
        let Some((date, time)) = text.split_once([' ', 'T']) else {
            let (hour, minute) = clock(text)?;
            return self.next(hour, minute, now);
        };
        let (hour, minute) = clock(time)?;
        let mut parts = date.splitn(3, '-');
        let year = parts.next()?;
        // `27-01-31` would be a day of the year 27.
        (year.len() == 4).then_some(())?;
        let month = parts.next()?.parse().ok()?;
        let day = parts.next()?.parse().ok()?;
        self.at(year.parse().ok()?, month, day, hour, minute)
    }

    /// What a clock and a calendar in the zone show at `moment`: to look for
    /// birthdays of today there, or to group by day.
    ///
    /// To show a time to people, write
    /// [`moment.long_date_short_time()`](Timestamp::long_date_short_time) instead:
    /// Discord then shows it to everyone in their own zone.
    pub fn local(&self, moment: impl Into<rda_base::time::Wall>) -> LocalTime {
        // Every `Wall` that is no timestamp is outside the years 1 to 9999.
        let moment = Timestamp::from_wall(moment.into())
            .and_then(|moment| self.zoned(moment))
            .unwrap_or_else(|| jiff::Timestamp::UNIX_EPOCH.to_zoned_datetime(self.zone.clone()));
        let part = |value: i8| value.unsigned_abs();
        LocalTime {
            year: moment.year(),
            month: part(moment.month()),
            day: part(moment.day()),
            hour: part(moment.hour()),
            minute: part(moment.minute()),
            second: part(moment.second()),
            weekday: moment.weekday().into(),
        }
    }

    fn zoned(&self, moment: Timestamp) -> Option<jiff::ZonedDateTime> {
        let moment = jiff::Timestamp::from_millisecond(moment.as_unix_millis()).ok()?;
        Some(moment.to_zoned_datetime(self.zone.clone()))
    }

    fn on(&self, date: Date, time: Time) -> Option<Timestamp> {
        let at = DateTime::from_parts(date, time)
            .to_zoned_datetime(self.zone.clone())
            .ok()?;
        Timestamp::from_unix_millis(at.timestamp().as_millisecond())
    }
}

fn time_of_day(hour: u8, minute: u8) -> Option<Time> {
    Time::new(hour.try_into().ok()?, minute.try_into().ok()?, 0, 0).ok()
}

impl fmt::Debug for TimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TimeZone").field(&self.name()).finish()
    }
}

impl fmt::Display for TimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The error of [`TimeZone::get`]: there is no such time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownTimeZone(Box<str>);

impl fmt::Display for UnknownTimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the time zone `{}` is unknown; use an IANA name such as `Europe/Berlin`, or `UTC`",
            self.0
        )
    }
}

impl std::error::Error for UnknownTimeZone {}

impl FromStr for TimeZone {
    type Err = UnknownTimeZone;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::get(name)
    }
}

/// The name of a zone in the text of a prefix command.
impl FromArg for TimeZone {
    const EXPECTED: &'static str = "a time zone such as `Europe/Berlin`";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::get(text).map_err(|_| ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

/// A zone from a STRING option, by its name. Add an autocomplete with
/// [`TimeZone::suggest`]. Another text is a user error, "`zone` is not a time
/// zone such as `Europe/Berlin`." (framework text `rda-invalid-time-zone`).
impl SlashOption for TimeZone {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        Self::get(&String::from_value(value)?).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_TIME_ZONE,
                "is not a time zone such as `Europe/Berlin`.",
            )
        })
    }
}

/// The zone's name.
impl Serialize for TimeZone {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for TimeZone {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::get(&String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn berlin() -> TimeZone {
        TimeZone::get("europe/berlin").unwrap()
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn names_are_known_stored_and_suggested() {
        assert_eq!(berlin().name(), "Europe/Berlin");
        assert_eq!(
            serde_json::to_string(&berlin()).unwrap(),
            "\"Europe/Berlin\""
        );
        let read: TimeZone = serde_json::from_str("\"Europe/Berlin\"").unwrap();
        assert_eq!(read, berlin());
        assert!(serde_json::from_str::<TimeZone>("\"Mars/Olympus\"").is_err());
        assert!(TimeZone::get("").is_err());
        assert_eq!(TimeZone::utc(), TimeZone::get("UTC").unwrap());

        assert_eq!(TimeZone::suggest("Berl")[0], "Europe/Berlin");
        assert_eq!(TimeZone::suggest("utc"), ["UTC"]);
        assert_eq!(TimeZone::suggest("europe").len(), 25);
        assert_eq!(TimeZone::suggest("").len(), 25);
        assert!(TimeZone::suggest("nowhere").is_empty());
    }

    #[test]
    fn a_time_of_day_is_the_next_one() {
        let next = |after: &str| berlin().next(2, 30, at(after)).unwrap();
        assert_eq!(next("2026-12-26T01:29:59Z"), at("2026-12-26T01:30:00Z"));
        assert_eq!(next("2026-12-26T01:30:00Z"), at("2026-12-27T01:30:00Z"));
        // 02:00 jumps to 03:00: the skipped time moves on by the gap.
        assert_eq!(next("2026-03-28T20:00:00Z"), at("2026-03-29T01:30:00Z"));
        // 03:00 goes back to 02:00: the first of the two, then the next day.
        assert_eq!(next("2026-10-24T20:00:00Z"), at("2026-10-25T00:30:00Z"));
        assert_eq!(next("2026-10-25T00:30:00Z"), at("2026-10-26T01:30:00Z"));
        assert_eq!(berlin().next(24, 0, at("2026-12-26T00:00:00Z")), None);
        assert_eq!(berlin().at(2027, 2, 30, 12, 0), None);
        assert_eq!(berlin().at(2027, 1, 1, 12, 60), None);
    }

    #[test]
    fn what_people_write_is_read() {
        let now = at("2027-01-31T19:00:00Z");
        for (text, expected) in [
            ("20:15", Some("2027-01-31T19:15:00Z")),
            (" 7:05 ", Some("2027-02-01T06:05:00Z")),
            ("2027-07-01 18:30", Some("2027-07-01T16:30:00Z")),
            ("2027-07-01T18:30", Some("2027-07-01T16:30:00Z")),
            ("27-07-01 18:30", None),
            ("2027-07-01", None),
            ("18", None),
            ("18:3", None),
            ("-1:30", None),
            ("", None),
        ] {
            assert_eq!(berlin().parse(text, now), expected.map(at), "{text}");
        }
    }

    #[test]
    fn a_moment_is_shown_as_there() {
        let local = berlin().local(at("2027-01-31T23:30:05Z"));
        assert_eq!((local.year, local.month, local.day), (2027, 2, 1));
        assert_eq!((local.hour, local.minute, local.second), (0, 30, 5));
        assert_eq!(local.weekday, Weekday::Monday);
        assert_eq!((local.weekday.number(), Weekday::Sunday.number()), (1, 7));
        assert_eq!(local.weekday.to_string(), "Monday");
    }
}
