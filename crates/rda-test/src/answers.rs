//! What the mock Discord answers to the test bots: the messages and commands
//! a bot sends come back as Discord would return them.

use std::collections::BTreeMap;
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

impl Answers {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(State {
            own_ids: false,
            next: FIRST_MESSAGE,
            channels: BTreeMap::new(),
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
                // that is filled in later.
                if matches!(body["type"].as_u64(), Some(4 | 5)) {
                    let mut data = body["data"].clone();
                    if body["type"] == 5 {
                        // LOADING.
                        data = json!({"flags": data["flags"].as_u64().unwrap_or(0) | 1 << 7});
                    }
                    state.send(token, true, &data, &files);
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

    /// Where the message is that a request names.
    fn position(&self, token: &str, original: bool, id: Option<u64>) -> Option<usize> {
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
        let list = if list.is_array() {
            list.clone()
        } else {
            json!([])
        };
        let before = std::mem::replace(&mut message[key], list);
        // A few of them come back in another shape than they are sent in. One
        // that cannot be read as it is must not fail the bot's request.
        if Message::from_json(&mut message.to_string().into_bytes()).is_err() {
            message[key] = if before.is_null() { json!([]) } else { before };
        }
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
