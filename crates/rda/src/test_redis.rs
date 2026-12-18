//! Support for the tests that run against a real Redis server
//! (`RDA_TEST_REDIS_URL`): a key prefix of their own and removing what
//! they wrote, so repeated runs do not fill the test database.

/// A key prefix for `test` unique to this run, under `rda-test:`.
pub(crate) fn prefix(test: &str) -> String {
    #[allow(clippy::disallowed_methods, reason = "a unique key prefix per run")]
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("rda-test:{test}:{}:{nanos}:", std::process::id())
}

/// Deletes every key under `prefix` on the Redis server at `url`.
///
/// # Panics
///
/// If Redis cannot be reached or refuses a command.
pub(crate) async fn delete_keys(url: &str, prefix: &str) {
    let client = redis::Client::open(url).expect("a valid Redis URL");
    let mut connection = client
        .get_multiplexed_async_connection()
        .await
        .expect("Redis answers");
    let mut cursor = 0_u64;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(format!("{prefix}*"))
            .arg("COUNT")
            .arg(1000)
            .query_async(&mut connection)
            .await
            .expect("SCAN works");
        if !keys.is_empty() {
            let _: u64 = redis::cmd("UNLINK")
                .arg(keys)
                .query_async(&mut connection)
                .await
                .expect("UNLINK works");
        }
        if next == 0 {
            break;
        }
        cursor = next;
    }
}
