//! What the mock Discord answers from what a
//! [`TestClient`](crate::client::TestClient) knows: the messages, servers and
//! members of the test.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use rda_http::route::Method;
use serde_json::{Value, json};

use crate::answers::Answers;
use crate::bot::{APPLICATION_ID, sample_user};
use crate::mock::{MockCall, MockDiscord, MockResponse, api_path};
use crate::servers::{Servers, number};

const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
const BULK_DELETE: &str = "/channels/{channel_id}/messages/bulk-delete";
const REACTIONS: &str = "/channels/{channel_id}/messages/{message_id}/reactions";
const REACTION: &str = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}";
const OWN_REACTION: &str =
    "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me";
const USER_REACTION: &str =
    "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/{user_id}";
const CHANNEL: &str = "/channels/{channel_id}";
const GUILD: &str = "/guilds/{guild_id}";
const CHANNELS: &str = "/guilds/{guild_id}/channels";
const ROLES: &str = "/guilds/{guild_id}/roles";
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
const OWN_MEMBER: &str = "/guilds/{guild_id}/members/@me";
const MEMBER_ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
const BAN: &str = "/guilds/{guild_id}/bans/{user_id}";
const USER: &str = "/users/{user_id}";
const DIRECT: &str = "/users/@me/channels";

/// The ID of the first direct message channel.
const FIRST_DIRECT: u64 = 3_000_000;

/// The hash of a picture that the bot has uploaded.
const PICTURE: &str = "0123456789abcdef0123456789abcdef";

/// The direct message channels the bot has opened: channel by user.
type Direct = Arc<Mutex<BTreeMap<u64, u64>>>;

/// Lets `discord` answer from the messages of `answers` and from `servers`.
pub(crate) fn answer_from_known(discord: &MockDiscord, servers: &Servers, answers: &Answers) {
    for (method, template) in [
        (Method::Get, MESSAGE),
        (Method::Patch, MESSAGE),
        (Method::Delete, MESSAGE),
        (Method::Post, BULK_DELETE),
        (Method::Put, OWN_REACTION),
        (Method::Delete, OWN_REACTION),
        (Method::Delete, USER_REACTION),
        (Method::Delete, REACTION),
        (Method::Delete, REACTIONS),
    ] {
        let answers = answers.clone();
        let respond = Arc::new(move |call: &MockCall| message(&answers, call));
        discord.respond_with(method, template, respond);
    }
    let direct = Direct::default();
    for (method, template) in [
        (Method::Get, CHANNEL),
        (Method::Post, DIRECT),
        (Method::Get, USER),
        (Method::Get, GUILD),
        (Method::Get, CHANNELS),
        (Method::Get, ROLES),
        (Method::Get, MEMBER),
        (Method::Patch, MEMBER),
        (Method::Patch, OWN_MEMBER),
        (Method::Delete, MEMBER),
        (Method::Put, MEMBER_ROLE),
        (Method::Delete, MEMBER_ROLE),
        (Method::Put, BAN),
    ] {
        let (servers, direct) = (servers.clone(), Arc::clone(&direct));
        let respond = Arc::new(move |call: &MockCall| server(&servers, &direct, call));
        discord.respond_with(method, template, respond);
    }
}

/// The number at `index` of the path: 1 is the ID in `/channels/{id}/..`.
fn part(call: &MockCall, index: usize) -> u64 {
    let path = api_path(call.path_and_query.split('?').next().unwrap_or_default());
    let part = path.split('/').nth(index + 1);
    part.and_then(|part| part.parse().ok()).unwrap_or_default()
}

fn found(object: Option<Value>, missing: fn() -> MockResponse) -> MockResponse {
    object.map_or_else(missing, |object| {
        MockResponse::json(200, object.to_string())
    })
}

// discord: developers/topics/opcodes-and-status-codes.mdx, "JSON Error Codes".
fn no_channel() -> MockResponse {
    MockResponse::error(404, 10003, "Unknown Channel")
}

fn no_guild() -> MockResponse {
    MockResponse::error(404, 10004, "Unknown Guild")
}

fn no_member() -> MockResponse {
    MockResponse::error(404, 10007, "Unknown Member")
}

fn no_message() -> MockResponse {
    MockResponse::error(404, 10008, "Unknown Message")
}

fn no_role() -> MockResponse {
    MockResponse::error(404, 10011, "Unknown Role")
}

// discord: developers/resources/message.mdx: the operations and what they
// return.
fn message(answers: &Answers, call: &MockCall) -> MockResponse {
    let channel = part(call, 1);
    if call.template == Some(BULK_DELETE) {
        let sent = call.json();
        let ids = sent["messages"].as_array().into_iter().flatten();
        for id in ids.filter_map(number) {
            answers.remove(channel, id);
        }
        return MockResponse::no_content();
    }
    let id = part(call, 3);
    match (call.method, call.template) {
        (Method::Patch, _) => match answers.edit(channel, id, call) {
            Some(Ok(message)) => MockResponse::json(200, message.to_string()),
            Some(Err(())) => {
                let text = "Cannot edit a message authored by another user";
                MockResponse::error(403, 50005, text)
            }
            None => no_message(),
        },
        (Method::Get, _) => found(answers.get(channel, id), no_message),
        (Method::Delete, Some(MESSAGE)) => {
            if answers.remove(channel, id) {
                MockResponse::no_content()
            } else {
                no_message()
            }
        }
        // A reaction.
        _ if answers.get(channel, id).is_some() => MockResponse::no_content(),
        _ => no_message(),
    }
}

// discord: developers/resources/guild.mdx, channel.mdx and user.mdx: the
// operations and what they return.
fn server(servers: &Servers, direct: &Direct, call: &MockCall) -> MockResponse {
    let (id, user) = (part(call, 1), part(call, 3));
    match (call.method, call.template) {
        (_, Some(DIRECT)) => {
            let Some(user) = number(&call.json()["recipient_id"]) else {
                return MockResponse::error(400, 50035, "Invalid Form Body");
            };
            let mut direct = direct.lock().unwrap_or_else(PoisonError::into_inner);
            let next = FIRST_DIRECT + direct.len() as u64;
            let channel = *direct.entry(user).or_insert(next);
            let user = known_user(servers, user);
            MockResponse::json(200, direct_channel(channel, &user).to_string())
        }
        (_, Some(CHANNEL)) => {
            let known = servers.channel(id).or_else(|| {
                let direct = direct.lock().unwrap_or_else(PoisonError::into_inner);
                let (user, _) = direct.iter().find(|(_, channel)| **channel == id)?;
                Some(direct_channel(id, &known_user(servers, *user)))
            });
            found(known, no_channel)
        }
        (_, Some(USER)) => MockResponse::json(200, known_user(servers, id).to_string()),
        (_, Some(GUILD)) => found(servers.guild(id), no_guild),
        (_, Some(CHANNELS)) => found(servers.list_of(id, "channels"), no_guild),
        (_, Some(ROLES)) => found(servers.list_of(id, "roles"), no_guild),
        _ if !servers.has(id) => no_guild(),
        (Method::Get, Some(MEMBER)) => found(servers.rest_member(id, user), no_member),
        (Method::Patch, Some(MEMBER)) => {
            let changed = servers.change_member(id, user, |member| {
                if let (Some(member), Value::Object(sent)) = (member.as_object_mut(), call.json()) {
                    member.extend(sent);
                }
            });
            if changed {
                found(servers.rest_member(id, user), no_member)
            } else {
                no_member()
            }
        }
        // "Modify Current Member": the bot's name and pictures in the server.
        // The text of its profile is not part of a member.
        (_, Some(OWN_MEMBER)) => {
            let sent = call.json();
            let changed = servers.change_member(id, APPLICATION_ID, |member| {
                if let Some(nick) = sent.get("nick") {
                    member["nick"] = nick.clone();
                }
                for picture in ["avatar", "banner"] {
                    match sent.get(picture) {
                        Some(Value::Null) => member[picture] = Value::Null,
                        Some(_) => member[picture] = PICTURE.into(),
                        None => {}
                    }
                }
            });
            if changed {
                found(servers.rest_member(id, APPLICATION_ID), no_member)
            } else {
                no_member()
            }
        }
        (Method::Delete, Some(MEMBER)) => {
            if servers.remove_member(id, user) {
                MockResponse::no_content()
            } else {
                no_member()
            }
        }
        (_, Some(BAN)) => {
            servers.remove_member(id, user);
            MockResponse::no_content()
        }
        (method, _) => {
            let role = part(call, 5);
            if !servers.has_role(id, role) {
                return no_role();
            }
            let role = Value::from(role.to_string());
            let changed = servers.change_member(id, user, |member| {
                if !member["roles"].is_array() {
                    member["roles"] = json!([]);
                }
                if let Some(roles) = member["roles"].as_array_mut() {
                    roles.retain(|known| *known != role);
                    if method == Method::Put {
                        roles.push(role);
                    }
                }
            });
            if changed {
                MockResponse::no_content()
            } else {
                no_member()
            }
        }
    }
}

/// Nobody is unknown: a test need not describe the users it names.
fn known_user(servers: &Servers, id: u64) -> Value {
    servers.user(id).unwrap_or_else(|| sample_user(id))
}

// discord: developers/resources/channel.mdx, "Channel Types": DM (1).
fn direct_channel(id: u64, user: &Value) -> Value {
    json!({"id": id.to_string(), "type": 1, "last_message_id": null, "flags": 0,
        "recipients": [user]})
}
