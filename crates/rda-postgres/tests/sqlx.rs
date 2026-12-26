//! The types of `rda-model` in queries of sqlx (feature `sqlx-09`), against a
//! real PostgreSQL. Skipped without `RDA_TEST_POSTGRES_URL`.

use rda_model::id::{GuildId, UserId};
use rda_model::permissions::Permissions;
use rda_model::timestamp::Timestamp;
use sqlx::Connection;
use sqlx::postgres::PgConnection;

async fn connect() -> Option<PgConnection> {
    let url = std::env::var("RDA_TEST_POSTGRES_URL").ok()?;
    Some(PgConnection::connect(&url).await.unwrap())
}

#[tokio::test]
async fn values_go_into_the_database_and_back() {
    let Some(mut db) = connect().await else {
        return;
    };
    sqlx::query(
        "CREATE TEMPORARY TABLE bans (user_id BIGINT, guild_id BIGINT, allowed BIGINT, until TIMESTAMPTZ)",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let user = UserId::new(80351110224678912).unwrap();
    let allowed = Permissions::BAN_MEMBERS | Permissions::BYPASS_SLOWMODE;
    let until = Timestamp::parse("2030-02-28T23:59:59.250Z").unwrap();
    sqlx::query("INSERT INTO bans VALUES ($1, $2, $3, $4), ($5, NULL, 0, NULL)")
        .bind(user)
        .bind(GuildId::new(1))
        .bind(allowed)
        .bind(until)
        .bind(UserId::new(u64::MAX).unwrap())
        .execute(&mut db)
        .await
        .unwrap();

    type Row = (UserId, Option<GuildId>, Permissions, Option<Timestamp>);
    let rows: Vec<Row> = sqlx::query_as("SELECT * FROM bans ORDER BY guild_id NULLS LAST")
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert_eq!(rows[0], (user, GuildId::new(1), allowed, Some(until)));
    assert_eq!(rows[1].0.get(), u64::MAX);
    assert_eq!((rows[1].1, rows[1].3), (None, None));

    // Lists are arrays, and the database compares times itself.
    let found: Vec<UserId> =
        sqlx::query_scalar("SELECT user_id FROM bans WHERE user_id = ANY($1) AND until > $2")
            .bind(vec![user, UserId::new(2).unwrap()])
            .bind(Timestamp::parse("2030-02-28T23:59:59.249Z").unwrap())
            .fetch_all(&mut db)
            .await
            .unwrap();
    assert_eq!(found, [user]);
    let times: Vec<Timestamp> = sqlx::query_scalar("SELECT UNNEST($1)")
        .bind(vec![until])
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert_eq!(times, [until]);
}

#[tokio::test]
async fn a_value_that_is_none_of_ours_is_an_error() {
    let Some(mut db) = connect().await else {
        return;
    };
    let zero = sqlx::query_scalar::<_, UserId>("SELECT 0::BIGINT");
    let error = zero.fetch_one(&mut db).await.unwrap_err();
    assert!(error.to_string().contains("not a Discord ID"), "{error}");
    let forever = sqlx::query_scalar::<_, Timestamp>("SELECT 'infinity'::TIMESTAMPTZ");
    let error = forever.fetch_one(&mut db).await.unwrap_err();
    assert!(error.to_string().contains("out of range"), "{error}");
    let text = sqlx::query_scalar::<_, UserId>("SELECT '1'");
    assert!(text.fetch_one(&mut db).await.is_err());
}
