//! Tolerance rules for what Discord actually sends: missing required fields
//! in frequently received types, `"0"` IDs, flag keys sent as `null`, and
//! nonces that are integers or strings.

use rda_model::channel::{Channel, ForumTag};
use rda_model::json::FromJson;
use rda_model::message::Nonce;
use rda_model::user::User;

#[test]
fn frequent_types_default_missing_fields_with_a_default() {
    // `discriminator`, `flags` and `public_flags` are required but missing.
    let user = User::from_json(&mut br#"{"id": "1", "username": "x"}"#.to_vec()).unwrap();
    assert_eq!(&*user.discriminator, "");
    assert_eq!(user.flags, 0);
}

#[test]
fn fields_without_a_default_stay_required() {
    let error = User::from_json(&mut br#"{"username": "x"}"#.to_vec()).unwrap_err();
    assert!(error.message().contains("id"), "{error}");
}

#[test]
fn tolerance_applies_inside_unions() {
    // A guild channel without `name`, `position` and `flags`.
    let channel =
        Channel::from_json(&mut br#"{"id": "1", "guild_id": "2", "type": 0}"#.to_vec()).unwrap();
    let Channel::Guild(channel) = channel else {
        panic!("expected a guild channel, got {channel:?}");
    };
    assert_eq!(&*channel.name, "");
    assert_eq!(channel.position, 0);
}

#[test]
fn zero_ids_read_as_none() {
    let tag: ForumTag = serde_json::from_str(
        r#"{"id": "1", "name": "help", "moderated": false, "emoji_id": "0", "emoji_name": "❓"}"#,
    )
    .unwrap();
    assert_eq!(tag.emoji_id, None);
    let tag: ForumTag = serde_json::from_str(
        r#"{"id": "1", "name": "help", "moderated": false, "emoji_id": "41771983423143937", "emoji_name": null}"#,
    )
    .unwrap();
    assert_eq!(
        tag.emoji_id.map(|id| id.get()),
        Some(41_771_983_423_143_937)
    );
}

#[test]
fn nonces_keep_their_form() {
    assert_eq!(
        serde_json::from_str::<Nonce>("123").unwrap(),
        Nonce::Integer(123)
    );
    assert_eq!(serde_json::to_string(&Nonce::Integer(123)).unwrap(), "123");
    let text = Nonce::String("abc".into());
    assert_eq!(serde_json::to_string(&text).unwrap(), r#""abc""#);
    assert!(serde_json::from_str::<Nonce>("true").is_err());
}

// discord: developers/interactions/receiving-and-responding.mdx: the server
// installation's value is "0" when the interaction came from a DM with the
// bot. A message's interaction metadata carrying it must still parse.
#[test]
fn interaction_metadata_with_a_bot_dm_server_install_parses() {
    let metadata: rda_model::component::MessageComponentInteractionMetadata = serde_json::from_str(
        r#"{"id": "10", "type": 3, "interacted_message_id": "11",
                "authorizing_integration_owners": {"0": "0", "1": "42"}}"#,
    )
    .unwrap();
    let owners = metadata.authorizing_integration_owners;
    assert!(owners.guild_install);
    assert_eq!(owners.guild_id, None);
    assert_eq!(owners.user_install.map(|id| id.get()), Some(42));
}
