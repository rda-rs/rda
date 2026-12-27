use rda_base::time::{hours, mins, secs};

use crate::{Cache, CachePolicy, CacheResource, MemberPolicy, Sweep, Sweeper};

fn sweepers(policy: CachePolicy) -> Vec<(Sweeper, std::time::Duration)> {
    Cache::with_policy(policy).sweepers()
}

#[test]
fn resource_switches_the_same_fields_as_the_shorthands() {
    for resource in CacheResource::ALL
        .iter()
        .copied()
        .filter(|resource| resource.is_optional())
    {
        let on = CachePolicy::default().resource(resource, true);
        let off = CachePolicy::default().resource(resource, false);
        let field = |policy: &CachePolicy| match resource {
            CacheResource::ThreadMembers => policy.thread_members,
            CacheResource::Members => format!("{:?}", policy.members) == "MemberPolicy(all)",
            CacheResource::Entitlements => policy.entitlements,
            CacheResource::Subscriptions => policy.subscriptions,
            CacheResource::SoundboardSounds => policy.soundboard_sounds,
            CacheResource::Emojis => policy.emojis,
            CacheResource::Stickers => policy.stickers,
            CacheResource::StageInstances => policy.stage_instances,
            CacheResource::ScheduledEvents => policy.scheduled_events,
            CacheResource::AutoModerationRules => policy.automod_rules,
            CacheResource::Integrations => policy.integrations,
            CacheResource::Presences => policy.presences,
            CacheResource::VoiceStates => policy.voice_states,
            CacheResource::Bans => policy.bans,
            CacheResource::Invites => policy.invites,
            CacheResource::DmChannels => policy.dm_channels,
            CacheResource::Messages => policy.messages.is_some(),
            other => unreachable!("{other} is always kept"),
        };
        assert!(field(&on), "{resource} on");
        assert!(!field(&off), "{resource} off");
    }
    assert!(CachePolicy::default().bans(true).bans);
    assert!(!CachePolicy::default().entitlements(false).entitlements);
}

#[test]
fn resource_on_keeps_a_message_policy_already_set() {
    let policy = CachePolicy::default()
        .messages(crate::Lru(5))
        .resource(CacheResource::Messages, true);
    assert_eq!(policy.messages.unwrap().channel_capacity(), 5);
    let policy = CachePolicy::default().resource(CacheResource::Messages, true);
    assert_eq!(
        policy.messages.unwrap().channel_capacity(),
        CacheResource::DEFAULT_MESSAGES
    );
    let policy = CachePolicy::default()
        .members(MemberPolicy::owner())
        .resource(CacheResource::Members, false);
    assert_eq!(format!("{:?}", policy.members), "MemberPolicy(own)");
}

#[test]
fn turning_on_an_always_kept_resource_does_nothing() {
    let policy = CachePolicy::default().resource(CacheResource::Channels, true);
    assert_eq!(sweepers(policy), Sweeper::defaults());
}

#[test]
#[should_panic(expected = "always keeps roles")]
fn an_always_kept_resource_cannot_be_turned_off() {
    let _ = CachePolicy::default().resource(CacheResource::Roles, false);
}

#[test]
fn sweep_changes_interval_and_lifetime() {
    let policy = CachePolicy::default()
        .sweep(
            CacheResource::Threads,
            Sweep::every(mins(5)).older_than(hours(2)),
        )
        .sweep(CacheResource::Members, Sweep::every(mins(1)));
    let sweepers = sweepers(policy);
    assert_eq!(
        sweepers[0],
        (
            Sweeper::ArchivedThreads {
                older_than: hours(2)
            },
            mins(5)
        )
    );
    assert!(sweepers.contains(&(Sweeper::Members, mins(1))));
    // The others keep their defaults.
    assert!(sweepers.contains(&(Sweeper::UnusedUsers, mins(10))));
}

#[test]
fn sweep_off_removes_a_sweeper_and_a_later_call_wins() {
    let policy = CachePolicy::default().sweep(CacheResource::Threads, Sweep::off());
    assert!(
        !sweepers(policy)
            .iter()
            .any(|(sweeper, _)| sweeper.resource() == CacheResource::Threads)
    );
    let policy = CachePolicy::default()
        .sweep(CacheResource::Subscriptions, Sweep::off())
        .sweep(CacheResource::Entitlements, Sweep::every(mins(3)));
    assert!(sweepers(policy).contains(&(Sweeper::ExpiredEntitlements, mins(3))));
}

#[test]
fn sweep_of_an_optional_resource_needs_the_resource() {
    let sweep = Sweep::every(mins(2)).older_than(mins(30));
    let off = CachePolicy::default().sweep(CacheResource::DmChannels, sweep);
    assert!(
        !sweepers(off)
            .iter()
            .any(|(sweeper, _)| sweeper.resource() == CacheResource::DmChannels)
    );
    let on = CachePolicy::default()
        .dm_channels(true)
        .sweep(CacheResource::DmChannels, sweep);
    assert!(sweepers(on).contains(&(Sweeper::IdleDmChannels { idle_for: mins(30) }, mins(2))));
}

#[test]
fn every_clamps_a_tiny_interval() {
    assert_eq!(
        Sweep::every(std::time::Duration::ZERO).interval(),
        Some(secs(1))
    );
}

#[test]
#[should_panic(expected = "have no sweeper")]
fn sweep_of_a_resource_without_a_sweeper_panics() {
    let _ = CachePolicy::default().sweep(CacheResource::Roles, Sweep::every(mins(1)));
}

#[test]
#[should_panic(expected = "does not remove by age")]
fn a_lifetime_for_a_sweeper_without_ages_panics() {
    let _ = CachePolicy::default().sweep(
        CacheResource::Invites,
        Sweep::every(mins(1)).older_than(hours(1)),
    );
}

#[test]
fn every_sweeper_maps_back_to_its_resource() {
    for &resource in CacheResource::ALL {
        if let Some(sweeper) = resource.sweeper() {
            let back = sweeper.resource();
            assert!(
                back == resource
                    || (resource == CacheResource::Subscriptions
                        && back == CacheResource::Entitlements),
                "{resource}"
            );
        }
    }
    for (sweeper, _) in Sweeper::defaults() {
        assert_eq!(sweeper.resource().sweeper(), Some(sweeper));
    }
}

#[test]
fn required_intents_follow_the_enabled_resources() {
    use rda_model::gateway::Intents;

    // Resources on by default add nothing beyond GUILDS.
    assert_eq!(CachePolicy::default().required_intents(), Intents::GUILDS);
    let policy = CachePolicy::default()
        .resource(CacheResource::Invites, true)
        .resource(CacheResource::AutoModerationRules, true)
        .resource(CacheResource::SoundboardSounds, true)
        .resource(CacheResource::Integrations, true)
        .dm_channels(true)
        .messages(crate::Lru(10));
    assert_eq!(
        policy.required_intents(),
        Intents::GUILDS
            | Intents::GUILD_INVITES
            | Intents::AUTO_MODERATION_CONFIGURATION
            | Intents::GUILD_EXPRESSIONS
            | Intents::GUILD_INTEGRATIONS
            | Intents::GUILD_MESSAGES
            | Intents::DIRECT_MESSAGES
    );
    assert!(!policy.required_intents().intersects(Intents::PRIVILEGED));

    // Members in voice come with voice states; others need GUILD_MEMBERS.
    let voice = CachePolicy::default().members(MemberPolicy::voice());
    assert_eq!(
        voice.required_intents(),
        Intents::GUILDS | Intents::GUILD_VOICE_STATES
    );
    for members in [
        MemberPolicy::all(),
        MemberPolicy::owner(),
        MemberPolicy::voice().and(MemberPolicy::filter(|_| true)),
    ] {
        let policy = CachePolicy::default().members(members);
        assert!(policy.required_intents().contains(Intents::GUILD_MEMBERS));
    }
    let privileged = CachePolicy::default()
        .presences(true)
        .thread_members(true)
        .required_intents();
    assert_eq!(
        privileged,
        Intents::GUILDS | Intents::GUILD_PRESENCES | Intents::GUILD_MEMBERS
    );
}

#[test]
fn a_policy_that_keeps_every_member_has_no_member_sweeper() {
    let sweeps_members = |policy| {
        sweepers(policy)
            .iter()
            .any(|(sweeper, _)| *sweeper == Sweeper::Members)
    };
    assert!(sweeps_members(CachePolicy::default()));
    assert!(sweeps_members(
        CachePolicy::default().members(MemberPolicy::voice())
    ));
    // Nothing for it to remove, and every member to look at.
    for all in [
        MemberPolicy::all(),
        MemberPolicy::owner().or(MemberPolicy::all()),
        MemberPolicy::all().and(MemberPolicy::all()),
    ] {
        assert!(!sweeps_members(CachePolicy::default().members(all)));
    }
}
