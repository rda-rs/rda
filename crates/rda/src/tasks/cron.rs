//! [`Cron`]: a cron pattern in a time zone.

use std::fmt;
use std::sync::Arc;

use rda_base::time::Wall;
use rda_model::timestamp::Timestamp;

/// A cron pattern evaluated in an IANA time zone: the schedule of a task
/// that runs at fixed times of day (feature `cron`).
///
/// The pattern has five fields (minute, hour, day of month, month, day of
/// week) or six with seconds first, and accepts the usual extensions:
/// `L` (last day of the month or last weekday), `W` (nearest weekday),
/// `#` (`FRI#2`, the second Friday), names (`MON`, `JAN`) and the
/// `@daily` family.
///
/// Times are wall-clock times *in the zone*, so "09:00 every day" stays
/// at 09:00 when daylight saving time begins or ends:
///
/// - when a time falls into the gap of a spring-forward change (02:30 on
///   a night that jumps from 02:00 to 03:00), the run happens once, at
///   the first instant after the gap (03:00);
/// - when a time occurs twice in a fall-back change (02:30 on a night
///   that goes from 03:00 back to 02:00), the run happens once, at the
///   first of the two;
/// - interval patterns (`*/15 * * * *`) follow the real elapsed time: no
///   run is skipped or repeated around a change.
///
/// The zone is always explicit (`"UTC"` included): a server's local zone
/// is an accident of deployment.
///
/// # Examples
///
/// ```
/// use rda::tasks::Cron;
/// use rda::model::timestamp::Timestamp;
///
/// // Mondays at 09:00 in Berlin.
/// let cron = Cron::new("0 9 * * MON", "Europe/Berlin").unwrap();
/// let saturday = Timestamp::parse("2026-02-28T16:00:00Z").unwrap();
/// // Berlin is one hour ahead of UTC in winter.
/// let next = cron.next_after(saturday).unwrap();
/// assert_eq!(next.to_string(), "2026-03-02T08:00:00.000+00:00");
/// assert!(Cron::new("0 9 * * MON", "Mars/Olympus").is_err());
/// ```
#[derive(Clone)]
pub struct Cron {
    inner: Arc<Inner>,
}

/// The parsed schedule, shared by clones.
struct Inner {
    pattern: Box<str>,
    zone: Box<str>,
    cron: croner::Cron,
    tz: jiff::tz::TimeZone,
}

impl Cron {
    /// The schedule `pattern` in time zone `zone`, an IANA name such as
    /// `"Europe/Berlin"`, or `"UTC"`.
    ///
    /// # Errors
    ///
    /// [`CronError`] when the pattern does not parse or the zone is not
    /// known to the time zone database.
    pub fn new(pattern: &str, zone: &str) -> Result<Self, CronError> {
        let cron = croner::parser::CronParser::builder()
            .seconds(croner::parser::Seconds::Optional)
            .build()
            .parse(pattern)
            .map_err(|error| {
                CronError(format!("the cron pattern `{pattern}` is invalid: {error}"))
            })?;
        let tz = jiff::tz::TimeZone::get(zone).map_err(|error| {
            CronError(format!(
                "the time zone `{zone}` is unknown ({error}); use an IANA name such as \
                 `Europe/Berlin`, or `UTC`"
            ))
        })?;
        Ok(Self {
            inner: Arc::new(Inner {
                pattern: pattern.into(),
                zone: zone.into(),
                cron,
                tz,
            }),
        })
    }

    /// The pattern as given.
    pub fn pattern(&self) -> &str {
        &self.inner.pattern
    }

    /// The time zone's name as given.
    pub fn zone(&self) -> &str {
        &self.inner.zone
    }

    /// The first time after `after` that the pattern matches, or `None`
    /// when it never matches again (a pattern for a date that cannot
    /// come, such as February 30).
    pub fn next_after(&self, after: impl Into<Wall>) -> Option<Timestamp> {
        let start = jiff::Timestamp::from_millisecond(after.into().as_unix_millis())
            .ok()?
            .to_zoned_datetime(self.inner.tz.clone());
        let next = self.inner.cron.find_next_occurrence(&start, false).ok()?;
        Timestamp::from_unix_millis(next.timestamp().as_millisecond())
    }
}

impl PartialEq for Cron {
    fn eq(&self, other: &Self) -> bool {
        self.pattern() == other.pattern() && self.zone() == other.zone()
    }
}

impl Eq for Cron {}

impl fmt::Debug for Cron {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cron")
            .field("pattern", &self.pattern())
            .field("zone", &self.zone())
            .finish()
    }
}

/// The error of [`Cron::new`]: the pattern or the time zone is invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronError(String);

impl fmt::Display for CronError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CronError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unix milliseconds of an RFC 3339 time.
    fn at(text: &str) -> Wall {
        let stamp: jiff::Timestamp = text.parse().unwrap();
        Wall::from_unix_millis(stamp.as_millisecond())
    }

    fn next(cron: &Cron, after: &str) -> Wall {
        cron.next_after(at(after)).unwrap().to_wall()
    }

    #[test]
    fn patterns_and_zones_are_checked() {
        assert!(Cron::new("0 9 * * MON", "UTC").is_ok());
        assert!(
            Cron::new("*/10 * * * * *", "UTC").is_ok(),
            "seconds are optional"
        );
        let error = Cron::new("61 * * * *", "UTC").unwrap_err().to_string();
        assert!(error.contains("pattern"), "{error}");
        let error = Cron::new("0 9 * * *", "Local").unwrap_err().to_string();
        assert!(error.contains("IANA"), "{error}");
    }

    #[test]
    fn spring_forward_runs_a_skipped_time_once_after_the_gap() {
        // Berlin, 2026-03-29: 02:00 CET jumps to 03:00 CEST.
        let cron = Cron::new("30 2 * * *", "Europe/Berlin").unwrap();
        assert_eq!(
            next(&cron, "2026-03-28T23:00:00Z"),
            at("2026-03-29T01:00:00Z")
        );
        assert_eq!(
            next(&cron, "2026-03-29T01:00:00Z"),
            at("2026-03-30T00:30:00Z")
        );
        // New York, 2026-03-08: 02:00 EST jumps to 03:00 EDT.
        let cron = Cron::new("30 2 * * *", "America/New_York").unwrap();
        assert_eq!(
            next(&cron, "2026-03-08T05:00:00Z"),
            at("2026-03-08T07:00:00Z")
        );
    }

    #[test]
    fn fall_back_runs_a_repeated_time_once_at_its_first_occurrence() {
        // Berlin, 2026-10-25: 03:00 CEST goes back to 02:00 CET.
        let cron = Cron::new("30 2 * * *", "Europe/Berlin").unwrap();
        let first = next(&cron, "2026-10-24T23:00:00Z");
        assert_eq!(first, at("2026-10-25T00:30:00Z"), "02:30 CEST");
        assert_eq!(
            next(&cron, &rfc(first)),
            at("2026-10-26T01:30:00Z"),
            "not 02:30 CET again"
        );
        // Sydney (southern hemisphere), 2026-04-05: 03:00 AEDT back to 02:00 AEST.
        let cron = Cron::new("30 2 * * *", "Australia/Sydney").unwrap();
        let first = next(&cron, "2026-04-04T14:00:00Z");
        assert_eq!(first, at("2026-04-04T15:30:00Z"), "02:30 AEDT");
        assert_eq!(next(&cron, &rfc(first)), at("2026-04-05T16:30:00Z"));
    }

    #[test]
    fn intervals_follow_elapsed_time_across_a_change() {
        // Every 30 minutes through Berlin's fall-back hour: every real
        // half hour, the repeated hour included.
        let cron = Cron::new("*/30 * * * *", "Europe/Berlin").unwrap();
        let mut times = Vec::new();
        let mut cursor = at("2026-10-24T23:45:00Z");
        for _ in 0..6 {
            cursor = cron.next_after(cursor).unwrap().to_wall();
            times.push(rfc(cursor));
        }
        assert_eq!(
            times,
            [
                "2026-10-25T00:00:00Z",
                "2026-10-25T00:30:00Z",
                "2026-10-25T01:00:00Z",
                "2026-10-25T01:30:00Z",
                "2026-10-25T02:00:00Z",
                "2026-10-25T02:30:00Z",
            ]
        );
    }

    #[test]
    fn zones_without_daylight_saving_keep_their_offset() {
        let cron = Cron::new("0 9 * * *", "Asia/Tokyo").unwrap();
        assert_eq!(
            next(&cron, "2026-07-01T00:00:00Z"),
            at("2026-07-02T00:00:00Z")
        );
        assert_eq!(
            next(&cron, "2026-12-31T23:00:00Z"),
            at("2027-01-01T00:00:00Z")
        );
    }

    fn rfc(wall: Wall) -> String {
        jiff::Timestamp::from_millisecond(wall.as_unix_millis())
            .unwrap()
            .to_string()
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 200,
            failure_persistence: None,
            ..Default::default()
        })]

        #[test]
        fn a_daily_time_comes_once_on_every_local_day(
            minute in 0u8..60,
            hour in 0u8..24,
            // Around 2020 to 2035, from any instant.
            start in 1_577_836_800_000i64..2_051_222_400_000,
            // Zones that change by an hour or by half of one, in both
            // hemispheres, at night and at midnight.
            zone in proptest::sample::select(vec![
                "UTC",
                "Europe/Berlin",
                "America/New_York",
                "Australia/Sydney",
                "Australia/Lord_Howe",
                "America/Santiago",
                "Africa/Cairo",
                "Asia/Kathmandu",
            ]),
        ) {
            let cron = Cron::new(&format!("{minute} {hour} * * *"), zone).unwrap();
            let tz = jiff::tz::TimeZone::get(zone).unwrap();
            let day = |at: Wall| {
                jiff::Timestamp::from_millisecond(at.as_unix_millis())
                    .unwrap()
                    .to_zoned_datetime(tz.clone())
                    .date()
            };
            let mut last = cron
                .next_after(Wall::from_unix_millis(start))
                .unwrap()
                .to_wall();
            proptest::prop_assert!(last.as_unix_millis() > start);
            for _ in 0..400 {
                let next = cron.next_after(last).unwrap().to_wall();
                proptest::prop_assert_eq!(
                    day(next),
                    day(last).tomorrow().unwrap(),
                    "{} {:?} after {}", zone, rfc(next), rfc(last)
                );
                last = next;
            }
        }
    }
}
