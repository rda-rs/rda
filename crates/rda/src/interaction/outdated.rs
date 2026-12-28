//! Taking away what can be clicked on a message whose time is over.
//!
//! Removing all components is right for a message that has a text. One made
//! of components alone would be empty then, which Discord refuses, so its
//! buttons and menus are grayed out instead and the rest stays.

use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::id::{ChannelId, MessageId};
use rda_model::message::{Message, MessageFlags};

/// Removes the components of `message` with the bot token, or grays them out
/// if the message has nothing else.
///
/// # Errors
///
/// The answer to the edit, when Discord refuses it.
pub(crate) async fn retire(
    http: &Http,
    channel: ChannelId,
    message: MessageId,
) -> Result<(), rda_http::error::HttpError> {
    let removed = http
        .api()
        .update_message(channel, message, Reply::new().clear_components().into())
        .idempotent()
        .await;
    // discord: developers/resources/message.mdx, "Edit Message": a message
    // cannot be left empty, which one made of components alone would be.
    let refused = match removed {
        Ok(_) => return Ok(()),
        Err(error) if error.status() == Some(400) => error,
        Err(error) => return Err(error),
    };
    let sent = http.api().get_message(channel, message).await?;
    let Some(reply) = grayed(&sent) else {
        return Err(refused);
    };
    http.api()
        .update_message(channel, message, reply.into())
        .idempotent()
        .await?;
    Ok(())
}

/// What an update of `message`, whose time is over, sends: no components, or
/// for a message made of components alone the same ones grayed out.
#[cfg_attr(
    not(all(feature = "flows", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
pub(crate) fn retired(message: Option<&Message>) -> Reply {
    message
        .filter(|message| {
            message.flags.contains(MessageFlags::IS_COMPONENTS_V2)
                || (message.content.is_empty()
                    && message.embeds.is_empty()
                    && message.attachments.is_empty())
        })
        .and_then(grayed)
        .unwrap_or_else(|| Reply::new().clear_components())
}

/// The components of `message` as they are, but none of them usable; `None`
/// if there are none.
fn grayed(message: &Message) -> Option<Reply> {
    if message.components.is_empty() {
        return None;
    }
    Some(Reply::components_of(message).disable_components())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rda_model::json;

    fn message(content: &str, flags: u64, components: &str) -> Message {
        let mut json = format!(
            r#"{{"id": "900", "channel_id": "10", "author": {{"id": "3", "username": "bot",
            "discriminator": "0"}}, "content": "{content}", "timestamp": "2026-01-01T00:00:00Z",
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
            "flags": {flags}, "components": {components}}}"#
        )
        .into_bytes();
        json::from_slice(&mut json).unwrap()
    }

    fn body(reply: Reply) -> serde_json::Value {
        let edit = rda_http::api::UpdateMessageRequest::from(reply);
        serde_json::to_value(&edit).unwrap()
    }

    #[test]
    fn a_message_of_components_alone_keeps_them_grayed_out() {
        let components = r#"[
            {"type": 17, "id": 1, "spoiler": false, "components": [
                {"type": 10, "id": 2, "content": "Vote"},
                {"type": 9, "id": 3, "components": [{"type": 10, "id": 4, "content": "Tea"}],
                 "accessory": {"type": 2, "id": 5, "style": 1, "label": "+1", "custom_id": "a"}},
                {"type": 13, "id": 6, "spoiler": false, "name": "rules.txt", "size": 4,
                 "file": {"id": "7", "attachment_id": "8",
                          "url": "https://cdn.discordapp.com/attachments/10/8/rules.txt?ex=1"}}]},
            {"type": 1, "id": 9, "components": [
                {"type": 2, "id": 10, "style": 1, "label": "Close", "custom_id": "b"},
                {"type": 2, "id": 11, "style": 5, "label": "Rules", "url": "https://example.com"}]}
        ]"#;
        let edit = body(retired(Some(&message("", 1 << 15, components))));
        assert_eq!(edit["flags"], 1 << 15, "{edit}");
        let text = edit.get("content");
        assert!(text.is_none_or(serde_json::Value::is_null), "{edit}");
        let container = &edit["components"][0]["components"];
        assert_eq!(container[0]["content"], "Vote");
        assert_eq!(container[1]["accessory"]["disabled"], true);
        assert_eq!(container[2]["file"]["url"], "attachment://rules.txt");
        let row = &edit["components"][1]["components"];
        assert_eq!(row[0]["disabled"], true);
        assert_ne!(row[1]["disabled"], true, "a link stays usable");
    }

    #[test]
    fn a_message_with_a_text_loses_its_components() {
        let row = r#"[{"type": 1, "id": 1, "components": [
            {"type": 2, "id": 2, "style": 1, "label": "Close", "custom_id": "b"}]}]"#;
        for message in [Some(&message("Vote", 0, row)), None] {
            assert_eq!(body(retired(message))["components"], serde_json::json!([]));
        }
        // Neither text nor Components V2: only the button is there.
        let edit = body(retired(Some(&message("", 0, row))));
        assert_eq!(edit["components"][0]["components"][0]["disabled"], true);
    }
}
