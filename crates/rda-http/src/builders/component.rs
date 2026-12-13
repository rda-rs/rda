//! Message components: buttons, select menus and action rows, and the
//! layout components of Components V2 (text displays, sections,
//! containers, separators and thumbnails).
//!
//! A [`Component`] serializes to the JSON Discord expects, with the right
//! `type`. Whether a message uses Components V2 follows from its components:
//! the builder sets the flag (see [`Reply`](super::Reply)).

use super::accessibility::{AccessibilityIssue, AccessibilityProblem, emoji_only};
use rda_model::component::{
    ButtonStyleType, MessageComponentSeparatorSpacingSize, MessageComponentType,
};
use rda_model::raw::RawValue;
use rda_model::str::Str;
use serde_core::ser::{SerializeMap, Serializer};

use super::ValidationError;

/// One message component.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Component {
    /// A row of up to five buttons, or a single select menu.
    ActionRow(Vec<Component>),
    /// A button.
    Button(Button),
    /// A select menu.
    Select(Select),
    /// Markdown text (Components V2).
    TextDisplay(Str),
    /// Text next to an accessory (Components V2).
    Section(Section),
    /// A box around other components, optionally colored (Components V2).
    Container(Container),
    /// Space, optionally with a line, between components (Components V2).
    Separator(Separator),
    /// A small image, used as a section's accessory (Components V2).
    Thumbnail(Thumbnail),
    /// Any component, as raw JSON; RDA does not look inside it.
    Raw(RawValue),
}

impl Component {
    /// A row of components: up to five buttons, or one select menu.
    pub fn row(components: impl IntoIterator<Item = impl Into<Component>>) -> Self {
        Self::ActionRow(components.into_iter().map(Into::into).collect())
    }

    /// A text display.
    pub fn text(content: impl Into<Str>) -> Self {
        Self::TextDisplay(content.into())
    }

    /// Whether the component needs Components V2.
    pub fn is_v2(&self) -> bool {
        match self {
            Self::TextDisplay(_)
            | Self::Section(_)
            | Self::Container(_)
            | Self::Separator(_)
            | Self::Thumbnail(_) => true,
            Self::ActionRow(_) | Self::Button(_) | Self::Select(_) | Self::Raw(_) => false,
        }
    }

    /// The custom ID of an interactive component.
    fn custom_id(&self) -> Option<&str> {
        match self {
            Self::Button(button) => button.custom_id.as_deref(),
            Self::Select(select) => Some(&select.custom_id),
            _ => None,
        }
    }
}

// discord: developers/components/reference.mdx: up to 40 components in a
// message (nested ones included), custom IDs of 1 to 100 characters unique
// within the message, up to 5 buttons or one select per action row, up to
// 25 select options, 1 to 3 texts per section, and up to 4000 characters
// across all text displays.
/// The most components a message may have, nested ones included.
pub const MAX_COMPONENTS: usize = 40;
/// The most characters across a message's text displays.
pub const MAX_TEXT_DISPLAY_CHARS: usize = 4000;
/// The longest custom ID.
pub const MAX_CUSTOM_ID_CHARS: usize = 100;

/// Checks `components` against Discord's limits for one message.
///
/// # Errors
///
/// The first rule broken, as a [`ValidationError`] naming the component by
/// its path (such as `components[1].components[0]`).
pub fn validate(components: &[Component]) -> Result<(), ValidationError> {
    let mut check = Check::default();
    for (index, component) in components.iter().enumerate() {
        check.visit(component, &format!("components[{index}]"))?;
    }
    if check.count > MAX_COMPONENTS {
        return Err(ValidationError::new(
            "components",
            "total components",
            MAX_COMPONENTS,
            check.count,
        ));
    }
    if check.text_chars > MAX_TEXT_DISPLAY_CHARS {
        return Err(ValidationError::new(
            "components",
            "characters across text displays",
            MAX_TEXT_DISPLAY_CHARS,
            check.text_chars,
        ));
    }
    Ok(())
}

/// Adds the accessibility problems of `components` to `issues`: emoji-only
/// button and select option labels, and thumbnails without alt text.
pub(crate) fn accessibility(components: &[Component], issues: &mut Vec<AccessibilityIssue>) {
    fn visit(component: &Component, path: &str, issues: &mut Vec<AccessibilityIssue>) {
        match component {
            Component::ActionRow(children) => {
                for (index, child) in children.iter().enumerate() {
                    visit(child, &format!("{path}.components[{index}]"), issues);
                }
            }
            Component::Container(container) => {
                for (index, child) in container.children.iter().enumerate() {
                    visit(child, &format!("{path}.components[{index}]"), issues);
                }
            }
            Component::Section(section) => {
                visit(&section.accessory, &format!("{path}.accessory"), issues);
            }
            Component::Button(button) => {
                if button.label.as_deref().is_some_and(emoji_only) {
                    issues.push(AccessibilityIssue::new(
                        path,
                        AccessibilityProblem::EmojiOnlyLabel,
                    ));
                }
            }
            Component::Select(select) => {
                if let SelectKind::String(options) = &select.kind {
                    for (index, option) in options.iter().enumerate() {
                        if emoji_only(&option.label) {
                            issues.push(AccessibilityIssue::new(
                                format!("{path}.options[{index}]"),
                                AccessibilityProblem::EmojiOnlyLabel,
                            ));
                        }
                    }
                }
            }
            Component::Thumbnail(thumbnail) => {
                if thumbnail.description.is_none() {
                    issues.push(AccessibilityIssue::new(
                        path,
                        AccessibilityProblem::MissingAltText,
                    ));
                }
            }
            Component::TextDisplay(_) | Component::Separator(_) | Component::Raw(_) => {}
        }
    }
    for (index, component) in components.iter().enumerate() {
        visit(component, &format!("components[{index}]"), issues);
    }
}

#[derive(Default)]
struct Check {
    count: usize,
    text_chars: usize,
    custom_ids: Vec<Str>,
}

impl Check {
    fn visit(&mut self, component: &Component, path: &str) -> Result<(), ValidationError> {
        self.count += 1;
        if let Some(id) = component.custom_id() {
            let chars = id.chars().count();
            if !(1..=MAX_CUSTOM_ID_CHARS).contains(&chars) {
                return Err(ValidationError::new(
                    path,
                    "custom_id characters (1 to 100)",
                    MAX_CUSTOM_ID_CHARS,
                    chars,
                ));
            }
            if self.custom_ids.iter().any(|seen| &**seen == id) {
                return Err(ValidationError::duplicate(path, id));
            }
            self.custom_ids.push(id.into());
        }
        match component {
            Component::ActionRow(children) => {
                let selects = children
                    .iter()
                    .filter(|child| matches!(child, Component::Select(_)))
                    .count();
                if selects > 0 && children.len() > 1 {
                    return Err(ValidationError::new(
                        path,
                        "components next to a select menu",
                        0,
                        children.len() - 1,
                    ));
                }
                if children.len() > 5 {
                    return Err(ValidationError::new(
                        path,
                        "buttons in an action row",
                        5,
                        children.len(),
                    ));
                }
                for (index, child) in children.iter().enumerate() {
                    self.visit(child, &format!("{path}.components[{index}]"))?;
                }
            }
            Component::Select(select) => {
                if let Some(options) = select.options()
                    && options.len() > 25
                {
                    return Err(ValidationError::new(
                        path,
                        "select options",
                        25,
                        options.len(),
                    ));
                }
            }
            Component::TextDisplay(text) => self.text_chars += text.chars().count(),
            Component::Section(section) => {
                let texts = section.texts();
                if !(1..=3).contains(&texts.len()) {
                    return Err(ValidationError::new(
                        path,
                        "texts in a section (1 to 3)",
                        3,
                        texts.len(),
                    ));
                }
                self.count += texts.len();
                self.text_chars += texts.iter().map(|text| text.chars().count()).sum::<usize>();
                self.visit(&section.accessory, &format!("{path}.accessory"))?;
            }
            Component::Container(container) => {
                for (index, child) in container.children.iter().enumerate() {
                    self.visit(child, &format!("{path}.components[{index}]"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

macro_rules! into_component {
    ($($variant:ident($ty:ty)),*) => {$(
        impl From<$ty> for Component {
            fn from(value: $ty) -> Self {
                Self::$variant(value)
            }
        }
    )*};
}

into_component!(
    Raw(RawValue),
    Button(Button),
    Select(Select),
    Section(Section),
    Container(Container),
    Separator(Separator),
    Thumbnail(Thumbnail)
);

/// A button: it sends an interaction with its custom ID when clicked, or
/// opens its URL.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Button {
    style: ButtonStyleType,
    label: Option<Str>,
    custom_id: Option<Str>,
    url: Option<Str>,
    emoji: Option<Str>,
    disabled: bool,
}

impl Button {
    fn with_id(style: ButtonStyleType, label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self {
            style,
            label: Some(label.into()),
            custom_id: Some(custom_id.into()),
            url: None,
            emoji: None,
            disabled: false,
        }
    }

    /// A blurple button labelled `label` that sends `custom_id` when clicked.
    pub fn primary(label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self::with_id(ButtonStyleType::Primary, label, custom_id)
    }

    /// A grey button labelled `label` that sends `custom_id` when clicked.
    pub fn secondary(label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self::with_id(ButtonStyleType::Secondary, label, custom_id)
    }

    /// A green button labelled `label` that sends `custom_id` when clicked.
    pub fn success(label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self::with_id(ButtonStyleType::Success, label, custom_id)
    }

    /// A red button labelled `label` that sends `custom_id` when clicked.
    pub fn danger(label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self::with_id(ButtonStyleType::Danger, label, custom_id)
    }

    /// A grey button labelled `label` that opens `url`; it sends no
    /// interaction.
    pub fn link(label: impl Into<Str>, url: impl Into<Str>) -> Self {
        Self {
            style: ButtonStyleType::Link,
            label: Some(label.into()),
            custom_id: None,
            url: Some(url.into()),
            emoji: None,
            disabled: false,
        }
    }

    /// Shows a Unicode emoji before the label.
    pub fn emoji(mut self, emoji: impl Into<Str>) -> Self {
        self.emoji = Some(emoji.into());
        self
    }

    /// Greys the button out.
    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }
}

/// What a [`Select`] offers.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SelectKind {
    /// Choices the bot defines.
    String(Vec<SelectOption>),
    /// Users of the guild.
    User,
    /// Roles of the guild.
    Role,
    /// Users and roles.
    Mentionable,
    /// Channels of the guild.
    Channel,
}

/// A choice of a string select menu.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct SelectOption {
    label: Str,
    value: Str,
    description: Option<Str>,
    default: bool,
}

impl SelectOption {
    /// A choice shown as `label`, sent as `value`.
    pub fn new(label: impl Into<Str>, value: impl Into<Str>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            description: None,
            default: false,
        }
    }

    /// Adds a description under the label.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Selects the choice initially.
    pub fn selected(mut self) -> Self {
        self.default = true;
        self
    }
}

/// A select menu. It must be alone in its action row.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Select {
    kind: SelectKind,
    custom_id: Str,
    placeholder: Option<Str>,
    min_values: Option<u8>,
    max_values: Option<u8>,
    disabled: bool,
}

impl Select {
    /// A select menu of `kind` sending `custom_id`.
    pub fn new(custom_id: impl Into<Str>, kind: SelectKind) -> Self {
        Self {
            kind,
            custom_id: custom_id.into(),
            placeholder: None,
            min_values: None,
            max_values: None,
            disabled: false,
        }
    }

    /// A string select menu with `options`.
    pub fn strings(
        custom_id: impl Into<Str>,
        options: impl IntoIterator<Item = SelectOption>,
    ) -> Self {
        Self::new(custom_id, SelectKind::String(options.into_iter().collect()))
    }

    /// Text shown while nothing is selected.
    pub fn placeholder(mut self, placeholder: impl Into<Str>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    /// How many items may be selected (Discord allows 0 to 25).
    pub fn values(mut self, min: u8, max: u8) -> Self {
        self.min_values = Some(min);
        self.max_values = Some(max);
        self
    }

    /// Greys the menu out.
    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    pub(crate) fn custom_id(&self) -> &str {
        &self.custom_id
    }

    pub(crate) fn options(&self) -> Option<&[SelectOption]> {
        match &self.kind {
            SelectKind::String(options) => Some(options),
            _ => None,
        }
    }
}

/// Up to three texts next to an accessory: a button or a thumbnail.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Section {
    texts: Vec<Str>,
    accessory: Box<Component>,
}

impl Section {
    /// A section of `texts` (one to three) next to `accessory`.
    pub fn new(
        texts: impl IntoIterator<Item = impl Into<Str>>,
        accessory: impl Into<Component>,
    ) -> Self {
        Self {
            texts: texts.into_iter().map(Into::into).collect(),
            accessory: Box::new(accessory.into()),
        }
    }

    pub(crate) fn texts(&self) -> &[Str] {
        &self.texts
    }
}

/// A box around components, like an embed.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Container {
    children: Vec<Component>,
    accent_color: Option<u32>,
    spoiler: bool,
}

impl Container {
    /// A container of `children`.
    pub fn new(children: impl IntoIterator<Item = impl Into<Component>>) -> Self {
        Self {
            children: children.into_iter().map(Into::into).collect(),
            accent_color: None,
            spoiler: false,
        }
    }

    /// Colors the container's left edge (`0xRRGGBB`).
    pub fn accent_color(mut self, color: u32) -> Self {
        self.accent_color = Some(color);
        self
    }

    /// Hides the content until clicked.
    pub fn spoiler(mut self) -> Self {
        self.spoiler = true;
        self
    }
}

/// Vertical space between components.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Separator {
    divider: bool,
    large: bool,
}

impl Separator {
    /// Small space with a line.
    pub fn new() -> Self {
        Self {
            divider: true,
            large: false,
        }
    }

    /// Leaves out the line.
    pub fn invisible(mut self) -> Self {
        self.divider = false;
        self
    }

    /// Uses large space.
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }
}

impl Default for Separator {
    fn default() -> Self {
        Self::new()
    }
}

/// A small image from `url` (an `https://` or `attachment://` URL).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Thumbnail {
    url: Str,
    description: Option<Str>,
    spoiler: bool,
}

impl Thumbnail {
    /// A thumbnail of the image at `url`.
    pub fn new(url: impl Into<Str>) -> Self {
        Self {
            url: url.into(),
            description: None,
            spoiler: false,
        }
    }

    /// Alt text for the image.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Blurs the image until clicked.
    pub fn spoiler(mut self) -> Self {
        self.spoiler = true;
        self
    }
}

// discord: developers/components/reference.mdx: the structures of each
// component type.
impl serde_core::Serialize for Component {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Self::Raw(raw) = self {
            return raw.serialize(serializer);
        }
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::ActionRow(children) => {
                map.serialize_entry("type", &MessageComponentType::ActionRow)?;
                map.serialize_entry("components", children)?;
            }
            Self::Button(button) => {
                map.serialize_entry("type", &MessageComponentType::Button)?;
                map.serialize_entry("style", &button.style)?;
                if let Some(label) = &button.label {
                    map.serialize_entry("label", label)?;
                }
                if let Some(custom_id) = &button.custom_id {
                    map.serialize_entry("custom_id", custom_id)?;
                }
                if let Some(url) = &button.url {
                    map.serialize_entry("url", url)?;
                }
                if let Some(emoji) = &button.emoji {
                    map.serialize_entry("emoji", &Emoji(emoji))?;
                }
                if button.disabled {
                    map.serialize_entry("disabled", &true)?;
                }
            }
            Self::Select(select) => {
                let kind = match select.kind {
                    SelectKind::String(_) => MessageComponentType::StringSelect,
                    SelectKind::User => MessageComponentType::UserSelect,
                    SelectKind::Role => MessageComponentType::RoleSelect,
                    SelectKind::Mentionable => MessageComponentType::MentionableSelect,
                    SelectKind::Channel => MessageComponentType::ChannelSelect,
                };
                map.serialize_entry("type", &kind)?;
                map.serialize_entry("custom_id", &select.custom_id)?;
                if let Some(options) = select.options() {
                    map.serialize_entry("options", options)?;
                }
                if let Some(placeholder) = &select.placeholder {
                    map.serialize_entry("placeholder", placeholder)?;
                }
                if let Some(min) = select.min_values {
                    map.serialize_entry("min_values", &min)?;
                }
                if let Some(max) = select.max_values {
                    map.serialize_entry("max_values", &max)?;
                }
                if select.disabled {
                    map.serialize_entry("disabled", &true)?;
                }
            }
            Self::TextDisplay(content) => {
                map.serialize_entry("type", &MessageComponentType::TextDisplay)?;
                map.serialize_entry("content", content)?;
            }
            Self::Section(section) => {
                let texts: Vec<_> = section
                    .texts
                    .iter()
                    .cloned()
                    .map(Component::TextDisplay)
                    .collect();
                map.serialize_entry("type", &MessageComponentType::Section)?;
                map.serialize_entry("components", &texts)?;
                map.serialize_entry("accessory", &*section.accessory)?;
            }
            Self::Container(container) => {
                map.serialize_entry("type", &MessageComponentType::Container)?;
                map.serialize_entry("components", &container.children)?;
                if let Some(color) = container.accent_color {
                    map.serialize_entry("accent_color", &color)?;
                }
                if container.spoiler {
                    map.serialize_entry("spoiler", &true)?;
                }
            }
            Self::Separator(separator) => {
                let spacing = if separator.large {
                    MessageComponentSeparatorSpacingSize::Large
                } else {
                    MessageComponentSeparatorSpacingSize::Small
                };
                map.serialize_entry("type", &MessageComponentType::Separator)?;
                map.serialize_entry("divider", &separator.divider)?;
                map.serialize_entry("spacing", &spacing)?;
            }
            Self::Thumbnail(thumbnail) => {
                map.serialize_entry("type", &MessageComponentType::Thumbnail)?;
                map.serialize_entry("media", &Media(&thumbnail.url))?;
                if let Some(description) = &thumbnail.description {
                    map.serialize_entry("description", description)?;
                }
                if thumbnail.spoiler {
                    map.serialize_entry("spoiler", &true)?;
                }
            }
            Self::Raw(_) => unreachable!("handled above"),
        }
        map.end()
    }
}

impl serde_core::Serialize for SelectOption {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("label", &self.label)?;
        map.serialize_entry("value", &self.value)?;
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        if self.default {
            map.serialize_entry("default", &true)?;
        }
        map.end()
    }
}

/// `{"name": emoji}`: a Unicode emoji.
struct Emoji<'a>(&'a Str);

impl serde_core::Serialize for Emoji<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry("name", self.0)?;
        map.end()
    }
}

/// `{"url": url}`: an unfurled media item.
struct Media<'a>(&'a Str);

impl serde_core::Serialize for Media<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry("url", self.0)?;
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::IncomingWebhookUpdateRequestPartial;
    use crate::builders::Reply;

    fn json(value: &impl serde_core::Serialize) -> String {
        serde_json::to_string(value).unwrap()
    }

    #[test]
    fn components_serialize_with_their_types() {
        let row = Component::row([
            Button::primary("A", "a"),
            Button::link("Docs", "https://x.y"),
        ]);
        assert_eq!(
            json(&row),
            r#"{"type":1,"components":[{"type":2,"style":1,"label":"A","custom_id":"a"},{"type":2,"style":5,"label":"Docs","url":"https://x.y"}]}"#
        );
        let card = Container::new([
            Component::from(Section::new(
                ["**Title**"],
                Thumbnail::new("https://x.y/a.png"),
            )),
            Separator::new().into(),
            Component::text("body"),
        ])
        .accent_color(0x5865F2);
        assert_eq!(
            json(&Component::from(card)),
            r#"{"type":17,"components":[{"type":9,"components":[{"type":10,"content":"**Title**"}],"accessory":{"type":11,"media":{"url":"https://x.y/a.png"}}},{"type":14,"divider":true,"spacing":1},{"type":10,"content":"body"}],"accent_color":5793266}"#
        );
    }

    #[test]
    fn validation_catches_rules_before_sending() {
        let duplicate = [Component::row([
            Button::primary("1", "x"),
            Button::primary("2", "x"),
        ])];
        let error = validate(&duplicate).unwrap_err();
        assert_eq!(error.duplicate.as_deref(), Some("x"));
        assert_eq!(error.path, "components[0].components[1]");

        let six = Component::row((0..6).map(|i| Button::primary("b", format!("b{i}"))));
        assert_eq!(
            validate(&[six]).unwrap_err().what,
            "buttons in an action row"
        );

        let crowded = Component::row([
            Component::from(Select::strings("s", [SelectOption::new("a", "a")])),
            Button::primary("b", "b").into(),
        ]);
        assert!(validate(&[crowded]).is_err(), "a select sits alone");

        let many: Vec<_> = (0..41).map(|i| Component::text(format!("{i}"))).collect();
        assert_eq!(validate(&many).unwrap_err().what, "total components");

        let mixed = Reply::new().content("hi").component(Component::text("v2"));
        assert!(
            mixed.validate().is_err(),
            "content is not allowed in a V2 message"
        );
        assert!(
            Reply::new()
                .component(Component::text("v2"))
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn a_v2_reply_sets_its_flag_and_an_edit_to_v2_clears_the_old_fields() {
        let reply = Reply::new().component(Component::text("hello"));
        assert!(reply.is_v2());
        assert_eq!(
            json(&IncomingWebhookUpdateRequestPartial::from(reply)),
            r#"{"allowed_mentions":{"parse":[]},"components":[{"type":10,"content":"hello"}],"content":null,"embeds":null,"flags":32768,"poll":null}"#
        );
    }
}
