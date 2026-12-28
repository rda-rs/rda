//! Message components: buttons, select menus and action rows, and the
//! layout components of Components V2 (text displays, sections,
//! containers, collapsibles, separators, thumbnails, media galleries,
//! files and overflow menus).
//!
//! A [`Component`] serializes to the JSON Discord expects, with the right
//! `type`. Whether a message uses Components V2 follows from its components:
//! the builder sets the flag (see [`Reply`](super::Reply)).

use super::accessibility::{AccessibilityIssue, AccessibilityProblem, emoji_only, missing_alt};
use rda_model::channel::ChannelType;
use rda_model::color::Color;
use rda_model::component::{
    ButtonStyleType, MenuActionItemStyle, MessageComponentSeparatorSpacingSize,
    MessageComponentType, ThumbnailSize,
};
use rda_model::id::{ChannelId, RoleId, SkuId, UserId};
use rda_model::message::ReactionEmoji;
use rda_model::raw::RawValue;
use rda_model::str::Str;
use serde_core::ser::{SerializeMap, Serializer};

mod received;

use super::ValidationError;
pub use super::collapsible::{Collapsible, CollapsibleItem, MAX_COLLAPSIBLE_ITEMS};
use super::overflow_menu::Group;
pub use super::overflow_menu::{MAX_MENU_ITEMS, MenuItem, OverflowMenu};

/// One message component.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Component {
    /// A row of up to five buttons and overflow menus, or a single select
    /// menu.
    ActionRow(ActionRow),
    /// A button.
    Button(Button),
    /// A select menu.
    Select(Select),
    /// Markdown text (Components V2).
    TextDisplay(TextDisplay),
    /// Text next to an accessory (Components V2).
    Section(Section),
    /// A box around other components, optionally colored (Components V2).
    Container(Container),
    /// Space, optionally with a line, between components (Components V2).
    Separator(Separator),
    /// A small image, used as a section's accessory (Components V2).
    Thumbnail(Thumbnail),
    /// A grid of one to ten images or videos (Components V2).
    MediaGallery(MediaGallery),
    /// A file attached to the message, shown in place (Components V2).
    File(FileDisplay),
    /// A button that opens a menu of actions (Components V2).
    OverflowMenu(OverflowMenu),
    /// Items users expand to see more (Components V2).
    Collapsible(Collapsible),
    /// Any component, as raw JSON; RDA does not look inside it.
    Raw(RawValue),
}

impl Component {
    /// Whether it shares a row with buttons.
    fn fits_with_buttons(&self) -> bool {
        matches!(self, Self::Button(_) | Self::OverflowMenu(_))
    }

    /// A row of components: up to five buttons and overflow menus, or one
    /// select menu.
    pub fn row(components: impl IntoIterator<Item = impl Into<Component>>) -> Self {
        Self::ActionRow(ActionRow::new(components))
    }

    /// Buttons to turn the pages of a list that is made anew for every page:
    /// back, `2 / 10`, forward. `page` counts from 1, and `custom_id` gives
    /// the ID of the button that leads to a page.
    ///
    /// With a handler that is registered under that ID, the buttons work for
    /// as long as the message exists, also after the bot restarted. For
    /// pages that are only needed for a few minutes, `ctx.paginate(..)` of
    /// `rda` needs no handler.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::Component;
    ///
    /// // In a bot, `|page| top::id(page)` of `#[component("top:{page}")]`.
    /// let buttons = Component::page_buttons(2, 10, |page| format!("top:{page}"));
    /// ```
    // discord: developers/components/reference.mdx, "Custom ID": unique in a
    // message, so the button that leads nowhere has an ID of its own too.
    pub fn page_buttons<Id: Into<String>>(
        page: usize,
        pages: usize,
        custom_id: impl Fn(usize) -> Id,
    ) -> Self {
        let id = |page| -> String { custom_id(page).into() };
        let turn = |emoji: &str, to| Button {
            label: None,
            ..Button::primary("", id(to)).emoji(emoji)
        };
        Self::row([
            turn("◀️", page.saturating_sub(1)).disabled_if(page <= 1),
            Button::secondary(format!("{page} / {pages}"), id(page)).disabled(),
            turn("▶️", page.saturating_add(1)).disabled_if(page >= pages),
        ])
    }

    /// A text display.
    pub fn text(content: impl Into<Str>) -> Self {
        Self::TextDisplay(TextDisplay::new(content))
    }

    /// Grays out the buttons, selects and menu items in the component that
    /// need the bot; see `Reply::disable_components`.
    pub(super) fn disable(&mut self) {
        match self {
            Self::Button(button) => {
                if button.custom_id.is_some() {
                    button.disabled = true;
                }
            }
            Self::Select(select) => select.disabled = true,
            Self::OverflowMenu(menu) => menu.disable(),
            Self::ActionRow(row) => row.components.iter_mut().for_each(Self::disable),
            Self::Section(section) => section.accessory.disable(),
            Self::Container(container) => container.children.iter_mut().for_each(Self::disable),
            Self::Collapsible(collapsible) => collapsible
                .items
                .iter_mut()
                .flat_map(|item| &mut item.children)
                .for_each(Self::disable),
            Self::TextDisplay(_)
            | Self::Separator(_)
            | Self::Thumbnail(_)
            | Self::MediaGallery(_)
            | Self::File(_)
            | Self::Raw(_) => {}
        }
    }

    /// The button that sends `custom_id`, wherever in the component it is.
    pub(super) fn button_mut(&mut self, custom_id: &str) -> Option<&mut Button> {
        let find = |children: &mut Vec<Self>| {
            let mut children = children.iter_mut();
            // The index first: a found reference cannot leave the loop.
            children.position(|child| child.button_mut(custom_id).is_some())
        };
        match self {
            Self::Button(button) => {
                (button.custom_id.as_deref() == Some(custom_id)).then_some(button)
            }
            Self::Section(section) => section.accessory.button_mut(custom_id),
            Self::ActionRow(ActionRow { components, .. })
            | Self::Container(Container {
                children: components,
                ..
            }) => {
                let index = find(components)?;
                components[index].button_mut(custom_id)
            }
            Self::Collapsible(collapsible) => collapsible
                .items
                .iter_mut()
                .flat_map(|item| &mut item.children)
                .find_map(|child| child.button_mut(custom_id)),
            _ => None,
        }
    }

    /// Whether the component needs Components V2. An action row needs it
    /// when it holds an overflow menu.
    pub fn is_v2(&self) -> bool {
        match self {
            Self::TextDisplay(_)
            | Self::Section(_)
            | Self::Container(_)
            | Self::Separator(_)
            | Self::Thumbnail(_)
            | Self::MediaGallery(_)
            | Self::File(_)
            | Self::OverflowMenu(_)
            | Self::Collapsible(_) => true,
            Self::ActionRow(row) => row.components.iter().any(Self::is_v2),
            Self::Button(_) | Self::Select(_) | Self::Raw(_) => false,
        }
    }

    /// The number set with the component's `id` method.
    pub(super) fn number(&self) -> Option<u32> {
        match self {
            Self::Button(button) => button.id,
            Self::Select(select) => select.id,
            Self::Section(section) => section.id,
            Self::Container(container) => container.id,
            Self::Separator(separator) => separator.id,
            Self::Thumbnail(thumbnail) => thumbnail.id,
            Self::MediaGallery(gallery) => gallery.id,
            Self::File(file) => file.id,
            Self::OverflowMenu(menu) => menu.id,
            Self::Collapsible(collapsible) => collapsible.id,
            Self::ActionRow(row) => row.id,
            Self::TextDisplay(text) => text.id,
            Self::Raw(_) => None,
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

    /// Adds the custom IDs of this component and of those inside it.
    pub(super) fn collect_custom_ids<'a>(&'a self, ids: &mut Vec<&'a str>) {
        match self {
            Self::Button(_) | Self::Select(_) => ids.extend(self.custom_id()),
            Self::OverflowMenu(menu) => ids.extend(
                menu.items("")
                    .filter_map(|(_, item)| item.custom_id.as_deref()),
            ),
            Self::ActionRow(row) => {
                for child in &row.components {
                    child.collect_custom_ids(ids);
                }
            }
            Self::Section(section) => section.accessory.collect_custom_ids(ids),
            Self::Container(container) => {
                for child in &container.children {
                    child.collect_custom_ids(ids);
                }
            }
            Self::Collapsible(collapsible) => {
                for child in collapsible.items.iter().flat_map(|item| &item.children) {
                    child.collect_custom_ids(ids);
                }
            }
            Self::Raw(_)
            | Self::TextDisplay(_)
            | Self::Separator(_)
            | Self::Thumbnail(_)
            | Self::MediaGallery(_)
            | Self::File(_) => {}
        }
    }
}

// discord: developers/components/reference.mdx, "Anatomy of a Component":
// `id` is an optional 32-bit integer, unique within the message, and 0
// counts as empty.
macro_rules! component_ids {
    ($($name:ident),+ $(,)?) => {$(
        impl $name {
            /// Numbers the component, so that you can find it again when
            /// Discord sends the message or the form back. Discord numbers
            /// components without an ID itself; 0 means the same as no ID.
            /// IDs must be unique within a message or form. This is not the
            /// custom ID, which names what a click means.
            pub fn id(mut self, id: u32) -> Self {
                self.id = Some(id);
                self
            }
        }
    )+};
}
pub(super) use component_ids;
component_ids!(
    ActionRow,
    TextDisplay,
    Button,
    Select,
    Section,
    Container,
    Separator,
    Thumbnail,
    MediaGallery,
    FileDisplay,
    OverflowMenu,
    Collapsible,
);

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
/// The most items in a media gallery.
pub const MAX_GALLERY_ITEMS: usize = 10;
// discord: developers/components/reference.mdx, "Legacy Message Component
// Behavior": without Components V2 a message has up to 5 action rows.
/// The most action rows of a message without Components V2.
pub const MAX_LEGACY_ROWS: usize = 5;

/// Checks `components` against Discord's limits for one message, as a
/// Components V2 message if any of them needs it (see
/// [`Component::is_v2`]). A message that sets the `IS_COMPONENTS_V2` flag
/// itself goes through [`validate_message`] instead, as
/// [`Reply::validate`](super::Reply::validate) does.
///
/// # Errors
///
/// The first rule broken, as a [`ValidationError`] naming the component by
/// its path (such as `components[1].components[0]`): see
/// [`validate_message`].
pub fn validate(components: &[Component]) -> Result<(), ValidationError> {
    validate_message(components, components.iter().any(Component::is_v2))
}

/// Checks the `components` of a message against Discord's limits, as a
/// Components V2 message when `components_v2` is set.
///
/// Besides each component's own limits, it checks where components sit:
///
/// - Without Components V2, only action rows sit at the top, at most
///   [`MAX_LEGACY_ROWS`] of them.
/// - With Components V2, the top holds action rows, text displays,
///   sections, containers, collapsibles, separators, media galleries and
///   files, at most [`MAX_COMPONENTS`] components in all, nested ones
///   included.
/// - An action row holds one to five buttons and overflow menus, or a
///   single select menu, and nothing else.
/// - A button or an overflow menu sits in an action row or is a section's
///   accessory; a select menu sits in an action row; a thumbnail is a
///   section's accessory.
/// - A section's accessory is a button, an overflow menu or a thumbnail.
/// - A container holds what the top of a V2 message holds, except other
///   containers.
/// - An item of a collapsible holds what a container holds, except other
///   collapsibles.
///
/// [`Component::Raw`] components are not looked into and may sit anywhere.
///
/// # Errors
///
/// The first rule broken, as a [`ValidationError`] naming the component by
/// its path (such as `components[1].components[0]`).
pub fn validate_message(
    components: &[Component],
    components_v2: bool,
) -> Result<(), ValidationError> {
    if !components_v2 && components.len() > MAX_LEGACY_ROWS {
        return Err(ValidationError::new(
            "components",
            "action rows in a message without Components V2",
            MAX_LEGACY_ROWS,
            components.len(),
        ));
    }
    let top = if components_v2 {
        Place::TopV2
    } else {
        Place::TopLegacy
    };
    let mut check = Check::default();
    for (index, component) in components.iter().enumerate() {
        check.visit(component, &format!("components[{index}]"), top)?;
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
/// button, menu item and select option labels, and thumbnails and media gallery items
/// without alt text. File components are left out: Discord gives them no
/// description field.
// discord: developers/components/reference.mdx, "Thumbnail" and "Media
// Gallery Item": `description` is the alt text; "File" has none.
pub(crate) fn accessibility(components: &[Component], issues: &mut Vec<AccessibilityIssue>) {
    fn visit(component: &Component, path: &str, issues: &mut Vec<AccessibilityIssue>) {
        match component {
            Component::ActionRow(row) => {
                for (index, child) in row.components.iter().enumerate() {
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
                if missing_alt(thumbnail.description.as_deref()) {
                    issues.push(AccessibilityIssue::new(
                        path,
                        AccessibilityProblem::MediaWithoutDescription,
                    ));
                }
            }
            Component::MediaGallery(gallery) => {
                for (index, item) in gallery.items.iter().enumerate() {
                    if missing_alt(item.description.as_deref()) {
                        issues.push(AccessibilityIssue::new(
                            format!("{path}.items[{index}]"),
                            AccessibilityProblem::MediaWithoutDescription,
                        ));
                    }
                }
            }
            Component::OverflowMenu(menu) => {
                for (path, item) in menu.items(path) {
                    if emoji_only(&item.label) {
                        issues.push(AccessibilityIssue::new(
                            path,
                            AccessibilityProblem::EmojiOnlyLabel,
                        ));
                    }
                }
            }
            Component::Collapsible(collapsible) => {
                for (item, entry) in collapsible.items.iter().enumerate() {
                    for (index, child) in entry.children.iter().enumerate() {
                        let path = format!("{path}.items[{item}].components[{index}]");
                        visit(child, &path, issues);
                    }
                }
            }
            Component::TextDisplay(_)
            | Component::Separator(_)
            | Component::File(_)
            | Component::Raw(_) => {}
        }
    }
    for (index, component) in components.iter().enumerate() {
        visit(component, &format!("components[{index}]"), issues);
    }
}

/// Where a message refers to its own files.
#[derive(Default)]
pub(super) struct FileReferences<'a> {
    /// The path of each `attachment://` URL with the file name in it.
    pub(super) found: Vec<(String, &'a str)>,
    /// Whether a raw component is among the components; it may refer to
    /// files too, in a form that is not read here.
    pub(super) raw: bool,
}

impl<'a> FileReferences<'a> {
    /// Adds the file `url` refers to, if it is an `attachment://` URL.
    pub(super) fn url(&mut self, path: impl Into<String>, url: &'a str) {
        if let Some(name) = url.strip_prefix("attachment://") {
            self.found.push((path.into(), name));
        }
    }

    /// Adds the files `components` and those inside them refer to.
    pub(super) fn components(&mut self, components: &'a [Component], path: &str) {
        for (index, component) in components.iter().enumerate() {
            self.component(component, &format!("{path}[{index}]"));
        }
    }

    fn component(&mut self, component: &'a Component, path: &str) {
        match component {
            Component::Container(container) => {
                self.components(&container.children, &format!("{path}.components"));
            }
            Component::Section(section) => {
                self.component(&section.accessory, &format!("{path}.accessory"));
            }
            Component::Collapsible(collapsible) => {
                for (index, item) in collapsible.items.iter().enumerate() {
                    self.components(&item.children, &format!("{path}.items[{index}].components"));
                }
            }
            Component::MediaGallery(gallery) => {
                for (index, item) in gallery.items.iter().enumerate() {
                    self.url(format!("{path}.items[{index}]"), &item.url);
                }
            }
            Component::Thumbnail(thumbnail) => self.url(path, &thumbnail.url),
            Component::File(file) => self.url(path, &file.url),
            Component::Raw(_) => self.raw = true,
            Component::ActionRow(_)
            | Component::Button(_)
            | Component::Select(_)
            | Component::OverflowMenu(_)
            | Component::TextDisplay(_)
            | Component::Separator(_) => {}
        }
    }
}

/// Where a component sits, for the placement rules of
/// [`validate_message`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// At the top of a message without Components V2.
    TopLegacy,
    /// At the top of a Components V2 message.
    TopV2,
    /// In an action row.
    Row,
    /// In a container.
    Container,
    /// In an item of a collapsible.
    Collapsible,
    /// A section's accessory.
    Accessory,
}

// discord: developers/components/reference.mdx: the child components of
// "Action Row", "Section" (accessory), "Container" and "Collapsible
// Item", overflow menus "inside an Action Row or a Section's accessory
// field", buttons "inside an
// Action Row or a Section's accessory", selects "inside an Action Row in
// messages", thumbnails "as an accessory in a section".
/// Why `component` cannot sit at `place`, if it cannot.
fn misplaced(component: &Component, place: Place) -> Option<&'static str> {
    use Component as C;
    match (place, component) {
        (_, C::Raw(_))
        | (Place::Row, C::Button(_) | C::Select(_) | C::OverflowMenu(_))
        | (Place::Accessory, C::Button(_) | C::Thumbnail(_) | C::OverflowMenu(_))
        | (Place::TopLegacy, C::ActionRow(_))
        | (
            Place::TopV2,
            C::ActionRow(_)
            | C::TextDisplay(_)
            | C::Section(_)
            | C::Container(_)
            | C::Separator(_)
            | C::MediaGallery(_)
            | C::File(_)
            | C::Collapsible(_),
        )
        | (Place::Container, C::Collapsible(_))
        | (
            Place::Container | Place::Collapsible,
            C::ActionRow(_)
            | C::TextDisplay(_)
            | C::Section(_)
            | C::Separator(_)
            | C::MediaGallery(_)
            | C::File(_),
        ) => None,
        (Place::Row, _) => {
            Some("an action row holds only buttons and overflow menus, or a single select menu")
        }
        (Place::Accessory, _) => {
            Some("a section's accessory must be a button, an overflow menu or a thumbnail")
        }
        (_, C::Button(_)) => Some("a button must sit in an action row or be a section's accessory"),
        (_, C::OverflowMenu(_)) => {
            Some("an overflow menu must sit in an action row or be a section's accessory")
        }
        (_, C::Select(_)) => Some("a select menu must sit alone in an action row"),
        (_, C::Thumbnail(_)) => Some("a thumbnail can only be a section's accessory"),
        (Place::Container, C::Container(_)) => Some("a container cannot hold another container"),
        (Place::Collapsible, _) => {
            Some("an item of a collapsible cannot hold a container or another collapsible")
        }
        // Only an action row can sit at the top of a legacy message; the
        // other V2 components make a message V2 unless the caller said
        // otherwise.
        (Place::TopLegacy, _) => Some(
            "only action rows sit at the top of a message without Components V2; \
             set the IS_COMPONENTS_V2 flag for layout components",
        ),
    }
}

#[derive(Default)]
struct Check {
    count: usize,
    text_chars: usize,
    custom_ids: Vec<Str>,
    numbers: Vec<u32>,
}

impl Check {
    /// Checks the length of a custom ID and that no other component has it.
    fn custom_id(&mut self, path: &str, id: &str) -> Result<(), ValidationError> {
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
        Ok(())
    }

    /// Checks that no other component has the same `id`.
    // discord: developers/components/reference.mdx, "Anatomy of a
    // Component": `id` is unique within the message; 0 counts as not set.
    fn number(&mut self, path: &str, number: Option<u32>) -> Result<(), ValidationError> {
        let Some(number) = number.filter(|number| *number != 0) else {
            return Ok(());
        };
        if self.numbers.contains(&number) {
            return Err(ValidationError::invalid(
                path,
                "another component of the message has the same `id`; give each its own or leave \
                 it out",
            ));
        }
        self.numbers.push(number);
        Ok(())
    }

    fn visit(
        &mut self,
        component: &Component,
        path: &str,
        place: Place,
    ) -> Result<(), ValidationError> {
        if let Some(reason) = misplaced(component, place) {
            return Err(ValidationError::invalid(path, reason));
        }
        self.count += 1;
        if let Some(id) = component.custom_id() {
            self.custom_id(path, id)?;
        }
        self.number(path, component.number())?;
        match component {
            Component::ActionRow(row) => {
                let children = &row.components;
                if children.is_empty() {
                    return Err(ValidationError::invalid(
                        path,
                        "an action row needs one to five buttons or a select menu",
                    ));
                }
                let selects = children
                    .iter()
                    .filter(|child| matches!(child, Component::Select(_)))
                    .count();
                if selects > 0 && children.len() > 1 {
                    return Err(ValidationError::invalid(
                        path,
                        "a select menu fills its action row; put the other components into a \
                         row of their own",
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
                    self.visit(child, &format!("{path}.components[{index}]"), Place::Row)?;
                }
            }
            Component::Select(select) => {
                select.check(path)?;
                select.check_defaults(path)?;
            }
            Component::Button(button) => button.check(path)?,
            Component::MediaGallery(gallery) => {
                if !(1..=MAX_GALLERY_ITEMS).contains(&gallery.items.len()) {
                    return Err(ValidationError::new(
                        path,
                        "media gallery items (1 to 10)",
                        MAX_GALLERY_ITEMS,
                        gallery.items.len(),
                    ));
                }
                for (index, item) in gallery.items.iter().enumerate() {
                    check_alt_text(
                        &format!("{path}.items[{index}]"),
                        item.description.as_deref(),
                    )?;
                }
            }
            Component::Thumbnail(thumbnail) => {
                check_alt_text(path, thumbnail.description.as_deref())?;
            }
            Component::File(file) if !file.url.starts_with("attachment://") => {
                return Err(ValidationError::invalid(
                    path,
                    "a file component shows an attachment of the message; use an `attachment://<filename>` URL",
                ));
            }
            // discord: discord-api-spec openapi.json,
            // TextDisplayComponentForMessageRequest: `content` has at least
            // one character; ContainerComponentForMessageRequest:
            // `components` at least one item.
            Component::TextDisplay(text) if text.content.is_empty() => {
                return Err(ValidationError::invalid(path, "a text display needs text"));
            }
            Component::TextDisplay(text) => self.text_chars += text.content.chars().count(),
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
                if section.texts().any(str::is_empty) {
                    return Err(ValidationError::invalid(path, "a text display needs text"));
                }
                self.count += texts.len();
                self.text_chars += texts.map(|text| text.chars().count()).sum::<usize>();
                for (index, text) in section.texts.iter().enumerate() {
                    self.number(&format!("{path}.components[{index}]"), text.id)?;
                }
                self.visit(
                    &section.accessory,
                    &format!("{path}.accessory"),
                    Place::Accessory,
                )?;
            }
            Component::Container(container) => {
                if container.children.is_empty() {
                    return Err(ValidationError::invalid(
                        path,
                        "a container needs at least one component inside",
                    ));
                }
                for (index, child) in container.children.iter().enumerate() {
                    self.visit(
                        child,
                        &format!("{path}.components[{index}]"),
                        Place::Container,
                    )?;
                }
            }
            Component::OverflowMenu(menu) => {
                menu.check(path)?;
                for (path, item) in menu.items(path) {
                    self.count += 1;
                    self.number(&path, item.id)?;
                    if let Some(id) = &item.custom_id {
                        self.custom_id(&path, id)?;
                    }
                }
            }
            Component::Collapsible(collapsible) => {
                collapsible.check(path)?;
                for (item, entry) in collapsible.items.iter().enumerate() {
                    for (index, child) in entry.children.iter().enumerate() {
                        let path = format!("{path}.items[{item}].components[{index}]");
                        self.visit(child, &path, Place::Collapsible)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

// discord: developers/components/reference.mdx, "Thumbnail Structure" and
// "Media Gallery Item Structure": alt text of at most 1024 characters.
/// The longest alt text of a thumbnail or media gallery item.
pub const MAX_ALT_TEXT_CHARS: usize = 1024;

/// Fails when the alt text at `path` is longer than
/// [`MAX_ALT_TEXT_CHARS`].
fn check_alt_text(path: &str, description: Option<&str>) -> Result<(), ValidationError> {
    let chars = description.map_or(0, |text| text.chars().count());
    if chars > MAX_ALT_TEXT_CHARS {
        return Err(ValidationError::new(
            format!("{path}.description"),
            "alt text characters",
            MAX_ALT_TEXT_CHARS,
            chars,
        ));
    }
    Ok(())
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
    ActionRow(ActionRow),
    TextDisplay(TextDisplay),
    Button(Button),
    Select(Select),
    Section(Section),
    Container(Container),
    Separator(Separator),
    Thumbnail(Thumbnail),
    MediaGallery(MediaGallery),
    File(FileDisplay),
    OverflowMenu(OverflowMenu),
    Collapsible(Collapsible)
);

/// A row of up to five buttons and overflow menus, or of one select menu.
/// [`Component::row`] makes one without an [`id`](Self::id).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct ActionRow {
    id: Option<u32>,
    components: Vec<Component>,
}

impl ActionRow {
    /// A row of `components`, from left to right.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::{ActionRow, Button, Container, TextDisplay};
    ///
    /// // Find the text again by its number in the message Discord sends back.
    /// let card = Container::new([TextDisplay::new("0 votes").id(10)])
    ///     .component(ActionRow::new([Button::primary("Vote", "vote")]).id(11));
    /// # let _ = card;
    /// ```
    pub fn new(components: impl IntoIterator<Item = impl Into<Component>>) -> Self {
        Self {
            id: None,
            components: components.into_iter().map(Into::into).collect(),
        }
    }

    /// Adds a component at the right end of the row. Unlike
    /// [`new`](Self::new), which takes components of one type, calls can
    /// add different ones.
    pub fn component(mut self, component: impl Into<Component>) -> Self {
        self.components.push(component.into());
        self
    }
}

/// How many buttons a row holds.
// discord: developers/components/reference.mdx, "Action Row": up to five
// buttons.
const ROW_BUTTONS: usize = 5;

/// Adds `button` to the last row of `components` if that holds only buttons
/// and has room, else in a new row.
pub(super) fn push_button(components: &mut Vec<Component>, button: Button) {
    if let Some(Component::ActionRow(row)) = components.last_mut()
        && row.components.len() < ROW_BUTTONS
        && row.components.iter().all(Component::fits_with_buttons)
    {
        row.components.push(button.into());
    } else {
        components.push(Component::row([button]));
    }
}

/// Adds `buttons` to `components`, starting a new row.
pub(super) fn push_buttons(
    components: &mut Vec<Component>,
    buttons: impl IntoIterator<Item = Button>,
) {
    let mut buttons = buttons.into_iter();
    loop {
        let row: Vec<_> = buttons.by_ref().take(ROW_BUTTONS).collect();
        if row.is_empty() {
            break;
        }
        components.push(Component::row(row));
    }
}

/// Markdown text of a Components V2 message. [`Component::text`] makes one
/// without an [`id`](Self::id).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct TextDisplay {
    id: Option<u32>,
    content: Str,
}

impl TextDisplay {
    /// A text; Markdown works in it.
    pub fn new(content: impl Into<Str>) -> Self {
        Self {
            id: None,
            content: content.into(),
        }
    }
}

macro_rules! text_from {
    ($($text:ty),*) => {$(
        impl From<$text> for TextDisplay {
            /// A text without an [`id`](TextDisplay::id).
            fn from(content: $text) -> Self {
                Self::new(content)
            }
        }
    )*};
}

text_from!(&str, String, Str);

impl TextDisplay {
    pub(super) fn content(&self) -> &str {
        &self.content
    }
}

/// A button: it sends an interaction with its custom ID when clicked, or
/// opens its URL.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Button {
    id: Option<u32>,
    style: ButtonStyleType,
    label: Option<Str>,
    custom_id: Option<Str>,
    url: Option<Str>,
    sku_id: Option<SkuId>,
    emoji: Option<ReactionEmoji>,
    disabled: bool,
}

impl Button {
    fn with_id(style: ButtonStyleType, label: impl Into<Str>, custom_id: impl Into<Str>) -> Self {
        Self {
            id: None,
            style,
            label: Some(label.into()),
            custom_id: Some(custom_id.into()),
            url: None,
            sku_id: None,
            emoji: None,
            disabled: false,
        }
    }

    /// A blurple button labelled `label` (up to 80 characters) that sends
    /// `custom_id` (up to 100 characters) when clicked.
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

    /// A grey button labelled `label` that opens `url` (up to 512
    /// characters); it sends no interaction.
    pub fn link(label: impl Into<Str>, url: impl Into<Str>) -> Self {
        Self {
            id: None,
            style: ButtonStyleType::Link,
            label: Some(label.into()),
            custom_id: None,
            url: Some(url.into()),
            sku_id: None,
            emoji: None,
            disabled: false,
        }
    }

    /// Puts another label on the button (up to 80 characters), such as on one
    /// of a received message.
    pub fn label(mut self, label: impl Into<Str>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Gives the button another color:
    /// [`Primary`](ButtonStyleType::Primary) (blurple),
    /// [`Secondary`](ButtonStyleType::Secondary) (grey),
    /// [`Success`](ButtonStyleType::Success) (green) or
    /// [`Danger`](ButtonStyleType::Danger) (red). The styles for links and
    /// purchases go with buttons made as such.
    pub fn style(mut self, style: ButtonStyleType) -> Self {
        self.style = style;
        self
    }

    /// A button that opens the purchase page of the SKU `sku`; it sends no
    /// interaction. Discord draws its label, price and icon, so it takes
    /// no label or emoji (setting one fails validation).
    pub fn premium(sku: SkuId) -> Self {
        Self {
            id: None,
            style: ButtonStyleType::Premium,
            label: None,
            custom_id: None,
            url: None,
            sku_id: Some(sku),
            emoji: None,
            disabled: false,
        }
    }

    /// Shows a Unicode emoji, such as `"👍"`, before the label.
    /// A custom emoji works too: one the bot looked up
    /// ([`&Emoji`](rda_model::guild::Emoji)), its ID, written as in a message
    /// (`<:name:id>`, `<a:name:id>`), or as an
    /// [`AnyEmoji`](rda_model::utils::args::AnyEmoji), which reads what a user
    /// entered. An animated one given by its ID needs
    /// [`animated`](ReactionEmoji::animated), or Discord shows it still.
    pub fn emoji(mut self, emoji: impl Into<ReactionEmoji>) -> Self {
        self.emoji = Some(emoji.into());
        self
    }

    /// Checks the fields Discord allows for the button's style.
    // discord: developers/components/reference.mdx, "Button Structure":
    // labels of up to 80 characters, URLs of up to 512; premium buttons
    // have no custom_id, label, url or emoji. "Button Styles": a link
    // needs a url, a premium button a sku_id, the others a custom_id.
    fn check(&self, path: &str) -> Result<(), ValidationError> {
        if self.style == ButtonStyleType::Premium && (self.label.is_some() || self.emoji.is_some())
        {
            return Err(ValidationError::invalid(
                path,
                "a premium button shows the SKU's own label; remove its label and emoji",
            ));
        }
        let (has, needs) = match self.style {
            ButtonStyleType::Link => (
                self.url.is_some(),
                "a link button needs a URL; make it with `Button::link`",
            ),
            ButtonStyleType::Premium => (
                self.sku_id.is_some(),
                "a premium button needs a SKU; make it with `Button::premium`",
            ),
            ButtonStyleType::Primary
            | ButtonStyleType::Secondary
            | ButtonStyleType::Success
            | ButtonStyleType::Danger => (
                self.custom_id.is_some(),
                "a button with a color sends a custom ID; make it with `Button::primary` or one of \
                 the others",
            ),
            // A style of a newer Discord.
            _ => (true, ""),
        };
        if !has {
            return Err(ValidationError::invalid(path, needs));
        }
        if self.style != ButtonStyleType::Premium
            && self.emoji.is_none()
            && self.label.as_deref().is_none_or(str::is_empty)
        {
            return Err(ValidationError::invalid(
                path,
                "a button needs a label or an emoji",
            ));
        }
        if let Some(label) = &self.label {
            let chars = label.chars().count();
            if chars > 80 {
                return Err(ValidationError::new(
                    path,
                    "button label characters",
                    80,
                    chars,
                ));
            }
        }
        if let Some(url) = &self.url {
            let chars = url.chars().count();
            if chars > 512 {
                return Err(ValidationError::new(
                    path,
                    "button URL characters",
                    512,
                    chars,
                ));
            }
        }
        Ok(())
    }

    /// Greys the button out: it is shown but cannot be clicked.
    pub fn disabled(self) -> Self {
        self.disabled_if(true)
    }

    /// Greys the button out if `condition` is true and leaves it clickable
    /// if it is false, undoing an earlier [`disabled`](Self::disabled).
    /// Use it when the state is known only at runtime, such as a vote
    /// button that closes once the vote has ended.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::Button;
    ///
    /// let vote_closed = true;
    /// let button = Button::primary("Vote", "vote").disabled_if(vote_closed);
    /// assert_eq!(button, Button::primary("Vote", "vote").disabled());
    /// ```
    pub fn disabled_if(mut self, condition: bool) -> Self {
        self.disabled = condition;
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
    emoji: Option<ReactionEmoji>,
    default: bool,
}

impl SelectOption {
    /// A choice shown as `label`, sent as `value` (each up to 100
    /// characters).
    pub fn new(label: impl Into<Str>, value: impl Into<Str>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            description: None,
            emoji: None,
            default: false,
        }
    }

    /// Shows a Unicode emoji, such as `"🍕"`, before the label.
    /// A custom emoji works too: one the bot looked up
    /// ([`&Emoji`](rda_model::guild::Emoji)), its ID, written as in a message
    /// (`<:name:id>`, `<a:name:id>`), or as an
    /// [`AnyEmoji`](rda_model::utils::args::AnyEmoji), which reads what a user
    /// entered. An animated one given by its ID needs
    /// [`animated`](ReactionEmoji::animated), or Discord shows it still.
    pub fn emoji(mut self, emoji: impl Into<ReactionEmoji>) -> Self {
        self.emoji = Some(emoji.into());
        self
    }

    /// Adds a description under the label (up to 100 characters).
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Selects the choice initially.
    pub fn selected(self) -> Self {
        self.selected_if(true)
    }

    /// Selects the choice initially if `condition` is true and leaves it
    /// unselected if it is false, undoing an earlier
    /// [`selected`](Self::selected). Use it to show the user's current
    /// setting, such as `.selected_if(current == value)`.
    pub fn selected_if(mut self, condition: bool) -> Self {
        self.default = condition;
        self
    }
}

/// A select menu. It must be alone in its action row.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Select {
    id: Option<u32>,
    kind: SelectKind,
    custom_id: Str,
    placeholder: Option<Str>,
    min_values: Option<u8>,
    max_values: Option<u8>,
    defaults: Vec<DefaultValue>,
    channel_types: Vec<ChannelType>,
    disabled: bool,
    required: bool,
}

// discord: developers/components/reference.mdx, "String Select
// Structure" and "Select Option Structure": up to 25 options (a string
// menu needs one), placeholders up to 150 characters, min_values 0-25,
// max_values 1-25 (both default 1), option labels, values and
// descriptions up to 100 characters.
/// The most options of a string select menu, and the most items any
/// select menu lets the user pick.
pub const MAX_SELECT_OPTIONS: usize = 25;
/// The longest select menu placeholder.
pub const MAX_SELECT_PLACEHOLDER_CHARS: usize = 150;
/// The longest label, value or description of a select option.
pub const MAX_SELECT_OPTION_CHARS: usize = 100;

/// An item a user, role, mentionable or channel select menu shows as
/// selected when it appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DefaultValue {
    /// A user (user and mentionable menus).
    User(UserId),
    /// A role (role and mentionable menus).
    Role(RoleId),
    /// A channel (channel menus).
    Channel(ChannelId),
}

impl From<UserId> for DefaultValue {
    fn from(id: UserId) -> Self {
        Self::User(id)
    }
}

impl From<RoleId> for DefaultValue {
    fn from(id: RoleId) -> Self {
        Self::Role(id)
    }
}

impl From<ChannelId> for DefaultValue {
    fn from(id: ChannelId) -> Self {
        Self::Channel(id)
    }
}

impl Select {
    /// A select menu of `kind` sending `custom_id`. The constructors that
    /// name the kind ([`string`](Self::string), [`users`](Self::users),
    /// [`roles`](Self::roles), [`mentionables`](Self::mentionables),
    /// [`channels`](Self::channels)) read better; this one suits code
    /// that picks the kind at run time.
    pub fn new(custom_id: impl Into<Str>, kind: SelectKind) -> Self {
        Self {
            id: None,
            kind,
            custom_id: custom_id.into(),
            placeholder: None,
            min_values: None,
            max_values: None,
            defaults: Vec::new(),
            channel_types: Vec::new(),
            disabled: false,
            required: true,
        }
    }

    /// Items shown as selected when the menu appears, such as the roles a
    /// member has already: `UserId`, `RoleId` and `ChannelId` values, or
    /// [`DefaultValue`]s. They must fit the menu's kind (users and roles
    /// in a mentionable menu) and its [`min`](Self::min)/[`max`](Self::max)
    /// range; a
    /// string menu marks its choices with
    /// [`SelectOption::selected`] instead.
    pub fn default_values<V: Into<DefaultValue>>(
        mut self,
        values: impl IntoIterator<Item = V>,
    ) -> Self {
        self.defaults = values.into_iter().map(Into::into).collect();
        self
    }

    /// Limits a channel menu to channels of these types, such as
    /// [`ChannelType::GuildText`]; other kinds ignore it.
    pub fn channel_types(mut self, types: impl IntoIterator<Item = ChannelType>) -> Self {
        self.channel_types = types.into_iter().collect();
        self
    }

    /// Checks the default values against the kind and the values range.
    // discord: developers/components/reference.mdx, "Select Default Value
    // Structure": the count must be within min_values and max_values
    // (both default to 1).
    fn check_defaults(&self, path: &str) -> Result<(), ValidationError> {
        if self.defaults.is_empty() {
            return Ok(());
        }
        let fits = |value: &DefaultValue| {
            matches!(
                (&self.kind, value),
                (SelectKind::User, DefaultValue::User(_))
                    | (SelectKind::Role, DefaultValue::Role(_))
                    | (
                        SelectKind::Mentionable,
                        DefaultValue::User(_) | DefaultValue::Role(_)
                    )
                    | (SelectKind::Channel, DefaultValue::Channel(_))
            )
        };
        if let Some(index) = self.defaults.iter().position(|value| !fits(value)) {
            return Err(ValidationError::invalid(
                format!("{path}.default_values[{index}]"),
                "a default value must fit the select menu's kind (users or roles in a mentionable menu; none in a string menu)",
            ));
        }
        let max = usize::from(self.max_values.unwrap_or(1));
        if self.defaults.len() > max {
            return Err(ValidationError::new(
                path,
                "default values (at most max_values)",
                max,
                self.defaults.len(),
            ));
        }
        let min = usize::from(self.min_values.unwrap_or(1));
        if self.defaults.len() < min {
            return Err(ValidationError::new(
                path,
                "default values (at least min_values)",
                min,
                self.defaults.len(),
            ));
        }
        Ok(())
    }

    /// Checks the menu's own limits: the values range, the placeholder,
    /// and a string menu's options.
    fn check(&self, path: &str) -> Result<(), ValidationError> {
        let chars = |text: &str| text.chars().count();
        if let Some(placeholder) = &self.placeholder
            && chars(placeholder) > MAX_SELECT_PLACEHOLDER_CHARS
        {
            return Err(ValidationError::new(
                path,
                "placeholder characters",
                MAX_SELECT_PLACEHOLDER_CHARS,
                chars(placeholder),
            ));
        }
        let (min, max) = (
            usize::from(self.min_values.unwrap_or(1)),
            usize::from(self.max_values.unwrap_or(1)),
        );
        if min > MAX_SELECT_OPTIONS {
            return Err(ValidationError::new(
                path,
                "min_values (0 to 25)",
                MAX_SELECT_OPTIONS,
                min,
            ));
        }
        if !(1..=MAX_SELECT_OPTIONS).contains(&max) {
            return Err(ValidationError::new(
                path,
                "max_values (1 to 25)",
                MAX_SELECT_OPTIONS,
                max,
            ));
        }
        if min > max {
            return Err(ValidationError::new(
                path,
                "min_values (at most max_values, which defaults to 1)",
                max,
                min,
            ));
        }
        let Some(options) = self.choices() else {
            return Ok(());
        };
        if !(1..=MAX_SELECT_OPTIONS).contains(&options.len()) {
            return Err(ValidationError::new(
                path,
                "select options (1 to 25)",
                MAX_SELECT_OPTIONS,
                options.len(),
            ));
        }
        if options.len() < min {
            return Err(ValidationError::new(
                path,
                "select options (at least min_values)",
                min,
                options.len(),
            ));
        }
        // Discord also refuses menus whose options cannot be told apart,
        // and more preselected options than can be selected.
        let preselected = options.iter().filter(|option| option.default).count();
        if preselected > max {
            return Err(ValidationError::new(
                path,
                "selected options (at most max_values, which defaults to 1)",
                max,
                preselected,
            ));
        }
        for (index, option) in options.iter().enumerate() {
            let path = format!("{path}.options[{index}]");
            if option.label.is_empty() || option.value.is_empty() {
                return Err(ValidationError::invalid(
                    path,
                    "a select option needs a label and a value",
                ));
            }
            if options[..index].iter().any(|o| o.value == option.value) {
                return Err(ValidationError::invalid(
                    path,
                    "another option of the menu has the same value; values must differ",
                ));
            }
            let texts = [
                ("option label characters", Some(&option.label)),
                ("option value characters", Some(&option.value)),
                ("option description characters", option.description.as_ref()),
            ];
            for (what, text) in texts {
                if let Some(text) = text
                    && chars(text) > MAX_SELECT_OPTION_CHARS
                {
                    return Err(ValidationError::new(
                        path,
                        what,
                        MAX_SELECT_OPTION_CHARS,
                        chars(text),
                    ));
                }
            }
        }
        Ok(())
    }

    /// A string select menu: choices the bot defines, added with
    /// [`option`](Self::option) or [`options`](Self::options). Discord
    /// requires at least one choice.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::{Select, SelectOption};
    ///
    /// let menu = Select::string("toppings")
    ///     .options([
    ///         SelectOption::new("Cheese", "cheese").selected(),
    ///         SelectOption::new("Olives", "olives"),
    ///     ])
    ///     .placeholder("Pick toppings")
    ///     .min(1)
    ///     .max(2);
    /// # let _ = menu;
    /// ```
    pub fn string(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, SelectKind::String(Vec::new()))
    }

    /// A menu of the guild's users (members in a guild, the recipients in
    /// a DM).
    pub fn users(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, SelectKind::User)
    }

    /// A menu of the guild's roles.
    pub fn roles(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, SelectKind::Role)
    }

    /// A menu of users and roles.
    pub fn mentionables(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, SelectKind::Mentionable)
    }

    /// A menu of the guild's channels; limit the types with
    /// [`channel_types`](Self::channel_types).
    pub fn channels(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, SelectKind::Channel)
    }

    /// Adds a choice to a string menu; other kinds ignore it (their items
    /// come from Discord).
    pub fn option(mut self, option: SelectOption) -> Self {
        if let SelectKind::String(options) = &mut self.kind {
            options.push(option);
        }
        self
    }

    /// Adds every choice of `options` to a string menu, in order; other
    /// kinds ignore it.
    pub fn options(self, options: impl IntoIterator<Item = SelectOption>) -> Self {
        options.into_iter().fold(self, Self::option)
    }

    /// Text shown while nothing is selected (up to 150 characters).
    pub fn placeholder(mut self, placeholder: impl Into<Str>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    // discord: developers/components/reference.mdx, "String Select
    // Structure": min_values 0-25 and max_values 1-25, both default 1.
    /// The fewest items the user must select: 0 to 25, default 1. With 0
    /// the user can clear the selection; in a modal, 0 needs an
    /// [`optional`](Self::optional) menu.
    pub fn min(mut self, min: u8) -> Self {
        self.min_values = Some(min);
        self
    }

    /// The most items the user may select: 1 to 25, default 1.
    pub fn max(mut self, max: u8) -> Self {
        self.max_values = Some(max);
        self
    }

    /// Greys the menu out: it is shown but cannot be opened.
    pub fn disabled(self) -> Self {
        self.disabled_if(true)
    }

    /// Greys the menu out if `condition` is true and leaves it usable if it
    /// is false, undoing an earlier [`disabled`](Self::disabled). Use it
    /// when the state is known only at runtime.
    pub fn disabled_if(mut self, condition: bool) -> Self {
        self.disabled = condition;
        self
    }

    /// In a modal, lets the user submit without choosing anything; then
    /// [`min`](Self::min) may be 0. Messages ignore it.
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the menu optional in a modal if `condition` is true and
    /// required if it is false, undoing an earlier
    /// [`optional`](Self::optional). Messages ignore it.
    pub fn optional_if(mut self, condition: bool) -> Self {
        self.required = !condition;
        self
    }

    pub(crate) fn custom_id(&self) -> &str {
        &self.custom_id
    }

    pub(crate) fn is_required(&self) -> bool {
        self.required
    }

    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub(crate) fn min_values(&self) -> Option<u8> {
        self.min_values
    }

    pub(crate) fn choices(&self) -> Option<&[SelectOption]> {
        match &self.kind {
            SelectKind::String(options) => Some(options),
            _ => None,
        }
    }
}

/// Up to three texts next to an accessory: a button, an overflow menu or a
/// thumbnail.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Section {
    id: Option<u32>,
    texts: Vec<TextDisplay>,
    accessory: Box<Component>,
}

impl Section {
    /// A section of `texts` (one to three) next to `accessory`. A text is a
    /// string, or a [`TextDisplay`] to give it an [`id`](TextDisplay::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::{Button, Section, TextDisplay};
    ///
    /// let score = Section::new([TextDisplay::new("0 points").id(10)], Button::primary("+1", "add"))
    ///     .text("Press the button to score.");
    /// # let _ = score;
    /// ```
    pub fn new(
        texts: impl IntoIterator<Item = impl Into<TextDisplay>>,
        accessory: impl Into<Component>,
    ) -> Self {
        Self {
            id: None,
            texts: texts.into_iter().map(Into::into).collect(),
            accessory: Box::new(accessory.into()),
        }
    }

    /// Adds a text below the others; a section holds up to three.
    pub fn text(mut self, text: impl Into<TextDisplay>) -> Self {
        self.texts.push(text.into());
        self
    }

    pub(crate) fn texts(&self) -> impl ExactSizeIterator<Item = &str> {
        self.texts.iter().map(|text| &*text.content)
    }
}

/// A box around components, like an embed.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Container {
    id: Option<u32>,
    children: Vec<Component>,
    accent_color: Option<Color>,
    spoiler: bool,
}

impl Container {
    /// Adds a component at the end of the container. Unlike
    /// [`new`](Self::new), which takes components of one type, calls can
    /// add different ones.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::{Button, Component, Container};
    ///
    /// let card = Container::new([Component::text("## Rules")])
    ///     .text("Be nice.")
    ///     .component(Component::row([Button::primary("Accept", "accept")]));
    /// # let _ = card;
    /// ```
    pub fn component(mut self, component: impl Into<Component>) -> Self {
        self.children.push(component.into());
        self
    }

    /// Adds a button to the container: in the row of buttons added just before it
    /// while that has room (a row holds five), else in a new row. A button
    /// that is on its own in a [`component`](Self::component) call has no row
    /// around it, and Discord rejects the message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::{Button, Container};
    ///
    /// let card = Container::empty()
    ///     .text("## Rules")
    ///     .text("Be nice.")
    ///     .button(Button::primary("Accept", "accept"));
    /// # let _ = card;
    /// ```
    pub fn button(mut self, button: Button) -> Self {
        push_button(&mut self.children, button);
        self
    }

    /// Adds `buttons` in a row of their own, or in several when there are more
    /// than five.
    pub fn buttons(mut self, buttons: impl IntoIterator<Item = Button>) -> Self {
        push_buttons(&mut self.children, buttons);
        self
    }

    /// Adds a select menu, which has a row of its own.
    pub fn select(self, select: Select) -> Self {
        self.component(Component::row([select]))
    }

    /// Adds a text at the end of the container; Markdown works in it.
    pub fn text(self, text: impl Into<Str>) -> Self {
        self.component(Component::text(text))
    }

    /// A container without components, to add them one by one with
    /// [`text`](Self::text), [`button`](Self::button) and
    /// [`component`](Self::component). Discord needs at least one in it.
    pub fn empty() -> Self {
        Self::new(std::iter::empty::<Component>())
    }

    /// A container of `children`; add more with
    /// [`component`](Self::component) and [`text`](Self::text).
    pub fn new(children: impl IntoIterator<Item = impl Into<Component>>) -> Self {
        Self {
            id: None,
            children: children.into_iter().map(Into::into).collect(),
            accent_color: None,
            spoiler: false,
        }
    }

    /// Colors the container's left edge: a [`Color`] such as
    /// `Color::BLURPLE`, or `0xRRGGBB` as a `u32`.
    pub fn accent_color(mut self, color: impl Into<Color>) -> Self {
        self.accent_color = Some(color.into());
        self
    }

    /// Hides the content until clicked.
    pub fn spoiler(self) -> Self {
        self.spoiler_if(true)
    }

    /// Hides the content until clicked if `condition` is true and shows it
    /// openly if it is false, undoing an earlier
    /// [`spoiler`](Self::spoiler). Use it when only some content needs
    /// hiding, such as a spoiler setting chosen by the user.
    pub fn spoiler_if(mut self, condition: bool) -> Self {
        self.spoiler = condition;
        self
    }
}

/// Vertical space between components.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Separator {
    id: Option<u32>,
    divider: bool,
    large: bool,
}

impl Separator {
    /// Small space with a line.
    pub fn new() -> Self {
        Self {
            id: None,
            divider: true,
            large: false,
        }
    }

    /// Leaves out the line.
    pub fn invisible(self) -> Self {
        self.invisible_if(true)
    }

    /// Leaves out the line if `condition` is true and draws it if it is
    /// false, undoing an earlier [`invisible`](Self::invisible).
    pub fn invisible_if(mut self, condition: bool) -> Self {
        self.divider = !condition;
        self
    }

    /// Uses large space.
    pub fn large(self) -> Self {
        self.large_if(true)
    }

    /// Uses large space if `condition` is true and small space if it is
    /// false, undoing an earlier [`large`](Self::large).
    pub fn large_if(mut self, condition: bool) -> Self {
        self.large = condition;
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
    id: Option<u32>,
    url: Str,
    description: Option<Str>,
    spoiler: bool,
    size: Option<ThumbnailSize>,
}

impl Thumbnail {
    /// A thumbnail of the image at `url`.
    pub fn new(url: impl Into<Str>) -> Self {
        Self {
            id: None,
            url: url.into(),
            description: None,
            spoiler: false,
            size: None,
        }
    }

    /// How large the image is shown. Without it Discord shows the image
    /// large, and smaller where there is little room
    /// ([`ThumbnailSize::LargeResponsive`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::Thumbnail;
    /// use rda_model::component::ThumbnailSize;
    ///
    /// let icon = Thumbnail::new("https://example.com/icon.png")
    ///     .description("The bot's icon")
    ///     .size(ThumbnailSize::Small);
    /// # let _ = icon;
    /// ```
    pub fn size(mut self, size: ThumbnailSize) -> Self {
        self.size = Some(size);
        self
    }

    /// Alt text for the image, read by screen readers (up to 1024
    /// characters). Without it the accessibility check reports the
    /// thumbnail.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Blurs the image until clicked.
    pub fn spoiler(self) -> Self {
        self.spoiler_if(true)
    }

    /// Blurs the image until clicked if `condition` is true and shows it
    /// openly if it is false, undoing an earlier
    /// [`spoiler`](Self::spoiler).
    pub fn spoiler_if(mut self, condition: bool) -> Self {
        self.spoiler = condition;
        self
    }
}

/// A grid of one to ten images or videos (Components V2).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct MediaGallery {
    id: Option<u32>,
    items: Vec<MediaItem>,
}

impl MediaGallery {
    /// A gallery of `items` (one to ten).
    pub fn new(items: impl IntoIterator<Item = MediaItem>) -> Self {
        Self {
            id: None,
            items: items.into_iter().collect(),
        }
    }

    /// Adds an image or video at the end of the gallery.
    pub fn item(mut self, item: MediaItem) -> Self {
        self.items.push(item);
        self
    }
}

/// One image or video of a [`MediaGallery`].
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct MediaItem {
    url: Str,
    description: Option<Str>,
    spoiler: bool,
}

impl MediaItem {
    /// The media at `url` (an `https://` or `attachment://` URL).
    pub fn new(url: impl Into<Str>) -> Self {
        Self {
            url: url.into(),
            description: None,
            spoiler: false,
        }
    }

    /// Alt text for the media, read by screen readers (up to 1024
    /// characters). Without it the accessibility check reports the item.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Blurs the media until clicked.
    pub fn spoiler(self) -> Self {
        self.spoiler_if(true)
    }

    /// Blurs the media until clicked if `condition` is true and shows it
    /// openly if it is false, undoing an earlier
    /// [`spoiler`](Self::spoiler). Use it for galleries where only some
    /// items need hiding.
    pub fn spoiler_if(mut self, condition: bool) -> Self {
        self.spoiler = condition;
        self
    }
}

/// A file attached to the same message, shown in place among the
/// components (Components V2). Upload the file with the message and point
/// to it as `attachment://<filename>`; other URLs fail validation.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct FileDisplay {
    id: Option<u32>,
    url: Str,
    spoiler: bool,
}

impl FileDisplay {
    /// The attachment `filename` of the message: `FileDisplay::new("log.txt")`
    /// and `FileDisplay::new("attachment://log.txt")` mean the same.
    ///
    /// A plain name is changed as [`Upload::bytes`](super::upload::Upload::bytes)
    /// changes it (`my file.txt` is uploaded as `my_file.txt`), so give both
    /// the same name. An `attachment://` URL is taken as it is.
    pub fn new(filename: impl Into<Str>) -> Self {
        let filename = filename.into();
        let url = if filename.starts_with("attachment://") {
            filename
        } else {
            format!("attachment://{}", super::upload::clean_name(&filename)).into()
        };
        Self {
            id: None,
            url,
            spoiler: false,
        }
    }

    /// Hides the file until clicked.
    pub fn spoiler(self) -> Self {
        self.spoiler_if(true)
    }

    /// Hides the file until clicked if `condition` is true and shows it
    /// openly if it is false, undoing an earlier
    /// [`spoiler`](Self::spoiler).
    pub fn spoiler_if(mut self, condition: bool) -> Self {
        self.spoiler = condition;
        self
    }
}

// discord: developers/components/reference.mdx: the structures of each
// component type.
impl serde_core::Serialize for Component {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Raw(raw) => return raw.serialize(serializer),
            Self::OverflowMenu(menu) => return menu.serialize(serializer),
            Self::Collapsible(collapsible) => return collapsible.serialize(serializer),
            _ => {}
        }
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::ActionRow(row) => {
                map.serialize_entry("type", &MessageComponentType::ActionRow)?;
                map.serialize_entry("components", &row.components)?;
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
                if let Some(sku) = button.sku_id {
                    map.serialize_entry("sku_id", &sku)?;
                }
                if let Some(emoji) = &button.emoji {
                    map.serialize_entry("emoji", &Shown(emoji))?;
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
                if let Some(options) = select.choices() {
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
                if !select.defaults.is_empty() {
                    map.serialize_entry("default_values", &select.defaults)?;
                }
                if matches!(select.kind, SelectKind::Channel) && !select.channel_types.is_empty() {
                    map.serialize_entry("channel_types", &select.channel_types)?;
                }
                if select.disabled {
                    map.serialize_entry("disabled", &true)?;
                }
                if !select.required {
                    map.serialize_entry("required", &false)?;
                }
            }
            Self::TextDisplay(text) => {
                map.serialize_entry("type", &MessageComponentType::TextDisplay)?;
                map.serialize_entry("content", &text.content)?;
            }
            Self::Section(section) => {
                let texts: Vec<_> = section.texts.iter().cloned().map(Component::from).collect();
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
                if let Some(size) = &thumbnail.size {
                    map.serialize_entry("size", size)?;
                }
            }
            Self::MediaGallery(gallery) => {
                map.serialize_entry("type", &MessageComponentType::MediaGallery)?;
                map.serialize_entry("items", &gallery.items)?;
            }
            Self::File(file) => {
                map.serialize_entry("type", &MessageComponentType::File)?;
                map.serialize_entry("file", &Media(&file.url))?;
                if file.spoiler {
                    map.serialize_entry("spoiler", &true)?;
                }
            }
            Self::Raw(_) | Self::OverflowMenu(_) | Self::Collapsible(_) => {
                unreachable!("handled above")
            }
        }
        if let Some(id) = self.number() {
            map.serialize_entry("id", &id)?;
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
        if let Some(emoji) = &self.emoji {
            map.serialize_entry("emoji", &Shown(emoji))?;
        }
        if self.default {
            map.serialize_entry("default", &true)?;
        }
        map.end()
    }
}

/// Writes an emoji as a component has it: `{"name"}` for a Unicode emoji,
/// `{"id", "name", "animated"}` for a custom one.
pub(super) struct Shown<'a>(pub(super) &'a ReactionEmoji);

impl serde_core::Serialize for Shown<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if let Some(id) = self.0.id() {
            map.serialize_entry("id", &id)?;
        }
        // discord: discord-api-spec openapi.json, `ComponentEmojiForRequest`:
        // `name` is required, also with an ID, which decides alone.
        map.serialize_entry("name", self.0.name().unwrap_or("_"))?;
        if self.0.is_animated() {
            map.serialize_entry("animated", &true)?;
        }
        map.end()
    }
}

impl serde_core::Serialize for DefaultValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (id, kind) = match self {
            Self::User(id) => (id.get(), "user"),
            Self::Role(id) => (id.get(), "role"),
            Self::Channel(id) => (id.get(), "channel"),
        };
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("id", &id.to_string())?;
        map.serialize_entry("type", kind)?;
        map.end()
    }
}

impl serde_core::Serialize for MediaItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("media", &Media(&self.url))?;
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        if self.spoiler {
            map.serialize_entry("spoiler", &true)?;
        }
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
    use crate::api::UpdateWebhookMessageRequest;
    use crate::builders::Reply;

    fn json(value: &impl serde_core::Serialize) -> String {
        serde_json::to_string(value).unwrap()
    }

    #[test]
    fn buttons_share_a_row_of_five() {
        let button = |number: usize| Button::primary(number.to_string(), number.to_string());
        let rows = |reply: &Reply| -> Vec<usize> {
            let rows = serde_json::to_value(&reply.components).unwrap();
            let rows = rows.as_array().unwrap().iter();
            rows.map(|row| row["components"].as_array().unwrap().len())
                .collect()
        };
        let six = (0..6).fold(Reply::new(), |reply, n| reply.button(button(n)));
        assert_eq!(rows(&six), [5, 1]);
        let seven = Reply::new().button(button(9)).buttons((0..7).map(button));
        assert_eq!(rows(&seven), [1, 5, 2], "a row of their own");
        let menu = Select::string("menu").options([SelectOption::new("A", "a")]);
        let mixed = Reply::new().select(menu).button(button(1));
        assert_eq!(rows(&mixed), [1, 1], "a menu fills its row");
        assert!(validate(&mixed.components).is_ok());
        assert_eq!(rows(&Reply::new().buttons([])), [0; 0]);

        let card = Container::empty()
            .text("Hi")
            .button(button(1))
            .button(button(2));
        let card = serde_json::to_value(Component::from(card)).unwrap();
        assert_eq!(
            card["components"][1]["components"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn components_carry_their_number_once() {
        let numbered = Component::from(Separator::new().id(7));
        let json = serde_json::to_value(&numbered).unwrap();
        assert_eq!(json["id"], 7);
        let button = Component::row([Button::primary("Go", "go").id(8)]);
        assert_eq!(
            serde_json::to_value(&button).unwrap()["components"][0]["id"],
            8
        );
        assert!(validate(&[numbered.clone(), button]).is_ok());
        let text = Component::from(TextDisplay::new("Hi").id(9));
        assert_eq!(serde_json::to_value(&text).unwrap()["id"], 9);
        let row = Component::from(
            ActionRow::new([Button::primary("Go", "go")])
                .component(Button::danger("Stop", "stop"))
                .id(9),
        );
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["id"], 9);
        assert_eq!(json["components"].as_array().unwrap().len(), 2);
        assert!(validate(&[text, row]).is_err(), "both have the number 9");
        let error = validate(&[numbered.clone(), numbered]).unwrap_err();
        assert!(error.to_string().contains("same `id`"), "{error}");
    }

    #[test]
    fn section_texts_and_menu_items_share_the_numbers_of_the_message() {
        let section = |first, second, accessory| {
            let texts = [
                TextDisplay::new("One").id(first),
                TextDisplay::new("Two").id(second),
            ];
            let button = Button::primary("Go", "go").id(accessory);
            validate(&[Section::new(texts, button).into()])
        };
        assert!(section(1, 2, 3).is_ok());
        assert!(section(0, 0, 0).is_ok(), "0 is the same as no number");
        let error = section(1, 1, 3).unwrap_err();
        assert_eq!(error.path, "components[0].components[1]");
        let error = section(1, 2, 2).unwrap_err();
        assert_eq!(error.path, "components[0].accessory");

        let menu = |id| {
            let items = [
                MenuItem::new("Kick", "kick").id(4),
                MenuItem::new("Ban", "ban").id(id),
            ];
            validate(&[Component::row([OverflowMenu::new(items)])])
        };
        assert!(menu(5).is_ok());
        let error = menu(4).unwrap_err();
        assert!(error.path.ends_with("groups[0].components[1]"), "{error}");
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        assert_eq!(
            Button::primary("A", "a").disabled_if(true),
            Button::primary("A", "a").disabled()
        );
        assert_eq!(
            Button::primary("A", "a").disabled().disabled_if(false),
            Button::primary("A", "a")
        );
        assert_eq!(
            SelectOption::new("A", "a").selected_if(true),
            SelectOption::new("A", "a").selected()
        );
        assert_eq!(
            SelectOption::new("A", "a").selected().selected_if(false),
            SelectOption::new("A", "a")
        );
        assert_eq!(
            Select::users("u").disabled_if(true),
            Select::users("u").disabled()
        );
        assert_eq!(
            Select::users("u").disabled().disabled_if(false),
            Select::users("u")
        );
        assert_eq!(
            Separator::new().invisible_if(true).large_if(true),
            Separator::new().invisible().large()
        );
        assert_eq!(
            Separator::new()
                .invisible()
                .large()
                .invisible_if(false)
                .large_if(false),
            Separator::new()
        );
        let container = || Container::new([Component::text("a")]);
        assert_eq!(container().spoiler_if(true), container().spoiler());
        assert_eq!(container().spoiler().spoiler_if(false), container());
        let thumbnail = || Thumbnail::new("https://x.y/a.png");
        assert_eq!(thumbnail().spoiler_if(true), thumbnail().spoiler());
        assert_eq!(thumbnail().spoiler().spoiler_if(false), thumbnail());
        let item = || MediaItem::new("https://x.y/a.png");
        assert_eq!(item().spoiler_if(true), item().spoiler());
        assert_eq!(item().spoiler().spoiler_if(false), item());
        let file = || FileDisplay::new("log.txt");
        assert_eq!(file().spoiler_if(true), file().spoiler());
        assert_eq!(file().spoiler().spoiler_if(false), file());
        assert_eq!(
            json(&Component::from(file().spoiler_if(false))),
            json(&Component::from(file()))
        );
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
        .accent_color(Color::BLURPLE);
        assert_eq!(
            json(&Component::from(card)),
            r#"{"type":17,"components":[{"type":9,"components":[{"type":10,"content":"**Title**"}],"accessory":{"type":11,"media":{"url":"https://x.y/a.png"}}},{"type":14,"divider":true,"spacing":1},{"type":10,"content":"body"}],"accent_color":5793266}"#
        );
    }

    #[test]
    fn newer_components_serialize_and_validate() {
        let sku = SkuId::new(7).unwrap();
        let emoji = rda_model::id::EmojiId::new(9).unwrap();
        assert_eq!(
            json(&Component::from(Button::premium(sku))),
            r#"{"type":2,"style":6,"sku_id":"7"}"#
        );
        assert_eq!(
            json(&Component::from(
                Button::primary("Party", "p")
                    .emoji(ReactionEmoji::custom(emoji, "party").animated())
            )),
            r#"{"type":2,"style":1,"label":"Party","custom_id":"p","emoji":{"id":"9","name":"party","animated":true}}"#
        );
        assert_eq!(
            json(&Component::from(
                Button::link("Go", "https://x.y").emoji(emoji)
            )),
            r#"{"type":2,"style":5,"label":"Go","url":"https://x.y","emoji":{"id":"9","name":"_"}}"#
        );
        assert!(validate(&[Component::row([Button::premium(sku).emoji("x")])]).is_err());
        for wrong in [
            Button::primary("", "p"),
            Button::link("", "https://x.y"),
            Button::primary("Open", "p").style(ButtonStyleType::Link),
            Button::primary("Buy", "p").style(ButtonStyleType::Premium),
            Button::link("Go", "https://x.y").style(ButtonStyleType::Success),
        ] {
            assert!(
                validate(&[Component::row([wrong.clone()])]).is_err(),
                "{wrong:?}"
            );
        }
        let icon_only = Button::primary("", "p")
            .emoji("x")
            .style(ButtonStyleType::Danger);
        assert!(validate(&[Component::row([icon_only])]).is_ok());

        let gallery = MediaGallery::new([
            MediaItem::new("https://x.y/a.png").description("A cat"),
            MediaItem::new("attachment://b.png").spoiler(),
        ]);
        assert_eq!(
            json(&Component::from(gallery.clone())),
            r#"{"type":12,"items":[{"media":{"url":"https://x.y/a.png"},"description":"A cat"},{"media":{"url":"attachment://b.png"},"spoiler":true}]}"#
        );
        let mut issues = Vec::new();
        accessibility(&[gallery.into()], &mut issues);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "components[0].items[1]");
        assert!(validate(&[MediaGallery::new([]).into()]).is_err());

        assert_eq!(
            json(&Component::from(FileDisplay::new("log.txt").spoiler())),
            r#"{"type":13,"file":{"url":"attachment://log.txt"},"spoiler":true}"#
        );
        assert!(Component::from(FileDisplay::new("x")).is_v2());
    }

    #[test]
    fn select_defaults_fit_the_kind_and_range() {
        let user = UserId::new(1).unwrap();
        let role = RoleId::new(2).unwrap();
        let menu = Select::mentionables("who")
            .min(1)
            .max(2)
            .default_values([DefaultValue::User(user), DefaultValue::Role(role)]);
        assert_eq!(
            json(&Component::from(menu.clone())),
            r#"{"type":7,"custom_id":"who","min_values":1,"max_values":2,"default_values":[{"id":"1","type":"user"},{"id":"2","type":"role"}]}"#
        );
        assert!(validate(&[Component::row([menu])]).is_ok());

        let wrong = Select::new("r", SelectKind::Role).default_values([user]);
        assert_eq!(
            validate(&[Component::row([wrong])]).unwrap_err().path,
            "components[0].components[0].default_values[0]"
        );
        let too_many = Select::new("u", SelectKind::User).default_values([user, user]);
        assert!(validate(&[Component::row([too_many])]).is_err());

        let channels =
            Select::new("c", SelectKind::Channel).channel_types([ChannelType::GuildText]);
        assert!(json(&Component::from(channels)).contains(r#""channel_types":[0]"#));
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
            Component::from(Select::string("s").option(SelectOption::new("a", "a"))),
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
    fn select_menus_keep_to_their_limits() {
        let check = |menu: Select| {
            validate(&[Component::row([menu])])
                .err()
                .map(|error| error.what)
        };
        let fruit = || Select::string("fruit").option(SelectOption::new("Apple", "apple"));
        assert_eq!(check(fruit()), None);
        assert_eq!(
            check(Select::string("none")),
            Some("select options (1 to 25)")
        );
        let many = (0..26).map(|i| SelectOption::new("o", format!("{i}")));
        assert_eq!(
            check(Select::string("many").options(many)),
            Some("select options (1 to 25)")
        );
        assert_eq!(
            check(fruit().placeholder("p".repeat(151))),
            Some("placeholder characters")
        );
        assert_eq!(check(fruit().placeholder("p".repeat(150))), None);
        let long = "x".repeat(101);
        assert_eq!(
            check(Select::string("s").option(SelectOption::new(long.as_str(), "v"))),
            Some("option label characters")
        );
        assert_eq!(
            check(Select::string("s").option(SelectOption::new("l", long.as_str()))),
            Some("option value characters")
        );
        assert_eq!(
            check(fruit().option(SelectOption::new("l", "w").description(long.as_str()))),
            Some("option description characters")
        );
        assert_eq!(
            check(Select::users("u").max(0)),
            Some("max_values (1 to 25)")
        );
        assert_eq!(
            check(Select::users("u").max(26)),
            Some("max_values (1 to 25)")
        );
        assert_eq!(
            check(Select::users("u").min(26).max(25)),
            Some("min_values (0 to 25)")
        );
        assert_eq!(
            check(Select::users("u").min(3).max(2)),
            Some("min_values (at most max_values, which defaults to 1)")
        );
        assert_eq!(
            check(Select::users("u").min(2)),
            Some("min_values (at most max_values, which defaults to 1)")
        );
        assert_eq!(check(Select::users("u").min(0).max(25)), None);
        assert_eq!(
            check(fruit().min(2).max(2)),
            Some("select options (at least min_values)")
        );
        let (one, two) = (UserId::new(1).unwrap(), UserId::new(2).unwrap());
        assert_eq!(
            check(Select::users("u").min(2).max(3).default_values([one])),
            Some("default values (at least min_values)")
        );
        assert_eq!(
            check(Select::users("u").min(2).max(3).default_values([one, two])),
            None
        );
        assert!(
            json(&Component::from(Select::users("u").optional())).contains(r#""required":false"#)
        );
        assert!(!json(&Component::from(Select::users("u"))).contains("required"));
    }

    #[test]
    fn components_sit_only_where_discord_takes_them() {
        let button = || Component::from(Button::primary("b", "b"));
        let menu = || Component::from(Select::users("u"));
        let row = || Component::row([Button::primary("r", "r")]);
        let at = |components: &[Component], v2| {
            validate_message(components, v2)
                .err()
                .map(|error| error.path)
        };

        // Legacy messages: action rows only, at most five.
        assert_eq!(at(&[button()], false).as_deref(), Some("components[0]"));
        assert_eq!(at(&[menu()], false).as_deref(), Some("components[0]"));
        let rows: Vec<_> = (0..6)
            .map(|i| Component::row([Button::primary("r", format!("r{i}"))]))
            .collect();
        assert_eq!(
            validate_message(&rows, false).unwrap_err().what,
            "action rows in a message without Components V2"
        );
        assert!(validate_message(&rows[..5], false).is_ok());
        assert!(
            validate_message(&rows, true).is_ok(),
            "V2 counts components"
        );
        assert!(validate(&[button()]).is_err(), "inferred: not V2");

        // V2 messages: no bare buttons, selects or thumbnails at the top.
        let thumbnail = || Component::from(Thumbnail::new("https://x.y/a.png"));
        for bare in [button(), menu(), thumbnail()] {
            assert!(validate_message(&[bare], true).is_err());
        }

        // Rows hold buttons or one select, never nothing or another row.
        assert!(at(&[Component::row(Vec::<Component>::new())], false).is_some());
        assert_eq!(
            at(&[Component::row([row()])], false).as_deref(),
            Some("components[0].components[0]")
        );
        assert!(at(&[Component::row([Component::text("t")])], true).is_some());

        // Accessories are buttons or thumbnails; no section in a section.
        let section = |accessory: Component| Component::from(Section::new(["t"], accessory));
        assert!(at(&[section(button())], true).is_none());
        assert!(at(&[section(thumbnail())], true).is_none());
        assert_eq!(
            at(&[section(section(button()))], true).as_deref(),
            Some("components[0].accessory")
        );
        assert!(at(&[section(row())], true).is_some());

        // Containers hold V2 content and rows, but no containers or bare
        // buttons.
        let inner = Component::from(Container::new([Component::text("t")]));
        assert_eq!(
            at(&[Container::new([inner]).into()], true).as_deref(),
            Some("components[0].components[0]")
        );
        assert!(at(&[Container::new([button()]).into()], true).is_some());
        assert!(
            at(
                &[Container::new([row(), Component::text("t")]).into()],
                true
            )
            .is_none()
        );

        // A reply that sets the flag itself is checked as V2.
        let flagged = rows.into_iter().fold(
            Reply::new().flags(rda_model::message::MessageFlags::IS_COMPONENTS_V2),
            Reply::component,
        );
        assert!(flagged.validate().is_ok());
    }

    #[test]
    fn a_v2_reply_sets_its_flag_and_an_edit_to_v2_clears_the_old_fields() {
        let reply = Reply::new().component(Component::text("hello"));
        assert!(reply.is_v2());
        assert_eq!(
            json(&UpdateWebhookMessageRequest::from(reply)),
            r#"{"allowed_mentions":{"parse":[]},"components":[{"type":10,"content":"hello"}],"content":null,"embeds":null,"flags":32768,"poll":null}"#
        );
    }

    #[test]
    fn alt_text_over_1024_characters_is_refused() {
        let long = "a".repeat(MAX_ALT_TEXT_CHARS + 1);
        let fits = "a".repeat(MAX_ALT_TEXT_CHARS);
        let thumbnail = |text: &str| {
            Component::from(Section::new(
                ["t"],
                Thumbnail::new("https://x.y/a.png").description(text),
            ))
        };
        let gallery = |text: &str| {
            Component::from(MediaGallery::new([
                MediaItem::new("https://x.y/a.png").description("A cat"),
                MediaItem::new("https://x.y/b.png").description(text),
            ]))
        };

        assert!(validate(&[thumbnail(&fits), gallery(&fits)]).is_ok());
        let error = validate(&[thumbnail(&long)]).unwrap_err();
        assert_eq!(error.path, "components[0].accessory.description");
        assert_eq!((error.limit, error.actual), (1024, 1025));
        let error = validate(&[gallery(&long)]).unwrap_err();
        assert_eq!(error.path, "components[0].items[1].description");
    }

    #[test]
    fn a_section_needs_text_in_each_of_its_texts() {
        let section = |texts: [&str; 2]| {
            [Component::from(Section::new(
                texts.map(str::to_owned),
                Button::primary("Go", "go"),
            ))]
        };
        validate(&section(["One", "Two"])).unwrap();
        let error = validate(&section(["One", ""])).unwrap_err();
        assert!(error.to_string().contains("needs text"), "{error}");
    }

    #[test]
    fn a_file_is_found_under_the_name_it_is_uploaded_with() {
        use crate::builders::upload::Upload;

        let name = "monthly report (1).txt";
        let upload = Upload::bytes(name, "data");
        let json = serde_json::to_value(Component::from(FileDisplay::new(name))).unwrap();
        assert_eq!(
            json["file"]["url"],
            format!("attachment://{}", upload.name())
        );
        let json = serde_json::to_value(Component::from(FileDisplay::new("attachment://a.txt")));
        assert_eq!(json.unwrap()["file"]["url"], "attachment://a.txt");
    }

    #[test]
    fn disabling_covers_the_items_of_an_overflow_menu() {
        let menu = |edit: fn(MenuItem) -> MenuItem| {
            Component::row([OverflowMenu::new([
                edit(MenuItem::new("Edit", "edit")),
                MenuItem::link("Rules", "https://example.com"),
            ])])
        };
        assert_eq!(
            Reply::new()
                .component(menu(|item| item))
                .disable_components(),
            Reply::new().component(menu(MenuItem::disabled))
        );
    }

    #[test]
    fn texts_of_a_section_and_menu_items_carry_their_ids() {
        use crate::builders::component::{MenuItem, OverflowMenu};

        let section = Component::from(
            Section::new(
                [TextDisplay::new("0 votes").id(10)],
                OverflowMenu::new([MenuItem::new("Close", "close").id(12)]),
            )
            .text("Vote now"),
        );
        let json = serde_json::to_value(&section).unwrap();
        assert_eq!(json["components"][0]["id"], 10);
        assert!(json["components"][1].get("id").is_none());
        assert_eq!(json["accessory"]["groups"][0]["components"][0]["id"], 12);
    }

    #[test]
    fn page_buttons_lead_to_the_next_pages_and_stop_at_the_ends() {
        let json = |page, pages| {
            let row = Component::page_buttons(page, pages, |page| format!("top:{page}"));
            validate(std::slice::from_ref(&row)).unwrap();
            serde_json::to_value(row).unwrap()["components"].clone()
        };
        let middle = json(2, 10);
        assert_eq!(middle[0]["custom_id"], "top:1");
        assert_eq!(middle[0]["emoji"]["name"], "◀️");
        assert_eq!(middle[0].get("label"), None);
        assert_eq!(middle[1]["label"], "2 / 10");
        assert_eq!(middle[1]["disabled"], true);
        assert_eq!(middle[2]["custom_id"], "top:3");
        assert_eq!(middle[2].get("disabled"), None);
        let only = json(1, 1);
        assert_eq!(only[0]["disabled"], true);
        assert_eq!(only[2]["disabled"], true);
    }

    #[test]
    fn one_button_of_a_reply_is_changed_wherever_it_is() {
        use crate::builders::Reply;

        let reply = |take: Button| {
            let row = Component::row([Button::secondary("Close", "close"), take]);
            Reply::new().component(Container::new([row]))
        };
        let taken = reply(Button::primary("Take", "take")).change_button("take", |button| {
            button
                .label("Taken")
                .style(ButtonStyleType::Success)
                .disabled()
        });
        assert_eq!(taken, reply(Button::success("Taken", "take").disabled()));
        let same = reply(Button::primary("Take", "take"));
        assert_eq!(
            same.clone().change_button("nothing", Button::disabled),
            same
        );
    }
}
