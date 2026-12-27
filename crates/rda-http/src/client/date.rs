//! The `Date` header of Discord's responses: [`ServerDate`].

use rda_base::time::{Mono, Wall};
use rda_model::timestamp::Timestamp;

/// The time by Discord's clock that its latest response carried in the
/// `Date` header, and when that response arrived: what
/// [`Http::server_date`](super::Http::server_date) returns.
///
/// The header has a resolution of one second and is cut down, not rounded,
/// so Discord's clock read between `date` and `date` plus one second when
/// the response was made. Compared with the local wall time at `received`,
/// it shows how far the local clock is off, to within a second plus the
/// response's travel time: coarse, but independent of the event IDs the
/// finer clock skew estimate is based on, so it serves as a cross-check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerDate {
    /// When the response arrived.
    pub received: Mono,
    /// The time in its `Date` header.
    pub date: Wall,
}

/// Reads an HTTP date in the preferred format, such as
/// `Sun, 06 Nov 1994 08:49:37 GMT`; `None` for anything else, including
/// the obsolete formats servers no longer send.
// RFC 9110, section 5.6.7 (Date/Time Formats): IMF-fixdate.
pub(crate) fn parse(value: &str) -> Option<Wall> {
    let mut parts = value.split_ascii_whitespace();
    let _weekday = parts.next().filter(|day| day.ends_with(','))?;
    let day = parts.next().filter(|day| day.len() == 2)?;
    let month = match parts.next()? {
        "Jan" => b"01",
        "Feb" => b"02",
        "Mar" => b"03",
        "Apr" => b"04",
        "May" => b"05",
        "Jun" => b"06",
        "Jul" => b"07",
        "Aug" => b"08",
        "Sep" => b"09",
        "Oct" => b"10",
        "Nov" => b"11",
        "Dec" => b"12",
        _ => return None,
    };
    let year = parts.next().filter(|year| year.len() == 4)?;
    let time = parts.next().filter(|time| time.len() == 8)?;
    if parts.next() != Some("GMT") || parts.next().is_some() {
        return None;
    }
    // Every response has the header, so its parts are put in place without
    // formatting. The RFC 3339 parser checks the digits and the ranges.
    let mut text = *b"yyyy-mm-ddThh:mm:ssZ";
    text[..4].copy_from_slice(year.as_bytes());
    text[5..7].copy_from_slice(month);
    text[8..10].copy_from_slice(day.as_bytes());
    text[11..19].copy_from_slice(time.as_bytes());
    let text = std::str::from_utf8(&text).ok()?;
    Timestamp::parse(text).ok().map(Timestamp::to_wall)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imf_fixdates_are_read_and_other_shapes_refused() {
        assert_eq!(
            parse("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Wall::from_unix_millis(784_111_777_000))
        );
        for bad in [
            "",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
            "Sun, 06 Nov 1994 08:49:37 UTC",
            "Sun, 6 Nov 1994 08:49:37 GMT",
            "Sun, 06 Foo 1994 08:49:37 GMT",
            "Sun, 31 Feb 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 08:49:37 GMT extra",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
