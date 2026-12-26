//! Collapsibles: items users expand to see more.

use rda_model::component::MessageComponentType;
use rda_model::str::Str;
use serde_core::ser::{Serialize, SerializeMap, Serializer};

use super::ValidationError;
use super::component::Component;
use super::overflow_menu::length;

// discord: developers/components/reference.mdx, "Collapsible Structure" and
// "Collapsible Item Structure".
/// The most items in a collapsible.
pub const MAX_COLLAPSIBLE_ITEMS: usize = 10;
const MAX_TEXT_CHARS: usize = 100;

/// One to ten items that users click to show or hide what is inside
/// (Components V2).
///
/// Use it to keep a long message short, such as a changelog or an FAQ. It
/// sits at the top of a message or in a
/// [`Container`](super::component::Container). Each user expands and
/// collapses items for themselves; the bot is not told.
///
/// The collapsible and the components inside it count towards the 40
/// components of a message; the items do not.
///
/// # Examples
///
/// ```
/// use rda_http::builders::component::{Collapsible, CollapsibleItem, Component, validate};
///
/// let faq = Collapsible::new([
///     CollapsibleItem::new("How do I join?", [Component::text("Press **Join**.")]).expanded(),
///     CollapsibleItem::new("Is it free?", [Component::text("Yes.")])
///         .description("Prices and plans"),
/// ]);
/// assert!(validate(&[faq.into()]).is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Collapsible {
    pub(super) id: Option<u32>,
    pub(super) items: Vec<CollapsibleItem>,
}

impl Collapsible {
    /// A collapsible of `items` (one to ten).
    pub fn new(items: impl IntoIterator<Item = CollapsibleItem>) -> Self {
        Self {
            id: None,
            items: items.into_iter().collect(),
        }
    }

    /// Checks the number of items and their texts, not the components
    /// inside.
    pub(super) fn check(&self, path: &str) -> Result<(), ValidationError> {
        if !(1..=MAX_COLLAPSIBLE_ITEMS).contains(&self.items.len()) {
            return Err(ValidationError::new(
                path,
                "collapsible items (1 to 10)",
                MAX_COLLAPSIBLE_ITEMS,
                self.items.len(),
            ));
        }
        for (index, item) in self.items.iter().enumerate() {
            let path = format!("{path}.items[{index}]");
            length(
                &path,
                "collapsible label characters (1 to 100)",
                MAX_TEXT_CHARS,
                &item.label,
            )?;
            if let Some(description) = &item.description {
                length(
                    &path,
                    "collapsible description characters (1 to 100)",
                    MAX_TEXT_CHARS,
                    description,
                )?;
            }
            if item.children.is_empty() {
                return Err(ValidationError::invalid(
                    path,
                    "a collapsible item needs at least one component inside",
                ));
            }
        }
        Ok(())
    }
}

/// One item of a [`Collapsible`]: a label, and what it shows when expanded.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct CollapsibleItem {
    pub(super) label: Str,
    pub(super) description: Option<Str>,
    pub(super) expanded: bool,
    pub(super) children: Vec<Component>,
}

impl CollapsibleItem {
    /// An item that shows `children` when expanded: action rows, text
    /// displays, sections, separators, media galleries and files. The label
    /// is plain text of 1 to 100 characters.
    pub fn new(
        label: impl Into<Str>,
        children: impl IntoIterator<Item = impl Into<Component>>,
    ) -> Self {
        Self {
            label: label.into(),
            description: None,
            expanded: false,
            children: children.into_iter().map(Into::into).collect(),
        }
    }

    /// Plain text below the label, 1 to 100 characters.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Shows the item expanded at first.
    pub fn expanded(self) -> Self {
        self.expanded_if(true)
    }

    /// Shows the item expanded at first if `condition` is true and
    /// collapsed if it is false, undoing an earlier
    /// [`expanded`](Self::expanded).
    pub fn expanded_if(mut self, condition: bool) -> Self {
        self.expanded = condition;
        self
    }
}

impl Serialize for Collapsible {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::Collapsible)?;
        map.serialize_entry("items", &self.items)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.end()
    }
}

impl Serialize for CollapsibleItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("label", &self.label)?;
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        if self.expanded {
            map.serialize_entry("expanded", &true)?;
        }
        map.serialize_entry("components", &self.children)?;
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builders::component::{Button, Container, MAX_TEXT_DISPLAY_CHARS, validate};

    fn item(text: &str) -> CollapsibleItem {
        CollapsibleItem::new("Label", [Component::text(text)])
    }

    fn check(items: impl IntoIterator<Item = CollapsibleItem>) -> Result<(), ValidationError> {
        validate(&[Collapsible::new(items).into()])
    }

    #[test]
    fn serializes_as_discord_documents_it() {
        let component = Component::from(Collapsible::new([
            item("a").description("More").expanded(),
            item("b"),
        ]));
        assert_eq!(
            serde_json::to_value(component).unwrap(),
            serde_json::json!({"type": 24, "items": [
                {"label": "Label", "description": "More", "expanded": true,
                    "components": [{"type": 10, "content": "a"}]},
                {"label": "Label", "components": [{"type": 10, "content": "b"}]},
            ]})
        );
    }

    #[test]
    fn sits_at_the_top_and_in_containers_only() {
        let inner = Component::from(Collapsible::new([item("a")]));
        assert!(inner.is_v2());
        validate(&[Container::new([inner.clone()]).into()]).unwrap();
        check([CollapsibleItem::new("Nested", [inner])]).unwrap_err();
        check([CollapsibleItem::new(
            "Box",
            [Container::new([Component::text("a")])],
        )])
        .unwrap_err();
        validate(&[Component::row([Collapsible::new([item("a")])])]).unwrap_err();
    }

    #[test]
    fn checks_limits_and_what_is_inside() {
        check(vec![item("a"); 10]).unwrap();
        check(vec![item("a"); 11]).unwrap_err();
        check([]).unwrap_err();
        check([CollapsibleItem::new("Empty", Vec::<Component>::new())]).unwrap_err();
        check([item("a").description("x".repeat(101))]).unwrap_err();
        // Texts inside count towards the message's total.
        check([item(&"x".repeat(MAX_TEXT_DISPLAY_CHARS)), item("x")]).unwrap_err();

        let button = || Component::row([Button::primary("Go", "go")]);
        let error = check([
            CollapsibleItem::new("A", [button()]),
            CollapsibleItem::new("B", [button()]),
        ])
        .unwrap_err();
        assert_eq!(
            error.path,
            "components[0].items[1].components[0].components[0]"
        );
    }
}
