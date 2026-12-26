//! The typed sets of the `flags` fields.

use rda_model::flags::{
    ApplicationFlags, ContentScanFlags, MemberFlags, UnfurledMediaFlags, UserFlags,
};

#[test]
fn sets_keep_unknown_bits_and_convert_both_ways() {
    let flags = MemberFlags::from(1 | 1 << 40);
    assert!(flags.contains(MemberFlags::DID_REJOIN));
    assert!(!flags.contains(MemberFlags::IS_GUEST));
    assert_eq!(i64::from(flags), 1 | 1 << 40);
    assert_eq!(i64::from(UserFlags::from(-1)), -1);
}

#[test]
fn application_flags_have_the_bits_above_30() {
    let application = |flags: &str| -> rda_model::gateway::ReadyApplication {
        serde_json::from_str(&format!(r#"{{"id": "1", {flags}}}"#)).unwrap()
    };
    let both = application(r#""flags": 8192, "flags_new": "4294975488""#).all_flags();
    assert!(both.contains(ApplicationFlags::GATEWAY_PRESENCE_LIMITED));
    assert_eq!(both.bits(), 1 << 32 | 1 << 13);
    let old = application(r#""flags": 8192"#).all_flags();
    assert_eq!(old, ApplicationFlags::GATEWAY_PRESENCE_LIMITED);
    let bad = application(r#""flags": 8192, "flags_new": "many""#).all_flags();
    assert_eq!(bad, old);

    let partial: rda_model::guild::IntegrationApplication = serde_json::from_str(
        r#"{"id": "1", "name": "a", "icon": null, "description": "",
            "flags_new": "4294967296"}"#,
    )
    .unwrap();
    assert_eq!(partial.all_flags().bits(), 1 << 32);
}

#[test]
fn scanned_media_tells_what_was_found() {
    let media =
        |json: &str| -> rda_model::component::UnfurledMedia { serde_json::from_str(json).unwrap() };
    let found = media(
        r#"{"id": "1", "url": "https://example.com/a.gif", "proxy_url": "https://example.com/b",
            "flags": 1, "content_scan_metadata": {"flags": 6, "version": 1}}"#,
    );
    assert_eq!(found.flags, Some(UnfurledMediaFlags::IS_ANIMATED));
    let scan = found.content_scan_metadata.unwrap();
    assert!(scan.is_flagged());
    assert_eq!(
        scan.flags,
        ContentScanFlags::IS_GORE_CONTENT | ContentScanFlags::IS_SELF_HARM_CONTENT
    );

    let clean = media(
        r#"{"id": "1", "url": "https://example.com/a.png", "proxy_url": "https://example.com/b",
            "content_scan_metadata": {"flags": 0, "version": 1}}"#,
    );
    assert!(clean.flags.is_none());
    assert!(!clean.content_scan_metadata.unwrap().is_flagged());
}

#[test]
fn a_user_has_the_flags_of_both_fields() {
    let user: rda_model::user::User = serde_json::from_str(
        r#"{"id": "1", "username": "a", "discriminator": "0", "flags": 1, "public_flags": 64}"#,
    )
    .unwrap();
    assert_eq!(
        user.all_flags(),
        UserFlags::STAFF | UserFlags::HYPESQUAD_ONLINE_HOUSE_1
    );
}
