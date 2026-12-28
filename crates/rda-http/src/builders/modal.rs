//! Modals: popup forms opened as the answer to an interaction.

use rda_model::color::Color;
use rda_model::command::is_file_type;
use rda_model::component::{MessageComponentType, TextInputStyleType};
use rda_model::raw::RawValue;
use rda_model::str::Str;
use serde_core::ser::{SerializeMap, Serializer};

use super::ValidationError;
use super::component::{Component, MAX_CUSTOM_ID_CHARS, Select, TextDisplay, component_ids};
use crate::api::{ModalInteractionCallbackData, ModalInteractionCallbackRequest};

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
// discord: discord-api-spec openapi.json,
// TextDisplayComponentForModalRequest: `content` has 1 to 4000 characters.
const MAX_TEXT_CHARS: usize = 4000;
const MAX_PLACEHOLDER_CHARS: usize = 100;

/// A form (Discord calls it a modal): a title and up to five fields or texts.
///
/// # Examples
///
/// ```
/// use rda_http::builders::modal::{Form, TextInput};
///
/// let modal = Form::new("feedback", "Feedback")
///     .label("What went well?", TextInput::paragraph("good"))
///     .label("Your name", TextInput::short("name").optional());
/// assert!(modal.validate().is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Form {
    custom_id: Str,
    title: Str,
    components: Vec<ModalComponent>,
    /// A field that a change was meant for and that the form does not have.
    unknown_field: Option<Str>,
}

/// One top-level component of a [`Form`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ModalComponent {
    /// A field with a label above it.
    Label(Label),
    /// Markdown text.
    Text(TextDisplay),
    /// Any top-level component, as raw JSON, for one that this version of RDA
    /// does not know. RDA does not look inside it: it counts as one of the
    /// five components, and nothing else about it is checked. What the user
    /// entered is in the submission's raw data.
    Raw(RawValue),
}

/// A labelled field of a [`Form`].
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Label {
    id: Option<u32>,
    label: Str,
    description: Option<Str>,
    input: ModalInput,
}

impl Label {
    /// A field labelled `label` (up to 45 characters) with `input`.
    pub fn new(label: impl Into<Str>, input: impl Into<ModalInput>) -> Self {
        Self {
            id: None,
            label: label.into(),
            description: None,
            input: input.into(),
        }
    }

    /// Adds a description to the label (up to 100 characters).
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }
}

component_ids!(
    Label,
    FileUpload,
    RadioGroup,
    CheckboxGroup,
    Checkbox,
    ColorPicker,
    TextInput,
);

/// What a [`Label`] holds.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ModalInput {
    /// A text box.
    TextInput(TextInput),
    /// A select menu.
    Select(Select),
    /// A file picker.
    FileUpload(FileUpload),
    /// A single choice among two to ten options.
    RadioGroup(RadioGroup),
    /// Several choices among one to ten options.
    CheckboxGroup(CheckboxGroup),
    /// One yes/no box.
    Checkbox(Checkbox),
    /// A color.
    ColorPicker(ColorPicker),
}

impl ModalInput {
    fn custom_id(&self) -> &str {
        match self {
            Self::TextInput(input) => &input.custom_id,
            Self::Select(select) => select.custom_id(),
            Self::FileUpload(input) => &input.custom_id,
            Self::RadioGroup(input) => &input.custom_id,
            Self::CheckboxGroup(input) => &input.custom_id,
            Self::Checkbox(input) => &input.custom_id,
            Self::ColorPicker(input) => &input.custom_id,
        }
    }
}

impl ModalInput {
    /// The [`id`](TextInput::id) that was given to it.
    fn number(&self) -> Option<u32> {
        match self {
            Self::TextInput(input) => input.id,
            Self::Select(select) => Component::Select(select.clone()).number(),
            Self::FileUpload(input) => input.id,
            Self::RadioGroup(input) => input.id,
            Self::CheckboxGroup(input) => input.id,
            Self::Checkbox(input) => input.id,
            Self::ColorPicker(input) => input.id,
        }
    }
}

impl ModalComponent {
    /// The `id`s that were given to it and to the input inside.
    fn numbers(&self) -> [Option<u32>; 2] {
        match self {
            Self::Text(text) => [Component::from(text.clone()).number(), None],
            Self::Label(label) => [label.id, label.input.number()],
            Self::Raw(_) => [None, None],
        }
    }
}

macro_rules! into_input {
    ($($variant:ident),*) => {$(
        impl From<$variant> for ModalInput {
            fn from(input: $variant) -> Self {
                Self::$variant(input)
            }
        }
    )*};
}

into_input!(FileUpload, RadioGroup, CheckboxGroup, Checkbox, ColorPicker);

// discord: developers/components/reference.mdx, "File Upload", "Radio
// Group", "Checkbox Group" and "Checkbox": up to 10 files and 10 file
// types; radio groups have 2 to 10 options, checkbox groups 1 to 10;
// option values, labels and descriptions up to 100 characters. All of
// them sit inside a label.
const MAX_FILES: u8 = 10;
const MAX_CHOICE_OPTIONS: usize = 10;
const MAX_OPTION_CHARS: usize = 100;

/// A file picker in a modal. The submitted files arrive as attachments of
/// the modal interaction. Required unless made [`optional`](Self::optional).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct FileUpload {
    id: Option<u32>,
    custom_id: Str,
    min_values: Option<u8>,
    max_values: Option<u8>,
    required: bool,
    file_types: Vec<Str>,
}

impl FileUpload {
    /// A picker for one file, sending `custom_id`.
    pub fn new(custom_id: impl Into<Str>) -> Self {
        Self {
            id: None,
            custom_id: custom_id.into(),
            min_values: None,
            max_values: None,
            required: true,
            file_types: Vec::new(),
        }
    }

    // discord: developers/components/reference.mdx, "File Upload
    // Structure": min_values 0-10 and max_values up to 10, both default 1;
    // min_values 0 only together with `required: false`.
    /// The fewest files the user must upload: 0 to 10, default 1. A
    /// minimum of 0 needs [`optional`](Self::optional) as well.
    pub fn min(mut self, min: u8) -> Self {
        self.min_values = Some(min);
        self
    }

    /// The most files the user may upload: 1 to 10, default 1.
    pub fn max(mut self, max: u8) -> Self {
        self.max_values = Some(max);
        self
    }

    /// Lets the modal be submitted without a file.
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the picker optional if `condition` is true and required if it
    /// is false, undoing an earlier [`optional`](Self::optional). Use it
    /// when whether a file is needed is decided at runtime.
    pub fn optional_if(mut self, condition: bool) -> Self {
        self.required = !condition;
        self
    }

    /// Offers only files of these types: `"image"`, `"video"`, `"audio"`
    /// or an extension such as `".pdf"` (up to ten, in any case). Discord
    /// filters the picker by the file's name; check the files you receive
    /// all the same.
    pub fn file_types(mut self, types: impl IntoIterator<Item = impl Into<Str>>) -> Self {
        // discord: developers/reference.mdx, "File Type Filtering":
        // extensions are normalized to lowercase.
        let lower = |kind: Str| Str::from(kind.to_ascii_lowercase());
        self.file_types = types.into_iter().map(|kind| lower(kind.into())).collect();
        self
    }
}

/// An option of a [`RadioGroup`] or a [`CheckboxGroup`].
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct ChoiceOption {
    label: Str,
    value: Str,
    description: Option<Str>,
    default: bool,
}

impl ChoiceOption {
    /// An option shown as `label`, sent as `value` (each up to 100
    /// characters).
    pub fn new(label: impl Into<Str>, value: impl Into<Str>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            description: None,
            default: false,
        }
    }

    /// Adds a description under the label (up to 100 characters).
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Selects the option initially.
    pub fn selected(self) -> Self {
        self.selected_if(true)
    }

    /// Selects the option initially if `condition` is true and leaves it
    /// unselected if it is false, undoing an earlier
    /// [`selected`](Self::selected). Use it to show the user's current
    /// setting, such as `.selected_if(current == value)`.
    pub fn selected_if(mut self, condition: bool) -> Self {
        self.default = condition;
        self
    }
}

/// A single choice among two to ten options. Required unless made
/// [`optional`](Self::optional); the submitted value is the chosen
/// option's value, or none.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct RadioGroup {
    id: Option<u32>,
    custom_id: Str,
    options: Vec<ChoiceOption>,
    required: bool,
}

impl RadioGroup {
    /// A group of `options` sending `custom_id`.
    pub fn new(custom_id: impl Into<Str>, options: impl IntoIterator<Item = ChoiceOption>) -> Self {
        Self {
            id: None,
            custom_id: custom_id.into(),
            options: options.into_iter().collect(),
            required: true,
        }
    }

    /// Lets the modal be submitted with no option chosen.
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the group optional if `condition` is true and required if it
    /// is false, undoing an earlier [`optional`](Self::optional).
    pub fn optional_if(mut self, condition: bool) -> Self {
        self.required = !condition;
        self
    }
}

/// Checkboxes for one to ten options; the submitted values are those of
/// the checked options. Required unless made [`optional`](Self::optional).
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct CheckboxGroup {
    id: Option<u32>,
    custom_id: Str,
    options: Vec<ChoiceOption>,
    min_values: Option<u8>,
    max_values: Option<u8>,
    required: bool,
}

impl CheckboxGroup {
    /// A group of `options` sending `custom_id`.
    pub fn new(custom_id: impl Into<Str>, options: impl IntoIterator<Item = ChoiceOption>) -> Self {
        Self {
            id: None,
            custom_id: custom_id.into(),
            options: options.into_iter().collect(),
            min_values: None,
            max_values: None,
            required: true,
        }
    }

    // discord: developers/components/reference.mdx, "Checkbox Group
    // Structure": min_values 0-10 (default 1) and max_values 1-10 (default
    // the number of options); min_values 0 only together with
    // `required: false`.
    /// The fewest options the user must check: 0 to 10, default 1. A
    /// minimum of 0 needs [`optional`](Self::optional) as well.
    pub fn min(mut self, min: u8) -> Self {
        self.min_values = Some(min);
        self
    }

    /// The most options the user may check: 1 to 10, at most the number of
    /// options; by default all of them.
    pub fn max(mut self, max: u8) -> Self {
        self.max_values = Some(max);
        self
    }

    /// Lets the modal be submitted with nothing checked.
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the group optional if `condition` is true and required if it
    /// is false, undoing an earlier [`optional`](Self::optional).
    pub fn optional_if(mut self, condition: bool) -> Self {
        self.required = !condition;
        self
    }
}

/// One yes/no box; the submitted value is whether it is checked.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Checkbox {
    id: Option<u32>,
    custom_id: Str,
    default: bool,
}

impl Checkbox {
    /// An unchecked box sending `custom_id`.
    pub fn new(custom_id: impl Into<Str>) -> Self {
        Self {
            id: None,
            custom_id: custom_id.into(),
            default: false,
        }
    }

    /// Checks the box initially.
    pub fn checked(self) -> Self {
        self.checked_if(true)
    }

    /// Checks the box initially if `condition` is true and leaves it
    /// unchecked if it is false, undoing an earlier
    /// [`checked`](Self::checked). Use it to show the user's current
    /// setting.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::modal::Checkbox;
    ///
    /// let subscribed = true;
    /// let checkbox = Checkbox::new("newsletter").checked_if(subscribed);
    /// assert_eq!(checkbox, Checkbox::new("newsletter").checked());
    /// ```
    pub fn checked_if(mut self, condition: bool) -> Self {
        self.default = condition;
        self
    }
}

// discord: developers/components/reference.mdx, "Color Picker Structure".
/// A color picker in a modal. Required unless made
/// [`optional`](Self::optional).
///
/// # Examples
///
/// ```
/// use rda_http::builders::modal::{ColorPicker, Form};
/// use rda_model::color::Color;
///
/// let modal = Form::new("team", "Team setup").label(
///     "Accent color",
///     ColorPicker::new("accent").initial(Color::BLURPLE),
/// );
/// assert!(modal.validate().is_ok());
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct ColorPicker {
    id: Option<u32>,
    custom_id: Str,
    initial: Option<Color>,
    required: bool,
}

impl ColorPicker {
    /// A picker without a chosen color, sending `custom_id`.
    pub fn new(custom_id: impl Into<Str>) -> Self {
        Self {
            id: None,
            custom_id: custom_id.into(),
            initial: None,
            required: true,
        }
    }

    /// The color chosen when the modal opens: a [`Color`], or `0xRRGGBB`
    /// as a `u32`.
    pub fn initial(mut self, color: impl Into<Color>) -> Self {
        self.initial = Some(color.into());
        self
    }

    /// Lets the modal be submitted without a color.
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the picker optional if `condition` is true and required if it
    /// is false, undoing an earlier [`optional`](Self::optional).
    pub fn optional_if(mut self, condition: bool) -> Self {
        self.required = !condition;
        self
    }
}

/// Refuses `min_values` 0 for an input that must be answered.
// discord: developers/components/reference.mdx, "File Upload Structure" and
// "Checkbox Group Structure": `min_values` must be left out or at least 1
// unless `required` is false.
fn check_required_min(path: &str, required: bool, min: Option<u8>) -> Result<(), ValidationError> {
    if required && min == Some(0) {
        return Err(ValidationError::invalid(
            path,
            "a required input needs min_values of at least 1; make it `optional()` to allow \
             choosing nothing",
        ));
    }
    Ok(())
}

/// Checks the options of a radio or checkbox group.
fn check_options(
    path: &str,
    options: &[ChoiceOption],
    min: usize,
    what: &'static str,
) -> Result<(), ValidationError> {
    if !(min..=MAX_CHOICE_OPTIONS).contains(&options.len()) {
        return Err(ValidationError::new(
            path,
            what,
            MAX_CHOICE_OPTIONS,
            options.len(),
        ));
    }
    for (index, option) in options.iter().enumerate() {
        if option.label.is_empty() || option.value.is_empty() {
            return Err(ValidationError::invalid(
                format!("{path}.options[{index}]"),
                "an option needs a label and a value",
            ));
        }
        if options[..index].iter().any(|o| o.value == option.value) {
            return Err(ValidationError::invalid(
                format!("{path}.options[{index}]"),
                "another option of the input has the same value; values must differ",
            ));
        }
        let texts = [
            Some(&option.label),
            Some(&option.value),
            option.description.as_ref(),
        ];
        for text in texts.into_iter().flatten() {
            let chars = text.chars().count();
            if chars > MAX_OPTION_CHARS {
                return Err(ValidationError::new(
                    format!("{path}.options[{index}]"),
                    "option characters",
                    MAX_OPTION_CHARS,
                    chars,
                ));
            }
        }
    }
    Ok(())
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
    id: Option<u32>,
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
            id: None,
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

    // discord: developers/components/reference.mdx, "Text Input
    // Structure": min_length 0-4000, max_length 1-4000.
    /// The shortest answer the user may give, in characters: 0 to 4000.
    pub fn min_length(mut self, min: u16) -> Self {
        self.min_length = Some(min);
        self
    }

    /// The longest answer the user may give, in characters: 1 to 4000.
    pub fn max_length(mut self, max: u16) -> Self {
        self.max_length = Some(max);
        self
    }

    /// Lets the user leave the box empty.
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the box optional if `condition` is true and required if it is
    /// false, undoing an earlier [`optional`](Self::optional). Use it when
    /// whether an answer is needed is decided at runtime.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::modal::TextInput;
    ///
    /// let anonymous_allowed = true;
    /// let name = TextInput::short("name").optional_if(anonymous_allowed);
    /// assert_eq!(name, TextInput::short("name").optional());
    /// ```
    pub fn optional_if(mut self, condition: bool) -> Self {
        self.required = !condition;
        self
    }

    /// Fills the box in advance (up to 4000 characters).
    pub fn value(mut self, value: impl Into<Str>) -> Self {
        self.value = Some(value.into());
        self
    }

    /// Text shown while the box is empty, at most 100 characters.
    pub fn placeholder(mut self, placeholder: impl Into<Str>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }
}

impl Form {
    /// An empty modal sending `custom_id` when submitted.
    pub fn new(custom_id: impl Into<Str>, title: impl Into<Str>) -> Self {
        Self {
            custom_id: custom_id.into(),
            title: title.into(),
            components: Vec::new(),
            unknown_field: None,
        }
    }

    /// Replaces the title, such as with one in the user's language or with
    /// the name of what is edited.
    pub fn title(mut self, title: impl Into<Str>) -> Self {
        self.title = title.into();
        self
    }

    /// Replaces the label of the field whose input has the custom ID
    /// `custom_id`. For a form made with `#[derive(Modal)]` that is the name
    /// of the struct's field.
    ///
    /// A form without such a field does not pass [`validate`](Self::validate)
    /// and is not sent.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::modal::{Form, TextInput};
    ///
    /// let form = Form::new("feedback", "Feedback")
    ///     .label("What went well?", TextInput::paragraph("good"));
    /// let german = form
    ///     .title("Rückmeldung")
    ///     .relabel("good", "Was war gut?")
    ///     .describe("good", "Ein Satz genügt.");
    /// assert!(german.validate().is_ok());
    /// ```
    pub fn relabel(self, custom_id: &str, label: impl Into<Str>) -> Self {
        self.change(custom_id, |field| field.label = label.into())
    }

    /// Replaces the description of the field whose input has the custom ID
    /// `custom_id`; see [`relabel`](Self::relabel).
    pub fn describe(self, custom_id: &str, description: impl Into<Str>) -> Self {
        self.change(custom_id, |field| {
            field.description = Some(description.into())
        })
    }

    fn change(mut self, custom_id: &str, change: impl FnOnce(&mut Label)) -> Self {
        let field = self
            .components
            .iter_mut()
            .find_map(|component| match component {
                ModalComponent::Label(label) if label.input.custom_id() == custom_id => Some(label),
                _ => None,
            });
        match field {
            Some(field) => change(field),
            None => self.unknown_field = Some(Str::from(custom_id)),
        }
        self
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

    /// Adds markdown text: a string, or a [`TextDisplay`] to give it an
    /// [`id`](TextDisplay::id).
    pub fn text(mut self, content: impl Into<TextDisplay>) -> Self {
        self.components.push(ModalComponent::Text(content.into()));
        self
    }

    /// Adds any top-level component as raw JSON; see
    /// [`ModalComponent::Raw`].
    pub fn raw(mut self, component: RawValue) -> Self {
        self.components.push(ModalComponent::Raw(component));
        self
    }

    /// Checks the modal against Discord's limits.
    ///
    /// # Errors
    ///
    /// The first rule broken: the length of a custom ID, the title, a label,
    /// a description or a text (none of them may be empty; all texts have
    /// 4000 characters together), the number of components (1 to 5), a length
    /// or placeholder over its limit, a file type Discord does not know,
    /// numbers of choices that do not fit together, or a custom ID or an `id`
    /// used twice.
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
        if !(1..=MAX_TITLE_CHARS).contains(&chars(&self.title)) {
            return Err(ValidationError::new(
                "title",
                "characters (1 to 45)",
                MAX_TITLE_CHARS,
                chars(&self.title),
            ));
        }
        if let Some(name) = &self.unknown_field {
            return Err(ValidationError::invalid(
                format!("field `{name}`"),
                "the form has no field whose input has this custom ID, so it cannot be changed; \
                 add the field first, or correct the ID",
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
        let mut numbers: Vec<u32> = Vec::new();
        let mut text_chars = 0;
        for (index, component) in self.components.iter().enumerate() {
            let path = format!("components[{index}]");
            let over = |what, limit, text: &str| {
                (chars(text) > limit)
                    .then(|| ValidationError::new(path.clone(), what, limit, chars(text)))
            };
            let within = |what, limit, text: &str| match chars(text) {
                0 => Err(ValidationError::new(path.clone(), what, limit, 0)),
                _ => over(what, limit, text).map_or(Ok(()), Err),
            };
            // discord: developers/components/reference.mdx, "Anatomy of a
            // Component": an `id` is unique in the form, and 0 is as none.
            for number in component.numbers().into_iter().flatten() {
                if number != 0 && numbers.contains(&number) {
                    return Err(ValidationError::invalid(
                        path,
                        "another component of the form has the same `id`; give each its own or \
                         leave it out",
                    ));
                }
                numbers.push(number);
            }
            let label = match component {
                ModalComponent::Label(label) => label,
                ModalComponent::Raw(_) => continue,
                ModalComponent::Text(text) => {
                    within(
                        "text characters (1 to 4000)",
                        MAX_TEXT_CHARS,
                        text.content(),
                    )?;
                    // discord: developers/components/reference.mdx, "Text
                    // Display": "The character count of all text display
                    // components in a message or modal may total up to 4000".
                    text_chars += chars(text.content());
                    if text_chars > MAX_TEXT_CHARS {
                        return Err(ValidationError::new(
                            "components",
                            "characters of all texts together",
                            MAX_TEXT_CHARS,
                            text_chars,
                        ));
                    }
                    continue;
                }
            };
            within("label characters (1 to 45)", MAX_LABEL_CHARS, &label.label)?;
            if let Some(description) = &label.description {
                within(
                    "description characters (1 to 100)",
                    MAX_DESCRIPTION_CHARS,
                    description,
                )?;
            }
            match &label.input {
                ModalInput::TextInput(input) => {
                    if input.max_length == Some(0) {
                        return Err(ValidationError::new(
                            path,
                            "text input max_length (1 to 4000)",
                            MAX_INPUT_CHARS,
                            0,
                        ));
                    }
                    if let (Some(min), Some(max)) = (input.min_length, input.max_length)
                        && min > max
                    {
                        return Err(ValidationError::new(
                            path,
                            "text input min_length (at most max_length)",
                            usize::from(max),
                            usize::from(min),
                        ));
                    }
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
                }
                ModalInput::Select(select) => {
                    // discord: developers/components/reference.mdx, "String
                    // Select Structure": a modal cannot hold a disabled
                    // component, and min_values must be at least 1 unless
                    // the menu is not required.
                    if select.is_disabled() {
                        return Err(ValidationError::invalid(
                            format!("{path}.component"),
                            "a modal cannot hold a disabled select menu",
                        ));
                    }
                    if select.is_required() && select.min_values() == Some(0) {
                        return Err(ValidationError::invalid(
                            format!("{path}.component"),
                            "a required select menu needs min_values of at least 1; make it \
                             `optional()` to allow choosing nothing",
                        ));
                    }
                    // Checked as a message checks it, from inside a row.
                    super::component::validate(std::slice::from_ref(&Component::row([
                        select.clone()
                    ])))
                    .map_err(|mut error| {
                        error.path = error.path.replacen(
                            "components[0].components[0]",
                            &format!("{path}.component"),
                            1,
                        );
                        error
                    })?;
                }
                ModalInput::FileUpload(upload) => {
                    let max = upload.max_values.max(upload.min_values).unwrap_or(1);
                    if max > MAX_FILES {
                        return Err(ValidationError::new(
                            path,
                            "files",
                            usize::from(MAX_FILES),
                            usize::from(max),
                        ));
                    }
                    // discord: developers/components/reference.mdx, "File
                    // Upload Structure": min_values and max_values both
                    // default to 1.
                    let (min, max) = (
                        upload.min_values.unwrap_or(1),
                        upload.max_values.unwrap_or(1),
                    );
                    check_required_min(&path, upload.required, upload.min_values)?;
                    if min > max {
                        return Err(ValidationError::new(
                            path,
                            "min_values (at most max_values, which defaults to 1)",
                            usize::from(max),
                            usize::from(min),
                        ));
                    }
                    if upload.file_types.len() > usize::from(MAX_FILES) {
                        return Err(ValidationError::new(
                            path,
                            "file types",
                            usize::from(MAX_FILES),
                            upload.file_types.len(),
                        ));
                    }
                    if !upload.file_types.iter().all(|kind| is_file_type(kind)) {
                        return Err(ValidationError::invalid(
                            path,
                            "a file type is `image`, `video`, `audio` or an extension with a \
                             dot, such as `.pdf`",
                        ));
                    }
                }
                ModalInput::RadioGroup(group) => {
                    check_options(&path, &group.options, 2, "radio options (2 to 10)")?;
                    let selected = group.options.iter().filter(|o| o.default).count();
                    if selected > 1 {
                        return Err(ValidationError::new(
                            path,
                            "selected radio options",
                            1,
                            selected,
                        ));
                    }
                }
                ModalInput::CheckboxGroup(group) => {
                    check_options(&path, &group.options, 1, "checkbox options (1 to 10)")?;
                    if group.max_values == Some(0) {
                        return Err(ValidationError::new(
                            path,
                            "max_values (1 to the number of options)",
                            group.options.len(),
                            0,
                        ));
                    }
                    if let Some(max) = group.max_values
                        && usize::from(max) > group.options.len()
                    {
                        return Err(ValidationError::new(
                            path,
                            "max_values (at most the number of options)",
                            group.options.len(),
                            usize::from(max),
                        ));
                    }
                    // discord: developers/components/reference.mdx,
                    // "Checkbox Group Structure": min_values defaults to 1,
                    // max_values to the number of options.
                    check_required_min(&path, group.required, group.min_values)?;
                    let min = usize::from(group.min_values.unwrap_or(1));
                    let max = group.max_values.map_or(group.options.len(), usize::from);
                    if min > max {
                        return Err(ValidationError::new(
                            path,
                            "min_values (at most max_values, which defaults to the number of options)",
                            max,
                            min,
                        ));
                    }
                    let selected = group.options.iter().filter(|o| o.default).count();
                    if selected > max {
                        return Err(ValidationError::new(
                            path,
                            "selected checkboxes (at most max_values)",
                            max,
                            selected,
                        ));
                    }
                }
                ModalInput::Checkbox(_) | ModalInput::ColorPicker(_) => {}
            }
            let input_id = label.input.custom_id();
            within(
                "custom_id characters (1 to 100)",
                MAX_CUSTOM_ID_CHARS,
                input_id,
            )?;
            if ids.contains(&input_id) {
                return Err(ValidationError::duplicate(path, input_id));
            }
            ids.push(input_id);
        }
        Ok(())
    }
}

impl From<Form> for ModalInteractionCallbackRequest {
    /// The callback that opens the modal.
    fn from(modal: Form) -> Self {
        let data =
            ModalInteractionCallbackData::new(modal.custom_id, modal.title, modal.components);
        Self::new(data)
    }
}

impl serde_core::Serialize for ModalComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(text) => Component::from(text.clone()).serialize(serializer),
            Self::Raw(raw) => raw.serialize(serializer),
            Self::Label(label) => {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("type", &MessageComponentType::Label)?;
                if let Some(id) = label.id {
                    map.serialize_entry("id", &id)?;
                }
                map.serialize_entry("label", &label.label)?;
                if let Some(description) = &label.description {
                    map.serialize_entry("description", description)?;
                }
                match &label.input {
                    ModalInput::TextInput(input) => map.serialize_entry("component", input)?,
                    ModalInput::Select(select) => {
                        map.serialize_entry("component", &Component::Select(select.clone()))?;
                    }
                    ModalInput::FileUpload(input) => map.serialize_entry("component", input)?,
                    ModalInput::RadioGroup(input) => map.serialize_entry("component", input)?,
                    ModalInput::CheckboxGroup(input) => {
                        map.serialize_entry("component", input)?;
                    }
                    ModalInput::Checkbox(input) => map.serialize_entry("component", input)?,
                    ModalInput::ColorPicker(input) => map.serialize_entry("component", input)?,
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
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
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

impl serde_core::Serialize for FileUpload {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::FileUpload)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.serialize_entry("custom_id", &self.custom_id)?;
        if let Some(min) = self.min_values {
            map.serialize_entry("min_values", &min)?;
        }
        if let Some(max) = self.max_values {
            map.serialize_entry("max_values", &max)?;
        }
        if !self.required {
            map.serialize_entry("required", &false)?;
        }
        if !self.file_types.is_empty() {
            map.serialize_entry("file_types", &self.file_types)?;
        }
        map.end()
    }
}

impl serde_core::Serialize for ChoiceOption {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("value", &self.value)?;
        map.serialize_entry("label", &self.label)?;
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        if self.default {
            map.serialize_entry("default", &true)?;
        }
        map.end()
    }
}

impl serde_core::Serialize for RadioGroup {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::RadioGroup)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.serialize_entry("custom_id", &self.custom_id)?;
        map.serialize_entry("options", &self.options)?;
        if !self.required {
            map.serialize_entry("required", &false)?;
        }
        map.end()
    }
}

impl serde_core::Serialize for CheckboxGroup {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::CheckboxGroup)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.serialize_entry("custom_id", &self.custom_id)?;
        map.serialize_entry("options", &self.options)?;
        if let Some(min) = self.min_values {
            map.serialize_entry("min_values", &min)?;
        }
        if let Some(max) = self.max_values {
            map.serialize_entry("max_values", &max)?;
        }
        if !self.required {
            map.serialize_entry("required", &false)?;
        }
        map.end()
    }
}

impl serde_core::Serialize for Checkbox {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::Checkbox)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.serialize_entry("custom_id", &self.custom_id)?;
        if self.default {
            map.serialize_entry("default", &true)?;
        }
        map.end()
    }
}

impl serde_core::Serialize for ColorPicker {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &MessageComponentType::ColorPicker)?;
        if let Some(id) = self.id {
            map.serialize_entry("id", &id)?;
        }
        map.serialize_entry("custom_id", &self.custom_id)?;
        if !self.required {
            map.serialize_entry("required", &false)?;
        }
        if let Some(color) = self.initial {
            map.serialize_entry("default", &color)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_pickers_serialize_as_discord_documents_them() {
        assert_eq!(
            serde_json::to_value(ColorPicker::new("accent").initial(0x58_65F2)).unwrap(),
            serde_json::json!({"type": 28, "custom_id": "accent", "default": 0x58_65F2})
        );
        assert_eq!(
            serde_json::to_value(ColorPicker::new("banner").optional()).unwrap(),
            serde_json::json!({"type": 28, "custom_id": "banner", "required": false})
        );
    }

    #[test]
    fn a_raw_component_is_sent_as_it_is() {
        let raw = serde_json::json!({"type": 99, "label": "New"});
        let raw: RawValue = serde_json::from_value(raw).unwrap();
        let form = Form::new("m", "Form").raw(raw.clone());
        assert!(form.validate().is_ok());
        let sent = serde_json::to_value(ModalInteractionCallbackRequest::from(form)).unwrap();
        assert_eq!(
            sent["data"]["components"],
            serde_json::json!([{"type": 99, "label": "New"}])
        );
        let many = (0..6).fold(Form::new("m", "Form"), |form, _| form.raw(raw.clone()));
        assert!(many.validate().is_err(), "it counts as a component");
    }

    #[test]
    fn what_discord_would_refuse_is_found_before() {
        let form = || Form::new("m", "Form");
        let options = || [ChoiceOption::new("A", "a"), ChoiceOption::new("B", "b")];
        let picker = |types: &[&'static str]| {
            form().label(
                "Files",
                FileUpload::new("f").file_types(types.iter().copied()),
            )
        };
        let group = |group: CheckboxGroup| form().label("Boxes", group);
        let long = "x".repeat(2001);
        for (form, problem) in [
            (picker(&["pdf"]), "a file type is"),
            (picker(&["image/png"]), "a file type is"),
            (form().text(long.clone()).text(long), "of all texts"),
            (
                group(CheckboxGroup::new("c", options()).optional().min(0).max(0)),
                "max_values (1 to",
            ),
            (
                group(CheckboxGroup::new("c", options().map(ChoiceOption::selected)).max(1)),
                "selected checkboxes",
            ),
            (
                form()
                    .text(TextDisplay::new("Hello").id(3))
                    .label("Name", TextInput::short("n").id(3)),
                "the same `id`",
            ),
        ] {
            let error = form.validate().unwrap_err().to_string();
            assert!(error.contains(problem), "{error}");
        }
        let fine = picker(&["image", ".PDF"]);
        assert_eq!(fine, picker(&["image", ".pdf"]));
        assert_eq!(fine.validate(), Ok(()));
        let zeros = form().text(TextDisplay::new("a").id(0));
        let zeros = zeros.field(Label::new("Name", TextInput::short("n").id(0)));
        assert_eq!(zeros.validate(), Ok(()));
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        assert_eq!(
            TextInput::short("t").optional_if(true),
            TextInput::short("t").optional()
        );
        assert_eq!(
            TextInput::short("t").optional().optional_if(false),
            TextInput::short("t")
        );
        assert_eq!(
            FileUpload::new("f").optional_if(true),
            FileUpload::new("f").optional()
        );
        assert_eq!(
            FileUpload::new("f").optional().optional_if(false),
            FileUpload::new("f")
        );
        let options = || [ChoiceOption::new("A", "a"), ChoiceOption::new("B", "b")];
        assert_eq!(
            RadioGroup::new("r", options()).optional_if(true),
            RadioGroup::new("r", options()).optional()
        );
        assert_eq!(
            RadioGroup::new("r", options())
                .optional()
                .optional_if(false),
            RadioGroup::new("r", options())
        );
        assert_eq!(
            CheckboxGroup::new("c", options()).optional_if(true),
            CheckboxGroup::new("c", options()).optional()
        );
        assert_eq!(
            CheckboxGroup::new("c", options())
                .optional()
                .optional_if(false),
            CheckboxGroup::new("c", options())
        );
        assert_eq!(
            ChoiceOption::new("A", "a").selected_if(true),
            ChoiceOption::new("A", "a").selected()
        );
        assert_eq!(
            ChoiceOption::new("A", "a").selected().selected_if(false),
            ChoiceOption::new("A", "a")
        );
        assert_eq!(
            Checkbox::new("x").checked().checked_if(false),
            Checkbox::new("x")
        );
        let required = Form::new("m", "t").label("a", TextInput::short("t").optional_if(false));
        let json = serde_json::to_string(&ModalInteractionCallbackRequest::from(required)).unwrap();
        assert!(!json.contains("required"), "{json}");
    }

    #[test]
    fn a_modal_serializes_its_labels_and_inputs() {
        let modal = Form::new("feedback", "Feedback").text("Tell us").label(
            "Name",
            TextInput::short("name")
                .min_length(1)
                .max_length(32)
                .optional(),
        );
        let body = ModalInteractionCallbackRequest::from(modal);
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"data":{"components":[{"type":10,"content":"Tell us"},{"type":18,"label":"Name","component":{"type":4,"custom_id":"name","style":1,"min_length":1,"max_length":32,"required":false}}],"custom_id":"feedback","title":"Feedback"},"type":9}"#
        );
    }

    #[test]
    fn newer_inputs_serialize_inside_labels() {
        let modal = Form::new("report", "Report")
            .label(
                "Screenshots",
                FileUpload::new("shots")
                    .min(0)
                    .max(3)
                    .file_types(["image"])
                    .optional(),
            )
            .label(
                "Severity",
                RadioGroup::new(
                    "severity",
                    [
                        ChoiceOption::new("Low", "low"),
                        ChoiceOption::new("High", "high").selected(),
                    ],
                ),
            )
            .label(
                "Areas",
                CheckboxGroup::new("areas", [ChoiceOption::new("Chat", "chat")])
                    .min(0)
                    .max(1)
                    .optional(),
            )
            .label("Contact me", Checkbox::new("contact").checked());
        assert!(modal.validate().is_ok());
        let json = serde_json::to_string(&ModalInteractionCallbackRequest::from(modal)).unwrap();
        assert!(json.contains(r#"{"type":19,"custom_id":"shots","min_values":0,"max_values":3,"required":false,"file_types":["image"]}"#), "{json}");
        assert!(json.contains(r#"{"type":21,"custom_id":"severity","options":[{"value":"low","label":"Low"},{"value":"high","label":"High","default":true}]}"#), "{json}");
        assert!(json.contains(r#"{"type":22,"custom_id":"areas","options":[{"value":"chat","label":"Chat"}],"min_values":0,"max_values":1,"required":false}"#), "{json}");
        assert!(
            json.contains(r#"{"type":23,"custom_id":"contact","default":true}"#),
            "{json}"
        );
    }

    #[test]
    fn modal_selects_and_text_inputs_keep_to_modal_rules() {
        let with = |input: ModalInput| Form::new("m", "t").label("Pick", input).validate();
        let menu =
            || Select::string("s").option(super::super::component::SelectOption::new("a", "a"));
        assert!(with(menu().into()).is_ok());
        assert!(with(menu().disabled().into()).is_err(), "no disabled menus");
        let error = with(menu().min(0).into()).unwrap_err();
        assert_eq!(error.path, "components[0].component");
        assert!(with(menu().min(0).optional().into()).is_ok());
        let error = with(Select::string("s").into()).unwrap_err();
        assert_eq!(
            (error.path.as_str(), error.what),
            ("components[0].component", "select options (1 to 25)")
        );

        let text = |input: TextInput| with(input.into()).err().map(|error| error.what);
        assert_eq!(
            text(TextInput::short("t").min_length(10).max_length(5)),
            Some("text input min_length (at most max_length)")
        );
        assert_eq!(
            text(TextInput::short("t").max_length(0)),
            Some("text input max_length (1 to 4000)")
        );
        assert_eq!(
            text(TextInput::short("t").min_length(5).max_length(5)),
            None
        );
    }

    #[test]
    fn a_minimum_above_the_default_maximum_is_refused() {
        let upload = Form::new("m", "t").label("a", FileUpload::new("f").min(3));
        assert!(
            upload
                .validate()
                .unwrap_err()
                .what
                .starts_with("min_values")
        );
        let upload = Form::new("m", "t").label("a", FileUpload::new("f").min(3).max(3));
        assert!(upload.validate().is_ok());

        let options = [ChoiceOption::new("One", "1"), ChoiceOption::new("Two", "2")];
        let group = Form::new("m", "t").label("a", CheckboxGroup::new("c", options.clone()).min(3));
        assert!(group.validate().unwrap_err().what.starts_with("min_values"));
        let group = Form::new("m", "t").label("a", CheckboxGroup::new("c", options).min(2));
        assert!(group.validate().is_ok());
    }

    #[test]
    fn newer_input_limits_are_checked() {
        let lonely =
            Form::new("m", "t").label("a", RadioGroup::new("r", [ChoiceOption::new("One", "1")]));
        assert_eq!(
            lonely.validate().unwrap_err().what,
            "radio options (2 to 10)"
        );
        let files = Form::new("m", "t").label("a", FileUpload::new("f").min(1).max(11));
        assert_eq!(files.validate().unwrap_err().what, "files");
        let wide = Form::new("m", "t").label(
            "a",
            CheckboxGroup::new("c", [ChoiceOption::new("One", "1")]).max(2),
        );
        assert!(wide.validate().is_err());
        let twice = Form::new("m", "t")
            .label("a", Checkbox::new("x"))
            .label("b", TextInput::short("x"));
        assert_eq!(
            twice.validate().unwrap_err().duplicate.as_deref(),
            Some("x")
        );
    }

    #[test]
    fn modal_limits_are_checked() {
        assert!(
            Form::new("m", "t").validate().is_err(),
            "at least one component"
        );
        let lost = Form::new("m", "t").text("a").relabel("name", "Name");
        let error = lost.validate().unwrap_err().to_string();
        assert!(
            error.starts_with("field `name`: the form has no field"),
            "{error}"
        );
        let long_title = Form::new("m", "x".repeat(46)).text("a");
        assert_eq!(long_title.validate().unwrap_err().path, "title");
        let six = (0..6).fold(Form::new("m", "t"), |modal, i| modal.text(format!("{i}")));
        assert!(six.validate().is_err());
        let twice = Form::new("m", "t")
            .label("a", TextInput::short("x"))
            .label("b", TextInput::short("x"));
        assert_eq!(
            twice.validate().unwrap_err().duplicate.as_deref(),
            Some("x")
        );
    }

    #[test]
    fn a_modal_is_refused_for_what_discord_refuses() {
        let long_id = || "i".repeat(101);
        let one = |input: ModalInput| Form::new("form", "Form").label("Label", input);
        let options = || [ChoiceOption::new("A", "a"), ChoiceOption::new("B", "b")];
        for (modal, path) in [
            (Form::new("form", "").text("Hello"), "title"),
            (Form::new("form", "Form").text(""), "components[0]"),
            (
                Form::new("form", "Form").text("x".repeat(4001)),
                "components[0]",
            ),
            (
                Form::new("form", "Form").label("", TextInput::short("a")),
                "components[0]",
            ),
            (
                Form::new("form", "Form")
                    .field(Label::new("Label", TextInput::short("a")).description("")),
                "components[0]",
            ),
            (one(TextInput::short(long_id()).into()), "components[0]"),
            (one(TextInput::short("").into()), "components[0]"),
            (one(FileUpload::new(long_id()).into()), "components[0]"),
            (
                one(RadioGroup::new(long_id(), options()).into()),
                "components[0]",
            ),
            (
                one(CheckboxGroup::new(long_id(), options()).into()),
                "components[0]",
            ),
            (one(Checkbox::new(long_id()).into()), "components[0]"),
            (one(ColorPicker::new(long_id()).into()), "components[0]"),
        ] {
            let error = modal.validate().expect_err(path);
            assert_eq!(error.path, path, "{error}");
        }
        Form::new("form", "Form")
            .text("x".repeat(4000))
            .label("Label", TextInput::short("i".repeat(100)))
            .validate()
            .unwrap();
    }

    #[test]
    fn components_carry_their_ids() {
        let modal = Form::new("form", "Form")
            .text(TextDisplay::new("Read this").id(1))
            .field(Label::new("Name", TextInput::short("name").id(3)).id(2))
            .field(Label::new("Agree", Checkbox::new("agree")));
        let json = serde_json::to_value(&modal.components).unwrap();
        assert_eq!(json[0]["id"], 1);
        assert_eq!(json[1]["id"], 2);
        assert_eq!(json[1]["component"]["id"], 3);
        assert!(json[2].get("id").is_none());
        assert!(json[2]["component"].get("id").is_none());
    }
}
