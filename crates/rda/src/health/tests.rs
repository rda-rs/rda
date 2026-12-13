use super::*;

#[test]
fn states_and_reasons_have_names() {
    assert_eq!(
        HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY).to_string(),
        "degraded (shards_not_ready)"
    );
    assert_eq!(DegradedReasons::empty().to_string(), "none");
    assert_eq!(
        ShardReadiness::Loading { pending_guilds: 3 }.to_string(),
        "loading (3 guilds pending)"
    );
    assert_eq!(
        ShardReadiness::Loading { pending_guilds: 3 }.name(),
        "loading"
    );
}
