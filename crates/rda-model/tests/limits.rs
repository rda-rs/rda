//! Discord limits match the values RDA's validators are designed around.

use rda_model::limits;

#[test]
fn limits_match_discord() {
    // discord: openapi.json request schemas; message.mdx (embed total);
    // application-commands.mdx (command counts); receiving-and-responding.mdx
    // (modal components).
    assert_eq!(limits::WEBHOOK_CONTENT, 2000);
    assert_eq!(limits::EMBEDS_PER_MESSAGE, 10);
    assert_eq!(limits::EMBED_TOTAL, 6000);
    assert_eq!(limits::EMBED_FIELDS, 25);
    assert_eq!(limits::CUSTOM_ID, 100);
    assert_eq!(limits::ACTION_ROW_COMPONENTS, 5);
    assert_eq!(limits::COMPONENTS_PER_MESSAGE, 40);
    assert_eq!(limits::MODAL_COMPONENTS, 5);
    assert_eq!(limits::COMMAND_NAME, 32);
    assert_eq!(limits::CONTEXT_MENU_COMMANDS, 15);
}

#[test]
fn limits_of_servers_and_messages_match_discord() {
    // discord: the resource pages of the developer documentation, one per
    // group.
    assert_eq!((limits::POLL_QUESTION, limits::POLL_ANSWER), (300, 55));
    assert_eq!(
        (limits::POLL_ANSWERS, limits::POLL_DURATION_HOURS),
        (10, 768)
    );
    assert_eq!(limits::BULK_DELETE_MESSAGES, 100);
    assert_eq!((limits::NICKNAME, limits::ROLE_NAME), (32, 100));
    assert_eq!((limits::BULK_BAN_USERS, limits::TIMEOUT_DAYS), (200, 28));
    assert_eq!(limits::BAN_DELETE_MESSAGE_SECONDS, 7 * 24 * 60 * 60);
    assert_eq!((limits::CHANNEL_TOPIC, limits::FORUM_TOPIC), (1024, 4096));
    assert_eq!(limits::SLOWMODE_SECONDS, 6 * 60 * 60);
    assert_eq!((limits::FORUM_TAGS, limits::POST_TAGS), (20, 5));
    assert_eq!(limits::EMOJI_FILE_BYTES, 256 * 1024);
    assert_eq!(limits::STICKER_FILE_BYTES, 512 * 1024);
    assert_eq!(limits::SCHEDULED_EVENT_LOCATION, 100);
    assert_eq!(
        (limits::AUTOMOD_KEYWORDS, limits::AUTOMOD_KEYWORD),
        (1000, 60)
    );
    assert_eq!(limits::AUTOMOD_CUSTOM_MESSAGE, 150);
    assert_eq!(limits::WELCOME_CHANNEL_DESCRIPTION, 50);
}
