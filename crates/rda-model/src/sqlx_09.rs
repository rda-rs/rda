//! The types of this crate in queries of sqlx 0.9 (feature `sqlx-09`).
//!
//! - An [`Id`] is a `BIGINT`, by its 64 bits ([`Id::to_i64`]), in every
//!   database sqlx knows.
//! - [`Permissions`] are a `BIGINT` likewise ([`Permissions::to_i64`]).
//! - A [`Timestamp`] is a `TIMESTAMPTZ`, in PostgreSQL only. Other databases
//!   have no such type that everybody agrees on: store
//!   [`Timestamp::as_unix_millis`] there.
//!
//! In PostgreSQL a list of each is an array, for `= ANY($1)` and `UNNEST`.

use sqlx::database::Database;
use sqlx::decode::Decode;
use sqlx::encode::{Encode, IsNull};
use sqlx::error::BoxDynError;
use sqlx::postgres::{
    PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres,
};
use sqlx::types::Type;

use crate::id::Id;
use crate::permissions::Permissions;
use crate::timestamp::Timestamp;

/// The ID as a `BIGINT` (feature `sqlx-09`). Zero, which is no ID, is an
/// error when it is read.
impl<DB: Database, M> Type<DB> for Id<M>
where
    i64: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <i64 as Type<DB>>::type_info()
    }

    fn compatible(info: &DB::TypeInfo) -> bool {
        <i64 as Type<DB>>::compatible(info)
    }
}

impl<'q, DB: Database, M> Encode<'q, DB> for Id<M>
where
    i64: Encode<'q, DB>,
{
    fn encode_by_ref(
        &self,
        buffer: &mut <DB as Database>::ArgumentBuffer,
    ) -> Result<IsNull, BoxDynError> {
        Encode::<DB>::encode(self.to_i64(), buffer)
    }

    fn produces(&self) -> Option<DB::TypeInfo> {
        Encode::<DB>::produces(&self.to_i64())
    }

    fn size_hint(&self) -> usize {
        Encode::<DB>::size_hint(&self.to_i64())
    }
}

impl<'r, DB: Database, M> Decode<'r, DB> for Id<M>
where
    i64: Decode<'r, DB>,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        let number = <i64 as Decode<DB>>::decode(value)?;
        Self::from_i64(number).ok_or_else(|| "0 is not a Discord ID".into())
    }
}

impl<M> PgHasArrayType for Id<M> {
    fn array_type_info() -> PgTypeInfo {
        <i64 as PgHasArrayType>::array_type_info()
    }
}

/// The permissions as a `BIGINT` (feature `sqlx-09`). A permission above the
/// 64th bit, which Discord does not have yet, is an error when it is written.
impl<DB: Database> Type<DB> for Permissions
where
    i64: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <i64 as Type<DB>>::type_info()
    }

    fn compatible(info: &DB::TypeInfo) -> bool {
        <i64 as Type<DB>>::compatible(info)
    }
}

impl<'q, DB: Database> Encode<'q, DB> for Permissions
where
    i64: Encode<'q, DB>,
{
    fn encode_by_ref(
        &self,
        buffer: &mut <DB as Database>::ArgumentBuffer,
    ) -> Result<IsNull, BoxDynError> {
        let bits = self
            .to_i64()
            .ok_or("these permissions need more than 64 bits, store them as text")?;
        Encode::<DB>::encode(bits, buffer)
    }

    fn size_hint(&self) -> usize {
        size_of::<i64>()
    }
}

impl<'r, DB: Database> Decode<'r, DB> for Permissions
where
    i64: Decode<'r, DB>,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(Self::from_i64(<i64 as Decode<DB>>::decode(value)?))
    }
}

impl PgHasArrayType for Permissions {
    fn array_type_info() -> PgTypeInfo {
        <i64 as PgHasArrayType>::array_type_info()
    }
}

/// 2000-01-01T00:00:00Z, from which PostgreSQL counts, in Unix milliseconds.
const POSTGRES_EPOCH_MILLIS: i64 = 946_684_800_000;

/// The time as a `TIMESTAMPTZ` (feature `sqlx-09`). A time in the database
/// that is finer than a millisecond is cut to one; `infinity` and years
/// after 9999 are an error when they are read.
impl Type<Postgres> for Timestamp {
    fn type_info() -> PgTypeInfo {
        // The name every PostgreSQL has built in; it is known without a
        // query.
        PgTypeInfo::with_name("TIMESTAMPTZ")
    }
}

impl PgHasArrayType for Timestamp {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::array_of("TIMESTAMPTZ")
    }
}

impl Encode<'_, Postgres> for Timestamp {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // PostgreSQL's binary form: microseconds since its epoch. A
        // timestamp is before the year 10000, so nothing overflows.
        let micros = (self.as_unix_millis() - POSTGRES_EPOCH_MILLIS) * 1000;
        Encode::<Postgres>::encode(micros, buffer)
    }

    fn size_hint(&self) -> usize {
        size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for Timestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => {
                let micros = <i64 as Decode<Postgres>>::decode(value)?;
                from_postgres_micros(micros)
                    .ok_or_else(|| "the time in the database is out of range".into())
            }
            PgValueFormat::Text => Ok(from_postgres_text(value.as_str()?)?),
        }
    }
}

/// The time `micros` microseconds after PostgreSQL's epoch. `infinity` and
/// `-infinity` are the largest and the smallest number.
fn from_postgres_micros(micros: i64) -> Option<Timestamp> {
    let millis = micros.div_euclid(1000).checked_add(POSTGRES_EPOCH_MILLIS)?;
    Timestamp::from_unix_millis(millis)
}

/// A time as PostgreSQL writes it in the ISO style:
/// `2024-01-02 03:04:05.678+00`, the minutes of the offset only where they
/// are not zero.
fn from_postgres_text(text: &str) -> Result<Timestamp, crate::timestamp::ParseTimestampError> {
    let mut iso = text.replacen(' ', "T", 1);
    let time = iso.find('T').unwrap_or(0);
    if let Some(sign) = iso[time..].find(['+', '-'])
        && iso.len() - time - sign == "+00".len()
    {
        iso.push_str(":00");
    }
    Timestamp::parse(&iso)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::UserId;

    /// What a value is on the wire.
    fn bytes<T: for<'q> Encode<'q, Postgres>>(value: T) -> Vec<u8> {
        let mut buffer = PgArgumentBuffer::default();
        assert!(!value.encode_by_ref(&mut buffer).unwrap().is_null());
        assert_eq!(buffer.len(), value.size_hint());
        buffer.to_vec()
    }

    #[test]
    fn values_are_written_as_their_64_bits() {
        let id = UserId::new(u64::MAX).unwrap();
        assert_eq!(bytes(id), (-1i64).to_be_bytes());
        let permissions = Permissions::VIEW_CHANNEL | Permissions::BYPASS_SLOWMODE;
        assert_eq!(bytes(permissions), (0x400i64 | 1 << 52).to_be_bytes());
        let epoch = Timestamp::parse("2000-01-01T00:00:00.001Z").unwrap();
        assert_eq!(bytes(epoch), 1000i64.to_be_bytes());

        let mut buffer = PgArgumentBuffer::default();
        let future = Permissions::from_bits_retain(1 << 64);
        assert!(Encode::<Postgres>::encode_by_ref(&future, &mut buffer).is_err());
    }

    #[test]
    fn times_are_counted_from_the_epoch_of_postgres() {
        for text in [
            "1999-12-31T23:59:59.999Z",
            "2000-01-01T00:00:00Z",
            "2024-02-29T12:30:00.123Z",
            "9999-12-31T23:59:59.999Z",
        ] {
            let time = Timestamp::parse(text).unwrap();
            let micros = (time.as_unix_millis() - POSTGRES_EPOCH_MILLIS) * 1000;
            assert_eq!(from_postgres_micros(micros), Some(time), "{text}");
            assert_eq!(from_postgres_micros(micros + 999), Some(time), "{text}");
        }
        assert_eq!(from_postgres_micros(i64::MAX), None);
        assert_eq!(from_postgres_micros(i64::MIN), None);
    }

    #[test]
    fn the_text_of_postgres_is_a_time() {
        let time = Timestamp::parse("2024-01-02T03:04:05.678Z").unwrap();
        for text in [
            "2024-01-02 03:04:05.678+00",
            "2024-01-02 03:04:05.678912+00",
            "2024-01-02 04:04:05.678+01",
            "2024-01-01 23:34:05.678-03:30",
        ] {
            assert_eq!(from_postgres_text(text), Ok(time), "{text}");
        }
        assert!(from_postgres_text("infinity").is_err());
        assert!(from_postgres_text("").is_err());
    }

    #[test]
    fn types_are_those_of_the_columns() {
        type Db = Postgres;
        let id = <UserId as Type<Db>>::type_info();
        assert_eq!(id, <i64 as Type<Db>>::type_info());
        assert_eq!(<Permissions as Type<Db>>::type_info(), id);
        let time = <Timestamp as Type<Db>>::type_info();
        assert_eq!(time.to_string(), "TIMESTAMPTZ");
        assert!(!<UserId as Type<Db>>::compatible(&time));
    }
}
