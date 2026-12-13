//! Modals: popup forms opened as the answer to an interaction.

use rda_model::component::{MessageComponentType, TextInputStyleType};
use rda_model::interaction::InteractionCallbackType;
use rda_model::json::FromJson as _;
use rda_model::raw::RawValue;
use rda_model::str::Str;
use serde_core::ser::{SerializeMap, Serializer};

use super::ValidationError;
use super::component::{Component, MAX_CUSTOM_ID_CHARS, Select};
use crate::api::{ModalInteractionCallbackRequest, ModalInteractionCallbackRequestData};

// discord: developers/interactions/receiving-and-responding.mdx, "Modal":
// custom_id 1-100 characters, title up to 45, 1 to 5 components;
// components/reference.mdx, "Label" (label up to 45, description up to
// 100) and "Text Input" (lengths and value up to 4000, placeholder up to
// 100).
/// The longest modal title.
pub const MAX_TITLE_CHARS: usize = 45;
/// The most top-level components in a modal.
pub const MAX_MODAL_COMPONENTS: usize = 5;
const MAX_LABEL_CHARS: usize = 45;
const MAX_DESCRIPTION_CHARS: usize = 100;
const MAX_INPUT_CHARS: usize = 4000;
const MAX_PLACEHOLDER_CHARS: usize = 100;

/// A modal: a title and up to five fields or texts.
///
/// # Examples
///
/// ```
/// use rda_http::builders::modal::{Modal, TextInput};
///
/// let modal = Modal::new("feedback", "Feedback")
///     .label("What went well?", TextInput::paragraph("good"))
///     .label("Your name", TextInput::short("name").optional());
/// assert!(modal.validate().is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Modal {
    custom_id: Str,
    title: Str,
    components: Vec<ModalComponent>,
}

/// One top-level component of a [`Modal`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ModalComponent {
    /// A field with a label above it.
    Label(Label),
    /// Markdown text.
    Text(Str),
}

/// A labelled field of a [`Modal`].
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Label {
    label: Str,
    description: Option<Str>,
    input: ModalInput,
}

impl Label {
    /// A field labelled `label` with `input`.
    pub fn new(label: impl Into<Str>, input: impl Into<ModalInput>) -> Self {
        Self {
            label: label.into(),
            description: None,
            input: input.into(),
        }
    }

    /// Adds a description to the label.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// What a [`Label`] holds.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ModalInput {
    /// A text box.
    TextInput(TextInput),
    /// A select menu.
    Select(Select),
}

impl From<TextInput> for ModalInput {
    fn from(input: TextInput) -> Self {
        Self::TextInput(input)
    }
}

impl From<Select> for ModalInput {
    fn from(select: Select) -> Self {
        Self::Select(select)
    }
}

/// A text box in a modal. Required unless made [`optional`](Self::optional).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct TextInput {
    custom_id: Str,
    style: TextInputStyleType,
    min_length: Option<u16>,
    max_length: Option<u16>,
    required: bool,
    value: Option<Str>,
    placeholder: Option<Str>,
}

impl TextInput {
    fn new(custom_id: impl Into<Str>, style: TextInputStyleType) -> Self {
        Self {
            custom_id: custom_id.into(),
            style,
            min_length: None,
            max_length: None,
            required: true,
            value: None,
            placeholder: None,
        }
    }

    /// A one-line text box.
    pub fn short(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, TextInputStyleType::Short)
    }

    /// A multi-line text box.
    pub fn paragraph(custom_id: impl Into<Str>) -> Self {
        Self::new(custom_id, TextInputStyleType::Paragraph)
    }

    /// The allowed length of the answer (Discord allows up to 4000).
    pub fn length(mut self, min: u16, max: u16) -> Self {
        self.min_length = Some(min);
        self.max_length = Some(max);
        self
    }

    /// Lets the user leave the box empty.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Fills the box in advance.
    pub fn value(mut self, value: impl Into<Str>) -> Self {
        self.value = Some(value.into());
        self
    }

    /// Text shown while the box is empty.
    pub fn placeholder(mut self, placeholder: impl Into<Str>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }
}

impl Modal {
    /// An empty modal sending `custom_id` when submitted.
    pub fn new(custom_id: impl Into<Str>, title: impl Into<Str>) -> Self {
        Self {
            custom_id: custom_id.into(),
            title: title.into(),
            components: Vec::new(),
        }
    }

    /// Adds a field labelled `label`.
    pub fn label(self, label: impl Into<Str>, input: impl Into<ModalInput>) -> Self {
        self.field(Label::new(label, input))
    }

    /// Adds a field.
    pub fn field(mut self, label: Label) -> Self {
        self.components.push(ModalComponent::Label(label));
        self
    }

    /// Adds markdown text.
    pub fn text(mut self, content: impl Into<Str>) -> Self {
        self.components.push(ModalComponent::Text(content.into()));
        self
    }

    /// Checks the modal against Discord's limits.
    ///
    /// # Errors
    ///
    /// The first rule broken: the custom ID or title length, the number of
    /// components (1 to 5), a label, description, length or placeholder
    /// over its limit, or a custom ID used twice.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let chars = |text: &str| text.chars().count();
        let id = chars(&self.custom_id);
        if !(1..=MAX_CUSTOM_ID_CHARS).contains(&id) {
            return Err(ValidationError::new(
                "custom_id",
                "characters (1 to 100)",
                MAX_CUSTOM_ID_CHARS,
                id,
            ));
        }
        if chars(&self.title) > MAX_TITLE_CHARS {
            return Err(ValidationError::new(
                "title",
                "characters",
                MAX_TITLE_CHARS,
                chars(&self.title),
            ));
        }
        let count = self.components.len();
        if !(1..=MAX_MODAL_COMPONENTS).contains(&count) {
            return Err(ValidationError::new(
                "components",
                "components (1 to 5)",
                MAX_MODAL_COMPONENTS,
                count,
            ));
        }
        let mut ids: Vec<&str> = Vec::new();
        for (index, component) in self.components.iter().enumerate() {
            let ModalComponent::Label(label) = component else {
                continue;
            };
            let path = format!("components[{index}]");
            let over = |what, limit, text: &str| {
                (chars(text) > limit)
                    .then(|| ValidationError::new(path.clone(), what, limit, chars(text)))
            };
            if let Some(error) = over("label characters", MAX_LABEL_CHARS, &label.label) {
                return Err(error);
            }
            if let Some(error) = label
                .description
                .as_deref()
                .and_then(|text| over("description characters", MAX_DESCRIPTION_CHARS, text))
            {
                return Err(error);
            }
            let input_id = match &label.input {
                ModalInput::TextInput(input) => {
                    let length = input
                        .max_length
                        .max(input.min_length)
                        .map_or(0, usize::from);
                    if length > MAX_INPUT_CHARS {
                        return Err(ValidationError::new(
                            path,
                            "text input length",
                            MAX_INPUT_CHARS,
                            length,
                        ));
                    }
                    if let Some(error) = input
                        .value
                        .as_deref()
                        .and_then(|text| over("value characters", MAX_INPUT_CHARS, text))
                    {
                        return Err(error);
                    }
                    if let Some(error) = input.placeholder.as_deref().and_then(|text| {
                        over("placeholder characters", MAX_PLACEHOLDER_CHARS, text)
                    }) {
                        return Err(error);
                    }
                    &*input.custom_id
                }
                ModalInput::Select(select) => {
                    super::component::validate(std::slice::from_ref(&Component::Select(
                        select.clone(),
                    )))?;
                    select.custom_id()
                }
            };
            if ids.contains(&input_id) {
                return Err(ValidationError::duplicate(path, input_id));
            }
            ids.push(input_id);
        }
        Ok(())
    }
}

impl From<Modal> for ModalInteractionCallbackRequest {
    /// The callback that opens the modal.
    fn from(modal: Modal) -> Self {
        let components = modal.components.iter().map(|component| {
            // Our own types always serialize to valid JSON.
            let mut json = serde_json::to_vec(component).expect("a modal component serializes");
            RawValue::from_json(&mut json).expect("serialized JSON parses")
        });
        let data =
            ModalInteractionCallbackRequestData::new(components, modal.custom_id, modal.title);
        Self::new(data, InteractionCallbackType::Modal)
    }
}

impl serde_core::Serialize for ModalComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(content) => Component::TextDisplay(content.clone()).serialize(serializer),
            Self::Label(label) => {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("type", &MessageComponentType::Label)?;
                map.serialize_entry("label", &label.label)?;
                if let Some(description) = &label.description {
                    map.serialize_entry("description", description)?;
                }
                match &label.input {
                    ModalInput::TextInput(input) => map.serialize_entry("component", input)?,
                    ModalInput::Select(select) => {
                        map.serialize_entry("component", &Component::Select(select.clone()))?;
                    }
                }
                map.end()
            }
        }
    }
}

impl serde_core::Serialize for TextInput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::TextInput)?;
        map.serialize_entry("custom_id", &self.custom_id)?;
        map.serialize_entry("style", &self.style)?;
        if let Some(min) = self.min_length {
            map.serialize_entry("min_length", &min)?;
        }
        if let Some(max) = self.max_length {
            map.serialize_entry("max_length", &max)?;
        }
        if !self.required {
            map.serialize_entry("required", &false)?;
        }
        if let Some(value) = &self.value {
            map.serialize_entry("value", value)?;
        }
        if let Some(placeholder) = &self.placeholder {
            map.serialize_entry("placeholder", placeholder)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_modal_serializes_its_labels_and_inputs() {
        let modal = Modal::new("feedback", "Feedback")
            .text("Tell us")
            .label("Name", TextInput::short("name").length(1, 32).optional());
        let body = ModalInteractionCallbackRequest::from(modal);
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"data":{"components":[{"type":10,"content":"Tell us"},{"type":18,"label":"Name","component":{"type":4,"custom_id":"name","style":1,"min_length":1,"max_length":32,"required":false}}],"custom_id":"feedback","title":"Feedback"},"type":9}"#
        );
    }

    #[test]
    fn modal_limits_are_checked() {
        assert!(
            Modal::new("m", "t").validate().is_err(),
            "at least one component"
        );
        let long_title = Modal::new("m", "x".repeat(46)).text("a");
        assert_eq!(long_title.validate().unwrap_err().path, "title");
        let six = (0..6).fold(Modal::new("m", "t"), |modal, i| modal.text(format!("{i}")));
        assert!(six.validate().is_err());
        let twice = Modal::new("m", "t")
            .label("a", TextInput::short("x"))
            .label("b", TextInput::short("x"));
        assert_eq!(
            twice.validate().unwrap_err().duplicate.as_deref(),
            Some("x")
        );
    }
}
