//! Filling in the form (modal) that the bot opened, as a user does.

use serde_json::{Value, json};

use crate::bot::{sample_channel, sample_member, sample_role, sample_user};
use crate::servers::number;

// discord: developers/components/reference.mdx, "Component Types".
const ACTION_ROW: u64 = 1;
const STRING_SELECT: u64 = 3;
const TEXT_INPUT: u64 = 4;
const USER_SELECT: u64 = 5;
const ROLE_SELECT: u64 = 6;
const MENTIONABLE_SELECT: u64 = 7;
const CHANNEL_SELECT: u64 = 8;
const LABEL: u64 = 18;
const FILE_UPLOAD: u64 = 19;
const RADIO_GROUP: u64 = 21;
const CHECKBOX_GROUP: u64 = 22;
const CHECKBOX: u64 = 23;
const COLOR_PICKER: u64 = 28;

/// A form that is open in front of the user.
#[derive(Debug)]
pub(crate) struct Form {
    parts: Vec<Part>,
}

/// One component of the form.
#[derive(Debug)]
enum Part {
    /// A label with an input, or the older action row with a text input.
    Input(Input),
    /// A text, which Discord sends back with its type only.
    Display(u64),
}

#[derive(Debug)]
struct Input {
    /// The type of the component around the input.
    around: u64,
    /// What the user reads above the input.
    label: String,
    /// The input as the bot sent it.
    input: Value,
    /// What is in it: a list for the inputs with `values`, else the one
    /// `value`.
    answer: Value,
}

impl Form {
    /// The form in `modal`, the data of the bot's answer. The inputs hold
    /// what the bot filled in.
    pub(crate) fn open(modal: &Value) -> Self {
        let parts = list(&modal["components"]).map(|part| {
            let around = kind(part);
            let (input, label) = match around {
                LABEL => (&part["component"], &part["label"]),
                ACTION_ROW => (&part["components"][0], &part["components"][0]["label"]),
                other => return Part::Display(other),
            };
            Part::Input(Input {
                around,
                label: label.as_str().unwrap_or_default().to_owned(),
                input: input.clone(),
                answer: prefilled(input),
            })
        });
        Self {
            parts: parts.collect(),
        }
    }

    fn inputs(&self) -> impl Iterator<Item = &Input> {
        self.parts.iter().filter_map(|part| match part {
            Part::Input(input) => Some(input),
            Part::Display(_) => None,
        })
    }

    /// The input that the user knows as `name`, or the bot as its custom ID.
    #[track_caller]
    fn input(&mut self, name: &str) -> &mut Input {
        let labels: Vec<_> = self.inputs().map(|input| input.label.clone()).collect();
        self.parts
            .iter_mut()
            .filter_map(|part| match part {
                Part::Input(input) => Some(input),
                Part::Display(_) => None,
            })
            .find(|input| input.label == name || input.input["custom_id"] == name)
            .unwrap_or_else(|| panic!("the form has no field `{name}`, only {labels:?}"))
    }

    /// Replaces what is in the field `name`.
    #[track_caller]
    pub(crate) fn fill(&mut self, name: &str, value: Value) {
        let input = self.input(name);
        let wrong = |wanted: &str| -> ! {
            panic!("the field `{name}` takes {wanted}, not {value}");
        };
        input.answer = match kind(&input.input) {
            TEXT_INPUT => match &value {
                Value::String(_) => value,
                Value::Number(number) => number.to_string().into(),
                _ => wrong("a text"),
            },
            CHECKBOX if value.is_boolean() => value,
            CHECKBOX => wrong("`true` or `false`"),
            COLOR_PICKER if value.is_u64() || value.is_null() => value,
            COLOR_PICKER => wrong("a color"),
            RADIO_GROUP if value.is_null() => value,
            RADIO_GROUP => input.option(name, &value),
            STRING_SELECT | CHECKBOX_GROUP => {
                let chosen = one_or_more(&value);
                chosen.map(|value| input.option(name, value)).collect()
            }
            USER_SELECT | ROLE_SELECT | MENTIONABLE_SELECT | CHANNEL_SELECT => one_or_more(&value)
                .map(|id| match id {
                    Value::Number(id) => Value::from(id.to_string()),
                    id if number(id).is_some() => id.clone(),
                    _ => wrong("IDs"),
                })
                .collect(),
            FILE_UPLOAD => wrong("a file: use `upload`"),
            other => panic!("the field `{name}` is of the unknown type {other}"),
        };
    }

    /// Adds the attachment `id` to the upload `name`.
    #[track_caller]
    pub(crate) fn upload(&mut self, name: &str, id: u64) {
        let input = self.input(name);
        let takes_files = kind(&input.input) == FILE_UPLOAD;
        assert!(takes_files, "the field `{name}` takes no files");
        if let Value::Array(files) = &mut input.answer {
            files.push(id.to_string().into());
        }
    }

    /// The components as Discord sends them for the submitted form.
    pub(crate) fn components(&self) -> Value {
        let number_of = |place: usize| place as u64 + 1;
        // discord: developers/components/reference.mdx, the "Interaction
        // Response Structure" of each component.
        let parts = self.parts.iter().enumerate().map(|(place, part)| {
            let input = match part {
                Part::Display(kind) => return json!({"type": kind, "id": number_of(place)}),
                Part::Input(input) => input,
            };
            let field = if input.has_one_value() {
                "value"
            } else {
                "values"
            };
            let sent = json!({
                "type": input.input["type"],
                // After those of the labels, like the IDs Discord gives.
                "id": number_of(place + self.parts.len()),
                "custom_id": input.input["custom_id"],
                field: input.answer,
            });
            match input.around {
                LABEL => json!({"type": LABEL, "id": number_of(place), "component": sent}),
                row => json!({"type": row, "id": number_of(place), "components": [sent]}),
            }
        });
        parts.collect()
    }

    /// Adds the users, roles and channels that are chosen to the `resolved`
    /// data, unless the test has put them there. `in_guild` is whether users
    /// come with a membership.
    pub(crate) fn resolve(&self, resolved: &mut Value, in_guild: bool) {
        let mut add = |of: &str, id: u64, object: Value| {
            let id = id.to_string();
            if resolved[of].get(&id).is_none() {
                resolved[of][id] = object;
            }
        };
        for input in self.inputs() {
            let of = kind(&input.input);
            for id in list(&input.answer).filter_map(number) {
                let is_role = || {
                    let sent = id.to_string();
                    list(&input.input["default_values"])
                        .any(|value| value["id"] == sent && value["type"] == "role")
                };
                match of {
                    ROLE_SELECT => add("roles", id, sample_role(id)),
                    // Either may be meant.
                    MENTIONABLE_SELECT if is_role() => add("roles", id, sample_role(id)),
                    CHANNEL_SELECT => {
                        let wanted = input.input["channel_types"][0].as_i64();
                        add("channels", id, sample_channel(id, wanted.unwrap_or(0)));
                    }
                    USER_SELECT | MENTIONABLE_SELECT => {
                        add("users", id, sample_user(id));
                        if in_guild {
                            add("members", id, sample_member());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Fails the test for a form that Discord would not let the user send.
    #[track_caller]
    pub(crate) fn check(&self) {
        for input in self.inputs() {
            input.check();
        }
    }
}

impl Input {
    fn has_one_value(&self) -> bool {
        matches!(
            kind(&self.input),
            TEXT_INPUT | RADIO_GROUP | CHECKBOX | COLOR_PICKER
        )
    }

    /// The value of the option that the user knows as `chosen`, or the bot
    /// as its value.
    #[track_caller]
    fn option(&self, name: &str, chosen: &Value) -> Value {
        let options = || list(&self.input["options"]);
        let found = options()
            .find(|option| option["value"] == *chosen)
            .or_else(|| options().find(|option| option["label"] == *chosen));
        let Some(option) = found else {
            let labels: Vec<_> = options().map(|option| &option["label"]).collect();
            panic!("the field `{name}` has no option {chosen}, only {labels:?}");
        };
        option["value"].clone()
    }

    #[track_caller]
    fn check(&self) {
        let (label, input) = (&self.label, &self.input);
        // discord: developers/components/reference.mdx, the structure of
        // each input: `required` defaults to true, and what is left empty
        // may be so whatever the minimum is, if it is not required.
        let required = input["required"] != false;
        let limit = |key: &str| input[key].as_u64();
        let (count, least, most, what) = match kind(input) {
            CHECKBOX => return,
            RADIO_GROUP | COLOR_PICKER => (u64::from(!self.answer.is_null()), 1, 1, "chosen"),
            TEXT_INPUT => {
                let text = self.answer.as_str().unwrap_or_default();
                (
                    text.encode_utf16().count() as u64,
                    limit("min_length").unwrap_or(1),
                    limit("max_length").unwrap_or(4000),
                    "characters long",
                )
            }
            other => {
                let default = match other {
                    CHECKBOX_GROUP => list(&input["options"]).count() as u64,
                    _ => 1,
                };
                (
                    list(&self.answer).count() as u64,
                    limit("min_values").unwrap_or(1),
                    limit("max_values").unwrap_or(default),
                    "chosen",
                )
            }
        };
        if count == 0 {
            assert!(
                !required,
                "the field `{label}` is required, so Discord does not send the form without it"
            );
            return;
        }
        assert!(
            (least..=most).contains(&count),
            "the field `{label}` takes {least} to {most}, but {count} are {what}, so Discord does \
             not send the form"
        );
    }
}

/// What is in `input` when the form opens.
fn prefilled(input: &Value) -> Value {
    let chosen = || {
        let options = list(&input["options"]);
        options
            .filter(|option| option["default"] == true)
            .map(|option| option["value"].clone())
    };
    match kind(input) {
        TEXT_INPUT => input["value"].as_str().unwrap_or_default().into(),
        CHECKBOX => (input["default"] == true).into(),
        COLOR_PICKER => input["default"].clone(),
        RADIO_GROUP => chosen().next().unwrap_or_default(),
        STRING_SELECT | CHECKBOX_GROUP => chosen().collect(),
        _ => list(&input["default_values"])
            .map(|value| value["id"].clone())
            .collect(),
    }
}

fn kind(component: &Value) -> u64 {
    component["type"].as_u64().unwrap_or_default()
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// The items of a list, or the one value itself; nothing for `null`.
fn one_or_more(value: &Value) -> impl Iterator<Item = &Value> {
    let one = Some(value).filter(|value| !value.is_array() && !value.is_null());
    list(value).chain(one)
}
