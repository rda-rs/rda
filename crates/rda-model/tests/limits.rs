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
