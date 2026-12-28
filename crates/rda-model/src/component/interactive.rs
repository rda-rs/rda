//! The components of a message that people can use.

use super::{
    ActionRowChild, ActionRowComponent, ButtonComponent, CollapsibleChild, CollapsibleComponent,
    ContainerChild, MentionableSelectComponent, MenuActionItemComponent, MessageComponent,
    OverflowMenuComponent, RoleSelectComponent, SectionAccessory, SectionComponent,
    StringSelectComponent,
};
use crate::channel::ChannelSelectComponent;
use crate::message::Message;
use crate::user::UserSelectComponent;

/// A button or a menu of a message the bot has received, wherever in the
/// message it is; from [`Message::component`] and
/// [`Message::interactive_components`].
///
/// # Examples
///
/// ```
/// use rda_model::component::InteractiveComponent;
/// use rda_model::message::Message;
///
/// /// The text on the button `custom_id`.
/// fn label<'a>(message: &'a Message, custom_id: &str) -> Option<&'a str> {
///     match message.component(custom_id)? {
///         InteractiveComponent::Button(button) => button.label.as_deref(),
///         _ => None,
///     }
/// }
/// # let _ = label;
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum InteractiveComponent<'a> {
    /// A button, also one that opens a link.
    Button(&'a ButtonComponent),
    /// A menu of texts the bot has chosen.
    StringSelect(&'a StringSelectComponent),
    /// A menu of users.
    UserSelect(&'a UserSelectComponent),
    /// A menu of roles.
    RoleSelect(&'a RoleSelectComponent),
    /// A menu of users and roles.
    MentionableSelect(&'a MentionableSelectComponent),
    /// A menu of channels.
    ChannelSelect(&'a ChannelSelectComponent),
    /// An entry of an overflow menu, which works like a button.
    MenuItem(&'a MenuActionItemComponent),
}

impl<'a> InteractiveComponent<'a> {
    /// The custom ID; `None` for a button or an entry without one, such as a
    /// link.
    pub fn custom_id(self) -> Option<&'a str> {
        match self {
            Self::Button(button) => button.custom_id.as_deref(),
            Self::StringSelect(select) => Some(&select.custom_id),
            Self::UserSelect(select) => Some(&select.custom_id),
            Self::RoleSelect(select) => Some(&select.custom_id),
            Self::MentionableSelect(select) => Some(&select.custom_id),
            Self::ChannelSelect(select) => Some(&select.custom_id),
            Self::MenuItem(item) => item.custom_id.as_deref(),
        }
    }

    /// The number the component has in its message.
    pub fn id(self) -> u32 {
        match self {
            Self::Button(button) => button.id,
            Self::StringSelect(select) => select.id,
            Self::UserSelect(select) => select.id,
            Self::RoleSelect(select) => select.id,
            Self::MentionableSelect(select) => select.id,
            Self::ChannelSelect(select) => select.id,
            Self::MenuItem(item) => item.id,
        }
    }
}

impl Message {
    /// Every button and menu of the message in the order they are shown, also
    /// those inside of containers, sections and collapsible parts. Components
    /// this version does not know are left out.
    pub fn interactive_components(&self) -> Vec<InteractiveComponent<'_>> {
        let mut found = Vec::new();
        for component in self.components.iter() {
            match component {
                MessageComponent::ActionRow(row) => in_row(row, &mut found),
                MessageComponent::Collapsible(part) => in_collapsible(part, &mut found),
                MessageComponent::Section(section) => in_section(section, &mut found),
                MessageComponent::Container(container) => {
                    for child in &container.components {
                        match child {
                            ContainerChild::ActionRow(row) => in_row(row, &mut found),
                            ContainerChild::Collapsible(part) => in_collapsible(part, &mut found),
                            ContainerChild::Section(section) => in_section(section, &mut found),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }

    /// The button or menu with `custom_id`, wherever it is in the message.
    /// Discord allows an ID only once per message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::Message;
    ///
    /// fn has_poll_button(message: &Message) -> bool {
    ///     message.component("poll:vote").is_some()
    /// }
    /// # let _ = has_poll_button;
    /// ```
    pub fn component(&self, custom_id: &str) -> Option<InteractiveComponent<'_>> {
        self.interactive_components()
            .into_iter()
            .find(|component| component.custom_id() == Some(custom_id))
    }
}

fn in_row<'a>(row: &'a ActionRowComponent, found: &mut Vec<InteractiveComponent<'a>>) {
    for child in &row.components {
        found.push(match child {
            ActionRowChild::Button(button) => InteractiveComponent::Button(button),
            ActionRowChild::StringSelect(select) => InteractiveComponent::StringSelect(select),
            ActionRowChild::UserSelect(select) => InteractiveComponent::UserSelect(select),
            ActionRowChild::RoleSelect(select) => InteractiveComponent::RoleSelect(select),
            ActionRowChild::MentionableSelect(select) => {
                InteractiveComponent::MentionableSelect(select)
            }
            ActionRowChild::ChannelSelect(select) => InteractiveComponent::ChannelSelect(select),
            ActionRowChild::OverflowMenu(menu) => {
                in_menu(menu, found);
                continue;
            }
            // A text input is only in forms.
            ActionRowChild::TextInput(_) | ActionRowChild::Unknown { .. } => continue,
        });
    }
}

fn in_menu<'a>(menu: &'a OverflowMenuComponent, found: &mut Vec<InteractiveComponent<'a>>) {
    let items = menu.groups.iter().flat_map(|group| &group.components);
    found.extend(items.map(InteractiveComponent::MenuItem));
}

fn in_section<'a>(section: &'a SectionComponent, found: &mut Vec<InteractiveComponent<'a>>) {
    match &section.accessory {
        SectionAccessory::Button(button) => found.push(InteractiveComponent::Button(button)),
        SectionAccessory::OverflowMenu(menu) => in_menu(menu, found),
        SectionAccessory::Thumbnail(_) | SectionAccessory::Unknown { .. } => {}
    }
}

fn in_collapsible<'a>(part: &'a CollapsibleComponent, found: &mut Vec<InteractiveComponent<'a>>) {
    for child in part.items.iter().flat_map(|item| &item.components) {
        match child {
            CollapsibleChild::ActionRow(row) => in_row(row, found),
            CollapsibleChild::Section(section) => in_section(section, found),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_are_found_at_every_depth() {
        let button = |id: u32, custom: &str| {
            format!(r#"{{"type":2,"id":{id},"style":1,"label":"L{id}","custom_id":"{custom}"}}"#)
        };
        let row = |child: &str| format!(r#"{{"type":1,"id":90,"components":[{child}]}}"#);
        let text = r#"{"type":10,"id":91,"content":"text"}"#;
        let section = |accessory: &str| {
            format!(r#"{{"type":9,"id":92,"components":[{text}],"accessory":{accessory}}}"#)
        };
        let select = r#"{"type":3,"id":4,"custom_id":"pick","min_values":1,"max_values":1,
            "options":[{"label":"Tea","value":"t"}]}"#;
        let components = [
            row(&button(1, "top")),
            section(&button(2, "side")),
            format!(
                r#"{{"type":17,"id":93,"spoiler":false,"components":[{},{},{{"type":99}}]}}"#,
                row(select),
                section(&button(3, "deep"))
            ),
        ];
        let json = format!(
            r#"{{"id":"1","channel_id":"2","type":0,"content":"","timestamp":"2026-01-01T00:00:00Z",
                "edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],
                "mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"flags":0,
                "author":{{"id":"3","username":"a","discriminator":"0","avatar":null,
                    "global_name":null}},"components":[{}]}}"#,
            components.join(",")
        );
        let message: Message = serde_json::from_str(&json).unwrap();
        let all = message.interactive_components();
        let ids: Vec<_> = all.iter().map(|component| component.custom_id()).collect();
        assert_eq!(ids, [Some("top"), Some("side"), Some("pick"), Some("deep")]);
        let Some(InteractiveComponent::Button(deep)) = message.component("deep") else {
            panic!("{all:?}");
        };
        assert_eq!(deep.label.as_deref(), Some("L3"));
        assert_eq!(message.component("pick").unwrap().id(), 4);
        assert!(message.component("gone").is_none());
    }
}
