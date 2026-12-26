//! Components of a received message as builders again.

use rda_model::component::{
    ActionRowChild, ActionRowComponent, ButtonComponent, CollapsibleChild, CollapsibleComponent,
    ComponentEmoji, ContainerChild, FileComponent, MediaGalleryComponent, MentionableDefaultValue,
    MessageComponent, OverflowMenuComponent, SectionAccessory, SectionComponent,
    SeparatorComponent, StringSelectOption, TextDisplayComponent, ThumbnailComponent,
    UnfurledMedia,
};

use super::*;

/// The builder for a component of a received message, to send it again with a
/// change. `Reply::components_of` does this for a whole message.
///
/// Everything the builders can set is taken over, the numbers
/// ([`id`](Button::id)) included. Files that were uploaded with the message
/// are named by their file name (`attachment://..`), so they stay when the
/// same message is edited; in another message they have to be uploaded again.
/// A component this version of RDA does not know becomes
/// [`Component::Raw`].
impl From<&MessageComponent> for Component {
    fn from(component: &MessageComponent) -> Self {
        match component {
            MessageComponent::ActionRow(row) => row_of(row).into(),
            MessageComponent::Collapsible(collapsible) => collapsible_of(collapsible).into(),
            MessageComponent::Container(container) => Self::Container(Container {
                id: Some(container.id),
                children: container.components.iter().map(in_container).collect(),
                accent_color: container.accent_color,
                spoiler: container.spoiler,
            }),
            MessageComponent::File(file) => file_of(file).into(),
            MessageComponent::MediaGallery(gallery) => gallery_of(gallery).into(),
            MessageComponent::Section(section) => section_of(section).into(),
            MessageComponent::Separator(separator) => separator_of(separator).into(),
            MessageComponent::TextDisplay(text) => text_of(text).into(),
            MessageComponent::Unknown { raw, .. } => Self::Raw(raw.clone()),
            // The enum is `non_exhaustive`; the code that would bring another
            // kind brings its arm here.
            _ => Self::Raw(RawValue::Null),
        }
    }
}

fn in_container(child: &ContainerChild) -> Component {
    match child {
        ContainerChild::ActionRow(row) => row_of(row).into(),
        ContainerChild::Collapsible(collapsible) => collapsible_of(collapsible).into(),
        ContainerChild::File(file) => file_of(file).into(),
        ContainerChild::MediaGallery(gallery) => gallery_of(gallery).into(),
        ContainerChild::Section(section) => section_of(section).into(),
        ContainerChild::Separator(separator) => separator_of(separator).into(),
        ContainerChild::TextDisplay(text) => text_of(text).into(),
        ContainerChild::Unknown { raw, .. } => Component::Raw(raw.clone()),
        _ => Component::Raw(RawValue::Null),
    }
}

fn in_collapsible(child: &CollapsibleChild) -> Component {
    match child {
        CollapsibleChild::ActionRow(row) => row_of(row).into(),
        CollapsibleChild::File(file) => file_of(file).into(),
        CollapsibleChild::MediaGallery(gallery) => gallery_of(gallery).into(),
        CollapsibleChild::Section(section) => section_of(section).into(),
        CollapsibleChild::Separator(separator) => separator_of(separator).into(),
        CollapsibleChild::TextDisplay(text) => text_of(text).into(),
        CollapsibleChild::Unknown { raw, .. } => Component::Raw(raw.clone()),
        _ => Component::Raw(RawValue::Null),
    }
}

fn row_of(row: &ActionRowComponent) -> ActionRow {
    ActionRow {
        id: Some(row.id),
        components: row.components.iter().map(in_row).collect(),
    }
}

/// A select menu: they differ in what can be chosen only.
macro_rules! select_of {
    ($select:expr, $kind:expr, $defaults:expr, $channel_types:expr) => {
        Component::Select(Select {
            id: Some($select.id),
            kind: $kind,
            custom_id: $select.custom_id.clone(),
            placeholder: $select.placeholder.clone(),
            min_values: u8::try_from($select.min_values).ok(),
            max_values: u8::try_from($select.max_values).ok(),
            defaults: $defaults,
            channel_types: $channel_types,
            disabled: $select.disabled == Some(true),
            required: true,
        })
    };
}

fn in_row(child: &ActionRowChild) -> Component {
    match child {
        ActionRowChild::Button(button) => button_of(button).into(),
        ActionRowChild::OverflowMenu(menu) => menu_of(menu).into(),
        ActionRowChild::StringSelect(select) => {
            let options = select.options.iter().map(option_of).collect();
            select_of!(select, SelectKind::String(options), Vec::new(), Vec::new())
        }
        ActionRowChild::UserSelect(select) => {
            let defaults = select.default_values.iter().flatten();
            let defaults = defaults.map(|user| user.id.into()).collect();
            select_of!(select, SelectKind::User, defaults, Vec::new())
        }
        ActionRowChild::RoleSelect(select) => {
            let defaults = select.default_values.iter().flatten();
            let defaults = defaults.map(|role| role.id.into()).collect();
            select_of!(select, SelectKind::Role, defaults, Vec::new())
        }
        ActionRowChild::MentionableSelect(select) => {
            let defaults = select.default_values.iter().flatten();
            let defaults = defaults.filter_map(|value| match value {
                MentionableDefaultValue::Role(role) => Some(role.id.into()),
                MentionableDefaultValue::User(user) => Some(user.id.into()),
                _ => None,
            });
            let defaults = defaults.collect();
            select_of!(select, SelectKind::Mentionable, defaults, Vec::new())
        }
        ActionRowChild::ChannelSelect(select) => {
            let defaults = select.default_values.iter().flatten();
            let defaults = defaults.map(|channel| channel.id.into()).collect();
            let kinds = select.channel_types.clone().unwrap_or_default();
            select_of!(select, SelectKind::Channel, defaults, kinds)
        }
        ActionRowChild::Unknown { raw, .. } => Component::Raw(raw.clone()),
        // A text input is part of a form, never of a message.
        _ => Component::Raw(RawValue::Null),
    }
}

fn button_of(button: &ButtonComponent) -> Button {
    Button {
        id: Some(button.id),
        style: button.style,
        label: button.label.clone(),
        custom_id: button.custom_id.clone(),
        url: button.url.clone(),
        sku_id: button.sku_id,
        emoji: button.emoji.as_ref().map(emoji_of),
        disabled: button.disabled == Some(true),
    }
}

fn emoji_of(emoji: &ComponentEmoji) -> Emoji {
    match emoji.id {
        Some(id) => Emoji::Custom {
            id,
            name: emoji.name.clone(),
            animated: emoji.animated == Some(true),
        },
        None => Emoji::Unicode(emoji.name.clone()),
    }
}

fn option_of(option: &StringSelectOption) -> SelectOption {
    SelectOption {
        label: option.label.clone(),
        value: option.value.clone(),
        description: option.description.clone(),
        emoji: option.emoji.as_ref().map(emoji_of),
        default: option.default == Some(true),
    }
}

fn menu_of(menu: &OverflowMenuComponent) -> OverflowMenu {
    OverflowMenu {
        id: Some(menu.id),
        groups: menu
            .groups
            .iter()
            .map(|group| Group {
                label: group.label.clone(),
                items: group
                    .components
                    .iter()
                    .map(|item| MenuItem {
                        id: Some(item.id),
                        style: item.style.unwrap_or(MenuActionItemStyle::Default),
                        label: item.label.clone(),
                        custom_id: item.custom_id.clone(),
                        url: item.url.clone(),
                        description: item.description.clone(),
                        emoji: item.emoji.as_ref().map(emoji_of),
                        disabled: item.disabled == Some(true),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn collapsible_of(collapsible: &CollapsibleComponent) -> Collapsible {
    let items = collapsible.items.iter().map(|item| CollapsibleItem {
        label: item.label.clone(),
        description: item.description.clone(),
        expanded: item.expanded == Some(true),
        children: item.components.iter().map(in_collapsible).collect(),
    });
    Collapsible {
        id: Some(collapsible.id),
        items: items.collect(),
    }
}

fn section_of(section: &SectionComponent) -> Section {
    Section {
        id: Some(section.id),
        texts: section.components.iter().map(text_of).collect(),
        accessory: Box::new(match &section.accessory {
            SectionAccessory::Button(button) => button_of(button).into(),
            SectionAccessory::OverflowMenu(menu) => menu_of(menu).into(),
            SectionAccessory::Thumbnail(thumbnail) => thumbnail_of(thumbnail).into(),
            SectionAccessory::Unknown { raw, .. } => Component::Raw(raw.clone()),
            _ => Component::Raw(RawValue::Null),
        }),
    }
}

fn text_of(text: &TextDisplayComponent) -> TextDisplay {
    TextDisplay {
        id: Some(text.id),
        content: text.content.clone(),
    }
}

fn separator_of(separator: &SeparatorComponent) -> Separator {
    Separator {
        id: Some(separator.id),
        divider: separator.divider,
        large: separator.spacing == MessageComponentSeparatorSpacingSize::Large,
    }
}

fn thumbnail_of(thumbnail: &ThumbnailComponent) -> Thumbnail {
    Thumbnail {
        id: Some(thumbnail.id),
        url: url_of(&thumbnail.media),
        description: thumbnail.description.clone(),
        spoiler: thumbnail.spoiler,
        size: thumbnail.size,
    }
}

fn gallery_of(gallery: &MediaGalleryComponent) -> MediaGallery {
    let items = gallery.items.iter().map(|item| MediaItem {
        url: url_of(&item.media),
        description: item.description.clone(),
        spoiler: item.spoiler,
    });
    MediaGallery {
        id: Some(gallery.id),
        items: items.collect(),
    }
}

fn file_of(file: &FileComponent) -> FileDisplay {
    FileDisplay {
        id: Some(file.id),
        url: url_of(&file.file),
        spoiler: file.spoiler,
    }
}

/// Names an uploaded file the way it is sent, not by the address Discord
/// serves it from, which changes.
// discord: developers/components/reference.mdx, "Unfurled Media Item": the
// `url` is any address or an `attachment://<filename>` reference, and a File
// component takes only the latter.
fn url_of(media: &UnfurledMedia) -> Str {
    let path = media.url.split(['?', '#']).next().unwrap_or_default();
    match path.rsplit('/').next() {
        Some(name) if media.attachment_id.is_some() && !name.is_empty() => {
            format!("attachment://{name}").into()
        }
        _ => media.url.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn again(component: Value) -> Value {
        let mut bytes = component.to_string().into_bytes();
        let received: MessageComponent = rda_model::json::from_slice(&mut bytes).unwrap();
        serde_json::to_value(Component::from(&received)).unwrap()
    }

    #[test]
    fn every_component_is_sent_as_it_came() {
        let select = |kind: u8, extra: Value| {
            let mut select = json!({"type": kind, "id": 2, "custom_id": "pick",
                "placeholder": "Pick", "min_values": 0, "max_values": 2, "disabled": true});
            for (key, value) in extra.as_object().unwrap() {
                select[key] = value.clone();
            }
            json!({"type": 1, "id": 1, "components": [select]})
        };
        let button = json!({"type": 2, "id": 5, "style": 1, "label": "+1", "custom_id": "a",
            "emoji": {"id": "77", "name": "up", "animated": true}});
        let menu = json!({"type": 25, "id": 6, "groups": [
            {"label": "More", "components": [{"type": 26, "id": 7, "style": 2, "label": "Ban",
                "custom_id": "ban", "description": "Out", "emoji": {"name": "🔨"}}]}]});
        let text = json!({"type": 10, "id": 3, "content": "Hi"});
        let section =
            json!({"type": 9, "id": 4, "components": [text.clone()], "accessory": button.clone()});
        for component in [
            select(
                3,
                json!({"options": [{"label": "Tea", "value": "tea", "default": true,
                "description": "Hot", "emoji": {"name": "🍵"}}]}),
            ),
            select(5, json!({"default_values": [{"id": "7", "type": "user"}]})),
            select(6, json!({"default_values": [{"id": "8", "type": "role"}]})),
            select(
                7,
                json!({"default_values":
                [{"id": "7", "type": "user"}, {"id": "8", "type": "role"}]}),
            ),
            select(
                8,
                json!({"channel_types": [0, 5],
                "default_values": [{"id": "9", "type": "channel"}]}),
            ),
            json!({"type": 1, "id": 1, "components": [button, menu]}),
            json!({"type": 17, "id": 1, "accent_color": 255, "spoiler": true, "components": [
                section.clone(),
                {"type": 14, "id": 8, "divider": false, "spacing": 2}]}),
            json!({"type": 24, "id": 1, "items": [{"label": "A", "description": "B",
                "expanded": true, "components": [text, section]}]}),
        ] {
            assert_eq!(again(component.clone()), component);
        }
    }

    #[test]
    fn uploaded_files_are_named_and_other_addresses_stay() {
        let uploaded = "https://cdn.discordapp.com/attachments/10/8/rules.txt?ex=1";
        let file = json!({"type": 13, "id": 1, "spoiler": false, "name": "rules.txt", "size": 4,
            "file": {"id": "7", "attachment_id": "8", "url": uploaded}});
        assert_eq!(again(file)["file"]["url"], "attachment://rules.txt");
        let gallery = json!({"type": 12, "id": 1, "items": [
            {"media": {"url": uploaded, "attachment_id": "8"}, "spoiler": false},
            {"media": {"url": "https://example.com/a.png?b=1"}, "spoiler": false}]});
        let gallery = again(gallery);
        assert_eq!(
            gallery["items"][0]["media"]["url"],
            "attachment://rules.txt"
        );
        assert_eq!(
            gallery["items"][1]["media"]["url"],
            "https://example.com/a.png?b=1"
        );
    }

    #[test]
    fn a_component_from_the_future_is_sent_as_it_is() {
        let unknown = json!({"type": 99, "id": 1, "spark": "yes"});
        assert_eq!(again(unknown.clone()), unknown);
    }
}
