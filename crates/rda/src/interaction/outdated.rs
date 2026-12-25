//! Taking away what can be clicked on a message whose time is over.
//!
//! Removing all components is right for a message that has a text. One made
//! of components alone would be empty then, which Discord refuses, so its
//! buttons and menus are grayed out instead and the rest stays.

use rda_http::builders::Reply;
use rda_http::builders::component::Component;
use rda_http::client::Http;
use rda_model::component::{
    ActionRowChild, CollapsibleChild, CollapsibleComponent, ContainerChild, MessageComponent,
    OverflowMenuComponent, SectionAccessory, SectionComponent, UnfurledMedia,
};
use rda_model::id::{ChannelId, MessageId};
use rda_model::json;
use rda_model::message::{Message, MessageFlags};
use rda_model::raw::RawValue;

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
    let mut reply = Reply::new();
    if message.flags.contains(MessageFlags::IS_COMPONENTS_V2) {
        reply = reply.flags(MessageFlags::IS_COMPONENTS_V2);
    }
    for component in &message.components {
        let mut component = component.clone();
        gray(&mut component);
        let mut bytes = json::to_vec(&component).ok()?;
        let raw = json::from_slice::<RawValue>(&mut bytes).ok()?;
        reply = reply.component(Component::Raw(raw));
    }
    Some(reply)
}

fn gray(component: &mut MessageComponent) {
    match component {
        MessageComponent::ActionRow(row) => gray_row(&mut row.components),
        MessageComponent::Collapsible(collapsible) => gray_collapsible(collapsible),
        MessageComponent::Container(container) => {
            for child in &mut container.components {
                match child {
                    ContainerChild::ActionRow(row) => gray_row(&mut row.components),
                    ContainerChild::Collapsible(collapsible) => gray_collapsible(collapsible),
                    ContainerChild::File(file) => resend(&mut file.file),
                    ContainerChild::MediaGallery(gallery) => gallery
                        .items
                        .iter_mut()
                        .for_each(|item| resend(&mut item.media)),
                    ContainerChild::Section(section) => gray_section(section),
                    _ => {}
                }
            }
        }
        MessageComponent::File(file) => resend(&mut file.file),
        MessageComponent::MediaGallery(gallery) => gallery
            .items
            .iter_mut()
            .for_each(|item| resend(&mut item.media)),
        MessageComponent::Section(section) => gray_section(section),
        _ => {}
    }
}

fn gray_row(children: &mut [ActionRowChild]) {
    for child in children {
        match child {
            // A link needs no bot, so it stays usable.
            ActionRowChild::Button(button) if button.custom_id.is_some() => {
                button.disabled = Some(true);
            }
            ActionRowChild::ChannelSelect(select) => select.disabled = Some(true),
            ActionRowChild::MentionableSelect(select) => select.disabled = Some(true),
            ActionRowChild::OverflowMenu(menu) => gray_menu(menu),
            ActionRowChild::RoleSelect(select) => select.disabled = Some(true),
            ActionRowChild::StringSelect(select) => select.disabled = Some(true),
            ActionRowChild::UserSelect(select) => select.disabled = Some(true),
            _ => {}
        }
    }
}

fn gray_menu(menu: &mut OverflowMenuComponent) {
    for item in menu
        .groups
        .iter_mut()
        .flat_map(|group| &mut group.components)
    {
        if item.custom_id.is_some() {
            item.disabled = Some(true);
        }
    }
}

fn gray_section(section: &mut SectionComponent) {
    match &mut section.accessory {
        SectionAccessory::Button(button) if button.custom_id.is_some() => {
            button.disabled = Some(true);
        }
        SectionAccessory::OverflowMenu(menu) => gray_menu(menu),
        SectionAccessory::Thumbnail(thumbnail) => resend(&mut thumbnail.media),
        _ => {}
    }
}

fn gray_collapsible(collapsible: &mut CollapsibleComponent) {
    let children = collapsible
        .items
        .iter_mut()
        .flat_map(|item| &mut item.components);
    for child in children {
        match child {
            CollapsibleChild::ActionRow(row) => gray_row(&mut row.components),
            CollapsibleChild::File(file) => resend(&mut file.file),
            CollapsibleChild::MediaGallery(gallery) => gallery
                .items
                .iter_mut()
                .for_each(|item| resend(&mut item.media)),
            CollapsibleChild::Section(section) => gray_section(section),
            _ => {}
        }
    }
}

/// Names an uploaded file the way it is sent, not by the address Discord
/// serves it from, which changes.
// discord: developers/components/reference.mdx, "Unfurled Media Item": the
// `url` is any address or an `attachment://<filename>` reference, and a File
// component takes only the latter.
fn resend(media: &mut UnfurledMedia) {
    if media.attachment_id.is_none() {
        return;
    }
    let path = media.url.split(['?', '#']).next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    if !name.is_empty() {
        media.url = format!("attachment://{name}").into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let edit = rda_http::api::MessageEditRequestPartial::from(reply);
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
