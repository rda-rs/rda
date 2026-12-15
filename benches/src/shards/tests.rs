use super::*;

fn small() -> Config {
    Config {
        max_concurrency: 4,
        ..Config::new(64)
    }
}

#[test]
fn every_scenario_recovers_without_breaking_an_invariant() {
    let report = run(&small());
    assert_eq!(report.violations(), Vec::<String>::new(), "{report:#?}");
    let names: Vec<_> = report.scenarios.iter().map(|r| r.scenario.name()).collect();
    assert_eq!(
        names,
        [
            "cold start",
            "reconnect storm",
            "zombie connections",
            "invalid sessions",
            "discord outage"
        ]
    );
    let [cold, storm, zombies, invalid, outage] = &report.scenarios[..] else {
        unreachable!();
    };
    // 16 shards per bucket identify 5 s apart.
    assert_eq!(cold.identifies, 64);
    assert!(cold.recovery.unwrap() >= Duration::from_secs(75));
    // A storm and zombies are resumed: no session start is spent.
    assert_eq!((storm.identifies, storm.resumes), (0, 64));
    assert_eq!(zombies.identifies, 0);
    assert!(zombies.hit > 0 && zombies.resumes >= u64::from(zombies.hit));
    assert!(invalid.identifies >= u64::from(invalid.hit));
    assert!(outage.identifies > 0, "lost sessions identify again");
    assert!(report.counters.lost > 0 && report.counters.processed > 0);
    assert_eq!(u64::from(report.discord_starts), report.counters.identifies);
}

#[test]
fn the_same_seed_gives_the_same_run() {
    let config = Config {
        shards: 24,
        ..small()
    };
    let first = run(&config);
    let second = run(&config);
    assert_eq!(first.scenarios, second.scenarios);
    assert_eq!(first.counters, second.counters);
    assert_eq!(first.simulated, second.simulated);
    let other = run(&Config { seed: 7, ..config });
    assert_ne!(first.counters, other.counters, "another seed differs");
}

#[test]
fn a_mass_identify_stops_at_the_session_start_reserve() {
    // 40 starts for the cold start, 10 left; the reserve is 5.
    let config = Config {
        shards: 40,
        start_limit: Some(50),
        scenarios: vec![Scenario::InvalidSessions {
            per_mille: 500,
            rejected_per_mille: 0,
        }],
        ..small()
    };
    let report = run(&config);
    assert_eq!(report.counters.start_limit_breaches, 0);
    assert!(report.discord_starts <= 50);
    assert!(report.counters.refused_starts > 0);
    assert!(!report.stopped.is_empty());
    assert!(
        report
            .stopped
            .iter()
            .all(|(_, reason)| reason.starts_with("SessionStartsExhausted"))
    );
    // The shards that could not identify are reported, not hidden.
    assert!(!report.violations().is_empty());
}
