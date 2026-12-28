//! What the mock Discord answers to the test bots: the messages and commands
//! a bot sends come back as Discord would return them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use rda_http::route::Method;
use rda_model::json::FromJson as _;
use rda_model::message::Message;
use serde_json::{Value, json};

use crate::bot::{
    APPLICATION_ID, CALLBACK, DEFAULT_CHANNEL_ID, FOLLOWUP, MESSAGE, MESSAGE_ID, ORIGINAL,
    WEBHOOK_MESSAGE,
};
use crate::mock::{MockCall, MockDiscord, MockResponse, api_path};
use crate::sent::read_body;
use crate::servers::number;

const CREATE_MESSAGE: &str = "/channels/{channel_id}/messages";
const COMMANDS: &str = "/applications/{application_id}/commands";
const COMMAND: &str = "/applications/{application_id}/commands/{command_id}";
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const GUILD_COMMAND: &str =
    "/applications/{application_id}/guilds/{guild_id}/commands/{command_id}";
/// The ID of the first message that is not the first answer to an
/// interaction.
const FIRST_MESSAGE: u64 = 1_000_000;
/// The ID of the first command.
const FIRST_COMMAND: u64 = 2_000_000;
/// The flag of a message that is filled in later.
// discord: developers/resources/message.mdx, "Message Flags": LOADING.
const LOADING: u64 = 1 << 7;
/// The channel of [`MESSAGE`], for a webhook nothing is known about.
const MESSAGE_CHANNEL: u64 = 10;

/// The messages the bot has sent, shared by the responders.
#[derive(Clone)]
pub(crate) struct Answers(Arc<Mutex<State>>);

struct State {
    /// Whether every followup has an ID of its own.
    own_ids: bool,
    next: u64,
    /// The channel of an interaction, by its token.
    channels: BTreeMap<String, u64>,
    /// The message a click or form comes from, by the interaction's token.
    origins: BTreeMap<String, Value>,
    /// The message that an interaction has updated instead of answering with
    /// a new one: its first answer from then on.
    updated: BTreeMap<String, u64>,
    /// Oldest first.
    messages: Vec<Stored>,
}

struct Stored {
    /// The token of the interaction or webhook; empty for a message to a
    /// channel.
    token: String,
    original: bool,
    message: Value,
}

impl Stored {
    fn is(&self, id: u64) -> bool {
        number(&self.message["id"]) == Some(id)
    }
}

impl Answers {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(State {
            own_ids: false,
            next: FIRST_MESSAGE,
            channels: BTreeMap::new(),
            origins: BTreeMap::new(),
            updated: BTreeMap::new(),
            messages: Vec::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Gives every followup an ID of its own from now on.
    pub(crate) fn own_ids(&self) {
        self.lock().own_ids = true;
    }

    /// Notes the channel of `interaction`, and fills in the message it comes
    /// from if the bot sent that one and the test names only its ID.
    pub(crate) fn accept(&self, interaction: &mut Value) {
        let mut state = self.lock();
        if let Some(token) = interaction["token"].as_str() {
            let channel = number(&interaction["channel_id"]).unwrap_or(DEFAULT_CHANNEL_ID);
            state.channels.insert(token.to_owned(), channel);
        }
        let only_id = interaction["message"]
            .as_object()
            .is_some_and(|message| message.len() == 1);
        if only_id {
            let id = &interaction["message"]["id"];
            let sent = state.messages.iter().rev();
            if let Some(sent) = sent
                .map(|sent| &sent.message)
                .find(|sent| sent["id"] == *id)
            {
                interaction["message"] = sent.clone();
            }
        }
        if let (Some(token), Some(message)) =
            (interaction["token"].as_str(), interaction.get("message"))
        {
            state.origins.insert(token.to_owned(), message.clone());
        }
    }

    /// Notes a message that somebody wrote, or that has changed.
    pub(crate) fn note(&self, message: &Value) {
        let Some(id) = number(&message["id"]) else {
            return;
        };
        let mut state = self.lock();
        let known = state.messages.iter_mut();
        let known = known.rev().find(|known| known.is(id));
        let mut message = message.clone();
        if let Some(fields) = message.as_object_mut() {
            // Only its event has them.
            fields.remove("guild_id");
            fields.remove("member");
        }
        match (known, message) {
            (Some(known), Value::Object(changes)) => {
                if let Some(known) = known.message.as_object_mut() {
                    known.extend(changes);
                }
            }
            (_, message) => state.messages.push(Stored {
                token: String::new(),
                original: false,
                message,
            }),
        }
    }

    /// The message `id` in `channel`.
    pub(crate) fn get(&self, channel: u64, id: u64) -> Option<Value> {
        let state = self.lock();
        let index = state.in_channel(channel, id)?;
        Some(state.messages[index].message.clone())
    }

    /// Deletes the message `id` in `channel`; whether there was one.
    pub(crate) fn remove(&self, channel: u64, id: u64) -> bool {
        let mut state = self.lock();
        let index = state.in_channel(channel, id);
        if let Some(index) = index {
            state.messages.remove(index);
        }
        index.is_some()
    }

    /// Edits the message `id` in `channel` as `call` asks: the message then,
    /// or `Err` for one that is not the bot's.
    pub(crate) fn edit(&self, channel: u64, id: u64, call: &MockCall) -> Option<Result<Value, ()>> {
        let (body, files) = read_body(&call.headers, &call.body);
        let mut state = self.lock();
        let index = state.in_channel(channel, id)?;
        let message = &mut state.messages[index].message;
        if number(&message["author"]["id"]) != Some(APPLICATION_ID) {
            return Some(Err(()));
        }
        change(message, &body, &files);
        Some(Ok(message.clone()))
    }

    /// Answers what a bot sends for an interaction or through a webhook.
    fn webhook(&self, call: &MockCall) -> MockResponse {
        let path = api_path(call.path_and_query.split('?').next().unwrap_or_default());
        let mut parts = path.split('/').skip(3);
        let token = parts.next().unwrap_or_default().to_owned();
        let named = parts.nth(1).and_then(|id| id.parse::<u64>().ok());
        let (body, files) = read_body(&call.headers, &call.body);
        let mut state = self.lock();
        match (call.method, call.template) {
            (_, Some(CALLBACK)) => {
                // discord: developers/interactions/receiving-and-responding.mdx,
                // "Interaction Callback Type": 4 sends a message, 5 sends one
                // that is filled in later, 6 keeps the message it comes from
                // to be edited later, 7 edits it.
                match body["type"].as_u64() {
                    Some(4) => {
                        state.send(token, true, &body["data"], &files);
                    }
                    Some(5) => {
                        let flags = body["data"]["flags"].as_u64().unwrap_or(0) | LOADING;
                        state.send(token, true, &json!({"flags": flags}), &files);
                    }
                    Some(6 | 7) => {
                        if let Some(index) = state.origin(&token) {
                            change(&mut state.messages[index].message, &body["data"], &files);
                        }
                    }
                    _ => {}
                }
                MockResponse::no_content()
            }
            (Method::Post, _) => {
                let sent = state.send(token, false, &body, &files);
                MockResponse::json(200, sent.to_string())
            }
            (Method::Delete, template) => {
                let original = template == Some(ORIGINAL);
                if let Some(index) = state.position(&token, original, named) {
                    state.messages.remove(index);
                }
                MockResponse::no_content()
            }
            (method, template) => {
                let original = template == Some(ORIGINAL);
                let index = match state.position(&token, original, named) {
                    Some(index) => index,
                    // One the test made up.
                    None => {
                        state.send(token, original, &Value::Null, &[]);
                        let index = state.messages.len() - 1;
                        if let Some(id) = named {
                            state.messages[index].message["id"] = id.to_string().into();
                        }
                        index
                    }
                };
                let message = &mut state.messages[index].message;
                if method == Method::Patch {
                    change(message, &body, &files);
                    if let Some(flags) = message["flags"].as_u64() {
                        message["flags"] = (flags & !LOADING).into();
                    }
                }
                MockResponse::json(200, message.to_string())
            }
        }
    }

    /// Answers a message sent to a channel.
    fn channel(&self, call: &MockCall) -> MockResponse {
        let channel = call.message().channel_id;
        let channel = channel.map_or(DEFAULT_CHANNEL_ID, |id| id.get());
        let (body, files) = read_body(&call.headers, &call.body);
        let mut state = self.lock();
        let id = state.next_id();
        let message = message(id, channel, &body, &files);
        let answer = MockResponse::json(200, message.to_string());
        state.messages.push(Stored {
            token: String::new(),
            original: false,
            message,
        });
        answer
    }
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    fn send(
        &mut self,
        token: String,
        original: bool,
        body: &Value,
        files: &[(String, Bytes)],
    ) -> &Value {
        let id = if original || !self.own_ids {
            MESSAGE_ID
        } else {
            self.next_id()
        };
        let channel = self.channels.get(&token).copied();
        let message = message(id, channel.unwrap_or(MESSAGE_CHANNEL), body, files);
        self.messages.push(Stored {
            token,
            original,
            message,
        });
        &self.messages[self.messages.len() - 1].message
    }

    /// Where the message `id` in `channel` is.
    fn in_channel(&self, channel: u64, id: u64) -> Option<usize> {
        let mut sent = self.messages.iter();
        sent.rposition(|sent| sent.is(id) && number(&sent.message["channel_id"]) == Some(channel))
    }

    /// Where the message is that the interaction `token` comes from, which is
    /// its first answer from now on. One that the test made up is added.
    fn origin(&mut self, token: &str) -> Option<usize> {
        let origin = self.origins.get(token)?;
        let id = number(&origin["id"])?;
        self.updated.insert(token.to_owned(), id);
        if let Some(index) = self.messages.iter().rposition(|sent| sent.is(id)) {
            return Some(index);
        }
        let channel = self.channels.get(token).copied();
        let mut message = message(id, channel.unwrap_or(MESSAGE_CHANNEL), &Value::Null, &[]);
        if let (Some(message), Some(origin)) = (message.as_object_mut(), origin.as_object()) {
            message.extend(origin.clone());
        }
        self.messages.push(Stored {
            token: String::new(),
            original: false,
            message,
        });
        Some(self.messages.len() - 1)
    }

    /// Where the message is that a request names.
    fn position(&self, token: &str, original: bool, id: Option<u64>) -> Option<usize> {
        if original && let Some(id) = self.updated.get(token) {
            return self.messages.iter().rposition(|sent| sent.is(*id));
        }
        self.messages.iter().rposition(|sent| {
            sent.token == token
                && if original {
                    sent.original
                } else {
                    number(&sent.message["id"]) == id
                }
        })
    }
}

/// The message Discord makes from the request `body`.
pub(crate) fn message(id: u64, channel: u64, body: &Value, files: &[(String, Bytes)]) -> Value {
    let mut message: Value = serde_json::from_str(MESSAGE).expect("a valid message");
    message["id"] = id.to_string().into();
    message["channel_id"] = channel.to_string().into();
    // discord: developers/resources/message.mdx, "Message Types": REPLY (19).
    if let Some(reference) = body.get("message_reference").filter(|to| to.is_object()) {
        message["type"] = 19.into();
        message["message_reference"] = json!({
            "type": reference.get("type").and_then(Value::as_u64).unwrap_or(0),
            "message_id": reference["message_id"],
            "channel_id": channel.to_string(),
        });
    }
    change(&mut message, body, files);
    message
}

/// Applies the request `body` to `message`: a field it leaves out stays.
fn change(message: &mut Value, body: &Value, files: &[(String, Bytes)]) {
    if let Some(content) = body.get("content") {
        message["content"] = content.as_str().unwrap_or_default().into();
    }
    if let Some(flags) = body.get("flags").and_then(Value::as_u64) {
        message["flags"] = flags.into();
    }
    if !files.is_empty() {
        let described = body["attachments"].as_array();
        let files = files.iter().enumerate().map(|(index, (name, data))| {
            let sent = described.and_then(|list| list.get(index));
            let id = index + 1;
            json!({
                "id": id.to_string(), "filename": name, "size": data.len(),
                "description": sent.map(|sent| sent["description"].clone()),
                "url": format!("https://cdn.discordapp.com/attachments/1/{id}/{name}"),
                "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/{name}"),
            })
        });
        message["attachments"] = files.collect();
    }
    for key in ["embeds", "components"] {
        let Some(list) = body.get(key) else { continue };
        let mut list = if list.is_array() {
            list.clone()
        } else {
            json!([])
        };
        if key == "components" {
            let mut used = BTreeSet::new();
            numbers(&list, &mut used);
            received(&mut list, &mut used);
        }
        let before = std::mem::replace(&mut message[key], list);
        // A few of them come back in another shape than they are sent in. One
        // that cannot be read as it is must not fail the bot's request.
        if Message::from_json(&mut message.to_string().into_bytes()).is_err() {
            message[key] = if before.is_null() { json!([]) } else { before };
        }
    }
}

/// Where a component holds other ones.
const INSIDE: [&str; 5] = ["components", "component", "accessory", "items", "groups"];

/// Collects the numbers the bot gave its components.
fn numbers(value: &Value, used: &mut BTreeSet<u64>) {
    match value {
        Value::Array(list) => list.iter().for_each(|one| numbers(one, used)),
        Value::Object(component) => {
            used.extend(component.get("id").and_then(Value::as_u64));
            let inside = INSIDE.iter().filter_map(|key| component.get(*key));
            inside.for_each(|children| numbers(children, used));
        }
        _ => {}
    }
}

/// Adds to the components of a request what Discord fills in: numbers that are
/// not in `used`, and defaults.
// discord: developers/components/reference.mdx, "Anatomy of a Component" (an
// `id` that is missing or 0 is the next free number) and the defaults of the
// select menus and the container.
fn received(value: &mut Value, used: &mut BTreeSet<u64>) {
    match value {
        Value::Array(list) => list.iter_mut().for_each(|one| received(one, used)),
        Value::Object(component) => {
            if let Some(kind) = component.get("type").and_then(Value::as_u64) {
                if component.get("id").and_then(Value::as_u64).unwrap_or(0) == 0 {
                    let free = (1..).find(|id| !used.contains(id)).unwrap_or(1);
                    used.insert(free);
                    component.insert("id".to_owned(), free.into());
                }
                if matches!(kind, 3 | 5..=8) {
                    component.entry("min_values").or_insert_with(|| 1.into());
                    component.entry("max_values").or_insert_with(|| 1.into());
                }
                if kind == 17 {
                    component.entry("spoiler").or_insert(false.into());
                }
            }
            for key in INSIDE {
                if let Some(children) = component.get_mut(key) {
                    received(children, used);
                }
            }
        }
        _ => {}
    }
}

/// Lets `discord` accept every answer to an interaction.
pub(crate) fn answer_interactions(discord: &MockDiscord) -> Answers {
    let answers = Answers::new();
    for (method, template) in [
        (Method::Post, CALLBACK),
        (Method::Post, FOLLOWUP),
        (Method::Get, ORIGINAL),
        (Method::Patch, ORIGINAL),
        (Method::Delete, ORIGINAL),
        (Method::Get, WEBHOOK_MESSAGE),
        (Method::Patch, WEBHOOK_MESSAGE),
        (Method::Delete, WEBHOOK_MESSAGE),
    ] {
        let answers = answers.clone();
        let respond = Arc::new(move |call: &MockCall| answers.webhook(call));
        discord.respond_with(method, template, respond);
    }
    answers
}

/// Lets `discord` accept messages to channels, in the numbering of
/// `answers`.
pub(crate) fn accept_messages(discord: &MockDiscord, answers: &Answers) {
    let answers = answers.clone();
    let respond = Arc::new(move |call: &MockCall| answers.channel(call));
    discord.respond_with(Method::Post, CREATE_MESSAGE, respond);
}

/// The bot's commands: the global ones (server 0) and those of servers.
#[derive(Default)]
struct Commands {
    lists: BTreeMap<u64, Vec<Value>>,
    created: u64,
}

impl Commands {
    /// `spec` as Discord returns it. A command keeps its ID when it is
    /// registered again under the same name.
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Object" and "Bulk Overwrite Global Application
    // Commands".
    fn register(&mut self, server: u64, spec: &Value) -> Value {
        let mut command = spec.clone();
        let kind = |command: &Value| command.get("type").and_then(Value::as_u64).unwrap_or(1);
        let known = self
            .lists
            .get(&server)
            .into_iter()
            .flatten()
            .find(|known| known["name"] == spec["name"] && kind(known) == kind(spec));
        let id = match known {
            Some(known) => known["id"].clone(),
            None => {
                self.created += 1;
                (FIRST_COMMAND + self.created - 1).to_string().into()
            }
        };
        command["type"] = kind(spec).into();
        command["version"] = id.clone();
        command["id"] = id;
        command["application_id"] = APPLICATION_ID.to_string().into();
        for (key, missing) in [
            ("description", json!("")),
            ("default_member_permissions", Value::Null),
        ] {
            if command.get(key).is_none() {
                command[key] = missing;
            }
        }
        if server != 0 {
            command["guild_id"] = server.to_string().into();
        }
        command
    }

    fn answer(&mut self, call: &MockCall) -> MockResponse {
        let path = api_path(call.path_and_query.split('?').next().unwrap_or_default());
        let after = |name: &str| {
            let mut parts = path.split('/').skip_while(|part| *part != name).skip(1);
            parts.next().and_then(|id| id.parse::<u64>().ok())
        };
        let server = after("guilds").unwrap_or(0);
        let sent = call.json();
        let Some(id) = after("commands") else {
            return match call.method {
                Method::Put => {
                    let sent = sent.as_array().into_iter().flatten();
                    let list: Vec<Value> = sent.map(|spec| self.register(server, spec)).collect();
                    let answer = Value::from(list.clone()).to_string();
                    self.lists.insert(server, list);
                    MockResponse::json(200, answer)
                }
                Method::Post => {
                    let command = self.register(server, &sent);
                    let list = self.lists.entry(server).or_default();
                    list.retain(|known| known["id"] != command["id"]);
                    list.push(command.clone());
                    MockResponse::json(201, command.to_string())
                }
                _ => {
                    let list = self.lists.get(&server).cloned().unwrap_or_default();
                    MockResponse::json(200, Value::from(list).to_string())
                }
            };
        };
        let list = self.lists.entry(server).or_default();
        let Some(index) = list
            .iter()
            .position(|known| number(&known["id"]) == Some(id))
        else {
            // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON
            // Error Codes".
            return MockResponse::error(404, 10063, "Unknown application command");
        };
        match call.method {
            Method::Delete => {
                list.remove(index);
                MockResponse::no_content()
            }
            Method::Patch => {
                if let (Some(command), Value::Object(sent)) = (list[index].as_object_mut(), sent) {
                    command.extend(sent);
                }
                MockResponse::json(200, list[index].to_string())
            }
            _ => MockResponse::json(200, list[index].to_string()),
        }
    }
}

/// Lets `discord` keep the commands the bot registers.
pub(crate) fn accept_commands(discord: &MockDiscord) {
    let commands = Arc::new(Mutex::new(Commands::default()));
    let lists = [COMMANDS, GUILD_COMMANDS];
    let single = [COMMAND, GUILD_COMMAND];
    let of_lists = [Method::Get, Method::Put, Method::Post];
    let of_single = [Method::Get, Method::Patch, Method::Delete];
    let operations = lists
        .into_iter()
        .flat_map(|template| of_lists.map(|method| (method, template)))
        .chain(
            single
                .into_iter()
                .flat_map(|template| of_single.map(|method| (method, template))),
        );
    for (method, template) in operations {
        let commands = Arc::clone(&commands);
        let respond = Arc::new(move |call: &MockCall| {
            let mut commands = commands.lock().unwrap_or_else(PoisonError::into_inner);
            commands.answer(call)
        });
        discord.respond_with(method, template, respond);
    }
}
