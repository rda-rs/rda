//! Signing requests with AWS Signature Version 4, and the dates of S3.

// aws: AmazonS3/latest/developerguide/sig-v4-header-based-auth.html,
// "Signature Calculations for the Authorization Header: Transferring Payload
// in a Single Chunk".

use std::fmt::Write as _;
use std::time::Duration;

use rda_base::time::Wall;
use rda_rt::crypto::{hmac_sha256, sha256};

/// Who signs, and for which region.
pub(super) struct Signer {
    pub(super) access_key: Box<str>,
    pub(super) secret_key: Box<str>,
    pub(super) region: Box<str>,
}

/// What a signature covers.
pub(super) struct Signed<'a> {
    pub(super) method: &'a str,
    /// The path as it is sent, percent-encoded.
    pub(super) path: &'a str,
    /// The query as [`query`] writes it.
    pub(super) query: &'a str,
    /// Names in lower case with their values, sorted by name; `host` and
    /// every `x-amz-` header must be among them.
    pub(super) headers: &'a [(&'a str, &'a str)],
    /// The hash of the body, as in `x-amz-content-sha256`.
    pub(super) body_hash: &'a str,
}

impl Signer {
    /// The `Authorization` header of `request`, sent at `time` (as
    /// [`timestamp`] writes it).
    pub(super) fn authorization(&self, request: &Signed<'_>, time: &str) -> String {
        let names: Vec<&str> = request.headers.iter().map(|(name, _)| *name).collect();
        let names = names.join(";");
        let mut canonical = format!("{}\n{}\n{}\n", request.method, request.path, request.query);
        for (name, value) in request.headers {
            let _ = writeln!(canonical, "{name}:{}", value.trim());
        }
        let _ = write!(canonical, "\n{names}\n{}", request.body_hash);

        let day = time.get(..8).unwrap_or(time);
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let canonical_hash = hex(&sha256(canonical.as_bytes()));
        let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{canonical_hash}");
        let mut key = hmac_sha256(
            format!("AWS4{}", self.secret_key).as_bytes(),
            day.as_bytes(),
        );
        for part in [&*self.region, "s3", "aws4_request"] {
            key = hmac_sha256(&key, part.as_bytes());
        }
        let signature = hex(&hmac_sha256(&key, text.as_bytes()));
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={names},Signature={signature}",
            self.access_key
        )
    }
}

/// Lower-case hexadecimal digits.
pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Percent-encodes everything but letters, digits and `-._~`, and `/` when
/// `slashes` are kept, as in a path.
pub(super) fn encode(text: &str, slashes: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || (slashes && byte == b'/') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The query of `pairs` in the form that is signed: encoded, sorted by name,
/// and with `=` also after a name without a value.
pub(super) fn query(pairs: &[(&str, &str)]) -> String {
    let mut pairs: Vec<String> = pairs
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name, false), encode(value, false)))
        .collect();
    pairs.sort_unstable();
    pairs.join("&")
}

/// `time` as S3 wants it in `x-amz-date`: `20130524T000000Z`.
pub(super) fn timestamp(time: Wall) -> String {
    let seconds = time.as_unix_millis().div_euclid(1000);
    let (days, seconds) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // The days since 0000-03-01, in eras of 400 years: every one has the same
    // length, and a leap day is the last day of its year.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// The time of year, month, day, hour, minute and second; `None` when one of
/// them is out of range.
fn time([year, month, day, hour, minute, second]: [i64; 6]) -> Option<Wall> {
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    // As in `timestamp`, with March as the first month.
    let year = year - i64::from(month <= 2);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = (year % 400) * 365 + (year % 400) / 4 - (year % 400) / 100 + day_of_year;
    let days = year / 400 * 146_097 + day_of_era - 719_468;
    let seconds = ((days * 24 + hour) * 60 + minute) * 60 + second;
    let seconds = Duration::from_secs(u64::try_from(seconds).ok()?);
    Some(Wall::from_unix_millis(0).saturating_add(seconds))
}

/// Reads the date of a header, such as `Fri, 24 May 2013 00:00:00 GMT`.
// RFC 9110, section 5.6.7: IMF-fixdate.
pub(super) fn parse_header_date(text: &str) -> Option<Wall> {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let mut parts = text.trim().strip_suffix(" GMT")?.split([' ', ':']).skip(1);
    let day = parts.next()?.parse().ok()?;
    let name = parts.next().filter(|name| name.len() == 3)?;
    let at = MONTHS.find(name).filter(|at| at % 3 == 0)?;
    let month = i64::try_from(at).ok()? / 3 + 1;
    let mut number = || parts.next()?.parse().ok();
    time([number()?, month, day, number()?, number()?, number()?])
}

/// Reads the date of a listing, such as `2013-05-24T00:00:00.000Z`, without
/// the fraction: a header has none, and both must give the same time.
pub(super) fn parse_list_date(text: &str) -> Option<Wall> {
    let text = text.trim().strip_suffix('Z')?;
    let mut parts = text.split(['-', 'T', ':', '.']);
    let mut number = || parts.next()?.parse().ok();
    time([
        number()?,
        number()?,
        number()?,
        number()?,
        number()?,
        number()?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hash of an empty body.
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const DATE: &str = "20130524T000000Z";
    const HOST: (&str, &str) = ("host", "examplebucket.s3.amazonaws.com");

    fn signature(request: &Signed<'_>) -> String {
        let signer = Signer {
            access_key: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            region: "us-east-1".into(),
        };
        signer.authorization(request, DATE)
    }

    // The four examples of the page named at the top.
    #[test]
    fn the_signatures_are_those_of_the_documentation() {
        let get = |path, query, range: Option<&'static str>| {
            let mut headers = vec![HOST];
            headers.extend(range.map(|range| ("range", range)));
            headers.extend([("x-amz-content-sha256", EMPTY), ("x-amz-date", DATE)]);
            signature(&Signed {
                method: "GET",
                path,
                query,
                headers: &headers,
                body_hash: EMPTY,
            })
        };
        assert_eq!(
            get("/test.txt", "", Some("bytes=0-9")),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        let lifecycle = query(&[("lifecycle", "")]);
        assert!(
            get("/", &lifecycle, None)
                .ends_with("=fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543")
        );
        let list = query(&[("prefix", "J"), ("max-keys", "2")]);
        assert!(
            get("/", &list, None)
                .ends_with("=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7")
        );

        let body_hash = hex(&sha256(b"Welcome to Amazon S3."));
        let put = signature(&Signed {
            method: "PUT",
            path: &encode("/test$file.text", true),
            query: "",
            headers: &[
                ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                HOST,
                ("x-amz-content-sha256", &body_hash),
                ("x-amz-date", DATE),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ],
            body_hash: &body_hash,
        });
        assert!(
            put.ends_with("=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"),
            "{put}"
        );
    }

    #[test]
    fn texts_are_encoded_byte_by_byte() {
        assert_eq!(encode("a b/c+%~\u{e9}", true), "a%20b/c%2B%25~%C3%A9");
        assert_eq!(encode("a/b", false), "a%2Fb");
        // Sorted after encoding, with `=` in any case.
        assert_eq!(query(&[("b", "x y"), ("a", "")]), "a=&b=x%20y");
    }

    #[test]
    fn dates_are_written_and_read() {
        for (seconds, written, header, listed) in [
            (
                0,
                "19700101T000000Z",
                "Thu, 01 Jan 1970 00:00:00 GMT",
                "1970-01-01T00:00:00.000Z",
            ),
            (
                951_827_696,
                "20000229T123456Z",
                "Tue, 29 Feb 2000 12:34:56 GMT",
                "2000-02-29T12:34:56.789Z",
            ),
            (
                1_369_353_600,
                DATE,
                "Fri, 24 May 2013 00:00:00 GMT",
                "2013-05-24T00:00:00Z",
            ),
            (
                4_107_542_399,
                "21000228T235959Z",
                "Sun, 28 Feb 2100 23:59:59 GMT",
                "2100-02-28T23:59:59.000Z",
            ),
        ] {
            let time = Wall::from_unix_millis(seconds * 1000);
            assert_eq!(timestamp(time), written);
            assert_eq!(parse_header_date(header), Some(time), "{header}");
            assert_eq!(parse_list_date(listed), Some(time), "{listed}");
        }
        for bad in [
            "",
            "GMT",
            "Fri, 24 anF 2013 00:00:00 GMT",
            "Fri, 24 May 2013 24:00:00 GMT",
        ] {
            assert_eq!(parse_header_date(bad), None, "{bad}");
        }
        for bad in ["", "Z", "2013-05-24", "2013-13-24T00:00:00Z"] {
            assert_eq!(parse_list_date(bad), None, "{bad}");
        }
    }
}
