//! The `data` of incoming interactions: what was used and with which
//! values.

use super::read::{Fields, Reader, enum_value};
use super::resolved::{Parsed, ResolvedData};
use crate::color::Color;
use crate::component::MessageComponentType;
use crate::decode::{DecodeReport, Degradation};
use crate::generated::interaction::{
    ApplicationCommandOptionType, ApplicationCommandType, InteractionType,
};
use crate::id::{AttachmentId, CommandId, GenericId, GuildId};
use crate::raw::RawValue;

/// The `data` of an incoming interaction, read for its type.
///
/// Read with [`parse`](Self::parse), which never fails: a field or entry
/// that cannot be read becomes [`Parsed::Unparsed`] (or is left out, for
/// a plain field) and is counted in
/// [`unparsed_fields`](Self::unparsed_fields).
///
/// # Examples
///
/// ```
/// use rda_model::interaction::{InteractionData, InteractionType};
///
/// let data = serde_json::from_str(
///     r#"{"custom_id": "vote:7", "component_type": 2}"#,
/// )
/// .unwrap();
/// let data = InteractionData::parse(InteractionType::MessageComponent, Some(data));
/// assert_eq!(data.as_component().unwrap().custom_id, "vote:7");
/// assert_eq!(data.unparsed_fields(), 0);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum InteractionData {
    /// No data: a PING, or an interaction Discord sent none with.
    #[default]
    None,
    /// A slash, user or message command, or an autocomplete request.
    Command(Box<CommandData>),
    /// A click on a button or a choice in a select menu.
    Component(Box<ComponentData>),
    /// A submitted modal.
    ModalSubmit(Box<ModalSubmitData>),
    /// The data of an interaction type this version of RDA does not know,
    /// as Discord sent it.
    Unknown(RawValue),
    /// Data that is not an object, as Discord sent it.
    Unparsed(RawValue),
}

impl InteractionData {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Data": application command data for types 2 and 4,
    // message component data for 3, modal submit data for 5; none for
    // PING.
    /// Reads `data`, the `data` field of an interaction of type `kind`.
    ///
    /// Never fails: what cannot be read is kept as
    /// [`Parsed::Unparsed`], left out, or (when `data` is not an object
    /// at all) kept whole as [`Unparsed`](Self::Unparsed); see
    /// [`unparsed_fields`](Self::unparsed_fields). Use
    /// [`parse_reported`](Self::parse_reported) to count what was
    /// tolerated.
    pub fn parse(kind: InteractionType, data: Option<RawValue>) -> Self {
        Self::parse_reported(kind, data, &mut DecodeReport::new())
    }

    /// Reads `data` like [`parse`](Self::parse) and adds what the read
    /// tolerated to `report`, so that drift in interaction payloads shows
    /// up next to that of the other payloads (see
    /// [`decode`](crate::decode)):
    ///
    /// - a field that is absent though Discord documents it (the name of
    ///   a command, the custom ID of a component or modal), or that has a
    ///   shape RDA cannot read and was left out, counts as a
    ///   [`MissingField`](Degradation::MissingField) of its type, such as
    ///   `CommandData`/`name`; data that is not an object counts as
    ///   `Interaction`/`data`;
    /// - an option, component or resolved entry kept as
    ///   [`Parsed::Unparsed`], or a resolved entry left out because its
    ///   key is not an ID, counts as a
    ///   [`DroppedElement`](Degradation::DroppedElement) of its type, such
    ///   as `User` or `ModalComponent`;
    /// - data of an interaction type, and modal components of a type,
    ///   this version does not know count as an
    ///   [`UnknownVariant`](Degradation::UnknownVariant); command, option,
    ///   component and channel types it does not know as an
    ///   [`UnknownValue`](Degradation::UnknownValue);
    /// - the resolved users, members, roles, messages and attachments are
    ///   parsed with the same report, so what their own parsers tolerate
    ///   is counted too.
    ///
    /// The value is the same as [`parse`](Self::parse) gives.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::decode::{DecodeReport, Degradation};
    /// use rda_model::interaction::{InteractionData, InteractionType};
    ///
    /// let data = serde_json::from_str(r#"{"component_type": 2}"#).unwrap();
    /// let mut report = DecodeReport::new();
    /// let data =
    ///     InteractionData::parse_reported(InteractionType::MessageComponent, Some(data), &mut report);
    /// assert_eq!(data.as_component().unwrap().custom_id, "");
    /// let missing = Degradation::MissingField { type_name: "ComponentData", field: "custom_id" };
    /// assert_eq!(report.count(missing), 1);
    /// ```
    pub fn parse_reported(
        kind: InteractionType,
        data: Option<RawValue>,
        report: &mut DecodeReport,
    ) -> Self {
        let Some(data) = data else {
            return Self::None;
        };
        // What is kept whole is moved, not copied.
        match Self::read(kind, &data, report) {
            Read::Typed(read) => read,
            Read::Unknown => Self::Unknown(data),
            Read::Unparsed => Self::Unparsed(data),
        }
    }

    /// Reads `data` like [`parse_reported`](Self::parse_reported), where
    /// it is: for data that stays in the interaction's payload, which
    /// would otherwise have to be cloned first. Only what the typed data
    /// keeps is copied out (names, values, resolved objects); data of an
    /// unknown interaction type, or data that is not an object, is copied
    /// whole into [`Unknown`](Self::Unknown) or
    /// [`Unparsed`](Self::Unparsed).
    ///
    /// The value and what is added to `report` are the same as
    /// [`parse_reported`](Self::parse_reported) gives for a clone of
    /// `data`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::decode::DecodeReport;
    /// use rda_model::interaction::{InteractionData, InteractionType};
    /// use rda_model::raw::RawValue;
    ///
    /// let payload: RawValue = serde_json::from_str(
    ///     r#"{"type": 3, "data": {"custom_id": "vote:7", "component_type": 2}}"#,
    /// )
    /// .unwrap();
    /// let mut report = DecodeReport::new();
    /// let data = InteractionData::parse_borrowed(
    ///     InteractionType::MessageComponent,
    ///     payload.get("data"),
    ///     &mut report,
    /// );
    /// assert_eq!(data.as_component().unwrap().custom_id, "vote:7");
    /// assert!(report.is_empty());
    /// ```
    pub fn parse_borrowed(
        kind: InteractionType,
        data: Option<&RawValue>,
        report: &mut DecodeReport,
    ) -> Self {
        let Some(data) = data else {
            return Self::None;
        };
        match Self::read(kind, data, report) {
            Read::Typed(read) => read,
            Read::Unknown => Self::Unknown(data.clone()),
            Read::Unparsed => Self::Unparsed(data.clone()),
        }
    }

    /// Sets the server the interaction was used in, for the
    /// [`resolved`](ResolvedData::guild_id) objects. Discord sends it beside
    /// the data, as `guild_id` of the interaction; `None` is a direct message.
    #[must_use]
    pub fn with_guild_id(mut self, guild: Option<GuildId>) -> Self {
        match &mut self {
            Self::Command(data) => data.resolved.guild_id = guild,
            Self::Component(data) => data.resolved.guild_id = guild,
            Self::ModalSubmit(data) => data.resolved.guild_id = guild,
            Self::None | Self::Unknown(_) | Self::Unparsed(_) => {}
        }
        self
    }

    /// Reads `data` for an interaction of type `kind`, noting what was
    /// tolerated in `report`; says so instead when the data is to be kept
    /// whole.
    fn read(kind: InteractionType, data: &RawValue, report: &mut DecodeReport) -> Read {
        if data.is_null() {
            return Read::Typed(Self::None);
        }
        let read = match kind {
            InteractionType::ApplicationCommand
            | InteractionType::ApplicationCommandAutocomplete => {
                CommandData::read(data, report).map(|data| Self::Command(Box::new(data)))
            }
            InteractionType::MessageComponent => {
                ComponentData::read(data, report).map(|data| Self::Component(Box::new(data)))
            }
            InteractionType::ModalSubmit => {
                ModalSubmitData::read(data, report).map(|data| Self::ModalSubmit(Box::new(data)))
            }
            _ => {
                report.note(Degradation::UnknownVariant {
                    type_name: "InteractionData",
                });
                return Read::Unknown;
            }
        };
        match read {
            Some(read) => Read::Typed(read),
            None => {
                report.note(Degradation::MissingField {
                    type_name: "Interaction",
                    field: "data",
                });
                Read::Unparsed
            }
        }
    }

    /// The number of fields and entries that could not be read: `0` when
    /// everything was read, `1` for [`Unparsed`](Self::Unparsed) data.
    pub fn unparsed_fields(&self) -> usize {
        match self {
            Self::Command(data) => data.unparsed,
            Self::Component(data) => data.unparsed,
            Self::ModalSubmit(data) => data.unparsed,
            Self::Unparsed(_) => 1,
            Self::None | Self::Unknown(_) => 0,
        }
    }

    /// The command data, for commands and autocomplete requests.
    pub fn as_command(&self) -> Option<&CommandData> {
        match self {
            Self::Command(data) => Some(data),
            _ => None,
        }
    }

    /// The component data, for component interactions.
    pub fn as_component(&self) -> Option<&ComponentData> {
        match self {
            Self::Component(data) => Some(data),
            _ => None,
        }
    }

    /// The modal data, for modal submissions.
    pub fn as_modal_submit(&self) -> Option<&ModalSubmitData> {
        match self {
            Self::ModalSubmit(data) => Some(data),
            _ => None,
        }
    }

    /// The resolved objects, if the data has any.
    pub fn resolved(&self) -> Option<&ResolvedData> {
        match self {
            Self::Command(data) => Some(&data.resolved),
            Self::Component(data) => Some(&data.resolved),
            Self::ModalSubmit(data) => Some(&data.resolved),
            _ => None,
        }
    }
}

/// What [`InteractionData::read`] made of the data: typed data, or the
/// variant that keeps the data whole.
enum Read {
    /// Typed data (or none, for `null`).
    Typed(InteractionData),
    /// Data of an interaction type this version does not know.
    Unknown,
    /// Data that is not an object.
    Unparsed,
}

/// The data of a command use or an autocomplete request.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct CommandData {
    /// The command's ID.
    pub id: Option<CommandId>,
    /// The command's name.
    pub name: String,
    /// The command's type: slash (`Chat`), user or message command.
    pub kind: Option<ApplicationCommandType>,
    /// The server the command is registered in; `None` for a global
    /// command.
    pub guild_id: Option<GuildId>,
    /// For a user or message command, the user or message it was used on;
    /// the object is in [`resolved`](Self::resolved).
    pub target_id: Option<GenericId>,
    /// The options at the top level: the values, or the one subcommand or
    /// subcommand group used. See [`leaf_options`](Self::leaf_options).
    pub options: Vec<Parsed<CommandDataOption>>,
    /// The objects named by the options or the target.
    pub resolved: ResolvedData,
    unparsed: usize,
}

impl CommandData {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Application Command Data Structure".
    fn read(data: &RawValue, report: &mut DecodeReport) -> Option<Self> {
        let fields = Fields::of(data, "CommandData")?;
        let mut reader = Reader::default();
        let r = &mut reader;
        let name = fields.take("name");
        if name.is_none() {
            r.skip(&name);
        }
        let options = r.list(fields.take("options"));
        let mut data = Self {
            id: r.id(fields.take("id")),
            name: r.string(name).unwrap_or_default(),
            kind: r
                .int(fields.take("type"))
                .map(|kind| enum_value!(r, ApplicationCommandType, kind)),
            guild_id: r.id(fields.take("guild_id")),
            target_id: r.id(fields.take("target_id")),
            options: options
                .iter()
                .map(|option| CommandDataOption::read(r, option))
                .collect(),
            resolved: ResolvedData::read(r, fields.take("resolved")),
            unparsed: 0,
        };
        data.unparsed = reader.finish(report);
        Some(data)
    }

    /// The subcommand path used: `["config", "set"]` for
    /// `/settings config set`, empty for a command without subcommands.
    pub fn subcommand_path(&self) -> Vec<&str> {
        let mut path = Vec::new();
        let mut options = self.options.as_slice();
        while let Some(group) = only_subcommand(options) {
            path.push(group.name.as_str());
            options = &group.options;
        }
        path
    }

    /// The options holding values: those of the subcommand used, or the
    /// top-level ones for a command without subcommands.
    pub fn leaf_options(&self) -> &[Parsed<CommandDataOption>] {
        let mut options = self.options.as_slice();
        while let Some(group) = only_subcommand(options) {
            options = &group.options;
        }
        options
    }

    /// The value option `name` among the [leaf options](Self::leaf_options),
    /// if the user gave it and it could be read.
    pub fn option(&self, name: &str) -> Option<&CommandDataOption> {
        self.leaf_options()
            .iter()
            .filter_map(Parsed::value)
            .find(|option| option.name == name)
    }

    /// In an autocomplete request, the option the user is typing.
    pub fn focused(&self) -> Option<&CommandDataOption> {
        self.leaf_options()
            .iter()
            .filter_map(Parsed::value)
            .find(|option| option.focused)
    }

    /// The number of fields and entries that could not be read.
    pub fn unparsed_fields(&self) -> usize {
        self.unparsed
    }
}

/// The subcommand or group in `options`, if it is the only option there.
fn only_subcommand(options: &[Parsed<CommandDataOption>]) -> Option<&CommandDataOption> {
    // A subcommand or group is the only option of its level; its own
    // options are the real ones.
    match options {
        [Parsed::Value(option)] if option.is_subcommand() => Some(option),
        _ => None,
    }
}

/// One option of a command use: a value the user gave, or the subcommand
/// or subcommand group used, with its own options.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct CommandDataOption {
    /// The option's name.
    pub name: String,
    /// The option's type.
    pub kind: ApplicationCommandOptionType,
    /// The value, as Discord sent it: a string, integer, number or boolean
    /// depending on [`kind`](Self::kind); IDs are strings. `None` for a
    /// subcommand or group. In an autocomplete request the
    /// [focused](Self::focused) option's value is the text typed so far,
    /// which may be a string for a numeric option.
    pub value: Option<RawValue>,
    /// The options of a subcommand or group; empty otherwise.
    pub options: Vec<Parsed<CommandDataOption>>,
    /// Whether the user is typing this option, in an autocomplete request.
    pub focused: bool,
}

impl CommandDataOption {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Application Command Interaction Data Option Structure": `name` and
    // `type` always; `value` (string, integer, double or boolean) or
    // `options`; `focused` in autocomplete.
    fn read(reader: &mut Reader, raw: &RawValue) -> Parsed<Self> {
        let scalar = matches!(
            raw.get("value"),
            None | Some(
                RawValue::Null
                    | RawValue::Bool(_)
                    | RawValue::Int(_)
                    | RawValue::UInt(_)
                    | RawValue::Float(_)
                    | RawValue::String(_)
            )
        );
        let named = raw.get("name").and_then(RawValue::as_str).is_some();
        let kind = raw.get("type").and_then(RawValue::as_i64);
        let (true, true, Some(kind)) = (scalar, named, kind) else {
            return reader.unparsed(raw, "CommandDataOption");
        };
        let Some(fields) = Fields::of(raw, "CommandDataOption") else {
            return reader.unparsed(raw, "CommandDataOption");
        };
        let options = reader.list(fields.take("options"));
        Parsed::Value(Self {
            name: reader.string(fields.take("name")).unwrap_or_default(),
            kind: enum_value!(reader, ApplicationCommandOptionType, kind),
            value: fields.take("value").to_value(),
            options: options
                .iter()
                .map(|option| Self::read(reader, option))
                .collect(),
            focused: reader.bool(fields.take("focused")).unwrap_or(false),
        })
    }

    /// Whether this is a subcommand or a subcommand group.
    pub fn is_subcommand(&self) -> bool {
        matches!(
            self.kind,
            ApplicationCommandOptionType::SubCommand
                | ApplicationCommandOptionType::SubCommandGroup
        )
    }

    /// The value as text, if it is a string (also IDs, and partial input
    /// in autocomplete).
    pub fn as_str(&self) -> Option<&str> {
        self.value.as_ref()?.as_str()
    }

    /// The value as an integer, if it is one.
    pub fn as_i64(&self) -> Option<i64> {
        self.value.as_ref()?.as_i64()
    }

    /// The value as a number, if it is an integer or a number.
    pub fn as_f64(&self) -> Option<f64> {
        match *self.value.as_ref()? {
            RawValue::Float(number) => Some(number),
            RawValue::Int(number) => Some(number as f64),
            RawValue::UInt(number) => Some(number as f64),
            _ => None,
        }
    }

    /// The value as a boolean, if it is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self.value.as_ref()? {
            RawValue::Bool(flag) => Some(*flag),
            _ => None,
        }
    }
}

/// The data of a component interaction: a button click or a select menu
/// choice.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ComponentData {
    /// The component's custom ID.
    pub custom_id: String,
    /// The component's `id`: the number it has among the components of its
    /// message. The one the bot gave it (such as `Button::id`), or the one
    /// Discord counted; `None` if Discord did not send it.
    pub id: Option<u32>,
    /// The component's type; `None` if Discord sent none that could be read.
    pub component_type: Option<MessageComponentType>,
    /// The values chosen in a select menu: option values for a string
    /// select, IDs for the others. Empty for buttons.
    pub values: Vec<String>,
    /// The users, members, roles and channels chosen in an
    /// auto-populated select menu.
    pub resolved: ResolvedData,
    unparsed: usize,
}

impl ComponentData {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Message Component Data Structure": `custom_id`, `component_type`,
    // `values` (always present for select menus) and `resolved`;
    // developers/components/reference.mdx, "Button Interaction Response
    // Structure" and its like: also `id`, a 32-bit integer.
    fn read(data: &RawValue, report: &mut DecodeReport) -> Option<Self> {
        let fields = Fields::of(data, "ComponentData")?;
        let mut reader = Reader::default();
        let r = &mut reader;
        let custom_id = fields.take("custom_id");
        if custom_id.is_none() {
            r.skip(&custom_id);
        }
        let mut data = Self {
            custom_id: r.string(custom_id).unwrap_or_default(),
            id: r
                .int(fields.take("id"))
                .and_then(|id| u32::try_from(id).ok()),
            component_type: r
                .int(fields.take("component_type"))
                .map(|kind| enum_value!(r, MessageComponentType, kind)),
            values: r.strings(fields.take("values")),
            resolved: ResolvedData::read(r, fields.take("resolved")),
            unparsed: 0,
        };
        data.unparsed = reader.finish(report);
        Some(data)
    }

    /// Whether the component is a select menu.
    pub fn is_select(&self) -> bool {
        matches!(
            self.component_type,
            Some(
                MessageComponentType::StringSelect
                    | MessageComponentType::UserSelect
                    | MessageComponentType::RoleSelect
                    | MessageComponentType::MentionableSelect
                    | MessageComponentType::ChannelSelect
            )
        )
    }

    /// The number of fields and entries that could not be read.
    pub fn unparsed_fields(&self) -> usize {
        self.unparsed
    }
}

/// The data of a submitted modal.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ModalSubmitData {
    /// The modal's custom ID.
    pub custom_id: String,
    /// The submitted components at the top level, as laid out in the form:
    /// labels and text displays, or action rows in the older layout.
    pub components: Vec<Parsed<ModalComponent>>,
    /// The users, roles and channels chosen in select menus and the files
    /// uploaded.
    pub resolved: ResolvedData,
    unparsed: usize,
}

impl ModalSubmitData {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Modal Submit Data Structure": `custom_id`, `components` and
    // `resolved`.
    fn read(data: &RawValue, report: &mut DecodeReport) -> Option<Self> {
        let fields = Fields::of(data, "ModalSubmitData")?;
        let mut reader = Reader::default();
        let r = &mut reader;
        let custom_id = fields.take("custom_id");
        if custom_id.is_none() {
            r.skip(&custom_id);
        }
        let components = r.list(fields.take("components"));
        let mut data = Self {
            custom_id: r.string(custom_id).unwrap_or_default(),
            components: components
                .iter()
                .map(|component| ModalComponent::read(r, component))
                .collect(),
            resolved: ResolvedData::read(r, fields.take("resolved")),
            unparsed: 0,
        };
        data.unparsed = reader.finish(report);
        Some(data)
    }

    /// Every submitted component that could be read, depth first: rows
    /// and labels before what they hold.
    pub fn all_components(&self) -> Vec<&ModalComponent> {
        fn walk<'a>(component: &'a Parsed<ModalComponent>, out: &mut Vec<&'a ModalComponent>) {
            let Parsed::Value(component) = component else {
                return;
            };
            out.push(component);
            match component {
                ModalComponent::ActionRow { components, .. } => {
                    components.iter().for_each(|child| walk(child, out));
                }
                ModalComponent::Label { component, .. } => walk(component, out),
                _ => {}
            }
        }
        let mut out = Vec::new();
        self.components
            .iter()
            .for_each(|component| walk(component, &mut out));
        out
    }

    /// The submitted input with `custom_id`, wherever it is in the form.
    pub fn component(&self, custom_id: &str) -> Option<&ModalComponent> {
        self.all_components()
            .into_iter()
            .find(|component| component.custom_id() == Some(custom_id))
    }

    /// The number of fields and entries that could not be read.
    pub fn unparsed_fields(&self) -> usize {
        self.unparsed
    }
}

/// Whether `value` is an RGB color without transparency.
fn is_rgb(value: i64) -> bool {
    (0..=0xFF_FFFF).contains(&value)
}

/// One submitted component of a modal, with what the user entered.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ModalComponent {
    /// An action row of the older layout, holding text inputs.
    #[non_exhaustive]
    ActionRow {
        /// The component's numeric ID.
        id: Option<u32>,
        /// What the row holds.
        components: Vec<Parsed<ModalComponent>>,
    },
    /// A label around one input.
    #[non_exhaustive]
    Label {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The input it labels.
        component: Box<Parsed<ModalComponent>>,
    },
    /// A text display; it carries no input.
    #[non_exhaustive]
    TextDisplay {
        /// The component's numeric ID.
        id: Option<u32>,
    },
    /// A text input and the text typed into it (empty when left empty).
    #[non_exhaustive]
    TextInput {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The input's custom ID.
        custom_id: String,
        /// The text typed.
        value: String,
    },
    /// A select menu of any kind and the values chosen.
    #[non_exhaustive]
    Select {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The kind of select menu.
        kind: MessageComponentType,
        /// The menu's custom ID.
        custom_id: String,
        /// Option values for a string select, IDs for the others; their
        /// objects are in the modal's resolved data.
        values: Vec<String>,
    },
    /// A file upload and the IDs of the uploaded files, whose objects are
    /// in the modal's resolved attachments.
    #[non_exhaustive]
    FileUpload {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The upload's custom ID.
        custom_id: String,
        /// The IDs of the uploaded files, in the order the user chose them.
        /// The files are in the submission's resolved data, under
        /// [`attachments`](ResolvedData::attachments).
        values: Vec<AttachmentId>,
    },
    /// A radio group and the value of the chosen option.
    #[non_exhaustive]
    RadioGroup {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The group's custom ID.
        custom_id: String,
        /// The chosen option's value; `None` when none was chosen.
        value: Option<String>,
    },
    /// A checkbox group and the values of the checked options.
    #[non_exhaustive]
    CheckboxGroup {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The group's custom ID.
        custom_id: String,
        /// The checked options' values; empty when none was checked.
        values: Vec<String>,
    },
    /// A single checkbox and whether it was checked.
    #[non_exhaustive]
    Checkbox {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The checkbox's custom ID.
        custom_id: String,
        /// Whether it was checked.
        value: bool,
    },
    /// A color picker and the color chosen.
    #[non_exhaustive]
    ColorPicker {
        /// The component's numeric ID.
        id: Option<u32>,
        /// The picker's custom ID.
        custom_id: String,
        /// The color; `None` when none was chosen.
        value: Option<Color>,
    },
    /// A component of a type this version of RDA does not know, as
    /// Discord sent it.
    Unknown(RawValue),
}

impl ModalComponent {
    // discord: developers/components/reference.mdx, the "Interaction
    // Response Structure" of each component allowed in modals: Action
    // Row (1, `components`), Label (18, `component`), Text Display (10),
    // Text Input (4, `value`), the selects (3, 5-8, `values`), File
    // Upload (19, `values`), Radio Group (21, `value` or null), Checkbox
    // Group (22, `values`), Checkbox (23, boolean `value`) and Color
    // Picker (28, RGB integer `value` or null); every input has a
    // `custom_id`.
    fn read(reader: &mut Reader, raw: &RawValue) -> Parsed<Self> {
        let Some(kind) = raw.get("type").and_then(RawValue::as_i64) else {
            return reader.unparsed(raw, "ModalComponent");
        };
        let kind = enum_value!(reader, MessageComponentType, kind);
        let named = raw.get("custom_id").and_then(RawValue::as_str).is_some();
        let value = raw.get("value");
        let strings = match raw.get("values") {
            None | Some(RawValue::Null) => true,
            Some(RawValue::Array(items)) => items.iter().all(|item| item.as_str().is_some()),
            Some(_) => false,
        };
        let valid = match kind {
            MessageComponentType::ActionRow => {
                matches!(raw.get("components"), Some(RawValue::Array(_)))
            }
            MessageComponentType::Label => {
                matches!(raw.get("component"), Some(RawValue::Object(_)))
            }
            MessageComponentType::TextDisplay => true,
            MessageComponentType::TextInput => named && value.and_then(RawValue::as_str).is_some(),
            MessageComponentType::StringSelect
            | MessageComponentType::UserSelect
            | MessageComponentType::RoleSelect
            | MessageComponentType::MentionableSelect
            | MessageComponentType::ChannelSelect
            | MessageComponentType::FileUpload
            | MessageComponentType::CheckboxGroup => named && strings,
            MessageComponentType::RadioGroup => {
                named && matches!(value, None | Some(RawValue::Null | RawValue::String(_)))
            }
            MessageComponentType::Checkbox => named && matches!(value, Some(RawValue::Bool(_))),
            MessageComponentType::ColorPicker => {
                named
                    && match value {
                        None | Some(RawValue::Null) => true,
                        Some(value) => value.as_i64().is_some_and(is_rgb),
                    }
            }
            _ => {
                reader.unknown_variant("ModalComponent");
                return Parsed::Value(Self::Unknown(raw.clone()));
            }
        };
        if !valid {
            return reader.unparsed(raw, "ModalComponent");
        }
        let Some(fields) = Fields::of(raw, "ModalComponent") else {
            return reader.unparsed(raw, "ModalComponent");
        };
        let r = reader;
        let id = r
            .int(fields.take("id"))
            .and_then(|id| u32::try_from(id).ok());
        let custom_id = r.string(fields.take("custom_id")).unwrap_or_default();
        let value = fields.take("value");
        let component = match kind {
            MessageComponentType::ActionRow => {
                let children = r.list(fields.take("components"));
                Self::ActionRow {
                    id,
                    components: children.iter().map(|child| Self::read(r, child)).collect(),
                }
            }
            MessageComponentType::Label => {
                let child = fields.take("component").value().unwrap_or(&RawValue::Null);
                Self::Label {
                    id,
                    component: Box::new(Self::read(r, child)),
                }
            }
            MessageComponentType::TextDisplay => Self::TextDisplay { id },
            MessageComponentType::TextInput => Self::TextInput {
                id,
                custom_id,
                value: r.string(value).unwrap_or_default(),
            },
            MessageComponentType::FileUpload => Self::FileUpload {
                id,
                custom_id,
                values: r.ids(fields.take("values")),
            },
            MessageComponentType::CheckboxGroup => Self::CheckboxGroup {
                id,
                custom_id,
                values: r.strings(fields.take("values")),
            },
            MessageComponentType::RadioGroup => Self::RadioGroup {
                id,
                custom_id,
                value: r.string(value),
            },
            MessageComponentType::Checkbox => Self::Checkbox {
                id,
                custom_id,
                value: r.bool(value).unwrap_or(false),
            },
            MessageComponentType::ColorPicker => Self::ColorPicker {
                id,
                custom_id,
                value: r
                    .int(value)
                    .and_then(|value| u32::try_from(value).ok())
                    .map(Color::new),
            },
            kind => Self::Select {
                id,
                kind,
                custom_id,
                values: r.strings(fields.take("values")),
            },
        };
        Parsed::Value(component)
    }

    /// The input's custom ID; `None` for rows, labels, text displays and
    /// unknown components.
    pub fn custom_id(&self) -> Option<&str> {
        match self {
            Self::TextInput { custom_id, .. }
            | Self::Select { custom_id, .. }
            | Self::FileUpload { custom_id, .. }
            | Self::RadioGroup { custom_id, .. }
            | Self::CheckboxGroup { custom_id, .. }
            | Self::Checkbox { custom_id, .. }
            | Self::ColorPicker { custom_id, .. } => Some(custom_id),
            Self::ActionRow { .. }
            | Self::Label { .. }
            | Self::TextDisplay { .. }
            | Self::Unknown(_) => None,
        }
    }

    /// The single text value: the text of a text input, the chosen
    /// option of a radio group.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::TextInput { value, .. } => Some(value),
            Self::RadioGroup { value, .. } => value.as_deref(),
            _ => None,
        }
    }

    /// The list of values: of a select menu or a checkbox group; empty for
    /// other components. The files of an upload are IDs, in
    /// [`FileUpload`](Self::FileUpload).
    pub fn values(&self) -> &[String] {
        match self {
            Self::Select { values, .. } | Self::CheckboxGroup { values, .. } => values,
            _ => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(kind: InteractionType, json: &str) -> InteractionData {
        InteractionData::parse(kind, Some(serde_json::from_str(json).unwrap()))
    }

    fn command(json: &str) -> CommandData {
        let data = parse(InteractionType::ApplicationCommand, json);
        data.as_command().unwrap().clone()
    }

    #[test]
    fn reads_a_slash_command_with_a_subcommand_group() {
        let data = command(
            r#"{"id": "771825006014889984", "name": "settings", "type": 1,
            "guild_id": "290926798626357999",
            "options": [{"name": "config", "type": 2, "options": [
                {"name": "set", "type": 1, "options": [
                    {"name": "key", "type": 3, "value": "lang"},
                    {"name": "level", "type": 4, "value": 3},
                    {"name": "ratio", "type": 10, "value": 0.5},
                    {"name": "loud", "type": 5, "value": true}]}]}]}"#,
        );
        assert_eq!(data.unparsed_fields(), 0);
        assert_eq!(data.name, "settings");
        assert_eq!(data.kind, Some(ApplicationCommandType::Chat));
        assert_eq!(data.id.unwrap().get(), 771_825_006_014_889_984);
        assert_eq!(data.subcommand_path(), ["config", "set"]);
        assert_eq!(data.leaf_options().len(), 4);
        assert_eq!(data.option("key").unwrap().as_str(), Some("lang"));
        assert_eq!(data.option("level").unwrap().as_i64(), Some(3));
        assert_eq!(data.option("level").unwrap().as_f64(), Some(3.0));
        assert_eq!(data.option("ratio").unwrap().as_f64(), Some(0.5));
        assert_eq!(data.option("loud").unwrap().as_bool(), Some(true));
        assert!(data.option("missing").is_none());
        assert!(data.focused().is_none());
    }

    #[test]
    fn reads_the_focused_option_of_an_autocomplete_request() {
        // From developers/interactions/application-commands.mdx,
        // "Autocomplete".
        let data = parse(
            InteractionType::ApplicationCommandAutocomplete,
            r#"{"id": "816437322781949972", "name": "airhorn", "type": 1,
            "version": "847194950382780532", "options": [
                {"type": 3, "name": "variant", "value": "data a user is typ", "focused": true}]}"#,
        );
        let data = data.as_command().unwrap();
        let focused = data.focused().unwrap();
        assert_eq!(focused.name, "variant");
        assert_eq!(focused.as_str(), Some("data a user is typ"));
        assert!(data.subcommand_path().is_empty());
    }

    #[test]
    fn reads_the_target_of_a_user_command() {
        let data = command(
            r#"{"id": "866818195033292850", "name": "context-menu-user-2", "type": 2,
            "target_id": "53908232506183680",
            "resolved": {"users": {"53908232506183680": {"id": "53908232506183680",
                "username": "mason", "discriminator": "1337"}}}}"#,
        );
        assert_eq!(data.kind, Some(ApplicationCommandType::User));
        let target = data.target_id.unwrap();
        assert_eq!(target.get(), 53_908_232_506_183_680);
        let user = &data.resolved.users[&target.cast()];
        assert_eq!(user.value().unwrap().username, "mason");
    }

    #[test]
    fn a_malformed_option_is_kept_raw_and_its_siblings_are_read() {
        let data = command(
            r#"{"id": "1", "name": "roll", "type": 1, "guild_id": 5, "options": [
                {"name": "sides", "type": 4, "value": 20},
                {"name": "bad", "type": 3, "value": {"nested": true}},
                {"type": 3, "value": "no name"},
                {"name": "label", "type": 3, "value": "d20", "focused": "yes"}]}"#,
        );
        // The two options, `guild_id` and `focused`.
        assert_eq!(data.unparsed_fields(), 4);
        assert_eq!(data.guild_id, None);
        assert!(data.options[1].is_unparsed());
        assert!(data.options[2].is_unparsed());
        assert_eq!(data.option("sides").unwrap().as_i64(), Some(20));
        assert_eq!(data.option("label").unwrap().as_str(), Some("d20"));
        assert!(!data.option("label").unwrap().focused);
    }

    #[test]
    fn reads_button_and_select_data() {
        let button = parse(
            InteractionType::MessageComponent,
            r#"{"custom_id": "click_one", "component_type": 2, "id": 7}"#,
        );
        let button = button.as_component().unwrap();
        assert_eq!(button.id, Some(7));
        assert_eq!(button.custom_id, "click_one");
        assert_eq!(button.component_type, Some(MessageComponentType::Button));
        assert!(button.values.is_empty());
        assert!(!button.is_select());

        let select = parse(
            InteractionType::MessageComponent,
            r#"{"custom_id": "who", "component_type": 5, "values": ["42", 7],
            "resolved": {"users": {"42": {"id": "42", "username": "ada", "discriminator": "0"}}}}"#,
        );
        let select = select.as_component().unwrap();
        assert!(select.is_select());
        assert_eq!(select.values, ["42"]);
        assert_eq!(select.unparsed_fields(), 1);
        assert_eq!(select.resolved.users.len(), 1);
    }

    #[test]
    fn reads_every_modal_component() {
        // The shapes of each "Interaction Response Structure" in
        // developers/components/reference.mdx.
        let data = parse(
            InteractionType::ModalSubmit,
            r#"{"custom_id": "feedback:7", "components": [
                {"type": 1, "id": 1, "components": [
                    {"type": 4, "id": 2, "custom_id": "subject", "value": "Bug"}]},
                {"type": 10, "id": 3},
                {"type": 18, "id": 4, "component":
                    {"type": 3, "id": 5, "custom_id": "topic", "values": ["ui"]}},
                {"type": 18, "id": 6, "component":
                    {"type": 19, "id": 7, "custom_id": "files", "values": ["111"]}},
                {"type": 18, "id": 8, "component":
                    {"type": 21, "id": 9, "custom_id": "size", "value": null}},
                {"type": 18, "id": 10, "component":
                    {"type": 22, "id": 11, "custom_id": "days", "values": ["mon", "fri"]}},
                {"type": 18, "id": 12, "component":
                    {"type": 23, "id": 13, "custom_id": "agree", "value": true}},
                {"type": 18, "id": 14, "component":
                    {"type": 6, "id": 15, "custom_id": "roles", "values": []}},
                {"type": 99, "id": 16}],
            "resolved": {"attachments": {"111": {"id": "111", "filename": "a.png",
                "size": 3, "url": "https://cdn.discordapp.com/a",
                "proxy_url": "https://media.discordapp.net/a"}}}}"#,
        );
        assert_eq!(data.unparsed_fields(), 0);
        let data = data.as_modal_submit().unwrap();
        assert_eq!(data.custom_id, "feedback:7");
        assert_eq!(data.component("subject").unwrap().text(), Some("Bug"));
        let topic = data.component("topic").unwrap();
        assert!(matches!(
            topic,
            ModalComponent::Select {
                kind: MessageComponentType::StringSelect,
                ..
            }
        ));
        assert_eq!(topic.values(), ["ui"]);
        let Some(ModalComponent::FileUpload { values, .. }) = data.component("files") else {
            panic!("no upload: {data:?}");
        };
        assert!(data.resolved.attachments.contains_key(&values[0]));
        assert_eq!(data.resolved.attachments.len(), 1);
        assert_eq!(data.component("size").unwrap().text(), None);
        assert_eq!(data.component("days").unwrap().values(), ["mon", "fri"]);
        assert!(matches!(
            data.component("agree"),
            Some(ModalComponent::Checkbox { value: true, .. })
        ));
        assert!(data.component("roles").unwrap().values().is_empty());
        assert!(matches!(
            data.components[1],
            Parsed::Value(ModalComponent::TextDisplay { id: Some(3) })
        ));
        assert!(matches!(
            data.components[8],
            Parsed::Value(ModalComponent::Unknown(_))
        ));
        assert!(data.component("missing").is_none());
    }

    #[test]
    fn a_color_picker_gives_the_color_or_none() {
        let data = parse(
            InteractionType::ModalSubmit,
            r#"{"custom_id": "team", "components": [
                {"type": 18, "id": 1, "component":
                    {"type": 28, "id": 2, "custom_id": "accent", "value": 5793266}},
                {"type": 18, "id": 3, "component":
                    {"type": 28, "id": 4, "custom_id": "banner", "value": null}},
                {"type": 28, "id": 5, "custom_id": "bad", "value": 16777216}]}"#,
        );
        assert_eq!(data.unparsed_fields(), 1);
        let data = data.as_modal_submit().unwrap();
        assert!(matches!(
            data.component("accent"),
            Some(ModalComponent::ColorPicker {
                value: Some(Color::BLURPLE),
                ..
            })
        ));
        assert!(matches!(
            data.component("banner"),
            Some(ModalComponent::ColorPicker { value: None, .. })
        ));
        assert!(data.component("bad").is_none());
    }

    #[test]
    fn a_malformed_modal_input_is_kept_raw() {
        let data = parse(
            InteractionType::ModalSubmit,
            r#"{"custom_id": "form", "components": [
                {"type": 18, "component": {"type": 4, "custom_id": "name", "value": 5}},
                {"type": 18, "component": {"type": 4, "custom_id": "city", "value": "Bonn"}},
                {"type": 23, "custom_id": "agree", "value": "yes"},
                {"custom_id": "typeless"}]}"#,
        );
        assert_eq!(data.unparsed_fields(), 3);
        let data = data.as_modal_submit().unwrap();
        assert!(data.component("name").is_none());
        assert_eq!(data.component("city").unwrap().text(), Some("Bonn"));
        let Parsed::Value(ModalComponent::Label { component, .. }) = &data.components[0] else {
            panic!("the label itself is read");
        };
        assert!(component.is_unparsed());
    }

    #[test]
    fn data_that_cannot_be_read_still_parses() {
        let data = parse(InteractionType::ApplicationCommand, "[1, 2]");
        assert!(matches!(data, InteractionData::Unparsed(_)));
        assert_eq!(data.unparsed_fields(), 1);
        assert!(data.resolved().is_none());

        let data = parse(InteractionType::ApplicationCommand, r#"{"type": 1}"#);
        assert_eq!(data.as_command().unwrap().name, "");
        assert_eq!(data.unparsed_fields(), 1);

        assert_eq!(
            InteractionData::parse(InteractionType::Ping, None),
            InteractionData::None
        );
        let data = parse(InteractionType::from_value(42), r#"{"x": 1}"#);
        assert!(matches!(data, InteractionData::Unknown(_)));
        assert_eq!(data.unparsed_fields(), 0);
    }
}
