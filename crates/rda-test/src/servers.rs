//! What a [`TestClient`](crate::client::TestClient) knows about the servers
//! of its test: who has which roles, and what they allow.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rda_base::time::{Clock, Wall};
use rda_model::channel::{ChannelPermissionOverwrite, ChannelType};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::{
    ChannelView, GuildView, MemberView, Permissions, VisibleChannel, guild_permissions,
    permissions_in,
};
use rda_model::timestamp::Timestamp;
use serde_json::{Map, Value, json};

use crate::bot::{APPLICATION_ID, DEFAULT_USER_NAME, sample_member};

/// The servers as the events of the test and the bot's own requests leave
/// them.
#[derive(Clone)]
pub(crate) struct Servers {
    by_id: Arc<Mutex<BTreeMap<u64, Value>>>,
    /// Tells whether a timeout is over.
    clock: Arc<dyn Clock>,
}

impl Servers {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            by_id: Arc::default(),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<u64, Value>> {
        self.by_id.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Follows the event `name`, as the bot's cache does.
    pub(crate) fn apply(&self, name: &str, data: &Value) {
        let mut servers = self.lock();
        match name {
            "GUILD_CREATE" => {
                if let Some(id) = number(&data["id"])
                    && data["unavailable"] != true
                {
                    servers.insert(id, data.clone());
                }
                return;
            }
            "GUILD_DELETE" => {
                if let Some(id) = number(&data["id"]) {
                    servers.remove(&id);
                }
                return;
            }
            "GUILD_UPDATE" => {
                let server = number(&data["id"]).and_then(|id| servers.get_mut(&id));
                if let Some(server) = server {
                    merge(server, data);
                }
                return;
            }
            _ => {}
        }
        let Some(server) = number(&data["guild_id"]).and_then(|id| servers.get_mut(&id)) else {
            return;
        };
        match name {
            "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
                upsert(server, "members", "/user/id", data);
            }
            "GUILD_MEMBER_REMOVE" => remove(server, "members", "/user/id", &data["user"]["id"]),
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => {
                upsert(server, "roles", "/id", &data["role"]);
            }
            "GUILD_ROLE_DELETE" => remove(server, "roles", "/id", &data["role_id"]),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => upsert(server, "channels", "/id", data),
            "CHANNEL_DELETE" => remove(server, "channels", "/id", &data["id"]),
            "THREAD_CREATE" | "THREAD_UPDATE" => upsert(server, "threads", "/id", data),
            "THREAD_DELETE" => remove(server, "threads", "/id", &data["id"]),
            _ => {}
        }
    }

    /// The servers as `GET /users/@me/guilds` with the query of `path` lists
    /// them.
    // discord: developers/resources/user.mdx, "Get Current User Guilds".
    pub(crate) fn list(&self, path: &str) -> Value {
        let query = path.split_once('?').map_or("", |(_, query)| query);
        let param = |name: &str| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value.parse::<u64>().ok())
        };
        let (after, before) = (param("after"), param("before"));
        let limit = usize::try_from(param("limit").unwrap_or(200)).unwrap_or(200);
        let now = self.clock.wall();
        let servers = self.lock();
        let mut wanted: Vec<_> = servers
            .iter()
            .filter(|(id, _)| after.is_none_or(|after| **id > after))
            .filter(|(id, _)| before.is_none_or(|before| **id < before))
            .collect();
        if before.is_some() && after.is_none() {
            // The page right before that server.
            wanted.drain(..wanted.len().saturating_sub(limit));
        }
        let list = wanted.into_iter().take(limit).map(|(id, server)| {
            let bot = member(server, APPLICATION_ID).unwrap_or(&Value::Null);
            let permissions = permissions(server, APPLICATION_ID, bot, None, now);
            json!({
                "id": id.to_string(), "name": server["name"].as_str().unwrap_or("Test server"),
                "icon": null, "banner": null, "features": [],
                "owner": server["owner_id"] == APPLICATION_ID.to_string().as_str(),
                "permissions": permissions.bits().to_string(),
            })
        });
        list.collect()
    }

    /// The member `user` of the server `guild`, as it was described.
    pub(crate) fn member(&self, guild: u64, user: u64) -> Option<Value> {
        member(self.lock().get(&guild)?, user).cloned()
    }

    /// Whether the bot is in the server `guild`.
    pub(crate) fn has(&self, guild: u64) -> bool {
        self.lock().contains_key(&guild)
    }

    /// Whether the server `guild` has the role `role`.
    pub(crate) fn has_role(&self, guild: u64, role: u64) -> bool {
        let servers = self.lock();
        servers
            .get(&guild)
            .is_some_and(|server| item(server, "roles", role).is_some())
    }

    /// The server `guild` as `GET /guilds/{guild_id}` returns it: without
    /// what only its `GUILD_CREATE` event has.
    // discord: developers/events/gateway-events.mdx, "Guild Create Extra
    // Fields".
    pub(crate) fn guild(&self, guild: u64) -> Option<Value> {
        let mut server = self.lock().get(&guild)?.clone();
        let fields = server.as_object_mut()?;
        for key in [
            "joined_at",
            "large",
            "unavailable",
            "member_count",
            "voice_states",
            "members",
            "channels",
            "threads",
            "presences",
            "stage_instances",
            "guild_scheduled_events",
            "soundboard_sounds",
        ] {
            fields.remove(key);
        }
        Some(server)
    }

    /// The `list` (`"channels"` or `"roles"`) of the server `guild`.
    pub(crate) fn list_of(&self, guild: u64, list: &str) -> Option<Value> {
        let mut items = self.lock().get(&guild)?[list].clone();
        if !items.is_array() {
            items = json!([]);
        }
        if list == "channels" {
            for channel in items.as_array_mut().into_iter().flatten() {
                channel["guild_id"] = guild.to_string().into();
            }
        }
        Some(items)
    }

    /// The channel or thread `id` of any server.
    pub(crate) fn channel(&self, id: u64) -> Option<Value> {
        self.lock().iter().find_map(|(guild, server)| {
            let known = item(server, "channels", id).or_else(|| item(server, "threads", id));
            let mut channel = known?.clone();
            channel["guild_id"] = guild.to_string().into();
            Some(channel)
        })
    }

    /// The user `id`, as a member of any server.
    pub(crate) fn user(&self, id: u64) -> Option<Value> {
        let servers = self.lock();
        let mut servers = servers.values();
        servers.find_map(|server| Some(member(server, id)?["user"].clone()))
    }

    /// The member `user` of the server `guild` as the REST API returns one.
    pub(crate) fn rest_member(&self, guild: u64, user: u64) -> Option<Value> {
        let mut member = self.member(guild, user)?;
        member.as_object_mut()?.remove("guild_id");
        Some(member)
    }

    /// Changes the member `user` of the server `guild`; whether there is one.
    pub(crate) fn change_member(
        &self,
        guild: u64,
        user: u64,
        change: impl FnOnce(&mut Value),
    ) -> bool {
        let mut servers = self.lock();
        let members = servers
            .get_mut(&guild)
            .and_then(|server| server.get_mut("members"))
            .and_then(Value::as_array_mut);
        let member = members
            .into_iter()
            .flatten()
            .find(|member| number(&member["user"]["id"]) == Some(user));
        let known = member.is_some();
        if let Some(member) = member {
            change(member);
        }
        known
    }

    /// Takes the member `user` out of the server `guild`; whether there was
    /// one.
    pub(crate) fn remove_member(&self, guild: u64, user: u64) -> bool {
        let mut servers = self.lock();
        let Some(server) = servers.get_mut(&guild) else {
            return false;
        };
        let known = member(server, user).is_some();
        remove(server, "members", "/user/id", &user.to_string().into());
        known
    }

    /// Replaces the sample objects in the `resolved` data of an interaction
    /// from a server with what the test has described. `given` are the ones
    /// the test has set itself.
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Resolved Data Structure": partial members have no `user`, `deaf` and
    // `mute`, partial channels have few fields, and both have `permissions`.
    pub(crate) fn resolve(&self, interaction: &mut Value, given: &BTreeSet<(String, u64)>) {
        let now = self.clock.wall();
        let servers = self.lock();
        let Some(guild) = number(&interaction["guild_id"]) else {
            return;
        };
        let Some(server) = servers.get(&guild) else {
            return;
        };
        let channel = number(&interaction["channel_id"]);
        let invoker = interaction["member"].clone();
        let Some(resolved) = interaction.pointer_mut("/data/resolved") else {
            return;
        };
        let samples = |resolved: &Value, kind: &str| -> Vec<u64> {
            let objects = resolved[kind].as_object().into_iter().flatten();
            objects
                .filter_map(|(id, _)| id.parse().ok())
                .filter(|id| !given.contains(&(kind.to_owned(), *id)))
                .collect()
        };
        for id in samples(resolved, "roles") {
            if let Some(role) = item(server, "roles", id) {
                resolved["roles"][id.to_string()] = role.clone();
            }
        }
        for id in samples(resolved, "users") {
            let Some(known) = member(server, id) else {
                continue;
            };
            let key = id.to_string();
            merge(&mut resolved["users"][&key], &known["user"]);
            if given.contains(&("members".to_owned(), id)) {
                continue;
            }
            let mut partial = sample_member();
            merge(&mut partial, known);
            if let Some(partial) = partial.as_object_mut() {
                for field in ["user", "deaf", "mute", "guild_id"] {
                    partial.remove(field);
                }
            }
            let allowed = permissions(server, id, known, channel, now);
            partial["permissions"] = allowed.bits().to_string().into();
            resolved["members"][key] = partial;
        }
        for id in samples(resolved, "channels") {
            let known = item(server, "channels", id).or_else(|| item(server, "threads", id));
            let Some(known) = known else { continue };
            let Some(sample) = resolved["channels"][id.to_string()].as_object_mut() else {
                continue;
            };
            for (key, value) in sample.iter_mut() {
                // The kind is the one the test has named.
                if let Some(known) = known.get(key).filter(|_| key != "type") {
                    *value = known.clone();
                }
            }
            sample.insert("guild_id".to_owned(), guild.to_string().into());
            if let Some(user) = number(&invoker["user"]["id"]) {
                let allowed = permissions(server, user, &invoker, Some(id), now);
                let allowed = allowed.bits().to_string();
                sample.insert("permissions".to_owned(), allowed.into());
            }
        }
    }

    /// Fills in what Discord sends with an interaction from a server: the
    /// roles of the member (unless `roles_given`) and what the member and
    /// the bot may do in the channel. What the test has set stays.
    pub(crate) fn complete(&self, interaction: &mut Value, roles_given: bool) {
        let now = self.clock.wall();
        let servers = self.lock();
        let Some(server) = number(&interaction["guild_id"]).and_then(|id| servers.get(&id)) else {
            return;
        };
        let channel = number(&interaction["channel_id"]);
        if let Some(user) = number(&interaction["member"]["user"]["id"]) {
            let known = member(server, user);
            let sent = &mut interaction["member"];
            if let Some(known) = known.and_then(Value::as_object) {
                if !roles_given {
                    sent["roles"] = known.get("roles").cloned().unwrap_or_default();
                }
                if let Some(user) = known.get("user").and_then(Value::as_object) {
                    for (key, value) in user {
                        let set = sent["user"].get(key);
                        if set.is_none_or(|set| key == "username" && set == DEFAULT_USER_NAME) {
                            sent["user"][key] = value.clone();
                        }
                    }
                }
                if let Some(sent) = sent.as_object_mut() {
                    for (key, value) in known {
                        if !sent.contains_key(key) {
                            sent.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            if sent.get("permissions").is_none() {
                let permissions = permissions(server, user, sent, channel, now);
                sent["permissions"] = permissions.bits().to_string().into();
            }
        }
        if interaction.get("app_permissions").is_none()
            && let Some(bot) = member(server, APPLICATION_ID)
        {
            let permissions = permissions(server, APPLICATION_ID, bot, channel, now);
            interaction["app_permissions"] = permissions.bits().to_string().into();
        }
    }
}

/// The ID in `value`, a string as Discord sends it.
pub(crate) fn number(value: &Value) -> Option<u64> {
    value.as_str()?.parse().ok()
}

fn member(server: &Value, user: u64) -> Option<&Value> {
    server["members"]
        .as_array()?
        .iter()
        .find(|member| number(&member["user"]["id"]) == Some(user))
}

/// The object with the ID `id` in `list` of `server`.
fn item<'a>(server: &'a Value, list: &str, id: u64) -> Option<&'a Value> {
    let items = server[list].as_array()?;
    items.iter().find(|item| number(&item["id"]) == Some(id))
}

fn merge(into: &mut Value, from: &Value) {
    if let (Some(into), Some(from)) = (into.as_object_mut(), from.as_object()) {
        for (key, value) in from {
            into.insert(key.clone(), value.clone());
        }
    }
}

/// Changes the item of `list` with the same ID as `item`, or adds it, also
/// to a server the test described without that list.
fn upsert(server: &mut Value, list: &str, id: &str, item: &Value) {
    if !server[list].is_array() {
        server[list] = Value::Array(Vec::new());
    }
    let Some(items) = server[list].as_array_mut() else {
        return;
    };
    match items
        .iter_mut()
        .find(|known| known.pointer(id) == item.pointer(id))
    {
        Some(known) => merge(known, item),
        None => items.push(item.clone()),
    }
}

fn remove(server: &mut Value, list: &str, pointer: &str, id: &Value) {
    if let Some(items) = server.get_mut(list).and_then(Value::as_array_mut) {
        items.retain(|known| known.pointer(pointer) != Some(id));
    }
}

/// What `user`, described by `member`, may do in `channel`; in the whole
/// server when the test has not described the channel.
fn permissions(
    server: &Value,
    user: u64,
    member: &Value,
    channel: Option<u64>,
    now: Wall,
) -> Permissions {
    let Some(view) = View::of(server) else {
        return Permissions::empty();
    };
    let roles: Vec<RoleId> = ids(&member["roles"]);
    let until = member["communication_disabled_until"]
        .as_str()
        .and_then(|until| Timestamp::parse(until).ok());
    let Some(user) = UserId::new(user) else {
        return Permissions::empty();
    };
    let member = MemberView::new(user, &roles).timed_out_until(until);
    channel
        .and_then(ChannelId::new)
        .and_then(|channel| permissions_in(&view, &member, channel, now).known())
        .or_else(|| guild_permissions(&view, &member, now).ok())
        .unwrap_or_default()
}

fn ids(list: &Value) -> Vec<RoleId> {
    let list = list.as_array().into_iter().flatten();
    list.filter_map(number).filter_map(RoleId::new).collect()
}

struct ChannelOf {
    kind: ChannelType,
    overwrites: Vec<ChannelPermissionOverwrite>,
    parent: Option<ChannelId>,
    locked: bool,
}

/// A server for the computation of permissions.
struct View {
    id: GuildId,
    owner: Option<UserId>,
    roles: BTreeMap<RoleId, Permissions>,
    channels: BTreeMap<ChannelId, ChannelOf>,
}

impl View {
    fn of(server: &Value) -> Option<Self> {
        let list = |key: &str| {
            let list = server[key].as_array().into_iter().flatten();
            list.filter_map(Value::as_object)
        };
        let id = |object: &Map<String, Value>| number(object.get("id")?);
        let roles = list("roles").filter_map(|role| {
            let bits = role.get("permissions")?.as_str()?.parse().ok()?;
            let permissions = Permissions::from_bits_retain(bits);
            Some((RoleId::new(id(role)?)?, permissions))
        });
        let channels = list("channels")
            .chain(list("threads"))
            .filter_map(|channel| {
                let overwrites = channel.get("permission_overwrites").cloned();
                let of = ChannelOf {
                    kind: ChannelType::from_value(channel.get("type")?.as_i64()?),
                    overwrites: overwrites
                        .and_then(|overwrites| serde_json::from_value(overwrites).ok())
                        .unwrap_or_default(),
                    parent: channel
                        .get("parent_id")
                        .and_then(number)
                        .and_then(ChannelId::new),
                    locked: channel
                        .get("thread_metadata")
                        .is_some_and(|thread| thread["locked"] == true),
                };
                Some((ChannelId::new(id(channel)?)?, of))
            });
        Some(Self {
            id: GuildId::new(number(&server["id"])?)?,
            owner: number(&server["owner_id"]).and_then(UserId::new),
            roles: roles.collect(),
            channels: channels.collect(),
        })
    }
}

impl GuildView for View {
    fn id(&self) -> GuildId {
        self.id
    }

    fn owner_id(&self) -> Option<UserId> {
        self.owner
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.roles.get(&role).copied()
    }

    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
        let channel = self.channels.get(&channel)?;
        let mut view =
            VisibleChannel::new(channel.kind, &channel.overwrites).locked(channel.locked);
        view.parent_id = channel.parent;
        Some(ChannelView::Visible(view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_adds_to_a_list_the_server_was_described_without() {
        let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(0));
        let servers = Servers::new(Arc::new(clock));
        servers.apply("GUILD_CREATE", &json!({"id": "1"}));
        let member = json!({"guild_id": "1", "user": {"id": "5"}, "roles": ["3"]});
        servers.apply("GUILD_MEMBER_ADD", &member);
        let known = servers.member(1, 5).expect("the member was added");
        assert_eq!(known["roles"], json!(["3"]));
    }
}
