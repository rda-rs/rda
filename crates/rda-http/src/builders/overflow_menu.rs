//! Overflow menus: a button that opens a menu of actions.

use rda_model::component::{MenuActionItemStyle, MessageComponentType};
use rda_model::id::EmojiId;
use rda_model::str::Str;
use serde_core::ser::{Serialize, SerializeMap, Serializer};

use super::ValidationError;
use super::component::Emoji;

// discord: developers/components/reference.mdx, "Overflow Menu Structure",
// "Overflow Menu Group Structure" and "Menu Action Item Structure".
/// The most items in an overflow menu, across all its groups.
pub const MAX_MENU_ITEMS: usize = 8;
const MAX_LABEL_CHARS: usize = 80;
const MAX_DESCRIPTION_CHARS: usize = 100;
const MAX_URL_CHARS: usize = 512;

/// A button that opens a menu of up to eight actions (Components V2).
///
/// Use it for actions that would crowd a message as buttons of their own. It
/// sits in an action row, next to buttons, or beside the text of a
/// [`Section`](super::component::Section). Choosing an item sends an
/// interaction with the item's custom ID, exactly like a click on a
/// [`Button`](super::component::Button), so the same handlers receive it.
///
/// The menu and each of its items count towards the 40 components of a
/// message.
///
/// # Examples
///
/// ```
/// use rda_http::builders::component::{Button, Component, MenuItem, OverflowMenu};
///
/// let menu = OverflowMenu::new([
///     MenuItem::new("Kick", "kick"),
///     MenuItem::danger("Ban", "ban").description("Removes their messages too"),
/// ])
/// .group("More", [MenuItem::link("Server rules", "https://example.com/rules")]);
///
/// let row = Component::row([
///     Component::from(Button::primary("Mute", "mute")),
///     menu.into(),
/// ]);
/// assert!(row.is_v2());
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct OverflowMenu {
    pub(super) id: Option<u32>,
    pub(super) groups: Vec<Group>,
}

/// Items of a menu under an optional heading.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Group {
    pub(super) label: Option<Str>,
    pub(super) items: Vec<MenuItem>,
}

impl OverflowMenu {
    /// A menu of `items`, without a heading. Add more items under a heading
    /// with [`group`](Self::group).
    pub fn new(items: impl IntoIterator<Item = MenuItem>) -> Self {
        Self {
            id: None,
            groups: vec![Group {
                label: None,
                items: items.into_iter().collect(),
            }],
        }
    }

    /// Adds `items` as a separate group under the heading `label` (1 to 80
    /// characters). For a menu in which every group has a heading, start
    /// with [`grouped`](Self::grouped).
    pub fn group(
        mut self,
        label: impl Into<Str>,
        items: impl IntoIterator<Item = MenuItem>,
    ) -> Self {
        self.groups.push(Group {
            label: Some(label.into()),
            items: items.into_iter().collect(),
        });
        self
    }

    /// A menu whose first group has the heading `label` (1 to 80
    /// characters).
    pub fn grouped(label: impl Into<Str>, items: impl IntoIterator<Item = MenuItem>) -> Self {
        Self {
            id: None,
            groups: Vec::new(),
        }
        .group(label, items)
    }

    /// Every item with its path below `path`.
    pub(super) fn items(&self, path: &str) -> impl Iterator<Item = (String, &MenuItem)> {
        self.groups.iter().enumerate().flat_map(move |(g, group)| {
            group
                .items
                .iter()
                .enumerate()
                .map(move |(i, item)| (format!("{path}.groups[{g}].components[{i}]"), item))
        })
    }

    /// Checks the number of items, and the texts of the groups and items.
    pub(super) fn check(&self, path: &str) -> Result<(), ValidationError> {
        for (index, group) in self.groups.iter().enumerate() {
            let path = format!("{path}.groups[{index}]");
            if group.items.is_empty() {
                return Err(ValidationError::invalid(
                    path,
                    "a group of an overflow menu needs at least one item",
                ));
            }
            if let Some(label) = &group.label {
                length(
                    &path,
                    "group label characters (1 to 80)",
                    MAX_LABEL_CHARS,
                    label,
                )?;
            }
        }
        let count = self.groups.iter().map(|group| group.items.len()).sum();
        if count > MAX_MENU_ITEMS {
            return Err(ValidationError::new(
                path,
                "items in an overflow menu",
                MAX_MENU_ITEMS,
                count,
            ));
        }
        self.items(path)
            .try_for_each(|(path, item)| item.check(&path))
    }
}

/// Fails unless `text` has 1 to `limit` characters.
pub(super) fn length(
    path: &str,
    what: &'static str,
    limit: usize,
    text: &str,
) -> Result<(), ValidationError> {
    let chars = text.chars().count();
    if (1..=limit).contains(&chars) {
        Ok(())
    } else {
        Err(ValidationError::new(path, what, limit, chars))
    }
}

impl OverflowMenu {
    /// Greys out the items that need the bot; see
    /// `Reply::disable_components`.
    // discord: developers/components/reference.mdx, "Menu Action Item
    // Structure": `disabled` is on the item; the menu has none.
    pub(super) fn disable(&mut self) {
        let items = self.groups.iter_mut().flat_map(|group| &mut group.items);
        for item in items.filter(|item| item.custom_id.is_some()) {
            item.disabled = true;
        }
    }
}

/// One action of an [`OverflowMenu`].
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct MenuItem {
    pub(super) id: Option<u32>,
    pub(super) style: MenuActionItemStyle,
    pub(super) label: Str,
    pub(super) custom_id: Option<Str>,
    pub(super) url: Option<Str>,
    pub(super) description: Option<Str>,
    pub(super) emoji: Option<Emoji>,
    pub(super) disabled: bool,
}

impl MenuItem {
    fn styled(style: MenuActionItemStyle, label: Str) -> Self {
        Self {
            id: None,
            style,
            label,
            custom_id: None,
            url: None,
            description: None,
            emoji: None,
            disabled: false,
        }
    }

    /// An item labelled `label` (1 to 80 characters) that sends `custom_id`
    /// when chosen.
    pub fn new(label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self {
            custom_id: Some(custom_id.into()),
            ..Self::styled(MenuActionItemStyle::Default, label.into())
        }
    }

    /// A red item that sends `custom_id` when chosen, for an action that
    /// cannot be undone.
    pub fn danger(label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self {
            custom_id: Some(custom_id.into()),
            ..Self::styled(MenuActionItemStyle::Danger, label.into())
        }
    }

    /// An item that opens `url` (up to 512 characters); it sends no
    /// interaction.
    pub fn link(label: impl Into<Str>, url: impl Into<Str>) -> Self {
        Self {
            url: Some(url.into()),
            ..Self::styled(MenuActionItemStyle::Link, label.into())
        }
    }

    /// Text below the label, 1 to 100 characters.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Shows a Unicode emoji, such as `"👍"`, next to the label.
    /// A custom emoji works too: one the bot looked up
    /// ([`&Emoji`](rda_model::guild::Emoji)), written as in a message
    /// (`<:name:id>`, `<a:name:id>`), or as an
    /// [`AnyEmoji`](rda_model::utils::args::AnyEmoji), which reads what a user
    /// entered.
    pub fn emoji(mut self, emoji: impl Into<Str>) -> Self {
        self.emoji = Some(Emoji::written(emoji.into()));
        self
    }

    /// Shows a custom emoji next to the label. `name` is the emoji's name;
    /// `animated` must match the emoji, or Discord shows it still.
    pub fn custom_emoji(mut self, id: EmojiId, name: impl Into<Str>, animated: bool) -> Self {
        self.emoji = Some(Emoji::Custom {
            id,
            name: name.into(),
            animated,
        });
        self
    }

    /// Greys the item out: it is shown but cannot be chosen.
    pub fn disabled(self) -> Self {
        self.disabled_if(true)
    }

    /// Greys the item out if `condition` is true and leaves it usable if it
    /// is false, undoing an earlier [`disabled`](Self::disabled).
    pub fn disabled_if(mut self, condition: bool) -> Self {
        self.disabled = condition;
        self
    }

    fn check(&self, path: &str) -> Result<(), ValidationError> {
        length(
            path,
            "menu item label characters (1 to 80)",
            MAX_LABEL_CHARS,
            &self.label,
        )?;
        if let Some(description) = &self.description {
            length(
                path,
                "menu item description characters (1 to 100)",
                MAX_DESCRIPTION_CHARS,
                description,
            )?;
        }
        if let Some(url) = &self.url {
            length(path, "menu item URL characters", MAX_URL_CHARS, url)?;
        }
        Ok(())
    }
}

super::component::component_ids!(MenuItem);

impl Serialize for OverflowMenu {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::OverflowMenu)?;
        map.serialize_entry("groups", &self.groups)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.end()
    }
}

impl Serialize for Group {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if let Some(label) = &self.label {
            map.serialize_entry("label", label)?;
        }
        map.serialize_entry("components", &self.items)?;
        map.end()
    }
}

impl Serialize for MenuItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::MenuActionItem)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.serialize_entry("style", &self.style)?;
        map.serialize_entry("label", &self.label)?;
        if let Some(custom_id) = &self.custom_id {
            map.serialize_entry("custom_id", custom_id)?;
        }
        if let Some(url) = &self.url {
            map.serialize_entry("url", url)?;
        }
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        if let Some(emoji) = &self.emoji {
            map.serialize_entry("emoji", emoji)?;
        }
        if self.disabled {
            map.serialize_entry("disabled", &true)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builders::component::{Button, Component, Section, Select, validate};

    fn items(count: usize) -> Vec<MenuItem> {
        (0..count)
            .map(|n| MenuItem::new(format!("Item {n}"), format!("item:{n}")))
            .collect()
    }

    fn row(menu: OverflowMenu) -> [Component; 1] {
        [Component::row([menu])]
    }

    #[test]
    fn serializes_as_discord_documents_it() {
        let menu = OverflowMenu::new([MenuItem::danger("Ban", "ban").emoji("🔨")]).group(
            "More",
            [MenuItem::link("Rules", "https://example.com")
                .description("Read them")
                .disabled()],
        );
        assert_eq!(
            serde_json::to_value(Component::from(menu)).unwrap(),
            serde_json::json!({"type": 25, "groups": [
                {"components": [{"type": 26, "style": 2, "label": "Ban", "custom_id": "ban",
                    "emoji": {"name": "🔨"}}]},
                {"label": "More", "components": [{"type": 26, "style": 3, "label": "Rules",
                    "url": "https://example.com", "description": "Read them", "disabled": true}]},
            ]})
        );
    }

    #[test]
    fn sits_in_rows_and_sections_and_makes_the_message_v2() {
        let menu = OverflowMenu::new(items(1));
        let mixed = Component::row([
            Button::primary("Go", "go").into(),
            Component::from(menu.clone()),
        ]);
        assert!(mixed.is_v2());
        validate(&[mixed]).unwrap();
        validate(&[Section::new(["Text"], menu.clone()).into()]).unwrap();

        let top = validate(&[menu.clone().into()]).unwrap_err();
        assert!(top.to_string().contains("overflow menu"), "{top}");
        validate(&[Component::row([
            Select::users("who").into(),
            Component::from(menu),
        ])])
        .unwrap_err();
    }

    #[test]
    fn checks_limits_across_groups() {
        validate(&row(OverflowMenu::new(items(8)))).unwrap();
        validate(&row(OverflowMenu::new(items(9)))).unwrap_err();
        let split = OverflowMenu::new(items(5)).group("B", items(4));
        assert_eq!(
            validate(&row(split)).unwrap_err().path,
            "components[0].components[0]"
        );
        validate(&row(OverflowMenu::new([]))).unwrap_err();
        validate(&row(OverflowMenu::grouped("", items(1)))).unwrap_err();
        validate(&row(OverflowMenu::new([MenuItem::new("", "id")]))).unwrap_err();
    }

    #[test]
    fn item_ids_are_checked_and_items_are_counted() {
        let clash = Component::row([
            Button::primary("Go", "item:0").into(),
            Component::from(OverflowMenu::new(items(1))),
        ]);
        let error = validate(&[clash]).unwrap_err();
        assert_eq!(
            error.path,
            "components[0].components[1].groups[0].components[0]"
        );
        validate(&row(OverflowMenu::new([MenuItem::new("A", "")]))).unwrap_err();

        // One row, one menu and eight items: 10 components each.
        let message = |rows: usize| -> Vec<Component> {
            (0..rows)
                .map(|row| {
                    Component::row([OverflowMenu::new(
                        (0..8).map(|n| MenuItem::new("Item", format!("{row}:{n}"))),
                    )])
                })
                .collect()
        };
        validate(&message(4)).unwrap();
        validate(&message(5)).unwrap_err();
    }
}
